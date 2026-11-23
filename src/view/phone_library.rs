//! Phone: the app opens on the phone's videos (Videos, Camera, Downloads), newest first; a tap
//! plays one, Back returns here.

use crate::app::{App, Message};
use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Alignment, Background, Border, Element, Length, Padding};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const EXTS: &[&str] = &["mp4", "m4v", "mkv", "webm", "mov", "avi", "3gp", "ts", "ogv"];

pub(crate) struct LocalVideo {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
}

/// The local videos, re-read at most every 10 s (directory listings only; cheap)
fn videos() -> std::sync::MutexGuard<'static, (Option<Instant>, Vec<LocalVideo>)> {
    static CACHE: Mutex<(Option<Instant>, Vec<LocalVideo>)> = Mutex::new((None, Vec::new()));
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if c.0.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/root".into());
        let mut out = Vec::new();
        for dir in ["Videos", "Movies", "DCIM", "Downloads"] {
            scan(&home.join(dir), 3, &mut out);
        }
        out.sort_by(|a, b| b.modified.cmp(&a.modified));
        out.dedup_by(|a, b| a.path == b.path);
        *c = (Some(Instant::now()), out);
    }
    c
}

fn scan(dir: &std::path::Path, depth: u8, out: &mut Vec<LocalVideo>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        let path = e.path();
        if meta.is_dir() {
            if depth > 0 {
                scan(&path, depth - 1, out);
            }
        } else if path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| EXTS.contains(&x.to_ascii_lowercase().as_str()))
        {
            out.push(LocalVideo { path, size: meta.len(), modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH) });
        }
    }
}

fn human_size(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.0} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} kB", b / 1024),
    }
}

fn age(t: SystemTime) -> String {
    let secs = SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    match secs {
        s if s < 3600 => "Just now".into(),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 86_400 * 30 => format!("{} d ago", s / 86_400),
        s => format!("{} mo ago", s / (86_400 * 30)),
    }
}

pub(crate) fn view<'a>(app: &'a App) -> Element<'a, Message> {
    let theme = app.themes.theme();
    let p = theme.palette.clone();
    let list = videos();
    let mut col = column![].spacing(2).width(Length::Fill);
    for v in list.1.iter() {
        let name = v.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let folder = v
            .path
            .parent()
            .and_then(|d| d.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = v.path.extension().map(|x| x.to_string_lossy().to_uppercase()).unwrap_or_default();
        let thumb = container(
            column![
                enzui_widgets::enz_icon("play").size(22.0).tint(p.accent).into_element(),
                text(ext).size(10.0).color(p.text_muted),
            ]
            .spacing(2)
            .align_x(Alignment::Center),
        )
        .center_x(Length::Fixed(96.0))
        .center_y(Length::Fixed(60.0))
        .style(move |_| container::Style {
            background: Some(Background::Color(p.surface_hover)),
            border: Border { radius: 10.0.into(), ..Default::default() },
            ..Default::default()
        });
        let path = v.path.clone();
        let pressed = p.surface_selected;
        col = col.push(
            button(
                row![
                    thumb,
                    column![
                        text(name).size(15.0).color(p.text).wrapping(text::Wrapping::None),
                        text(format!("{folder} · {} · {}", human_size(v.size), age(v.modified))).size(12.5).color(p.text_muted),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                ]
                .spacing(14)
                .align_y(Alignment::Center),
            )
            .on_press(Message::Launched(vec![path.into_os_string()]))
            .padding([8, 16])
            .width(Length::Fill)
            .style(move |_, st| button::Style {
                background: matches!(st, button::Status::Pressed).then_some(Background::Color(pressed)),
                ..Default::default()
            }),
        );
    }
    // the desktop start page's "Continue watching" / "Recently watched" (its own rows), then the
    // phone's videos
    let recent = app.settings.history.local_items();
    let has_recent = recent.clone().next().is_some() && app.video.is_ok();
    let section = |label: String| -> Element<'a, Message> {
        container(text(label).size(13.0).color(p.text_muted)).padding(Padding { top: 12.0, right: 18.0, bottom: 6.0, left: 18.0 }).into()
    };
    let mut lists = column![].width(Length::Fill);
    if has_recent {
        let resumable = recent.clone().any(|(_, item)| item.position_ms > 0);
        lists = lists.push(
            row![
                container(section(enzui_core::localization::text(if resumable {
                    "video-continue-watching-81ebbe"
                } else {
                    "video-recently-watched-eb33c3"
                }).to_string()))
                .width(Length::Fill),
                container(
                    button(text(enzui_core::localization::text("video-clear-list-a2a6ef").to_string()).size(13.0).color(p.accent))
                        .on_press(Message::ClearRecent)
                        .padding([6, 12])
                        .style(|_, _| button::Style::default()),
                )
                .padding(Padding { top: 6.0, right: 8.0, bottom: 0.0, left: 0.0 }),
            ]
            .align_y(Alignment::Center),
        );
        lists = lists.push(
            container(column(recent.map(|(index, item)| super::surface::recent_row(app, index, item))).spacing(2))
                .padding([0, 4]),
        );
        if !list.1.is_empty() {
            lists = lists.push(section("On this phone".to_owned()));
        }
    }
    let body: Element<'a, Message> = if list.1.is_empty() && !has_recent {
        enzui_widgets::status_page::enz_status_page("Videos")
            .description("Videos you record or download show up here.")
            .icon("clapperboard")
            .into()
    } else {
        scrollable(container(lists.push(col)).padding(Padding { top: 0.0, right: 0.0, bottom: 16.0, left: 0.0 }))
            .height(Length::Fill)
            .into()
    };
    // the desktop titlebar's actions: the media library (Plex / Jellyfin servers), Open, and its
    // menu (queue, network stream, repeat, information, ...)
    let mut page = column![enzui_widgets::phone::enz_large_title("Videos", vec![super::titlebar::action_island(app)])];
    // no playback (GStreamer missing, or its base plugins only): say so before a tap fails
    let missing = match &app.video {
        Err(reason) => Some((
            enzui_core::localization::text("video-videos-can-t-be-played-2af62d"),
            enzui_core::localized!(
                "video-reason-install-gstreamer-with-its-base-and-good-plugins-ba6474",
                "reason" => reason
            ),
        )),
        Ok(_) if !common_formats_playable() => Some((
            "Videos can't be played yet".to_owned(),
            "MP4, MKV and WebM need GStreamer's good plugins and libav: install \
             gst-plugins-good and gst-libav."
                .to_owned(),
        )),
        Ok(_) => None,
    };
    if let Some((title, detail)) = missing {
        let p = theme.palette.clone();
        let card = container(
                column![
                    text(title).size(15.0).color(p.text),
                    text(detail)
                    .size(12.5)
                    .color(p.text_muted),
                ]
                .spacing(4),
            )
            .padding([12, 16])
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(iced::Color { a: 0.16, ..p.danger })),
                border: Border { radius: 12.0.into(), ..Default::default() },
                ..Default::default()
            });
        page = page.push(container(card).padding([0, 16]));
    }
    page.push(body).spacing(8).width(Length::Fill).height(Length::Fill).into()
}

/// The MP4 / Matroska demuxers (gst-plugins-good) are installed, judged by the plugin files in
/// /usr/lib/gstreamer-1.0 (Arch's layout; elsewhere playback is assumed to work)
fn common_formats_playable() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let dir = std::path::Path::new("/usr/lib/gstreamer-1.0");
        !dir.is_dir() || dir.join("libgstisomp4.so").exists()
    })
}
