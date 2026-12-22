//! Playback and asynchronous application workflows through the real reducer.

use super::*;
use enzui_test_support::test_scratch::ScratchDir;
use iced::advanced::renderer::Headless;

// The clip includes English and French audio and an English subtitle track.
const CLIP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/clip.mkv");

struct Fixture {
    app: App,
    scratch: ScratchDir,
}

fn fixture(tag: &str, player: bool) -> Fixture {
    let scratch = ScratchDir::new(&format!("video-app-{tag}"));
    let themes = enzui_core::theme_file::integration::ThemeIntegration::unmanaged_compiled_theme(
        enzui_theme::EnzTheme::dark(),
    )
    .0;
    let video = if player {
        create_video_service()
    } else {
        Err("no player in this test".to_owned())
    };
    let settings = Settings {
        muted: true,
        ..Settings::default()
    };
    let app = App::with(themes, video, settings, Some(scratch.path().join("state")));
    Fixture { app, scratch }
}

// Paused timers complete immediately; OSD expiry is outside these media workflows.
fn settle(app: &mut App, task: iced::Task<Message>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("test runtime");
    let mut pending = vec![task];
    let mut image_renderer = None;
    while let Some(task) = pending.pop() {
        let Some(stream) = iced_runtime::task::into_stream(task) else {
            continue;
        };
        let messages: Vec<Message> = runtime.block_on(async {
            use iced::futures::StreamExt;
            stream
                .filter_map(|action| {
                    let message = match action {
                        iced_runtime::Action::Output(message) => Some(message),
                        iced_runtime::Action::Image(iced_runtime::image::Action::Allocate(
                            handle,
                            sender,
                        )) => {
                            let renderer = image_renderer.get_or_insert_with(|| {
                                iced::futures::executor::block_on(
                                    <iced::Renderer as Headless>::new(
                                        Default::default(),
                                        Some("tiny-skia"),
                                    ),
                                )
                                .expect("image renderer")
                            });
                            let _ = sender.send(iced::advanced::image::Renderer::load_image(
                                renderer, &handle,
                            ));
                            None
                        }
                        _ => None,
                    };
                    async move { message }
                })
                .collect()
                .await
        });
        for message in messages {
            if matches!(message, Message::OsdExpired(_)) {
                continue;
            }
            pending.push(app.update(message));
        }
    }
}

fn send(app: &mut App, message: Message) {
    let task = app.update(message);
    settle(app, task);
}

fn until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let started = std::time::Instant::now();
    while !done(app) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "timed out waiting for {what}: {:#?}",
            app.status
        );
        std::thread::sleep(Duration::from_millis(15));
        send(app, Message::VideoWake);
    }
}

fn open(app: &mut App, paths: &[std::path::PathBuf]) {
    send(app, Message::Dropped(paths.to_vec()));
}

#[test]
fn local_launches_preserve_order_literal_paths_and_safe_uri_routing() {
    {
        let mut fixture = fixture("mixed-inputs", false);
        let file = fixture.scratch.path().join("first.mkv");
        std::fs::write(&file, "fixture").unwrap();
        let folder = fixture.scratch.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let inside = folder.join("second.mp4");
        std::fs::write(&inside, "fixture").unwrap();
        let first_url = "https://example.com/first.mp4";
        let last_url = "https://example.com/last.mp4";
        let app = &mut fixture.app;
        app.plex.visible = true;
        let task = app.open_arguments(vec![
            first_url.into(),
            file.clone().into_os_string(),
            folder.into_os_string(),
            last_url.into(),
        ]);
        settle(app, task);
        assert!(!app.plex.visible);
        assert_eq!(
            app.playlist.entries(),
            &[
                Entry::Url(first_url.into()),
                Entry::File(file),
                Entry::File(inside),
                Entry::Url(last_url.into()),
            ],
            "mixed files, folders and URLs preserve launch order"
        );
    }
    {
        let mut fixture = fixture("desktop-uris", false);
        let path = fixture.scratch.path().join("spaces # café.mp4");
        std::fs::write(&path, "fixture").unwrap();
        let uri = format!("file://{}", path.display())
            .replace(' ', "%20")
            .replace('#', "%23");
        send(&mut fixture.app, Message::Launched(vec![uri.into()]));
        assert_eq!(
            fixture.app.playlist.current(),
            Some(&Entry::File(path.clone()))
        );
        for rejected in [
            "file://other-host/tmp/video.mp4",
            "file:///tmp/%ZZ",
            "javascript://alert",
            "http://user:secret@example.com/video.mp4",
        ] {
            send(&mut fixture.app, Message::Launched(vec![rejected.into()]));
            assert_eq!(
                fixture.app.playlist.current(),
                Some(&Entry::File(path.clone())),
                "{rejected}"
            );
        }
        assert!(
            !fixture.app.toasts.is_empty(),
            "desktop file uris decode and unsafe addresses do not replace playback"
        );
    }
    {
        use std::os::unix::ffi::OsStringExt;
        let mut fixture = fixture("native-name", false);
        let path = fixture
            .scratch
            .path()
            .join(std::ffi::OsString::from_vec(b"--movie-\xff.mp4".to_vec()));
        std::fs::write(&path, "fixture").unwrap();
        send(
            &mut fixture.app,
            Message::Launched(vec![path.clone().into_os_string()]),
        );
        let entry = Entry::File(path);
        assert_eq!(fixture.app.playlist.current(), Some(&entry));
        fixture.app.settings.history.record(
            &entry,
            "Native movie",
            Duration::from_secs(30),
            Some(Duration::from_secs(120)),
            1,
        );
        let state = fixture.scratch.path().join("saved");
        persistence::save(&state, &fixture.app.settings).unwrap();
        assert_eq!(persistence::load(&state).history.items()[0].entry, entry);
    }
}

