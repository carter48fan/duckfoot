//! The photo being edited: choosing it, saving it, rating it, and pasting onto it.

use crate::*;

/// How many photos' undo histories are kept after stepping away from them. Each is at
/// most 256 stacks of a few hundred bytes.
pub(crate) const HISTORY_KEPT: usize = 20;

impl PhotoApp {
    /// Save the open photo's edits now (Ctrl+S), whether or not autosave would have.
    pub fn save_current_sidecar(&mut self) {
        let Some(path) = self.loaded_path.clone() else {
            return;
        };
        if self.write_open_sidecar() {
            let name = photo_engine::sidecar_path(&path);
            self.set_status(format!("Saved sidecar: {}", file_name(&name)));
        }
    }

    /// Write the open photo's edits to its sidecar if they differ from what is on disk.
    /// Called when leaving a photo, a second after an edit settles, and by the shell on
    /// close, suspend and memory warnings: DESIGN.md forbids "are you sure", so nothing
    /// may depend on the user remembering to save. Returns false if something could not
    /// be written, and says why.
    pub fn flush(&mut self) -> bool {
        self.autosave_due = None;
        self.persist_session();
        if self.loaded_path.is_none() {
            return true;
        }
        let on_disk = self.saved_stack.as_ref().unwrap_or(&self.baseline);
        if self.committed_stack() == *on_disk {
            return true;
        }
        self.write_open_sidecar()
    }

    /// Saves the open photo on the way to doing `leave`, which closes it. False if its
    /// edits could not be written: the photo then stays open with them, the error saying
    /// why, and its button does `leave` without them ([`Self::leave_unsaved`]).
    fn may_leave(&mut self, leave: Leave) -> bool {
        if self.flush() {
            return true;
        }
        self.pending_leave = Some(leave);
        false
    }

    /// Leave the open photo without its unsaved edits, as asked when they could not be
    /// written. They go into its history, so coming back to it in this session and
    /// pressing undo still finds them.
    pub fn leave_unsaved(&mut self) {
        let Some(leave) = self.pending_leave.take() else {
            return;
        };
        self.cancel_crop();
        self.history.checkpoint(&self.stack);
        self.stack = self
            .saved_stack
            .clone()
            .unwrap_or_else(|| self.baseline.clone());
        self.needs_render = true;
        self.error = None;
        match leave {
            Leave::Open(path) => self.pending_open = Some(path),
            Leave::OpenAlone(path) => self.pending_alone = Some(path),
            Leave::ClearShelf => self.clear_shelf(),
            Leave::Remove(paths) => self.remove_from_shelf(&paths),
        }
    }

    /// The stack as it stands outside any gesture still in progress: a crop being framed
    /// is not part of it until it is applied.
    pub(crate) fn committed_stack(&self) -> PhotoStack {
        let mut stack = self.stack.clone();
        if self.cropping {
            stack.geometry.crop = self.crop_before;
        }
        stack
    }

    pub(crate) fn write_open_sidecar(&mut self) -> bool {
        let Some(path) = self.loaded_path.clone() else {
            return true;
        };
        if self.decode_failed {
            return true;
        }
        if self.sidecar_locked {
            self.error = Some(format!(
                "{}: edits are not being saved — its sidecar could not be read or is from a \
                 newer Duckfoot, and is left untouched",
                file_name(&path)
            ));
            return false;
        }
        // The camera orientation is the baseline of an unsaved photo; writing before it is
        // known would record the photo as unrotated for good.
        if self.orientation_pending && self.saved_stack.is_none() {
            let orientation =
                photo_engine::file_orientation(&photo_engine::copies::source_file(&path));
            self.apply_orientation(orientation);
        }
        let metadata = self
            .shelf
            .get(&path)
            .map(|it| it.metadata.clone())
            .unwrap_or_default();
        let stack = self.committed_stack();
        match photo_engine::save_sidecar_with_history(&path, &stack, &metadata, &self.history.past)
        {
            Ok(_) => {
                if let Some(item) = self.shelf.get_mut(&path) {
                    item.has_sidecar = true;
                    item.is_edited = false;
                }
                self.keep_if_changed_since_export(&path, &stack);
                self.saved_stack = Some(stack);
                if self.pending_leave.take().is_some() {
                    // What the failure said is no longer so.
                    self.error = None;
                }
                true
            }
            Err(e) => {
                self.error = Some(format!(
                    "Could not save edits to {}: {e:#}",
                    file_name(&path)
                ));
                false
            }
        }
    }

    /// Flush, and mark the session as closed cleanly. The shell calls this on the way out.
    /// Saves what is open and closes the session. False when the open photo's edits could
    /// not be written anywhere (the error says why): the shell then asks before quitting,
    /// and the session is left open (it is marked unclean) unless the user goes anyway.
    pub fn shutdown(&mut self) -> bool {
        if !self.await_metadata_writes(None) {
            self.error = Some(format!(
                "The edits and marks of {} photos are still being written",
                self.metadata_writes.len()
            ));
            return false;
        }
        if !self.flush() {
            return false;
        }
        self.end_session();
        true
    }

    /// Marks the session closed, saved or not (the user chose to quit anyway).
    pub fn end_session(&mut self) {
        // Another Duckfoot's marker is not this one's to take away.
        if self.second_instance {
            return;
        }
        self.session_lock = None;
        if let Some(lock) = session_lock_path(self.settings_dir.as_deref()) {
            let _ = std::fs::remove_file(lock);
        }
    }

    /// Write a rating or flag without touching the stack on disk. A photo that was never
    /// opened keeps a sidecar with no stack, so its camera orientation still decides how
    /// it opens.
    ///
    /// The open photo's sidecar is written here, since its autosave writes the same file
    /// from this thread. Any other's is changed at once in memory and written on the
    /// loader's file thread, in the order asked: marking a thousand photos never stalls
    /// a frame, and one file never has two writers (opening a photo, or quitting, waits
    /// for what is still being written; see [`Self::await_metadata_writes`]).
    pub(crate) fn update_metadata(
        &mut self,
        p: &Path,
        change: impl Fn(&mut photo_engine::AssetMetadata) + Send + Sync + 'static,
    ) {
        let open = self.loaded_path.as_deref() == Some(p);
        let xmp = self.settings.xmp_sidecars && photo_engine::copies::parse(p).is_none();
        let Some(item) = self.shelf.get_mut(p) else {
            return;
        };
        if !open {
            change(&mut item.metadata);
            *self.metadata_writes.entry(p.to_path_buf()).or_default() += 1;
            self.loader.file_job(loader::FileJob::Metadata {
                path: p.to_path_buf(),
                change: std::sync::Arc::new(change),
                xmp,
            });
            self.bump_shelf_epoch();
            return;
        }
        // Marked before its sidecar was read: read it now, so the marks it already has
        // are not written over with nothing.
        if item.pending {
            item.take(ShelfFacts::read(p));
            self.shelf_pending.remove(p);
        }
        change(&mut item.metadata);
        let metadata = item.metadata.clone();
        match photo_engine::update_sidecar(p, |data| data.metadata = metadata.clone()) {
            Ok(_) => item.has_sidecar = true,
            Err(e) => {
                self.error = Some(format!("Could not save to {}: {e:#}", file_name(p)));
            }
        }
        // A virtual copy's marks are its own; the file's .xmp follows the original.
        if xmp {
            if let Err(e) = photo_engine::xmp::change_sidecar(p, metadata.rating, change) {
                self.error = Some(format!("Could not update the .xmp sidecar: {e:#}"));
            }
        }
        self.bump_shelf_epoch();
    }

    /// Waits for marks and pastes still being written to `path`'s sidecar, or to any
    /// photo's if `None`: before a photo is opened, whose sidecar this thread then reads
    /// and writes, and before quitting, which would drop them. False if they were not done
    /// in time (a few seconds for one photo, a minute before quitting).
    pub(crate) fn await_metadata_writes(&mut self, path: Option<&Path>) -> bool {
        let (waiting, patience) = match path {
            Some(p) => (self.metadata_writes.contains_key(p), self.write_patience),
            None => (!self.metadata_writes.is_empty(), Duration::from_secs(60)),
        };
        let done = !waiting || self.loader.fence(patience);
        if !done {
            log::warn!("sidecars were still being written after {patience:?}");
        }
        done
    }

