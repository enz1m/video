//! Present GL video textures through the renderer's DMA-BUF importer.

use enzui_external_image::{DmaBuf, ExternalFrame, Lease, Plane, Status, fourcc};
use enzui_services::media::{
    MediaError, VideoService, VideoServiceConfig, video_service::VideoSinkContext,
};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as app;
use gstreamer_video::{
    VideoColorRange, VideoColorimetry, VideoFormat, VideoFormatInfo, VideoInfo,
    VideoTransferFunction,
};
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
    let Some(structure) = caps.structure(0) else {
        return 0.0;
    };
    let color = structure
        .get::<&str>("colorimetry")
        .ok()
        .and_then(|name| name.parse::<VideoColorimetry>().ok());
    match color.map(|c| c.transfer()) {
        Some(VideoTransferFunction::Smpte2084) => 1.0,
        Some(VideoTransferFunction::AribStdB67) => 2.0,
        Some(VideoTransferFunction::Unknown) | None if has_hdr10_metadata(structure) => 1.0,
        _ => 0.0,
    }
}

fn has_hdr10_metadata(structure: &gst::StructureRef) -> bool {
    if structure.has_field("mastering-display-info") {
        return true;
    }
    structure
        .get::<&str>("content-light-level")
        .ok()
        .is_some_and(|cll| !cll.is_empty() && cll != "0:0")
}

fn is_yuv_caps(structure: &gst::StructureRef) -> bool {
    let Ok(format) = structure.get::<&str>("format") else {
        return false;
    };
    if format == "DMA_DRM" {
        let Ok(drm_format) = structure.get::<&str>("drm-format") else {
            return false;
        };
        let fourcc = drm_format.split(':').next().unwrap_or(drm_format);
        return matches!(
            fourcc,
            "NV12"
                | "NV21"
                | "NV16"
                | "NV24"
                | "YU12"
                | "YV12"
                | "YU16"
                | "YV16"
                | "YU24"
                | "YV24"
                | "P010"
                | "P012"
                | "P016"
                | "YUYV"
                | "UYVY"
                | "YVYU"
                | "VYUY"
                | "Y210"
                | "Y410"
                | "Y212"
                | "Y412"
                | "AYUV"
                | "XYUV"
        );
    }
    let video_format = VideoFormat::from_string(format);
    video_format != VideoFormat::Unknown && VideoFormatInfo::from_format(video_format).is_yuv()
}

