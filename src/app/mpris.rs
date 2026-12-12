//! Desktop controls share the player's confirmed state and transport actions.

use super::{App, Entry, Message, io};
use crate::model::thumbnail::Thumbnail;
use enzui_core::media::{MediaCommand, MediaEvent, MediaEventKind, MediaState};
use enzui_services::media::{
    Generation, MprisCall, MprisConnection, MprisProperties, PlaybackStatus,
    mpris::{
        MprisAdapter,
        zbus_transport::{MPRIS_CALL_QUEUE_CAPACITY, MprisCallWakeReceiver, ZbusMprisConnection},
    },
};
use iced::{Subscription, Task};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Debug, Clone)]
pub(crate) enum Event {
    Connected(Arc<Mutex<Option<ZbusMprisConnection>>>),
    Wake,
    Artwork(u64, Option<Arc<tempfile::NamedTempFile>>),
}

#[derive(Default)]
pub(super) struct Controls {
    connection: Option<ZbusMprisConnection>,
    receiver: Option<MprisCallWakeReceiver>,
    art_token: Option<u64>,
    art: Option<Arc<tempfile::NamedTempFile>>,
    pending: bool,
    pub(super) state: MediaState,
    seeked: bool,
    pub(super) stopped: bool,
}

pub(super) fn connect() -> Task<Message> {
    crate::l10n::perform(
        async {
            tokio::task::spawn_blocking(|| ZbusMprisConnection::connect("Video").ok())
                .await
                .ok()
                .flatten()
        },
        |connection| Message::Media(Event::Connected(Arc::new(Mutex::new(connection)))),
    )
}

impl Controls {
    pub(super) fn confirm_seek(&mut self, position: Duration) {
        self.seeked = self.state.apply(&MediaEvent {
            generation: self.state.generation(),
            kind: MediaEventKind::PositionDiscontinuity(position),
        });
    }

    pub(super) fn subscription(&self) -> Subscription<Message> {
        self.receiver
            .as_ref()
            .map_or_else(Subscription::none, |receiver| {
                receiver.subscription().map(|_| Message::Media(Event::Wake))
            })
    }
}