    /// One of the writes to `path`'s sidecar queued on the file thread has been answered.
    fn sidecar_write_done(&mut self, path: &Path) {
        if let Some(n) = self.metadata_writes.get_mut(path) {
            *n -= 1;
            if *n == 0 {
                self.metadata_writes.remove(path);
            }
        }
    }

    /// A mark written off the UI thread: what is on disk now is what the shelf shows.
    fn metadata_written(
        &mut self,
        path: PathBuf,
        result: Result<photo_engine::AssetMetadata, String>,
        xmp_error: Option<String>,
    ) {
        self.sidecar_write_done(&path);
        let last = !self.metadata_writes.contains_key(&path);
        match result {
            Ok(metadata) => {
                if let Some(item) = self.shelf.get_mut(&path) {
                    item.has_sidecar = true;
                    // A later change already shows in memory; only the last write's
                    // answer is the whole truth.
                    if last {
                        item.metadata = metadata;
                    }
                    self.bump_shelf_epoch();
                }
            }
            Err(e) => self.error = Some(e),
        }
        if let Some(e) = xmp_error {
            self.error = Some(e);
        }
    }

    pub fn set_rating_for_path(&mut self, p: &Path, rating: u8) {
        self.update_metadata(p, move |m| m.rating = rating.min(5));
    }

    pub fn set_flag_for_path(&mut self, p: &Path, flag: photo_engine::Flag) {
        self.update_metadata(p, move |m| m.flag = flag);
    }

    /// The photos a mark is for: those selected that the filter shows (and the open one, if
    /// it is selected, which is on screen whatever the filter), or the open one if none is
    /// selected. A photo selected, then filtered out of sight, is not marked unseen.
    pub(crate) fn marked_paths(&self) -> Vec<PathBuf> {
        if self.selection.is_empty() {
            return self.loaded_path.iter().cloned().collect();
        }
        let mut paths: Vec<PathBuf> = self
            .displayed_indices()
            .into_iter()
            .map(|i| &self.shelf[i].path)
            .filter(|p| self.selection.is_selected(p))
            .cloned()
            .collect();
        if let Some(open) = &self.loaded_path {
            if self.selection.is_selected(open) && !paths.contains(open) {
                paths.push(open.clone());
            }
        }
        paths
    }

    pub fn set_rating_for_selection(&mut self, rating: u8) {
        let paths = self.marked_paths();
        if paths.is_empty() {
            return;
        }

        let count = paths.len();
        for p in &paths {
            self.set_rating_for_path(p, rating);
        }
        self.set_status(format!("Set {rating}★ on {count} photo(s)"));
    }

    pub fn set_flag_for_selection(&mut self, flag: photo_engine::Flag) {
        let paths = self.marked_paths();
        if paths.is_empty() {
            return;
        }

        let count = paths.len();
        let flag_str = match flag {
            photo_engine::Flag::Pick => "Pick",
            photo_engine::Flag::Reject => "Reject",
            photo_engine::Flag::Unflagged => "Unflagged",
        };
        for p in &paths {
            self.set_flag_for_path(p, flag);
        }
        self.set_status(format!("Set {flag_str} on {count} photo(s)"));
    }

    /// Shelve a folder's photos, and its folders' four deep (WP5.8), read on the
    /// loader's thread; the folders that held photos are watched.
    pub fn open_session_folder(&mut self, _gpu: &Gpu, folder: PathBuf) {
        self.scans_pending += 1;
        self.reading = Some(file_name(&folder));
        self.reads += 1;
        self.loader.file_job(loader::FileJob::Scan {
            folder,
            purpose: loader::ScanFor::Open,
            depth: 4,
            epoch: Some(self.loader.scan_epoch()),
        });
    }

    /// While a folder is read: how far it has got, with a button that stops it (WP5.8).
    pub(crate) fn show_reading(&mut self) {
        let Some(name) = &self.reading else { return };
        let (folders, photos) = self.loader.scan_progress();
        let msg = match (folders, photos) {
            (0, _) => format!("Reading {name}…"),
            (1, p) => format!("Reading {name}… {p} photos"),
            (f, p) => format!("Reading {name}… {p} photos in {f} folders"),
        };
        self.set_status_undoable(msg, NoticeAction::CancelScan);
    }

    /// Stops the folder reads under way; nothing they found is shelved.
    pub fn cancel_reading(&mut self) {
        if self.reading.take().is_some() {
            self.loader.cancel_scans();
            self.set_status("Stopped reading the folder");
        }
    }

    /// A folder read has come back.
    fn take_scan_result(
        &mut self,
        gpu: &Gpu,
        folder: PathBuf,
        purpose: loader::ScanFor,
        found: Vec<(PathBuf, Vec<PathBuf>)>,
    ) {
        self.scans_pending = self.scans_pending.saturating_sub(1);
        if purpose == loader::ScanFor::Watch {
            let listing = found
                .iter()
                .find(|(d, _)| *d == folder)
                .map(|(_, l)| l.clone())
                .unwrap_or_default();
            if folder.is_dir() {
                self.folder_watch.watch(folder, &listing);
            }
            return;
        }
        let images: Vec<PathBuf> = found.iter().flat_map(|(_, l)| l.iter().cloned()).collect();
        let Some(first) = images.first().cloned() else {
            self.set_status(format!(
                "No photos in {} or its folders",
                file_name(&folder)
            ));
            return;
        };
        let (count, folders) = (images.len(), found.len());
        if purpose == loader::ScanFor::Open {
            for (dir, listing) in &found {
                self.folder_watch.watch(dir.clone(), listing);
            }
        }
        let open_first = purpose == loader::ScanFor::Drop || self.loaded_path.is_none();
        self.add_to_shelf(gpu, images);
        if open_first {
            self.open_path(gpu, first);
        }
        self.set_status(if folders > 1 {
            format!("Added {count} photos from {folders} folders")
        } else {
            format!("Added {count} photos")
        });
    }

    pub fn revert_to_sidecar(&mut self) {
        let Some(path) = self.loaded_path.clone() else {
            return;
        };
        match load_sidecar(&path) {
            Ok(Some(saved)) => {
                self.history.checkpoint(&self.stack);
                self.saved_stack = Some(saved.clone());
                self.stack = saved;
                self.needs_render = true;
                if let Some(item) = self.shelf.get_mut(&path) {
                    item.is_edited = false;
                }
                self.set_status("Reverted to saved sidecar");
            }
            Ok(None) => {
                self.set_status("No saved edits to revert to");
            }
            Err(e) => {
                self.error = Some(format!("Failed to load sidecar: {e:#}"));
            }
        }
    }

    pub fn reset_to_default(&mut self) {
        self.history.checkpoint(&self.stack);
        self.stack = self.baseline.clone();
        self.needs_render = true;
        self.set_status("Reset all adjustments to default");
    }

    pub fn copy_adjustments(&mut self) {
        if self.loaded_path.is_none() {
            return;
        }
        self.clipboard_stack = Some(self.stack.clone());
        // A new look on the clipboard: the last paste to all is settled.
        self.bulk_paste.take_if(|b| b.waiting == 0);
        self.set_status(format!(
            "Copied adjustments (paste carries {})",
            self.paste_set.describe()
        ));
    }

    /// The clipboard's look on `target`, as far as the paste set carries it: by default
    /// every module on `target`'s own framing, since rotation, mirroring, straighten and
    /// crop belong to a photo, not to a look, and pasting them turns and crops photos
    /// that were never framed that way.
    pub(crate) fn pasted_onto(&self, copied: &PhotoStack, target: &PhotoStack) -> PhotoStack {
        self.paste_set.apply(copied, target)
    }

    pub fn paste_adjustments(&mut self) {
        let Some(copied) = &self.clipboard_stack else {
            self.set_status("Clipboard is empty");
            return;
        };
        if self.loaded_path.is_none() {
            return;
        }
        let pasted = self.pasted_onto(copied, &self.stack);
        self.history.checkpoint(&self.stack);
        self.stack = pasted;
        self.needs_render = true;
        self.set_status("Pasted adjustments from clipboard");
    }

