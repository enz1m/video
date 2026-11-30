//! Phone-only reducer code: the Back key.

use super::{App, Message};
use iced::Task;

impl App {
    /// Phone: the system back gesture (playing → the video list)
    pub(super) fn phone_back(&mut self) -> Task<Message> {
        // the in-app file chooser closes first, as its Cancel
        if self.chooser.is_fallback_open() {
            return self.update(Message::ChooserFallback(
                enzui_widgets::file_chooser::FallbackEvent::Cancel,
            ));
        }
        // the titlebar menu closes first, then a dialog (the URL form, info, …)
        if self.titlebar_menu {
            return self.update(Message::TitlebarMenu(false));
        }
        if !self.dialogs.is_empty() {
            return self.close_dialog();
        }
        // the Plex browser walks back like Escape: a sign-in step, details, a
        // library, then the Plex view closes
        if self.plex.visible {
            return self.update(Message::ExitFullscreenOrClose);
        }
        if self.fullscreen {
            return self.set_fullscreen(false);
        }
        if self.show_playlist {
            self.show_playlist = false;
            self.refresh_menus();
            return Task::none();
        }
        if self.has_source() {
            // stop and empty the queue: the phone's video list shows again
            self.record_progress();
            let mut tasks = Vec::new();
            while !self.playlist.is_empty() {
                tasks.push(self.remove_from_queue(0));
            }
            return Task::batch(tasks);
        }
        Task::none()
    }
}
