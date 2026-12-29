//! Closing the window: at once when nothing would be lost, and otherwise a question drawn
//! in the window itself. Not a system message box: a Linux without a dialog helper answers
//! those with silence, and then the app could not be closed at all.

use crate::*;

/// Why the window did not close when asked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closing {
    /// The open photo's edits could not be written anywhere.
    Unsaved,
    /// An export, or marks and edits on their way to disk. It closes once they are done.
    Working,
}

impl PhotoApp {
    /// The window has been asked to close. True if it can go now, with everything saved;
    /// otherwise the app says why, and [`Self::quitting`] is true once it may.
    pub fn request_close(&mut self) -> bool {
        self.closing = if self.still_writing() {
            // An export that failed before this was told then: only one that fails while it
            // is waited for keeps the window open.
            if matches!(self.export, Export::Failed(_)) {
                self.export = Export::Idle;
            }
            Some(Closing::Working)
        } else if self.shutdown() {
            self.quit = true;
            None
        } else {
            Some(Closing::Unsaved)
        };
        self.quit
    }

    /// Everything is saved, or the user chose to go without: the shell closes the window.
    pub fn quitting(&self) -> bool {
        self.quit
    }

    fn still_writing(&self) -> bool {
        !self.export_finished()
            || self.export_queue.as_ref().is_some_and(|q| q.is_running())
            || !self.metadata_writes.is_empty()
    }

    /// Go, whatever is not finished or saved.
    fn quit_anyway(&mut self) {
        self.closing = None;
        self.end_session();
        self.quit = true;
    }

    pub(crate) fn quit_window(&mut self, ctx: &egui::Context) {
        let Some(why) = self.closing else { return };
        if why == Closing::Working && !self.still_writing() {
            // An export that failed as it was waited for is told, not left behind.
            if matches!(self.export, Export::Failed(_)) {
                self.closing = None;
            } else {
                self.request_close();
            }
            ctx.request_repaint();
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        let (title, text, go) = match why {
            Closing::Unsaved => (
                "Edits not saved",
                format!(
                    "The open photo's edits could not be saved{}\n\nStay, and export the photo \
                     or free some space and try again, or quit and lose them.",
                    self.error
                        .as_deref()
                        .map_or(".".into(), |e| format!(":\n\n{e}"))
                ),
                "Quit and lose them",
            ),
            Closing::Working => (
                "Still writing",
                "An export, or edits to other photos, are still being written. Duckfoot \
                 closes by itself once they are done. Quitting now leaves them unfinished."
                    .to_string(),
                "Quit now",
            ),
        };
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::new("quit-backdrop"))
            .order(egui::Order::Tooltip)
            .fade_in(false)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.allocate_rect(screen, Sense::click());
                ui.painter()
                    .rect_filled(screen, 0.0, Color32::from_black_alpha(150));
            });
        let mut stay = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut quit = false;
        let area = egui::Area::new(egui::Id::new("quit"))
            .order(egui::Order::Tooltip)
            .fade_in(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::BG_950)
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .corner_radius(4.0)
                    .inner_margin(Margin::same(20))
                    .show(ui, |ui| {
                        ui.set_width(420.0_f32.min(screen.width() - 72.0));
                        ui.label(
                            RichText::new(title)
                                .family(theme::display())
                                .size(16.0)
                                .color(theme::TEXT_HI),
                        );
                        ui.add_space(8.0);
                        ui.label(theme::dim(text).size(12.5));
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            stay |= widgets::button(ui, Kind::Primary, "Stay", 100.0).clicked();
                            quit |= widgets::button(ui, Kind::Secondary, go, 0.0).clicked();
                        });
                    });
            });
        ctx.move_to_top(area.response.layer_id);
        if quit {
            self.quit_anyway();
        } else if stay {
            self.closing = None;
        }
    }

    /// Leave an export failed, as one that was told of earlier, for tests.
    #[doc(hidden)]
    pub fn fail_an_export_for_tests(&mut self) {
        self.export = Export::Failed("for a test".into());
    }

    /// Press the closing question's buttons, for tests.
    #[doc(hidden)]
    pub fn answer_quit_for_tests(&mut self, go: bool) {
        assert!(self.closing.is_some(), "nothing was asked");
        if go {
            self.quit_anyway();
        } else {
            self.closing = None;
        }
    }

    /// Whether the window is asking about closing.
    #[doc(hidden)]
    pub fn is_asking_to_quit(&self) -> bool {
        self.closing.is_some()
    }
}