    /// The edits of the photo open before this one, on this one's framing: stepping
    /// through a burst, each frame takes the last one's look in one tap, and the
    /// clipboard is left alone. A previous photo with no edits passes on the defaults.
    pub fn same_as_previous(&mut self) {
        let Some(prev) = self.previous_photo.clone() else {
            return;
        };
        if self.loaded_path.is_none() {
            return;
        }
        let look = match photo_engine::load_sidecar(&prev) {
            Ok(stack) => stack.unwrap_or_else(|| PhotoStack::for_path(&prev)),
            Err(e) => {
                self.error = Some(format!("{}: {e:#}", file_name(&prev)));
                return;
            }
        };
        let pasted = self.pasted_onto(&look, &self.stack);
        if pasted == self.stack {
            self.set_status(format!("Already the same as {}", file_name(&prev)));
            return;
        }
        self.history.checkpoint(&self.stack);
        self.stack = pasted;
        self.needs_render = true;
        self.set_status(format!("Same edits as {}", file_name(&prev)));
    }

    pub fn can_same_as_previous(&self) -> bool {
        self.previous_photo.is_some() && self.can_edit()
    }

    /// Paste the copied adjustments onto every photo on the shelf. The open one's are
    /// pasted here; the others' sidecars are written on the file thread, which says when
    /// they are done (the notice, and its undo).
    pub fn paste_to_all_in_shelf(&mut self) {
        let Some(copied) = self.clipboard_stack.clone() else {
            self.set_status("Clipboard is empty");
            return;
        };
        if self.bulk_paste.as_ref().is_some_and(|b| b.waiting > 0) {
            self.set_status("Still pasting onto the last lot");
            return;
        }
        let mut bulk = BulkPaste::default();
        let set = self.paste_set.clone();
        let paste: loader::StackChange =
            std::sync::Arc::new(move |own: &PhotoStack| set.apply(&copied, own));
        bulk.paste = Some(paste.clone());
        let paths: Vec<PathBuf> = self.shelf.iter().map(|it| it.path.clone()).collect();
        for path in paths {
            if self.loaded_path.as_ref() == Some(&path) {
                let pasted = paste(&self.stack);
                if pasted != self.stack {
                    self.history.checkpoint(&self.stack);
                    bulk.done.push(loader::Pasted {
                        path,
                        before: Some(std::mem::replace(&mut self.stack, pasted.clone())),
                        after: pasted,
                    });
                    self.needs_render = true;
                } else {
                    bulk.unchanged += 1;
                }
                continue;
            }
            bulk.waiting += 1;
            *self.metadata_writes.entry(path.clone()).or_default() += 1;
            self.loader.file_job(loader::FileJob::Paste {
                path,
                paste: paste.clone(),
            });
        }
        if bulk.waiting > 0 {
            self.set_status(format!("Pasting onto {} photos…", bulk.waiting));
        }
        self.bulk_paste = Some(bulk);
        self.bulk_paste_finished();
    }

    /// One photo of a paste to all, written (or not) on the file thread.
    pub(crate) fn pasted(
        &mut self,
        path: PathBuf,
        mut result: Result<Box<loader::Pasted>, String>,
    ) {
        self.sidecar_write_done(&path);
        if let (Ok(pasted), true) = (&mut result, self.is_open_early(&path)) {
            let paste = self.bulk_paste.as_ref().and_then(|b| b.paste.clone());
            let after = paste.map_or_else(|| pasted.after.clone(), |paste| paste(&self.stack));
            if after != self.stack {
                self.history.checkpoint(&self.stack);
                pasted.before = Some(std::mem::replace(&mut self.stack, after.clone()));
                self.needs_render = true;
            }
            pasted.after = after;
        }
        if result.is_ok() {
            if let Some(item) = self.shelf.get_mut(&path) {
                item.has_sidecar = true;
            }
            self.bump_shelf_epoch();
        }
        let Some(bulk) = &mut self.bulk_paste else {
            return;
        };
        bulk.waiting = bulk.waiting.saturating_sub(1);
        match result {
            Ok(pasted) => bulk.done.push(*pasted),
            Err(e) => bulk.failed.push(format!("{} ({e})", file_name(&path))),
        }
        self.bulk_paste_finished();
    }

    /// A disk that has stopped answering, until what this returns is dropped, for tests.
    #[doc(hidden)]
    pub fn stall_the_disk_for_tests(&mut self) -> std::sync::mpsc::Receiver<()> {
        self.write_patience = Duration::from_millis(50);
        self.loader.hold_files()
    }

    /// Whether `path` is open, and was read before what was queued for its sidecar.
    fn is_open_early(&self, path: &Path) -> bool {
        self.opened_early.as_deref() == Some(path) && self.loaded_path.as_deref() == Some(path)
    }

    /// Say how the paste to all went, once every photo has answered.
    fn bulk_paste_finished(&mut self) {
        let Some(bulk) = self.bulk_paste.as_mut().filter(|b| b.waiting == 0) else {
            return;
        };
        let count = bulk.done.len() + bulk.unchanged;
        let failed = std::mem::take(&mut bulk.failed);
        self.set_status_undoable(
            format!("Pasted onto {count} photos"),
            NoticeAction::PasteToAll,
        );
        if !failed.is_empty() {
            self.error = Some(format!(
                "Pasted onto {count} photos; could not paste onto {}",
                some_of(&failed)
            ));
        }
    }

    /// Take the last paste to all back off every photo not edited since. Only the edits go
    /// back: marks and snapshots made after the paste stay.
    pub fn undo_paste_to_all(&mut self) {
        let Some(bulk) = self.bulk_paste.take_if(|b| b.waiting == 0) else {
            return;
        };
        let mut undo = BulkUndo::default();
        for pasted in bulk.done {
            if self.loaded_path.as_ref() == Some(&pasted.path) {
                if self.stack == pasted.after {
                    self.history.checkpoint(&self.stack);
                    self.stack = pasted.before.unwrap_or_else(|| self.baseline.clone());
                    self.needs_render = true;
                    undo.restored += 1;
                } else {
                    undo.edited_since += 1;
                }
                continue;
            }
            undo.waiting += 1;
            undo.pasted.insert(
                pasted.path.clone(),
                (pasted.before.clone(), pasted.after.clone()),
            );
            *self.metadata_writes.entry(pasted.path.clone()).or_default() += 1;
            self.loader
                .file_job(loader::FileJob::Unpaste(Box::new(pasted)));
        }
        self.bulk_undo = Some(undo);
        self.bulk_undo_finished();
    }

    /// One photo of taking a paste to all back, done on the file thread.
    pub(crate) fn unpasted(&mut self, path: PathBuf, result: Result<loader::Unpasted, String>) {
        self.sidecar_write_done(&path);
        if let Ok(loader::Unpasted::Restored { has_sidecar }) = &result {
            if let Some(item) = self.shelf.get_mut(&path) {
                item.has_sidecar = *has_sidecar;
            }
            self.bump_shelf_epoch();
            let put_back = self
                .bulk_undo
                .as_mut()
                .and_then(|u| u.pasted.remove(&path))
                .filter(|(_, after)| self.is_open_early(&path) && self.stack == *after);
            if let Some((before, _)) = put_back {
                self.history.checkpoint(&self.stack);
                self.stack = before.unwrap_or_else(|| self.baseline.clone());
                self.needs_render = true;
            }
        }
        let Some(undo) = &mut self.bulk_undo else {
            return;
        };
        undo.waiting = undo.waiting.saturating_sub(1);
        match result {
            Ok(loader::Unpasted::Restored { .. }) => undo.restored += 1,
            Ok(loader::Unpasted::EditedSince) => undo.edited_since += 1,
            Err(e) => undo.failed.push(format!("{} ({e})", file_name(&path))),
        }
        self.bulk_undo_finished();
    }

    fn bulk_undo_finished(&mut self) {
        let Some(undo) = self.bulk_undo.take_if(|u| u.waiting == 0) else {
            return;
        };
        let mut said = format!("Took the paste back off {} photos", undo.restored);
        if undo.edited_since > 0 {
            said.push_str(&format!(
                "; {} edited since were left as they are",
                undo.edited_since
            ));
        }
        self.set_status(said);
        if !undo.failed.is_empty() {
            self.error = Some(format!(
                "Could not take the paste back off {}",
                some_of(&undo.failed)
            ));
        }
    }

    pub fn can_undo_paste_to_all(&self) -> bool {
        self.bulk_paste.as_ref().is_some_and(|b| b.waiting == 0)
    }

    pub fn add_to_shelf(&mut self, gpu: &Gpu, paths: Vec<PathBuf>) {
        let open_first = self.loaded_path.is_none();
        let first = self.shelve(paths);
        if let Some(first) = first.filter(|_| open_first) {
            self.edit_when_opened = true;
            self.open_path(gpu, first);
        }
    }

