//! Present GL video textures through the renderer's DMA-BUF importer.

use enzui_external_image::{DmaBuf, ExternalFrame, Lease, Plane, Status, fourcc};
use enzui_services::media::{
    MediaError, VideoService, VideoServiceConfig, video_service::VideoSinkContext,
};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as app;
use gstreamer_video::{VideoColorimetry, VideoInfo, VideoTransferFunction};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

pub(crate) struct Player {
    service: VideoService,
    latest: Arc<Mutex<Option<Picture>>>,
}

impl std::ops::Deref for Player {
    type Target = VideoService;
    fn deref(&self) -> &VideoService {
        &self.service
    }
}
impl std::ops::DerefMut for Player {
    fn deref_mut(&mut self) -> &mut VideoService {
        &mut self.service
    }
}

impl Player {
    pub(super) fn new(config: VideoServiceConfig) -> Result<Self, MediaError> {
        let latest = Arc::new(Mutex::new(None));
        let output = Arc::clone(&latest);
        let service = VideoService::new_with_sink(config, move |context| {
            if std::env::var_os("WAYLAND_DISPLAY").is_none()
                || std::env::var("ICED_BACKEND").is_ok_and(|v| v == "tiny-skia")
                || std::env::var_os("ENZUI_VIDEO_DISABLE_GL").is_some()
                || matches!(enzui_external_image::support(), Some(None))
            {
                return None;
            }
            sink(context, Arc::clone(&output))
        })?;
        Ok(Self { service, latest })
    }

    pub(super) fn shutdown(self) {
        drop(self.latest);
        let _ = self.service.shutdown(std::time::Duration::from_secs(5));
    }

    pub(super) fn take_picture(&self) -> Option<Picture> {
        let picture = self.latest.lock().ok()?.take()?;
        (picture.context.generation() == self.generation()).then_some(picture)
    }
}

pub(crate) struct Picture {
    pub(crate) source: enzui_external_image::ExternalFrameSource,
    sample: Arc<Mutex<gst::Sample>>,
    context: VideoSinkContext,
    pub(super) thumbnail: Option<crate::model::thumbnail::Thumbnail>,
}

impl Picture {
    pub(super) fn check(&self) {
        if self
            .source
            .latest()
            .is_some_and(|frame| matches!(frame.status(), Status::Refused(_)))
        {
            self.context.fallback();
        }
    }

    pub(super) fn snapshot(&self) -> Option<gst::Sample> {
        self.sample.lock().ok().map(|sample| sample.clone())
    }

    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        let frame = self.source.latest()?;
        Some((frame.buffer().width, frame.buffer().height))
    }
}

pub(super) fn pixels(sample: &gst::Sample) -> Option<Vec<u8>> {
    use gstreamer_video::{VideoFrameRef, prelude::*};
    let info = VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = VideoFrameRef::from_buffer_ref_readable(sample.buffer()?, &info).ok()?;
    let stride = usize::try_from(frame.plane_stride()[0]).ok()?;
    let width = info.width() as usize * 4;
    if width == 0 || stride < width {
        return None;
    }
    let mut result = Vec::with_capacity(width * info.height() as usize);
    for row in frame
        .plane_data(0)
        .ok()?
        .chunks(stride)
        .take(info.height() as usize)
    {
        result.extend_from_slice(row.get(..width)?);
    }
    (result.len() == width * info.height() as usize).then_some(result)
}

fn transfer(caps: &gst::CapsRef) -> f32 {
    let color = caps
        .structure(0)
        .and_then(|s| s.get::<&str>("colorimetry").ok())
        .and_then(|name| name.parse::<VideoColorimetry>().ok());
    match color.map(|c| c.transfer()) {
        Some(VideoTransferFunction::Smpte2084) => 1.0,
        Some(VideoTransferFunction::AribStdB67) => 2.0,
        _ => 0.0,
    }
}