fn artwork(dir: PathBuf, thumb: Thumbnail) -> Option<Arc<tempfile::NamedTempFile>> {
    let mut file = tempfile::Builder::new()
        .suffix(".png")
        .tempfile_in(dir)
        .ok()?;
    image::write_buffer_with_format(
        &mut file,
        &thumb.pixels,
        thumb.width,
        thumb.height,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .ok()?;
    Some(Arc::new(file))
}

fn micros(time: Duration) -> i64 {
    i64::try_from(time.as_micros()).unwrap_or(i64::MAX)
}

impl App {
    pub(super) fn media_event(&mut self, event: Event) -> Task<Message> {
        match event {
            Event::Connected(slot) => {
                if let Ok(mut slot) = slot.lock()
                    && let Some(mut connection) = slot.take()
                {
                    self.media.receiver = connection.take_call_wake_receiver();
                    self.media.connection = Some(connection);
                }
            }
            Event::Artwork(token, file) => {
                self.media.pending = false;
                if token == self.load_token && self.playing.is_some() {
                    self.media.art_token = Some(token);
                    self.media.art = file;
                }
            }
            Event::Wake => {
                let mut tasks = Vec::new();
                for _ in 0..MPRIS_CALL_QUEUE_CAPACITY {
                    let Some(call) = self
                        .media
                        .connection
                        .as_ref()
                        .and_then(ZbusMprisConnection::recv_call)
                    else {
                        break;
                    };
                    tasks.push(self.media_call(call));
                }
                return Task::batch(tasks);
            }
        }
        Task::none()
    }

    pub(super) fn media_properties(&self) -> MprisProperties {
        let status = &self.status;
        let active = self.playing.is_some()
            && status.has_source()
            && status.error.is_none()
            && self.closing.is_none();
        let service = self.plex.playing.as_ref();
        // Stream paths, queries and source names may contain credentials.
        let title = match (&self.playing, service) {
            (_, Some(item)) => Some(item.title.clone()),
            (Some(Entry::File(path)), _) => status
                .title
                .as_ref()
                .filter(|title| !title.trim().is_empty())
                .cloned()
                .or_else(|| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                }),
            (Some(Entry::Url(_)), _) => Some("Video".to_owned()),
            _ => None,
        };
        MprisProperties {
            playback_status: if active && !self.media.stopped {
                PlaybackStatus::from_playback(status.playback)
            } else {
                PlaybackStatus::Stopped
            },
            position_micros: micros(status.position),
            length_micros: status.duration.map(micros),
            volume: status.volume,
            muted: status.muted,
            rate: status.rate,
            can_seek: active && status.seekable,
            can_control: active,
            can_go_next: active
                && if service.is_some() {
                    self.plex.next_episode.is_some()
                } else {
                    self.playlist.has_next()
                },
            can_go_previous: active && service.is_none() && self.playlist.has_previous(),
            title: title.filter(|_| active),
            artists: Vec::new(),
            album: service
                .map(|item| item.grandparent_title.clone())
                .filter(|name| !name.is_empty()),
            art_url: self
                .media
                .art
                .as_ref()
                .and_then(|file| url::Url::from_file_path(file.path()).ok())
                .map(Into::into),
            generation: Generation::from_raw(self.load_token),
        }
    }

    pub(super) fn publish_media(&mut self) -> Task<Message> {
        if self.playing.is_none() {
            self.media.state = MediaState::new();
            self.media.seeked = false;
            self.media.stopped = false;
        }
        if self.playing.is_none() || self.media.art_token != Some(self.load_token) {
            self.media.art = None;
            self.media.art_token = None;
        }
        if self.media.connection.is_none() {
            return Task::none();
        }
        let properties = self.media_properties();
        if let Some(connection) = &mut self.media.connection
            && (self.media.seeked || connection.published_properties() != properties)
        {
            connection.publish_with_discontinuity(
                &properties,
                self.media.state.last_position_discontinuity(),
            );
            self.media.seeked = false;
        }
        if !properties.can_control
            || self.media.pending
            || self.media.art_token.is_some()
            || !self.status.has_video
        {
            return Task::none();
        }
        let Some(dir) = self.state_dir.clone() else {
            return Task::none();
        };
        let Some(thumb) = self.video_thumbnail() else {
            return Task::none();
        };
        let token = self.load_token;
        self.media.art_token = Some(token);
        self.media.pending = true;
        crate::l10n::perform(io::disk(move || artwork(dir, thumb)), move |file| {
            Message::Media(Event::Artwork(token, file))
        })
    }

    pub(super) fn media_call(&mut self, call: MprisCall) -> Task<Message> {
        let state = self.media_properties();
        if !state.can_control {
            return Task::none();
        }
        let mut snapshot = self.media.state.snapshot();
        snapshot.playback = self.status.playback;
        snapshot.capabilities.seekable = state.can_seek;
        snapshot.duration = self.status.duration;
        snapshot.position = self.status.position;
        let Ok(command) = MprisAdapter::new("Video").translate(&call, &snapshot) else {
            return Task::none();
        };
        match command {
            MediaCommand::Play if !self.status.is_playing() => self.toggle_play(),
            MediaCommand::Pause if self.status.is_playing() => self.toggle_play(),
            MediaCommand::Stop => {
                if let Ok(video) = &self.video {
                    video.pause();
                }
                let task = self.seek_to(Duration::ZERO);
                self.media.stopped = true;
                task
            }
            MediaCommand::NextTrack if state.can_go_next => self.next(),
            MediaCommand::PreviousTrack if state.can_go_previous => {
                self.playlist.previous();
                self.load_current()
            }
            MediaCommand::Seek(at) => self.seek_to(at),
            MediaCommand::SetVolume(value) => self.set_volume(value),
            MediaCommand::SetMute(value) if value != state.muted => self.toggle_mute(),
            MediaCommand::SetRate(rate) => self.set_rate(rate),
            _ => Task::none(),
        }
    }
}