    /// Put `paths` on the shelf without opening any; the first that was not there yet.
    pub(crate) fn shelve(&mut self, paths: Vec<PathBuf>) -> Option<PathBuf> {
        let mut first = None;
        for path in paths {
            if !self.shelf.contains(&path) {
                first.get_or_insert_with(|| path.clone());
                // Its thumbnail is asked for when its tile is first in view (WP5.2), its
                // sidecar and size read off this thread (WP5.3).
                self.shelf_pending.insert(path.clone());
                self.loader.file_job(loader::FileJob::Shelf(path.clone()));
                self.shelf.push(ShelfItem::waiting(path));
            }
        }
        self.bump_shelf_epoch();
        first
    }

    /// A virtual copy of `of` (W-05): its edits and marks as they stand, with a history of
    /// its own, shelved after it and its other copies, and opened.
    pub fn make_virtual_copy(&mut self, gpu: &Gpu, of: &std::path::Path) {
        // A copy of edits that are not on disk would be a copy of something else.
        if self.loaded_path.as_deref() == Some(of) && !self.flush() {
            return;
        }
        let copy = photo_engine::copies::next_copy(of, |p| self.shelf.contains(p));
        let (stack, metadata) = match photo_engine::load_sidecar_full(of) {
            Ok(Some(data)) => (data.stack, data.metadata),
            Ok(None) => (
                None,
                photo_engine::xmp::seed_metadata(&photo_engine::copies::source_file(of))
                    .unwrap_or_default(),
            ),
            // Its edits cannot be read, so they cannot be copied either.
            Err(e) => {
                self.error = Some(format!("Could not make a copy of {}: {e:#}", file_name(of)));
                return;
            }
        };
        // An unedited photo's copy starts from the camera's orientation, as it would.
        let stack = stack.unwrap_or_else(|| PhotoStack {
            geometry: photo_engine::file_orientation(&photo_engine::copies::source_file(of)),
            ..PhotoStack::for_path(of)
        });
        if let Err(e) = photo_engine::save_sidecar_full(&copy, Some(&stack), &metadata) {
            self.error = Some(format!("Could not make a copy of {}: {e:#}", file_name(of)));
            return;
        }
        let source = photo_engine::copies::source_file(of).into_owned();
        let same_photo =
            |p: &std::path::Path| photo_engine::copies::source_file(p).as_ref() == source;
        let at = match self.shelf.position(of) {
            Some(i) => {
                i + 1
                    + self.shelf[i + 1..]
                        .iter()
                        .take_while(|it| same_photo(&it.path))
                        .count()
            }
            None => self.shelf.len(),
        };
        self.request_thumbnail(&copy);
        self.shelf.insert(at, ShelfItem::new(copy.clone()));
        self.bump_shelf_epoch();
        self.open_path(gpu, copy.clone());
        self.set_status(crate::i18n::tr_args(
            "virtual-copy-made",
            &[("name", file_name(&copy).into())],
        ));
    }

    /// Take in what the last read of the watched folders found, and start the next.
    pub(crate) fn poll_folders(&mut self, ctx: &egui::Context, gpu: &Gpu) {
        if self.folder_watch.folders().is_empty() {
            return;
        }
        // Only while the window has focus: in the background the app sleeps, and the
        // first frame back (focus is an event) reads at once.
        let focused = ctx.input(|i| i.focused);
        if focused && !self.watch_focused {
            self.folder_watch.read_soon();
        }
        self.watch_focused = focused;
        if !focused {
            return;
        }
        if let Some(scan) = self.folder_watch.poll(std::time::Instant::now()) {
            self.take_scan(gpu, scan);
        }
        ctx.request_repaint_after(dam::watch::INTERVAL);
    }

    /// Read the watched folders now and take in what they hold.
    pub fn rescan_folders_now(&mut self, gpu: &Gpu) {
        let scan = self.folder_watch.scan_now();
        self.take_scan(gpu, scan);
    }

    fn take_scan(&mut self, gpu: &Gpu, scan: dam::watch::Scan) {
        let mut returned = Vec::new();
        for item in self.shelf.iter_mut() {
            let file = photo_engine::copies::source_file(&item.path).into_owned();
            let watched = file
                .parent()
                .is_some_and(|d| scan.folders.iter().any(|f| f == d));
            if !watched {
                continue;
            }
            let missing = !scan.present.contains(&file);
            if item.missing && !missing {
                returned.push(item.path.clone());
            }
            item.missing = missing;
        }
        for path in returned {
            self.thumbs_requested.remove(&path);
            self.request_thumbnail(&path);
        }
        let new: Vec<PathBuf> = scan
            .new
            .into_iter()
            .filter(|p| !self.shelf.contains(p))
            .collect();
        if !new.is_empty() {
            let n = new.len();
            self.add_to_shelf(gpu, new);
            self.set_status(format!("{n} new photo(s) arrived in a watched folder"));
        }
    }

    pub(crate) fn request_thumbnail(&mut self, path: &std::path::Path) {
        // Asked every frame for every tile in view: the set answers first, so the disk (a
        // dead network share, say) is touched once per photo, not once per frame.
        if self.held_back.is_some() || self.thumbs_requested.contains(path) {
            return;
        }
        if !photo_engine::copies::source_file(path).exists() {
            return;
        }
        if self.thumbs_requested.insert(path.to_path_buf()) {
            self.thumbs_pending.insert(path.to_path_buf());
            self.loader.thumbnail(path.to_path_buf());
        }
    }

    /// The most thumbnails kept: a phone has far less memory to spare.
    fn thumb_cap(&self) -> usize {
        if self.layout.is_compact() {
            400
        } else {
            1500
        }
    }

    /// Drop the least recently drawn thumbnails until `keep` are left; they are asked for
    /// again when their tiles come back into view.
    pub(crate) fn evict_thumbs(&mut self, keep: usize) {
        if self.thumbs.len() <= keep {
            return;
        }
        let mut by_age: Vec<(u64, PathBuf)> = self
            .thumbs
            .keys()
            .map(|p| (self.thumb_used.get(p).copied().unwrap_or(0), p.clone()))
            .collect();
        by_age.sort();
        let open = self.loaded_path.clone();
        for (_, path) in by_age.into_iter().take(self.thumbs.len() - keep) {
            if Some(&path) == open.as_ref() {
                continue;
            }
            self.thumbs.remove(&path);
            self.thumbs_requested.remove(&path);
            self.thumb_used.remove(&path);
        }
    }

    /// Give memory back when the system asks (Android's onTrimMemory): the engine's spare
    /// textures, and all but a quarter of the thumbnails.
    /// The shell has replaced egui's renderer and context (the window's surface changed
    /// format, L-21): whatever was registered with the old ones is gone, but the app, its
    /// photo and its roll are not. The photo's texture is registered again on the next
    /// render and thumbnails are asked for again as they come into view.
    pub fn renderer_replaced(&mut self) {
        // Not freed: the renderer that held it has gone.
        self.texture_id = None;
        self.retired_textures.clear();
        self.thumbs.clear();
        self.thumbs_requested.clear();
        self.thumb_used.clear();
        self.stage_preview = None;
        self.needs_render = true;
    }

    pub fn release_memory(&mut self) {
        self.engine.release_spares();
        self.prefetch = None;
        self.evict_thumbs(self.thumb_cap() / 4);
    }

    /// Step to the previous (-1) or next (+1) photo as the shelf shows them: through the
    /// active filter and sort, so stepping with "picks only" on stays on picks.
    pub(crate) fn step_photo(&mut self, gpu: &Gpu, dir: isize) {
        let Some(path) = self.neighbour(dir) else {
            return;
        };
        self.step_dir = dir.signum();
        self.open_path(gpu, path);
    }

    /// The photo `dir` steps from the one open (or opening) in the filmstrip's order,
    /// past any whose file is missing.
    fn neighbour(&self, dir: isize) -> Option<PathBuf> {
        let order = self.displayed_indices();
        if order.is_empty() {
            return None;
        }
        let open = self
            .loading
            .as_ref()
            .map(|(p, _)| p)
            .or(self.loaded_path.as_ref());
        let current = open.and_then(|p| order.iter().position(|&i| &self.shelf[i].path == p));
        let n = order.len() as isize;
        let next = match current {
            Some(i) => (i as isize + dir).rem_euclid(n) as usize,
            // The filter hides it, as it does one just rejected: on from where it was.
            None => {
                let was = open.and_then(|p| self.shelf.iter().position(|it| &it.path == p));
                let after = was.map_or(0, |was| {
                    order.partition_point(|&i| self.shelf_order(i, was).is_lt())
                });
                let step = if dir > 0 { dir - 1 } else { dir };
                (after as isize + step).rem_euclid(n) as usize
            }
        };
        // Past any photo whose file is missing, unless every one is.
        let n = order.len();
        let step = if dir < 0 { n - 1 } else { 1 };
        let found = (0..n)
            .map(|k| order[(next + k * step) % n])
            .find(|&i| !self.shelf[i].missing);
        Some(self.shelf[found.unwrap_or(order[next])].path.clone())
    }