fn renderer() -> Option<(enzui_external_image::Support, std::fs::File)> {
    let support = enzui_external_image::support().flatten()?;
    let (_, minor) = support.device?.render?;
    let node = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("/dev/dri/renderD{minor}"))
        .ok()?;
    if support.compare_node(node.as_fd()) != enzui_external_image::DeviceMatch::Same {
        return None;
    }
    Some((support, node))
}

fn sink(context: VideoSinkContext, latest: Arc<Mutex<Option<Picture>>>) -> Option<gst::Element> {
    // VA decoders may otherwise negotiate a CPU-mapped NV12 surface for
    // cropped pictures. Let the VA postprocessor export the visible region.
    let va = if gst::ElementFactory::find("vapostproc").is_some()
        && gst::ElementFactory::find("nvh264dec").is_none()
    {
        "vapostproc ! video/x-raw(memory:DMABuf) ! "
    } else {
        ""
    };
    let bin = gst::parse::bin_from_description(
        &format!("{va}glupload name=upload ! glcolorconvert ! gloverlaycompositor ! glshader name=tone ! glvideoflip video-direction=auto ! video/x-raw(memory:GLMemory),format=RGBA,pixel-aspect-ratio=1/1,texture-target=2D ! appsink name=out max-buffers=1 drop=true qos=true max-lateness=80000000 processing-deadline=0"),
        true).ok()?;
    let shader = bin.by_name("tone")?;
    shader.set_property("fragment", include_str!("tone.frag"));
    // RGB conversion removes the original transfer tag.
    bin.by_name("upload")?.static_pad("sink")?.add_probe(
        gst::PadProbeType::EVENT_DOWNSTREAM,
        move |_, probe| {
            if let Some(gst::EventView::Caps(event)) = probe.event().map(|event| event.view()) {
                shader.set_property(
                    "uniforms",
                    gst::Structure::builder("uniforms")
                        .field("transfer", transfer(event.caps()))
                        .build(),
                );
            }
            gst::PadProbeReturn::Ok
        },
    )?;
    let sink = bin.by_name("out")?.downcast::<app::AppSink>().ok()?;
    let device = std::sync::OnceLock::new();
    let source = enzui_external_image::ExternalFrameSource::new();
    let snapshot = std::sync::OnceLock::<Arc<Mutex<gst::Sample>>>::new();
    let deliver = Arc::new(move |sample: gst::Sample| {
        let Some(frame) = device
            .get_or_init(renderer)
            .as_ref()
            .and_then(|(support, node)| export(&sample, support, node))
        else {
            context.fallback();
            return Ok(gst::FlowSuccess::Ok);
        };
        if let Some(slot) = snapshot.get() {
            if source
                .latest()
                .is_some_and(|frame| matches!(frame.status(), Status::Refused(_)))
            {
                context.fallback();
                return Ok(gst::FlowSuccess::Ok);
            }
            let previous = {
                let mut current = slot.lock().map_err(|_| gst::FlowError::Error)?;
                std::mem::replace(&mut *current, sample)
            };
            drop(previous);
            source.publish(frame);
        } else {
            // Only the first picture needs a history thumbnail. Subsequent frames
            // bypass both CPU mapping and the application's update loop.
            let thumbnail = pixels(&sample).and_then(|p| {
                crate::model::thumbnail::shrink(frame.buffer().width, frame.buffer().height, &p)
            });
            let sample = snapshot.get_or_init(|| Arc::new(Mutex::new(sample)));
            source.publish(frame);
            let picture = Picture {
                source: source.clone(),
                sample: Arc::clone(sample),
                context: context.clone(),
                thumbnail,
            };
            let previous = latest
                .lock()
                .map_err(|_| gst::FlowError::Error)?
                .replace(picture);
            drop(previous);
            context.wake();
        }
        Ok(gst::FlowSuccess::Ok)
    });
    let preroll = Arc::clone(&deliver);
    sink.set_callbacks(
        app::AppSinkCallbacks::builder()
            .new_preroll(move |sink| preroll(sink.pull_preroll().map_err(|_| gst::FlowError::Eos)?))
            .new_sample(move |sink| deliver(sink.pull_sample().map_err(|_| gst::FlowError::Eos)?))
            .build(),
    );
    let element = bin.upcast::<gst::Element>();
    display(&element).then_some(element)
}