#[test]
fn desktop_controls_follow_the_loaded_track_and_reject_late_seeks() {
    use enzui_services::media::{MprisCall, PlaybackStatus, mpris::track_id};
    let mut fixture = fixture("desktop-controls", true);
    let second = fixture.scratch.path().join("second.mkv");
    std::fs::copy(CLIP, &second).expect("copy");
    let app = &mut fixture.app;
    assert!(!app.media_properties().can_control);
    open(app, &[CLIP.into(), second]);
    until(app, "playable", |app| {
        app.status.is_playing() && app.status.seekable
    });
    let first = app.media_properties();
    assert_eq!(first.playback_status, PlaybackStatus::Playing);
    assert!(first.can_go_next && !first.can_go_previous && first.can_seek);
    assert!(matches!(
        first.title.as_deref(),
        Some("Fixture clip" | "clip.mkv")
    ));
    assert!(first.length_micros.is_some_and(|length| length > 1_000_000));
    let command = |app: &mut App, call| {
        let task = app.media_call(call);
        settle(app, task);
    };
    command(app, MprisCall::Pause);
    until(app, "paused", |app| {
        app.media_properties().playback_status == PlaybackStatus::Paused
    });
    command(
        app,
        MprisCall::Seek {
            offset: 500_000,
            micros: true,
        },
    );
    assert!(app.pending_seek.is_some());
    until(app, "seek confirmed", |app| app.pending_seek.is_none());
    command(app, MprisCall::Next);
    until(app, "next", |app| {
        app.status.is_playing() && app.status.seekable
    });
    let next = app.media_properties();
    assert!(next.can_go_previous && !next.can_go_next);
    assert_ne!(first.generation, next.generation);
    for (generation, micros) in [
        (first.generation, 1_000_000),
        (next.generation, -1),
        (next.generation, i64::MAX),
    ] {
        command(
            app,
            MprisCall::SetPosition {
                track: track_id(generation),
                micros,
            },
        );
        assert!(app.pending_seek.is_none());
    }
    command(
        app,
        MprisCall::SetPosition {
            track: track_id(next.generation),
            micros: 1_000_000,
        },
    );
    assert!(app.pending_seek.is_some());
    command(app, MprisCall::Previous);
    until(app, "previous", |app| {
        app.status.is_playing() && app.media_properties().can_go_next
    });
    assert_eq!(app.playlist.current(), Some(&Entry::File(CLIP.into())));
    command(app, MprisCall::Stop);
    until(app, "rewound", |app| {
        !app.status.is_playing() && app.pending_seek.is_none()
    });
    assert_eq!(
        app.media_properties().playback_status,
        PlaybackStatus::Stopped
    );
    command(app, MprisCall::PlayPause);
    until(app, "resumed", |app| app.status.is_playing());
}

#[test]
fn desktop_metadata_never_falls_back_to_a_stream_address() {
    let mut fixture = fixture("desktop-metadata", false);
    let app = &mut fixture.app;
    let address = "https://example.invalid/private/path?token=hidden";
    app.playing = Some(Entry::Url(address.into()));
    app.status.source_name = Some(address.into());
    app.status.title = Some(address.into());
    let properties = app.media_properties();
    assert_eq!(properties.title.as_deref(), Some("Video"));
    assert!(properties.art_url.is_none() && properties.album.is_none());
}

#[test]
fn desktop_artwork_expires_with_its_track() {
    let mut fixture = fixture("desktop-art", false);
    let app = &mut fixture.app;
    let art = || {
        std::sync::Arc::new(
            tempfile::NamedTempFile::new_in(fixture.scratch.path()).expect("artwork"),
        )
    };
    app.playing = Some(Entry::File(CLIP.into()));
    app.status.source_name = Some("clip.mkv".into());
    app.load_token = 2;
    let stale = art();
    let path = stale.path().to_owned();
    send(app, Message::Media(mpris::Event::Artwork(1, Some(stale))));
    assert!(app.media_properties().art_url.is_none());
    assert!(!path.exists());
    let current = art();
    let path = current.path().to_owned();
    send(app, Message::Media(mpris::Event::Artwork(2, Some(current))));
    assert_eq!(
        app.media_properties().art_url,
        Some(url::Url::from_file_path(&path).expect("absolute").into())
    );
    app.playing = None;
    send(app, Message::Media(mpris::Event::Wake));
    assert!(!path.exists());
}

#[test]
fn clearing_the_watched_list_asks_first() {
    let mut fixture = fixture("clear-recent", false);
    let app = &mut fixture.app;
    app.settings.history.record(
        &Entry::File(CLIP.into()),
        "clip.mkv",
        Duration::from_secs(30),
        Some(Duration::from_secs(120)),
        1,
    );
    send(app, Message::AskClearRecent);
    send(app, Message::CloseDialog);
    assert_eq!(app.settings.history.items().len(), 1);
    send(app, Message::AskClearRecent);
    assert!(app.dialogs.is_open(&Dialog::ClearRecent));
    send(app, Message::ClearRecent);
    assert!(app.settings.history.items().is_empty());
    assert!(!app.dialogs.is_open(&Dialog::ClearRecent));
}