    /// Make the photo a step on ready while this one is looked at: decoded, uploaded and
    /// demosaicked in the background, so stepping to it has nothing to wait for. Only once
    /// the open photo has landed, and not on a phone, whose GPU memory is the whole
    /// device's.
    pub(crate) fn prefetch_next(&mut self) {
        if cfg!(target_os = "android")
            || self.single_photo()
            || self.loading.is_some()
            || !self.photo_on_stage()
            || self.engine.demosaic_pending()
        {
            return;
        }
        let Some(next) = self.neighbour(self.step_dir) else {
            return;
        };
        if self.loaded_path.as_ref() == Some(&next)
            || self.prefetch.as_ref().is_some_and(|(p, _)| *p == next)
        {
            return;
        }
        self.engine.drop_prepared();
        self.prefetch = Some((next.clone(), Prefetch::Decoding));
        self.loader.prefetch(next);
    }

    /// Open `path` as the only photo (`Platform::single_photo`): it replaces whatever was
    /// open, whose edits are saved on the way out, and nothing else is kept on the shelf to
    /// step to or prepare ahead.
    pub fn open_alone(&mut self, gpu: &Gpu, path: PathBuf) {
        if self.loaded_path.as_ref() != Some(&path) {
            self.cancel_crop();
            if !self.may_leave(Leave::OpenAlone(path.clone())) {
                return;
            }
        }
        self.take_off_shelf(|p| *p != path);
        self.removed_from_shelf.clear();
        self.prefetch = None;
        self.engine.drop_prepared();
        self.open_path(gpu, path);
        // The photo just left, if it was exported, is no longer needed.
        self.sweep_exported_copies();
    }

    /// Make `path` the photo being edited, and start decoding it.
    ///
    /// The controls move at once (U-01): the photo being left is saved, and the sliders
    /// show the new photo's own saved edits — or defaults, if it has none — from this
    /// frame on, while the decode runs in the background. Tone and colour can be edited
    /// straight away and appear when the pixels land; rotate, flip, crop and white balance
    /// wait for the decode, which is what knows the photo's true orientation and camera.
    pub fn open_path(&mut self, gpu: &Gpu, path: PathBuf) {
        log::info!("open {}", path.display());
        if !photo_engine::copies::source_file(&path).exists() {
            if let Some(item) = self.shelf.get_mut(&path) {
                item.missing = true;
            }
            self.set_status(format!(
                "{} is missing: reconnect its drive, or remove it from the shelf",
                file_name(&path)
            ));
            return;
        }
        // Nothing is held back any more: this one is asked for.
        self.held_back = None;
        // Its metadata comes with its thumbnail, and the Info card wants it whether or
        // not its tile is in view.
        self.request_thumbnail(&path);
        if let Some(item) = self.shelf.get_mut(&path) {
            item.missing = false;
        }
        if self.loaded_path.as_ref() == Some(&path) {
            let decoding_it = self.loading.as_ref().is_some_and(|(p, _)| *p == path);
            if decoding_it || self.engine_path.as_ref() == Some(&path) {
                return;
            }
        } else {
            // An unapplied crop is never saved, and a slider or crop drag in progress
            // belongs to the photo it started on.
            self.cancel_crop();
            if !self.may_leave(Leave::Open(path.clone())) {
                return;
            }
            self.begin_editing(&path);
        }
        self.open_generation += 1;
        // Its filmstrip thumbnail, at once, until something sharper comes: the stage never
        // goes blank between photos. A prepared photo needs it too, for the frame or two
        // before its texture is registered (`sync`), which is what takes it down.
        self.stage_preview = self.thumbs.get(&path).map(|t| (path.clone(), t.clone()));
        // Made ready ahead: nothing to decode, nothing to wait on.
        if let Some((_, Prefetch::Ready(orientation))) = self
            .prefetch
            .take_if(|(p, state)| *p == path && matches!(state, Prefetch::Ready(_)))
        {
            if self.engine.has_prepared() {
                self.loading = None;
                self.open_with(gpu, path, orientation, |engine| {
                    engine.install_prepared(gpu.device);
                    Ok(())
                });
                return;
            }
        }
        // Still on its way: opened the ordinary way instead.
        if self.prefetch.as_ref().is_some_and(|(p, _)| *p == path) {
            self.prefetch = None;
            self.engine.drop_prepared();
        }
        self.loading = Some((path.clone(), Instant::now()));
        self.loader.open(path, self.open_generation);
    }

    /// Point every control at `path`: its sidecar's stack, or defaults.
    pub(crate) fn begin_editing(&mut self, path: &Path) {
        // Marks not on disk yet are only in memory: those stand over what the file says.
        let written = self.await_metadata_writes(Some(path));
        self.opened_early = (!written).then(|| path.to_path_buf());
        let marks_in_memory = (!written)
            .then(|| self.shelf.get(path).map(|it| it.metadata.clone()))
            .flatten();
        self.error = None;
        self.pending_leave = None;
        // What a group's switch turned off, it turned off in the photo before.
        self.bypassed.clear();
        // A mask belongs to the photo it was drawn on.
        self.selected_mask = None;
        self.mask_drag = None;
        self.painting = None;
        self.selected_spot = None;
        self.spot_drag = None;
        self.pending_spot = None;
        self.cutout_studio.reset_cache();
        self.sidecar_locked = false;
        self.decode_failed = false;
        let (saved, metadata, snapshots, saved_history) =
            match photo_engine::load_sidecar_full(path) {
                Ok(Some(data)) => {
                    if data.is_from_newer_version() {
                        self.sidecar_locked = true;
                        self.error = Some(format!(
                            "{}: its sidecar is from a newer Duckfoot. Shown as saved; edits \
                         here will not be written over it.",
                            file_name(path)
                        ));
                    }
                    let snapshots = data
                        .snapshots
                        .into_iter()
                        .map(|s| (s.name, s.stack))
                        .collect();
                    (data.stack, data.metadata, snapshots, data.history)
                }
                // No sidecar yet: the marks another application left, as the shelf shows
                // them, so the first save keeps them.
                Ok(None) => (
                    None,
                    photo_engine::xmp::seed_metadata(&photo_engine::copies::source_file(path))
                        .unwrap_or_default(),
                    Vec::new(),
                    Vec::new(),
                ),
                Err(e) => {
                    // Holding edits this build cannot read is not the same as holding none:
                    // show it, and never write over it.
                    self.sidecar_locked = true;
                    self.error = Some(format!(
                        "{}: {e:#}. Its edits were not loaded, and the file is left untouched.",
                        file_name(path)
                    ));
                    (
                        None,
                        photo_engine::AssetMetadata::default(),
                        Vec::new(),
                        Vec::new(),
                    )
                }
            };

        let metadata = marks_in_memory.unwrap_or(metadata);
        if let Some(item) = self.shelf.get_mut(path) {
            if item.pending {
                item.take(ShelfFacts::read(path));
                self.shelf_pending.remove(path);
            }
            item.metadata = metadata;
            item.is_edited = false;
        } else {
            self.request_thumbnail(path);
            let mut item = ShelfItem::new(path.to_path_buf());
            item.metadata = metadata;
            self.shelf.push(item);
            self.bump_shelf_epoch();
        }
        // Stepping through a selection built for a batch keeps it.
        let keep_selection =
            self.selection.selected.len() > 1 && self.selection.selected.contains(path);
        if !keep_selection {
            self.selection.select_single(path.to_path_buf());
        }

        self.baseline = PhotoStack::for_path(path);
        self.orientation_pending = true;
        self.stack = saved.clone().unwrap_or_else(|| self.baseline.clone());
        self.saved_stack = saved;
        self.autosave_seen = self.stack.clone();
        self.autosave_due = None;
        // The history of the photo being left is parked, and this photo's taken back if
        // it was edited earlier in the session: undo belongs to a photo, not to the app.
        let history = self
            .parked_histories
            .iter()
            .position(|(p, _)| p == path)
            .map(|i| self.parked_histories.remove(i).1)
            // Else what the sidecar kept, so undo reaches back past a relaunch.
            .unwrap_or_else(|| {
                let truncated = saved_history.len() >= photo_engine::sidecar::HISTORY_STEPS;
                History::from_past(saved_history, truncated)
            });
        let left = std::mem::replace(&mut self.history, history);
        if let Some(previous) = self.loaded_path.take() {
            self.previous_photo = Some(previous.clone());
            if !left.past.is_empty() || !left.future.is_empty() {
                self.parked_histories.push((previous, left));
                if self.parked_histories.len() > HISTORY_KEPT {
                    self.parked_histories.remove(0);
                }
            }
        }
        self.snapshots = snapshots;
        self.loaded_path = Some(path.to_path_buf());
        self.view = View::default();
        self.cropping = false;
        self.crop_drag = None;
        self.needs_render = true;
        // An edit saved before the current colour math is drawn as it was; say so, and
        // offer the update rather than making it.
        if self.stack.rendering != photo_engine::params::Rendering::V2 {
            self.set_status_undoable(
                "This edit uses the older colour math (highlights, very bright colours)",
                NoticeAction::UpdateRendering,
            );
        }
    }