#[repr(C)]
#[derive(Default)]
struct Export {
    modifier: u64,
    allocation: u64,
    format: u32,
    stride: i32,
    offset: i32,
    fd: i32,
}

#[allow(
    unsafe_code,
    reason = "GStreamer GL texture export requires native context access"
)]
unsafe extern "C" {
    fn video_display(sink: *mut gst::ffi::GstElement) -> i32;
    fn video_export(
        buffer: *mut gst::ffi::GstBuffer,
        output: *mut Export,
        modifiers: *const u64,
        count: usize,
        node: i32,
    );
}

#[allow(
    unsafe_code,
    reason = "Pass a borrowed element to the synchronous GL bridge"
)]
fn display(element: &gst::Element) -> bool {
    // SAFETY: the element remains live throughout the call and takes its own context reference.
    unsafe { video_display(element.as_ptr()) != 0 }
}

#[allow(
    unsafe_code,
    reason = "Transfer the exported descriptor into Rust ownership"
)]
fn export(
    sample: &gst::Sample,
    support: &enzui_external_image::Support,
    node: &std::fs::File,
) -> Option<Arc<ExternalFrame>> {
    let info = VideoInfo::from_caps(sample.caps()?).ok()?;
    let buffer = sample.buffer()?;
    let mut out = Export {
        fd: -1,
        ..Default::default()
    };
    let modifiers = support.modifiers(fourcc::ABGR8888);
    if modifiers.is_empty()
        || info.width() > support.max_extent
        || info.height() > support.max_extent
    {
        return None;
    }
    // SAFETY: the GL callback completes before returning and borrows both arguments.
    unsafe {
        video_export(
            buffer.as_mut_ptr(),
            &mut out,
            modifiers.as_ptr(),
            modifiers.len(),
            node.as_raw_fd(),
        );
    }
    if out.fd < 0 {
        return None;
    }
    // SAFETY: successful EGL export transfers one new file descriptor to the caller.
    let fd = unsafe { OwnedFd::from_raw_fd(out.fd) };
    if !matches!(
        out.format,
        fourcc::ABGR8888 | fourcc::ARGB8888 | fourcc::XBGR8888 | fourcc::XRGB8888
    ) {
        return None;
    }
    let plane = Plane::new(fd, out.offset.try_into().ok()?, out.stride.try_into().ok()?);
    let hold = sample.clone();
    Some(ExternalFrame::new(
        DmaBuf {
            width: info.width(),
            height: info.height(),
            format: out.format,
            modifier: out.modifier,
            planes: vec![plane],
            allocation: out.allocation,
        },
        Lease::new(move || drop(hold)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hdr_transfer_tags_enable_tone_mapping() {
        gst::init().expect("GStreamer");
        for (color, expected) in [
            ("bt709", 0.0),
            ("bt2020", 0.0),
            ("bt2100-pq", 1.0),
            ("bt2100-hlg", 2.0),
        ] {
            let caps = gst::Caps::builder("video/x-raw")
                .field("colorimetry", color)
                .build();
            assert_eq!(transfer(&caps), expected, "{color}");
        }
    }

    #[test]
    fn frame_export_excludes_row_padding() {
        gst::init().expect("GStreamer");
        let caps = VideoInfo::builder(gstreamer_video::VideoFormat::Rgba, 2, 2)
            .build()
            .expect("info")
            .to_caps()
            .expect("caps");
        let mut buffer = gst::Buffer::from_mut_slice(vec![
            1u8, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0,
        ]);
        gstreamer_video::VideoMeta::add_full(
            buffer.make_mut(),
            gstreamer_video::VideoFrameFlags::empty(),
            gstreamer_video::VideoFormat::Rgba,
            2,
            2,
            &[0],
            &[12],
        )
        .expect("padded layout");
        let sample = gst::Sample::builder().caps(&caps).buffer(&buffer).build();
        assert_eq!(
            pixels(&sample).expect("picture"),
            (1..=16).collect::<Vec<u8>>()
        );
    }
}
