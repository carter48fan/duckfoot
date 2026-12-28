//! Asking the platform for things (pickers, places) and taking its answers.

use crate::*;

impl PhotoApp {
    pub(crate) fn pick_and_open(&mut self, ctx: &egui::Context) {
        let from = self.settings.import_dir.clone();
        self.request(ctx, platform::Request::OpenImage { from });
    }

    pub(crate) fn pick_and_shelve(&mut self, ctx: &egui::Context) {
        let from = self.settings.import_dir.clone();
        self.request(ctx, platform::Request::AddImages { from });
    }

    /// Pick a folder; its photos, and its folders' photos, are added to the shelf.
    pub(crate) fn pick_folder_and_shelve(&mut self, ctx: &egui::Context) {
        let from = self.settings.import_dir.clone();
        self.request(ctx, platform::Request::BrowseFolder { from });
    }

    pub(crate) fn pick_and_export(&mut self, ctx: &egui::Context) {
        self.pick_export(ctx, None);
    }

    /// Ask where to export the open photo. What is exported is the photo as it is now: the
    /// window stays live behind the picker, and by its answer another may be open.
    pub(crate) fn pick_export(
        &mut self,
        ctx: &egui::Context,
        cutout: Option<photo_engine::ExportSettings>,
    ) {
        if self.dialog_is_open() {
            return;
        }
        let format = cutout
            .as_ref()
            .map_or(self.export_settings.format, |c| c.format);
        let (dir, name) = self.export_suggestion(format.extension());
        self.pending_export = self.capture_export(cutout);
        self.request(ctx, platform::Request::ExportImage { dir, name });
    }

    /// A picker is still open, so another cannot be: said, rather than ignored, and what
    /// the open one is for is left as it is.
    pub(crate) fn dialog_is_open(&mut self) -> bool {
        let busy = self.platform.busy();
        if busy {
            self.set_status("Answer the dialog that is already open first");
        }
        busy
    }

    /// Pickers for photos start next time in the folder this one came from.
    fn remember_import_dir(&mut self, dir: Option<&Path>) {
        if let Some(dir) = dir {
            self.settings.import_dir = Some(dir.to_path_buf());
            self.save_settings();
        }
    }

    /// Ask the platform for a picker. Its answer is handled at the top of a later frame,
    /// which this makes sure happens even when the answer was immediate.
    pub(crate) fn request(&mut self, ctx: &egui::Context, request: platform::Request) {
        self.platform.request(request);
        ctx.request_repaint();
    }

    pub(crate) fn poll_platform(&mut self, gpu: &Gpu) {
        for response in self.platform.poll() {
            match response {
                platform::Response::OpenImage(path) => {
                    self.remember_import_dir(path.parent());
                    self.edit_when_opened = true;
                    if self.single_photo() {
                        self.open_alone(gpu, path);
                    } else {
                        self.open_path(gpu, path);
                    }
                }
                platform::Response::AddImages(paths) if self.single_photo() => {
                    // One at a time: the first of them is the photo.
                    if let Some(first) = paths.into_iter().next() {
                        self.remember_import_dir(first.parent());
                        self.edit_when_opened = true;
                        self.open_alone(gpu, first);
                    }
                }
                platform::Response::AddImages(paths) => {
                    self.remember_import_dir(paths.first().and_then(|p| p.parent()));
                    let first = paths.first().cloned();
                    self.add_to_shelf(gpu, paths);
                    // Switch to what was just added, as a drop does. `open_path` is a no-op
                    // when `add_to_shelf` already opened it (nothing was open before).
                    if let Some(first) = first {
                        self.open_path(gpu, first);
                    }
                }
                // A picked folder goes straight onto the shelf, its folders with it.
                platform::Response::BrowseFolder(dir) => {
                    self.remember_import_dir(Some(&dir));
                    self.open_session_folder(gpu, dir);
                }
                platform::Response::BatchOutputDir(dir) => {
                    self.settings.batch_output_dir = Some(dir.clone());
                    self.batch_output_dir = Some(dir);
                    self.save_settings();
                }
                platform::Response::ExportImage(path) => {
                    let Some(what) = self
                        .pending_export
                        .take()
                        .or_else(|| self.capture_export(None))
                    else {
                        self.platform.export_abandoned(&path);
                        self.export = Export::Failed("no photo is open".into());
                        continue;
                    };
                    self.settings.export_dir = path.parent().map(Path::to_path_buf);
                    // A cutout's settings are its own: the Export dialog's stay as they are.
                    if what.cutout.is_none() {
                        if let Ok(format) = photo_engine::ExportFormat::from_path(&path) {
                            self.export_settings.format = format;
                        }
                        self.settings.export = Some(self.export_settings);
                    }
                    self.save_settings();
                    self.export_to(gpu, path, what);
                }
                platform::Response::ImportPreset(path) => self.import_preset(&path),
                platform::Response::DisplayProfile(path) => self.use_display_profile(path),
                platform::Response::PrinterProfile(path) => self.use_printer_profile(path),
                platform::Response::LookFile(path) => {
                    let asked_for = self.look_for.take();
                    if asked_for.is_none() || asked_for == self.loaded_path {
                        self.use_look_file(path);
                    } else {
                        self.set_status("The look was for another photo: choose it again");
                    }
                }
                platform::Response::LowMemory => self.release_memory(),
                platform::Response::ExportPreset(path) => {
                    if let Some(preset) = self.exporting_preset.take() {
                        match photo_engine::fsio::atomic_write_bytes(
                            &path,
                            preset.to_json().as_bytes(),
                        ) {
                            // Where it went, on a phone: no dialog asked.
                            Ok(()) if self.platform.can_share() => {
                                self.set_status(format!("Exported {}", path.display()))
                            }
                            Ok(()) => self.set_status(format!("Exported {}", file_name(&path))),
                            Err(e) => {
                                self.platform.export_abandoned(&path);
                                self.error = Some(format!("{}: {e:#}", path.display()));
                            }
                        }
                    }
                }
                platform::Response::Status(msg) => self.set_status(msg),
            }
        }
    }
}