    /// Draw the open edit with the current colour math (`params::Rendering::V2`): one
    /// undo step, so it can be taken back.
    pub(crate) fn update_rendering(&mut self) {
        if !self.can_edit() || self.stack.rendering == photo_engine::params::Rendering::V2 {
            return;
        }
        self.history.checkpoint(&self.stack);
        self.stack.rendering = photo_engine::params::Rendering::V2;
        self.needs_render = true;
        self.set_status("Updated to the current colour math (undo to go back)");
    }

    /// The camera's orientation for the open photo is now known. It is what "no edits"
    /// means for it, so the baseline takes it — and so does a stack that is still the
    /// baseline, along with its undo history. A saved stack already carries its own.
    pub(crate) fn apply_orientation(&mut self, orientation: Geometry) {
        self.orientation_pending = false;
        let guessed = self.baseline.geometry;
        if guessed == orientation {
            return;
        }
        self.baseline.geometry = orientation;
        if self.saved_stack.is_none() {
            if self.stack.geometry == guessed {
                self.stack.geometry = orientation;
                self.needs_render = true;
            }
            if self.autosave_seen.geometry == guessed {
                self.autosave_seen.geometry = orientation;
            }
            self.history.rebase_geometry(guessed, orientation);
        }
    }

    /// The open photo, once its pixels are on the GPU. While a newly chosen photo decodes
    /// the engine still holds the last one, which must not be drawn, measured or exported
    /// as if it were the photo the controls now describe.
    pub(crate) fn ready_image(&self) -> Option<&photo_engine::LoadedImage> {
        if self.engine_path.is_some() && self.engine_path == self.loaded_path {
            self.engine.image()
        } else {
            None
        }
    }

    /// The photo's pixels are on the GPU and match the controls.
    pub fn is_photo_ready(&self) -> bool {
        self.ready_image().is_some()
    }

    /// The open photo's own texture is what the stage draws, not a stand-in.
    pub(crate) fn photo_on_stage(&self) -> bool {
        self.texture_id.is_some() && self.ready_image().is_some()
    }

    /// Collect whatever the workers have finished.
    pub(crate) fn poll_loader(&mut self, ctx: &egui::Context, gpu: &Gpu) {
        while let Ok(done) = self.loader.done.try_recv() {
            match done {
                loader::Done::Opened {
                    path,
                    generation,
                    result,
                    decode_ms,
                } if generation == self.open_generation => {
                    // The stand-in stays until the photo's own texture is on the stage
                    // (`sync`): the decode is only the CPU's half of opening it.
                    self.loading = None;
                    match result {
                        Ok(source) => {
                            self.decode_ms = decode_ms;
                            self.finish_open(gpu, path, source);
                        }
                        // DESIGN.md: failures surface in the UI, with the filename.
                        Err(e) => {
                            self.stage_preview = None;
                            self.error = Some(e);
                            self.edit_when_opened = false;
                            if self.loaded_path.as_ref() == Some(&path) {
                                self.decode_failed = true;
                            }
                        }
                    }
                }
                // Superseded by a newer request while it was decoding.
                loader::Done::Opened { .. } => {}
                loader::Done::Prefetched { path, result } => {
                    // Unless the photo expected next has changed since it was asked for.
                    if matches!(&self.prefetch, Some((p, Prefetch::Decoding)) if *p == path) {
                        let prepared = result.and_then(|uploaded| {
                            let orientation = uploaded.orientation;
                            self.engine
                                .prepare(gpu.device, gpu.queue, *uploaded)
                                .map(|()| orientation)
                                .map_err(|e| format!("{e:#}"))
                        });
                        let state = match prepared {
                            Ok(orientation) => Prefetch::Ready(orientation),
                            Err(e) => {
                                log::info!("not prepared ahead: {e}");
                                Prefetch::Failed
                            }
                        };
                        self.prefetch = Some((path, state));
                    }
                }
                loader::Done::Preview {
                    path,
                    generation,
                    image,
                    orientation,
                } => {
                    // Until the photo itself is on the stage, which can be well after its
                    // decode: the GPU still has to demosaic it.
                    let current = self.loaded_path.as_ref() == Some(&path)
                        && !self.decode_failed
                        && !self.photo_on_stage();
                    if generation == self.open_generation && current {
                        if self.orientation_pending {
                            self.apply_orientation(orientation);
                        }
                        let texture =
                            ctx.load_texture("stage preview", image, egui::TextureOptions::LINEAR);
                        self.stage_preview = Some((path, texture));
                    }
                }
                loader::Done::Shelf(facts) => {
                    if self.shelf_pending.remove(&facts.path) {
                        if let Some(item) = self.shelf.get_mut(&facts.path).filter(|it| it.pending)
                        {
                            item.take(facts);
                        }
                    }
                }
                loader::Done::Scanned {
                    folder,
                    purpose,
                    found,
                    cancelled,
                    epoch,
                } => {
                    let cancelled =
                        cancelled || epoch.is_some_and(|e| e != self.loader.scan_epoch());
                    if purpose != loader::ScanFor::Watch {
                        self.reads = self.reads.saturating_sub(1);
                        if self.reads == 0 {
                            self.reading = None;
                        }
                    }
                    if cancelled {
                        self.scans_pending = self.scans_pending.saturating_sub(1);
                    } else {
                        self.take_scan_result(gpu, folder, purpose, found);
                    }
                }
                loader::Done::Library {
                    entries,
                    deleted,
                    failed,
                } => self.take_library(entries, deleted, failed),
                loader::Done::Metadata {
                    path,
                    result,
                    xmp_error,
                } => self.metadata_written(path, result, xmp_error),
                loader::Done::Pasted { path, result } => self.pasted(path, result),
                loader::Done::Unpasted { path, result } => self.unpasted(path, result),
                loader::Done::Fenced => {}
                loader::Done::Thumbnail { path, image, info } => {
                    self.thumbs_pending.remove(&path);
                    if let Some(item) = self.shelf.get_mut(&path) {
                        item.info = info.map(|i| *i);
                    }
                    if let Some(image) = image {
                        let name = format!("thumb:{}", path.display());
                        let texture = ctx.load_texture(name, image, egui::TextureOptions::LINEAR);
                        // The open photo's stand-in, if it was chosen before its thumbnail
                        // came and nothing sharper has.
                        if self.stage_preview.is_none()
                            && self.loaded_path.as_ref() == Some(&path)
                            && !self.decode_failed
                            && !self.photo_on_stage()
                        {
                            self.stage_preview = Some((path.clone(), texture.clone()));
                        }
                        self.thumb_used.insert(path.clone(), self.frame_no);
                        self.thumbs.insert(path, texture);
                        let cap = self.thumb_cap();
                        self.evict_thumbs(cap);
                    }
                }
            }
        }
    }

    pub(crate) fn finish_open(
        &mut self,
        gpu: &Gpu,
        path: PathBuf,
        uploaded: Box<photo_engine::UploadedImage>,
    ) {
        let orientation = uploaded.orientation;
        // The pixels are already on the GPU (the loader uploaded them); what is left here
        // is recording the demosaic.
        log::info!("{}: uploaded, recording its demosaic", path.display());
        self.open_with(gpu, path, orientation, |engine| {
            engine.load_uploaded(gpu.device, gpu.queue, *uploaded)
        });
    }