// GStreamer treats an unspecified range (`0:M:T:P`) on YUV as full range during
// RGB conversion, lifting limited-range black from 0 to 16. Default unknown YUV
// range to limited (16-235) while preserving explicit full-range streams.
fn normalize_colorimetry(caps: &gst::CapsRef) -> Option<gst::Caps> {
    let structure = caps.structure(0)?;
    if !is_yuv_caps(structure) {
        return None;
    }
    let color = structure
        .get::<&str>("colorimetry")
        .ok()?
        .parse::<VideoColorimetry>()
        .ok()?;
    if color.range() != VideoColorRange::Unknown {
        return None;
    }
    let fixed = VideoColorimetry::new(
        VideoColorRange::Range16_235,
        color.matrix(),
        color.transfer(),
        color.primaries(),
    );
    let mut normalized = caps.to_owned();
    normalized
        .make_mut()
        .structure_mut(0)?
        .set("colorimetry", fixed.to_string());
    Some(normalized)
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
        "vapostproc name=vpp ! video/x-raw(memory:DMABuf) ! "
    } else {
        ""
    };
    let bin = gst::parse::bin_from_description(
        &format!("{va}glupload name=upload ! glcolorconvert ! gloverlaycompositor ! glshader name=tone ! glvideoflip video-direction=auto ! video/x-raw(memory:GLMemory),format=RGBA,pixel-aspect-ratio=1/1,texture-target=2D ! appsink name=out max-buffers=1 drop=true qos=true max-lateness=80000000 processing-deadline=0"),
        true).ok()?;
    let shader = bin.by_name("tone")?;
    shader.set_property("fragment", include_str!("tone.frag"));
    // Inspect and normalize caps before vapostproc or glcolorconvert can drop
    // transfer tags or treat an unspecified YUV range as full range.
    let entry = bin.by_name("vpp").or_else(|| bin.by_name("upload"))?;
    entry
        .static_pad("sink")?
        .add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, probe| {
            let mut replacement = None;
            if let Some(gst::EventView::Caps(event)) = probe.event().map(|event| event.view()) {
                let caps = event.caps();
                shader.set_property(
                    "uniforms",
                    gst::Structure::builder("uniforms")
                        .field("transfer", transfer(caps))
                        .build(),
                );
                replacement = normalize_colorimetry(caps);
            }
            if let Some(normalized) = replacement {
                probe.data = Some(gst::PadProbeData::Event(gst::event::Caps::new(&normalized)));
            }
            gst::PadProbeReturn::Ok
        })?;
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
    fn unknown_yuv_range_defaults_to_limited() {
        gst::init().expect("GStreamer");
        for (format, colorimetry) in [
            ("NV12", "0:3:5:1"),
            ("I420", "0:3:5:1"),
            ("P010_10LE", "0:6:14:6"),
        ] {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", format)
                .field("colorimetry", colorimetry)
                .build();
            let normalized = normalize_colorimetry(&caps).expect("should normalize unknown range");
            let parsed = normalized
                .structure(0)
                .and_then(|s| s.get::<&str>("colorimetry").ok())
                .and_then(|name| name.parse::<VideoColorimetry>().ok())
                .expect("valid colorimetry");
            assert_eq!(
                parsed.range(),
                VideoColorRange::Range16_235,
                "{format} {colorimetry} should become limited range"
            );
        }

        let dma_caps = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", "NV12:0x0100000000000009")
            .field("colorimetry", "0:3:5:1")
            .build();
        let normalized = normalize_colorimetry(&dma_caps).expect("DMA_DRM NV12 should normalize");
        let parsed = normalized
            .structure(0)
            .and_then(|s| s.get::<&str>("colorimetry").ok())
            .and_then(|name| name.parse::<VideoColorimetry>().ok())
            .expect("valid colorimetry");
        assert_eq!(
            parsed.range(),
            VideoColorRange::Range16_235,
            "DMA_DRM NV12 unknown range should become limited range"
        );
    }

    #[test]
    fn explicit_ranges_and_rgb_caps_are_unchanged() {
        gst::init().expect("GStreamer");
        for (format, colorimetry) in [
            ("NV12", "bt709"),
            ("NV12", "2:3:0:0"),
            ("NV12", "1:3:5:1"),
            ("RGBA", "0:0:5:1"),
        ] {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", format)
                .field("colorimetry", colorimetry)
                .build();
            assert!(
                normalize_colorimetry(&caps).is_none(),
                "{format} {colorimetry} should not be rewritten"
            );
        }

        let dma_rgb = gst::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", "AB24:0x0100000000000009")
            .field("colorimetry", "0:0:5:1")
            .build();
        assert!(
            normalize_colorimetry(&dma_rgb).is_none(),
            "DMA_DRM RGB should not be rewritten"
        );
    }

    #[test]
    fn hdr10_and_hlg_transfers_are_detected() {
        gst::init().expect("GStreamer");
        for (color, expected) in [
            ("bt709", 0.0),
            ("0:3:5:1", 0.0),
            ("bt2020", 0.0),
            ("bt2100-pq", 1.0),
            ("bt2100-hlg", 2.0),
        ] {
            let caps = gst::Caps::builder("video/x-raw")
                .field("colorimetry", color)
                .build();
            assert_eq!(transfer(&caps), expected, "{color}");
        }

        let hdr_mastering = gst::Caps::builder("video/x-raw")
            .field("colorimetry", "2:6:0:0")
            .field(
                "mastering-display-info",
                "34000:16000:13250:34500:7500:3000:15635:16450:10000000:1",
            )
            .build();
        assert_eq!(
            transfer(&hdr_mastering),
            1.0,
            "unknown transfer with mastering-display-info should enable PQ tone mapping"
        );

        let hdr_cll = gst::Caps::builder("video/x-raw")
            .field("colorimetry", "2:6:0:0")
            .field("content-light-level", "1000:400")
            .build();
        assert_eq!(
            transfer(&hdr_cll),
            1.0,
            "unknown transfer with non-zero content-light-level should enable PQ tone mapping"
        );

        let sdr_zero_cll = gst::Caps::builder("video/x-raw")
            .field("colorimetry", "2:6:0:0")
            .field("content-light-level", "0:0")
            .build();
        assert_eq!(
            transfer(&sdr_zero_cll),
            0.0,
            "zero content-light-level alone should not enable PQ tone mapping"
        );
    }
}
