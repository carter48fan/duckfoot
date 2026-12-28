//! Keyboard shortcuts, and the edits they share with buttons.

use crate::*;

/// `key` went down with modifiers `want` accepts. They are read from the key's own event:
/// by the time a frame is drawn, a quick Ctrl+Z has let go of Ctrl already.
pub(crate) fn hit(
    i: &egui::InputState,
    key: egui::Key,
    want: impl Fn(&egui::Modifiers) -> bool,
) -> bool {
    i.events.iter().any(|e| {
        matches!(e, egui::Event::Key { key: k, pressed: true, modifiers, .. }
            if *k == key && want(modifiers))
    })
}

impl PhotoApp {
    pub(crate) fn handle_keys(&mut self, ctx: &egui::Context, gpu: &Gpu) {
        // Asked about closing: only that takes keys.
        if self.closing.is_some() {
            return;
        }
        // Android's back gesture: close one thing per press, innermost first, and leave
        // the app only once there is nothing left to close.
        if ctx.input(|i| i.key_pressed(egui::Key::BrowserBack)) {
            if let Some(focused) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(focused));
            } else if self.shortcuts_open {
                self.shortcuts_open = false;
            } else if self.tour_step.is_some() {
                self.end_tour();
            } else if self.cropping {
                // As Esc: the framing in progress is thrown away.
                self.cancel_crop();
            } else if self.batch_dialog_open {
                self.batch_dialog_open = false;
            } else if self.export_dialog_open {
                self.export_dialog_open = false;
            } else if self.paste_picker_open {
                self.paste_picker_open = false;
            } else if self.selected_mask.is_some() {
                self.selected_mask = None;
            } else if self.healing {
                self.healing = false;
                self.selected_spot = None;
            } else if self.compact_more_open {
                self.compact_more_open = false;
            } else if self.layout.is_compact() && self.cutout_studio.open {
                self.cutout_studio.open = false;
            } else if self.customize_open {
                self.customize_open = false;
            } else if self.select_mode {
                self.select_mode = false;
            } else if self.library_filters_open {
                self.library_filters_open = false;
            } else if (self.view.zoom - 1.0).abs() > 0.01 {
                // Zoomed in, back returns to the whole photo before it leaves anything.
                self.view = View::default();
            } else if self.split_active {
                self.split_active = false;
                self.needs_render = true;
            } else if self.layout.is_compact()
                && self.compact_tab == Some(compact::Tab::Edit)
                && self.compact_controls_open
            {
                // Out of a tool, back to the ruler, as Snapseed's ✕ does.
                self.compact_controls_open = false;
            } else if self.layout.is_compact() && self.compact_tab.is_some() {
                self.compact_tab = None;
            } else {
                self.platform.leave();
            }
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && self.cancel_drag(ctx) {
            return;
        }
        // DESIGN.md: hotkeys never fire while a text field has focus. Only a text field: a
        // button reached with Tab has focus too, and must not swallow every shortcut.
        if ctx.text_edit_focused() {
            return;
        }
        // What that button does with keys (press it, move on from it) is its own.
        let on_widget = ctx.memory(|m| m.focused()).is_some();
        // `?` (or F1) opens the shortcut sheet; while it is up, keys only close it.
        let sheet = ctx.input(|i| {
            i.key_pressed(egui::Key::F1)
                || i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Text(t) if t == "?"))
        });
        // Help and the tour take the keys while they show: Esc, and ← → for the tour.
        if self.help_keys(ctx) {
            return;
        }
        if self.shortcuts_open {
            if sheet || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.shortcuts_open = false;
            }
            return;
        }
        if sheet && !self.layout.is_compact() {
            self.shortcuts_open = true;
            return;
        }
        // Nor behind a dialog, where they would change the photo out of sight.
        if self.export_dialog_open {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.export_dialog_open = false;
            }
            return;
        }
        if self.batch_dialog_open {
            return;
        }
        // Preferences and About are dialogs too: Esc closes them (their own code), and no
        // key reaches the photo behind them.
        if self.preferences_open || self.about_open {
            return;
        }
        if self.survey_keys(ctx, gpu) {
            return;
        }
        if !self.layout.is_compact() && ctx.input(|i| hit(i, egui::Key::N, |m| !m.command)) {
            self.start_survey(ctx);
            return;
        }
        if (self.selected_mask.is_some() || self.healing)
            && !self.cropping
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.selected_mask = None;
            self.healing = false;
            self.selected_spot = None;
            return;
        }
        if ctx.input(|i| hit(i, egui::Key::V, |m| m.command && m.shift)) {
            self.paste_picker_open = !self.paste_picker_open;
            return;
        }
        if self.paste_picker_open && !self.layout.is_compact() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.paste_picker_open = false;
            }
            return;
        }
        if ctx.input(|i| hit(i, egui::Key::E, |m| m.command && !m.shift))
            && self.ready_image().is_some()
        {
            if self.layout.is_compact() {
                self.compact_tab = Some(compact::Tab::Export);
            } else {
                self.export_dialog_open = true;
            }
            return;
        }
        self.knob_keys(ctx);
        let (prev, next) = ctx.input(|i| {
            (
                hit(i, egui::Key::ArrowLeft, |m| !m.alt),
                hit(i, egui::Key::ArrowRight, |m| !m.alt),
            )
        });
        // A slider reached with Tab takes the arrows for itself, and from a button they
        // move to the next.
        let (prev, next) = if on_widget {
            (false, false)
        } else {
            (prev, next)
        };
        if prev {
            self.step_photo(gpu, -1);
        }
        if next {
            self.step_photo(gpu, 1);
        }
        let (undo, redo) = ctx.input(|i| {
            (
                hit(i, egui::Key::Z, |m| m.command && !m.shift),
                // Ctrl+Y is Windows' own redo, harmless elsewhere: nothing else is on Y.
                hit(i, egui::Key::Z, |m| m.command && m.shift)
                    || hit(i, egui::Key::Y, |m| m.command && !m.shift),
            )
        });
        if undo {
            self.undo();
        }
        if redo {
            self.redo();
        }

        let (save, copy, paste, split_toggle, ctrl_a, batch_export) = ctx.input(|i| {
            (
                hit(i, egui::Key::S, |m| m.command && !m.shift),
                hit(i, egui::Key::C, |m| m.command && !m.shift),
                hit(i, egui::Key::V, |m| m.command && !m.shift && !m.alt),
                i.key_pressed(egui::Key::Backslash),
                hit(i, egui::Key::A, |m| m.command && !m.shift),
                hit(i, egui::Key::E, |m| m.command && m.shift),
            )
        });
        if save {
            self.save_current_sidecar();
        }
        if copy {
            self.copy_adjustments();
        }
        if paste {
            self.paste_adjustments();
        }
        if ctx.input(|i| hit(i, egui::Key::V, |m| m.command && m.alt)) {
            self.same_as_previous();
        }
        if ctx.input(|i| hit(i, egui::Key::Quote, |m| m.command)) {
            if let Some(path) = self.loaded_path.clone() {
                self.make_virtual_copy(gpu, &path);
            }
        }
        if split_toggle {
            self.split_active = !self.split_active;
            self.needs_render = true;
        }
        if ctrl_a {
            // Everything shown: a photo the filter hides is not what "all" means on screen,
            // and a batch export of the selection would otherwise take it too.
            let shown: Vec<PathBuf> = self
                .displayed_indices()
                .into_iter()
                .map(|i| self.shelf[i].path.clone())
                .collect();
            self.selection.select_all(&shown);
        }
        if batch_export {
            self.batch_dialog_open = true;
        }

        // While framing, X turns the crop's shape and O changes its guide.
        if self.cropping {
            let (swap, guide) = ctx.input(|i| {
                (
                    hit(i, egui::Key::X, |m| !m.command),
                    hit(i, egui::Key::O, |m| !m.command),
                )
            });
            if swap {
                self.swap_crop_aspect();
            }
            if guide {
                self.crop_guide = self.crop_guide.next();
            }
        }
        let (pick, reject, unflag) = ctx.input(|i| {
            (
                hit(i, egui::Key::P, |m| !m.command),
                !self.cropping && hit(i, egui::Key::X, |m| !m.command),
                hit(i, egui::Key::U, |m| !m.command),
            )
        });
        if pick {
            self.set_flag_for_selection(photo_engine::Flag::Pick);
        }
        if reject {
            self.set_flag_for_selection(photo_engine::Flag::Reject);
        }
        if unflag {
            self.set_flag_for_selection(photo_engine::Flag::Unflagged);
        }

        let plain = |i: &egui::InputState, k: egui::Key| hit(i, k, |m| !m.command);
        let rating_cmd = ctx.input(|i| {
            [
                egui::Key::Num0,
                egui::Key::Num1,
                egui::Key::Num2,
                egui::Key::Num3,
                egui::Key::Num4,
                egui::Key::Num5,
            ]
            .iter()
            .position(|k| plain(i, *k))
        });
        if let Some(r) = rating_cmd {
            self.set_rating_for_selection(r as u8);
        }
        let label_cmd = ctx.input(|i| {
            [
                egui::Key::Num6,
                egui::Key::Num7,
                egui::Key::Num8,
                egui::Key::Num9,
            ]
            .iter()
            .position(|k| plain(i, *k))
        });
        if let Some(n) = label_cmd {
            self.set_label_for_selection(Some(labels::LABELS[n].0));
        }

        let (fit, actual, zoom_toggle) = ctx.input(|i| {
            (
                hit(i, egui::Key::Num0, |m| m.command),
                hit(i, egui::Key::Num1, |m| m.command),
                hit(i, egui::Key::Z, |m| !m.command),
            )
        });
        if fit {
            self.view = View::default();
        }
        if actual {
            self.zoom_actual();
        }
        if zoom_toggle {
            if (self.view.zoom - 1.0).abs() < 0.05 {
                self.zoom_actual();
            } else {
                self.view = View::default();
            }
        }

        if ctx.input(|i| hit(i, egui::Key::J, |m| !m.command)) {
            self.clip_overlay = !self.clip_overlay;
        }
        if !self.layout.is_compact() && ctx.input(|i| hit(i, egui::Key::Comma, |m| m.command)) {
            self.preferences_open = !self.preferences_open;
        }
        // The shelf under the stage: F shows or hides it, G makes it a grid or a strip.
        if !self.layout.is_compact() {
            let (f, g) = ctx.input(|i| {
                let bare = |m: &egui::Modifiers| !m.command && !m.shift && !m.alt;
                (hit(i, egui::Key::F, bare), hit(i, egui::Key::G, bare))
            });
            if f {
                self.strip = if self.strip == StripMode::Hidden {
                    StripMode::Strip
                } else {
                    StripMode::Hidden
                };
            }
            if g {
                self.strip = if self.strip == StripMode::Grid {
                    StripMode::Strip
                } else {
                    StripMode::Grid
                };
            }
        }
        if ctx.input(|i| hit(i, egui::Key::S, |m| !m.command && !m.shift))
            && !self.layout.is_compact()
        {
            self.proofing = !self.proofing;
        }
        if ctx.input(|i| hit(i, egui::Key::W, |m| !m.command))
            && self.ready_image().is_some()
            && !self.cropping
        {
            self.picking_wb = !self.picking_wb;
        }

        let (rot_left, rot_right, flip_h, flip_v, crop_toggle, crop_esc, crop_enter) =
            ctx.input(|i| {
                (
                    hit(i, egui::Key::OpenBracket, |m| !m.command),
                    hit(i, egui::Key::CloseBracket, |m| !m.command),
                    hit(i, egui::Key::H, |m| !m.command),
                    hit(i, egui::Key::V, |m| !m.command),
                    hit(i, egui::Key::C, |m| !m.command),
                    i.key_pressed(egui::Key::Escape),
                    !on_widget && i.key_pressed(egui::Key::Enter),
                )
            });
        if rot_left {
            self.geometry_edit(Geometry::rotate_left);
        }
        if rot_right {
            self.geometry_edit(Geometry::rotate_right);
        }
        if flip_h {
            self.geometry_edit(Geometry::flip_h);
        }
        if flip_v {
            self.geometry_edit(Geometry::flip_v);
        }
        if crop_toggle {
            self.toggle_crop();
        }
        if crop_esc {
            self.cancel_crop();
            self.picking_wb = false;
            self.tat_mode = None;
            self.tat_drag = None;
        }
        if crop_enter {
            self.apply_crop();
        }
    }

    /// Turn or mirror the open photo as one undo step. Waits for the decode: until then
    /// the photo's true orientation is not known, so there is nothing sound to turn.
    /// Mid-crop, the crop that Cancel returns to turns with it.
    pub(crate) fn geometry_edit(&mut self, edit: impl Fn(&mut Geometry)) {
        if self.ready_image().is_none() {
            return;
        }
        let before = self.stack.clone();
        edit(&mut self.stack.geometry);
        if self.stack != before {
            self.checkpoint(&before);
            if self.cropping {
                let mut kept = before.geometry;
                kept.crop = self.crop_before;
                edit(&mut kept);
                self.crop_before = kept.crop;
            }
            self.needs_render = true;
        }
    }
}