    /// Put `path` on the stage, its pixels given to the engine by `install`.
    fn open_with(
        &mut self,
        gpu: &Gpu,
        path: PathBuf,
        orientation: photo_engine::Geometry,
        install: impl FnOnce(&mut Engine) -> anyhow::Result<()>,
    ) {
        if self.loaded_path.as_ref() != Some(&path) {
            // The user has moved on; the generation check makes this rare, not impossible.
            return;
        }
        self.release_texture(gpu);
        self.engine_path = None;
        let load_res = install(&mut self.engine);

        if let Err(e) = load_res {
            // DESIGN.md: failures surface in the UI, with the filename.
            self.error = Some(format!("{}: {e:#}", path.display()));
            self.edit_when_opened = false;
            self.decode_failed = true;
            return;
        }
        self.engine_path = Some(path.clone());
        if let Some(image) = self.engine.image().filter(|i| i.proxy_factor() > 1) {
            let k = image.proxy_factor();
            self.set_status(format!(
                "{} is larger than this GPU can hold: it is edited and exported at 1/{k} \
                 size ({} × {}).",
                file_name(&path),
                image.sensor_width,
                image.sensor_height
            ));
        }
        self.apply_orientation(orientation);
        if std::mem::take(&mut self.edit_when_opened) {
            // The grid of tools, to choose from.
            self.compact_tab = Some(compact::Tab::Edit);
            self.compact_controls_open = false;
        }
        // Not over a notice with a button (the older colour math's "update"): it was put up
        // when the photo was chosen, and this one only says what that already implies.
        let offering = self
            .live_notice()
            .is_some_and(|(_, action, _)| action.is_some());
        if self.saved_stack.is_some() && !offering {
            self.set_status(format!("Loaded sidecar for {}", file_name(&path)));
        }
        self.view = View::default();
        self.needs_render = true;
    }

    pub(crate) fn release_texture(&mut self, _gpu: &Gpu) {
        // Freed at the start of the next frame: a step taken after the stage was drawn
        // would otherwise leave this frame painting a texture that is gone.
        if let Some(id) = self.texture_id.take() {
            self.retired_textures.push(id);
        }
        self.texture_filter = None;
        self.engine.unload();
    }

    /// Write the open photo's snapshots into its sidecar, leaving the rest of it alone.
    pub(crate) fn save_snapshots(&mut self) {
        let Some(path) = self.loaded_path.clone() else {
            return;
        };
        if self.sidecar_locked || self.decode_failed {
            return;
        }
        let snapshots: Vec<photo_engine::Snapshot> = self
            .snapshots
            .iter()
            .map(|(name, stack)| photo_engine::Snapshot {
                name: name.clone(),
                stack: stack.clone(),
            })
            .collect();
        match photo_engine::update_sidecar(&path, |data| data.snapshots = snapshots.clone()) {
            Ok(_) => {
                if let Some(item) = self.shelf.get_mut(&path) {
                    item.has_sidecar = true;
                }
            }
            Err(e) => {
                self.error = Some(format!(
                    "Could not save snapshots for {}: {e:#}",
                    file_name(&path)
                ));
            }
        }
    }

    /// Save the open photo's current stack as a named snapshot, in its sidecar.
    pub fn take_snapshot(&mut self, name: &str) {
        if self.ready_image().is_none() {
            return;
        }
        let name = if name.trim().is_empty() {
            format!("snapshot {}", self.snapshots.len() + 1)
        } else {
            name.trim().to_string()
        };
        self.snapshots.push((name, self.stack.clone()));
        self.save_snapshots();
    }

    /// Snapshot `i`'s stack, as one undo step.
    pub fn recall_snapshot(&mut self, i: usize) {
        let Some((_, stack)) = self.snapshots.get(i) else {
            return;
        };
        if *stack == self.stack {
            return;
        }
        let stack = stack.clone();
        self.history.checkpoint(&self.stack);
        self.stack = stack;
        self.needs_render = true;
    }

    /// Delete snapshot `i`; the notice's Undo puts it back.
    pub fn delete_snapshot(&mut self, i: usize) {
        let (Some(path), true) = (self.loaded_path.clone(), i < self.snapshots.len()) else {
            return;
        };
        let snapshot = self.snapshots.remove(i);
        self.save_snapshots();
        let msg = format!("Deleted snapshot \u{201c}{}\u{201d}", snapshot.0);
        self.deleted_snapshot = Some((path, i, snapshot));
        self.set_status_undoable(msg, NoticeAction::DeleteSnapshot);
    }

    pub fn undo_delete_snapshot(&mut self) {
        let Some((path, i, snapshot)) = self.deleted_snapshot.take() else {
            return;
        };
        if self.loaded_path.as_ref() != Some(&path) {
            // Another photo is open now: put it back in the file it came from.
            let written = photo_engine::update_sidecar(&path, |data| {
                let at = i.min(data.snapshots.len());
                data.snapshots.insert(
                    at,
                    photo_engine::Snapshot {
                        name: snapshot.0.clone(),
                        stack: snapshot.1.clone(),
                    },
                );
            });
            if let Err(e) = written {
                self.error = Some(format!(
                    "Could not put the snapshot back in {}: {e:#}",
                    file_name(&path)
                ));
                // Still there to try again.
                self.deleted_snapshot = Some((path, i, snapshot));
            }
            return;
        }
        let at = i.min(self.snapshots.len());
        self.snapshots.insert(at, snapshot);
        self.save_snapshots();
    }

    /// Undo or redo to step `k` of the open photo's history.
    pub fn jump_history(&mut self, k: usize) {
        if self.history.jump_to(&mut self.stack, k) {
            self.needs_render = true;
        }
    }

    /// A file or folder dropped on the window. The shell sends one call per file, so they
    /// are collected here and shelved together on the next frame, instead of each
    /// superseding the one before and only the last surviving.
    pub fn drop_file(&mut self, path: PathBuf) {
        self.pending_drops.push(path);
    }

    /// Photos and folders given on the command line, or by a file manager: opened as if
    /// dropped on the window. Their paths may be relative to wherever that was run.
    pub fn open_from_outside(&mut self, paths: Vec<PathBuf>) {
        self.pending_drops.extend(
            paths
                .into_iter()
                .map(|p| std::path::absolute(&p).unwrap_or(p)),
        );
    }

    pub(crate) fn take_drops(&mut self, gpu: &Gpu) {
        if self.pending_drops.is_empty() {
            return;
        }
        let mut photos = Vec::new();
        let mut folders = 0;
        for path in std::mem::take(&mut self.pending_drops) {
            if path.is_dir() {
                // Read on the loader's thread, four folders deep.
                folders += 1;
                self.scans_pending += 1;
                self.reading = Some(file_name(&path));
                self.reads += 1;
                self.loader.file_job(loader::FileJob::Scan {
                    folder: path,
                    purpose: loader::ScanFor::Drop,
                    depth: 4,
                    epoch: Some(self.loader.scan_epoch()),
                });
            } else if photo_engine::is_supported_path(&path) {
                photos.push(path);
            }
        }
        let Some(first) = photos.first().cloned() else {
            if folders == 0 {
                self.set_status("Nothing there that Duckfoot can open");
            }
            return;
        };
        let count = photos.len();
        self.add_to_shelf(gpu, photos);
        self.open_path(gpu, first);
        if count > 1 {
            self.set_status(format!("Added {count} photos to the shelf"));
        }
    }

    /// Empty the shelf completely. Flushes the open photo if dirty, clears thumbnails
    /// and selections, and registers an undoable action to restore all items with Ctrl+Z.
    pub fn clear_shelf(&mut self) {
        if self.shelf.is_empty() {
            return;
        }
        if !self.may_leave(Leave::ClearShelf) {
            return;
        }
        let count = self.shelf.len();
        let removed = self.take_off_shelf(|_| true);
        self.close_photo();
        self.removed_from_shelf = removed;
        self.set_status_undoable(
            format!("Cleared shelf ({count} stills removed)"),
            NoticeAction::Remove,
        );
    }

    /// Take photos off the shelf. Nothing on disk changes; the notice's Undo puts them
    /// back where they were.
    pub fn remove_from_shelf(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let open_removed = self.loaded_path.as_ref().is_some_and(|p| paths.contains(p));
        // The open photo's place goes to the next one shown that stays, or else the one
        // before it.
        let successor = if open_removed {
            if !self.may_leave(Leave::Remove(paths.to_vec())) {
                return;
            }
            let order = self.displayed_indices();
            let open = order
                .iter()
                .position(|&i| Some(&self.shelf[i].path) == self.loaded_path.as_ref());
            let stays = |&&i: &&usize| !paths.contains(&self.shelf[i].path);
            open.and_then(|at| {
                order[at..]
                    .iter()
                    .find(stays)
                    .or_else(|| order[..at].iter().rev().find(stays))
            })
            .map(|&i| self.shelf[i].path.clone())
        } else {
            None
        };
        let removed = self.take_off_shelf(|p| paths.contains(p));
        if open_removed {
            self.close_photo();
            self.pending_open = successor;
        }
        let n = removed.len();
        self.removed_from_shelf = removed;
        self.set_status_undoable(
            if n == 1 {
                "Removed 1 photo from the shelf".to_string()
            } else {
                format!("Removed {n} photos from the shelf")
            },
            NoticeAction::Remove,
        );
    }

    /// Leave the stage empty: nothing being edited, nothing decoding. The pixels are let go
    /// on the next frame, which has the `Gpu` to free them with.
    fn close_photo(&mut self) {
        self.cancel_crop();
        self.prefetch = None;
        self.engine.drop_prepared();
        self.loaded_path = None;
        self.engine_path = None;
        self.loading = None;
        self.stage_preview = None;
        // A decode still running for it lands on nothing.
        self.open_generation += 1;
        self.error = None;
        self.decode_failed = false;
        self.edit_when_opened = false;
    }

    /// The shelf's items `gone` picks, taken off it with their thumbnails, each with the
    /// index it stood at.
    fn take_off_shelf(&mut self, gone: impl Fn(&PathBuf) -> bool) -> Vec<(usize, ShelfItem)> {
        let removed = self.shelf.take_where(|it| gone(&it.path));
        for (_, item) in &removed {
            self.selection.selected.remove(&item.path);
            // The texture goes with its handle.
            self.thumbs.remove(&item.path);
            self.thumbs_requested.remove(&item.path);
            self.thumbs_pending.remove(&item.path);
            self.thumb_used.remove(&item.path);
        }
        if !removed.is_empty() {
            self.bump_shelf_epoch();
        }
        removed
    }

    /// The phone's Library screen: open it and read the library off this thread.
    pub fn open_storage(&mut self) {
        let Some(dir) = self.platform.library_dir() else {
            return;
        };
        self.storage = Some(crate::dam::storage::StorageView::default());
        self.loader.file_job(loader::FileJob::Library {
            dir,
            delete: Vec::new(),
        });
    }

    /// Whether `path` (or the photo it is a copy of) is one of the library's copies.
    pub(crate) fn is_library_copy(&self, path: &Path) -> bool {
        self.platform
            .library_dir()
            .is_some_and(|dir| crate::dam::storage::is_in(&dir, path))
    }

    /// One photo at a time: `photo` has been exported with `stack`, so its library copy has
    /// done its job. It is marked to go once it is no longer open (see
    /// [`Self::sweep_exported_copies`]): a phone's photo editor is not where its photos are
    /// kept. Not if it has been edited since the export began: what the export does not
    /// show would be lost with the copy.
    pub(crate) fn exported_copy(&mut self, photo: &Path, stack: &PhotoStack) {
        if !self.single_photo() || !self.is_library_copy(photo) {
            return;
        }
        let as_exported = if self.loaded_path.as_deref() == Some(photo) {
            self.committed_stack() == *stack
        } else {
            match photo_engine::load_sidecar(photo) {
                Ok(saved) => saved.is_none_or(|s| s == *stack),
                Err(_) => false,
            }
        };
        if !as_exported {
            return;
        }
        let source = photo_engine::copies::source_file(photo).into_owned();
        self.exported_stack = Some((source.clone(), stack.clone()));
        if !self.settings.exported_copies.contains(&source) {
            self.settings.exported_copies.push(source);
            self.save_settings();
        }
    }

    /// The open photo has been changed on disk: if it was exported, and this is not what
    /// was exported, its copy is no longer spare.
    fn keep_if_changed_since_export(&mut self, photo: &Path, stack: &PhotoStack) {
        if self.settings.exported_copies.is_empty() {
            return;
        }
        let source = photo_engine::copies::source_file(photo);
        let as_exported = self
            .exported_stack
            .as_ref()
            .is_some_and(|(p, s)| *p == *source && s == stack);
        if !as_exported && self.settings.exported_copies.iter().any(|p| *p == *source) {
            self.settings.exported_copies.retain(|p| *p != *source);
            self.save_settings();
        }
    }

    /// Delete the exported library copies that are no longer open, sidecars and all, off
    /// the UI thread and without a word: nothing the user sees refers to them.
    pub(crate) fn sweep_exported_copies(&mut self) {
        let Some(dir) = self.platform.library_dir() else {
            return;
        };
        if !self.single_photo() || self.settings.exported_copies.is_empty() {
            return;
        }
        let open = self
            .loaded_path
            .as_deref()
            .map(|p| photo_engine::copies::source_file(p).into_owned());
        let (keep, delete): (Vec<PathBuf>, Vec<PathBuf>) =
            std::mem::take(&mut self.settings.exported_copies)
                .into_iter()
                .partition(|p| Some(p) == open.as_ref() || !p.starts_with(&dir));
        // One outside the library is never deleted, nor kept on the list.
        self.settings.exported_copies = keep.into_iter().filter(|p| p.starts_with(&dir)).collect();
        self.save_settings();
        if delete.is_empty() {
            return;
        }
        self.quiet_library_delete = true;
        self.loader
            .file_job(loader::FileJob::Library { dir, delete });
    }

    /// Deletes these photos of the library, with their sidecars and virtual copies, and
    /// takes them off the shelf. There is no undo, so the buttons that ask for it ask
    /// twice. The open photo is kept: its edits would be written back beside it.
    pub fn delete_copies(&mut self, photos: &[PathBuf]) {
        let Some(dir) = self.platform.library_dir() else {
            return;
        };
        let open = self
            .loaded_path
            .as_deref()
            .map(|p| photo_engine::copies::source_file(p).into_owned());
        let delete: Vec<PathBuf> = photos
            .iter()
            .filter(|p| p.starts_with(&dir) && Some(*p) != open.as_ref())
            .cloned()
            .collect();
        if delete.len() < photos.len() && open.is_some() {
            self.set_status("The open photo is kept: open another to delete it");
        }
        if delete.is_empty() {
            return;
        }
        self.take_off_shelf(|p| {
            delete
                .iter()
                .any(|d| *photo_engine::copies::source_file(p) == **d)
        });
        // What Undo would put back no longer exists.
        self.removed_from_shelf.retain(|(_, it)| {
            !delete
                .iter()
                .any(|d| *photo_engine::copies::source_file(&it.path) == **d)
        });
        let view = self.storage.get_or_insert_with(Default::default);
        view.entries = None;
        view.selected.clear();
        view.confirming = None;
        self.loader
            .file_job(loader::FileJob::Library { dir, delete });
    }

    fn take_library(
        &mut self,
        entries: Vec<crate::dam::storage::LibraryEntry>,
        deleted: usize,
        failed: Vec<String>,
    ) {
        let quiet = std::mem::take(&mut self.quiet_library_delete);
        if let Some(first) = failed.first() {
            log::warn!("could not delete from the library: {failed:?}");
            if !quiet {
                self.set_status(format!("Could not delete {first}"));
            }
        } else if deleted > 0 && !quiet {
            self.set_status(if deleted == 1 {
                "Deleted 1 copy from the library".to_string()
            } else {
                format!("Deleted {deleted} copies from the library")
            });
        }
        if let Some(view) = &mut self.storage {
            view.selected
                .retain(|p| entries.iter().any(|e| &e.path == p));
            view.entries = Some(entries);
        }
    }

    pub fn undo_remove_from_shelf(&mut self) {
        let removed = std::mem::take(&mut self.removed_from_shelf);
        let n = removed.len();
        self.shelf.put_back(removed);
        self.bump_shelf_epoch();
        self.set_status(format!("Put {n} back on the shelf"));
    }

    /// Invalidate shelf caches when items are added, removed, or modified.
    pub fn bump_shelf_epoch(&mut self) {
        self.shelf_epoch = self.shelf_epoch.wrapping_add(1);
    }
}
