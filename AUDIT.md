# Duckfoot audit

Audited at commit `20b8c64` (`v1.0.0` tag), 2026-12-27/28. Every finding was then worked through on 2026-12-28. **Section 0 is the state now**; the rest is the original audit, kept as it was written, line numbers included.

## 0. After the fixes: SOLID WITH GAPS

The ways to lose photos, edits or keywords that this audit found are closed, each with a test that repeats it. A damaged file can no longer lock anyone out. It is not BULLETPROOF, because there is still nothing to download until a release is published, and nothing here has been tried on a real phone, a real GPU, Windows or a Mac.

| ID | State | What changed, and how it was checked |
|---|---|---|
| C1 | **Fixed in code; the release is still to be published** | "No such tag" is no longer read as a commit, any other error stops the run, and a version must look like `v1.2.3`. The step was acted out with a stand-in for `gh`, not run on GitHub |
| C2, H7, M8 | Fixed, tested | A name already in use is never offered; writing onto the photo itself is refused by any path, in a batch too; what is exported is fixed when the dialog opens; one export at a time |
| C3, H14 | Fixed, tested in phone mode on the desktop | A phone's copy is deleted only if its edits are exactly the ones exported |
| C4, M11 | Fixed, tested | Marks from `.xmp` are read on opening and exported. A mark changed here changes only that mark in the `.xmp` |
| C5 | Fixed, tested | A photo whose edits cannot be saved stays open and says why, with a button to leave anyway |
| H1 | Fixed, tested, fuzzed | RAW files, their metadata and previews are sized before anything is allocated. After a crash the shelf is listed but nothing is opened. **Fuzzing the fix found one more such file (229 bytes, 4 GB); that is fixed too, and is now a seed** |
| H2 | Fixed in the workflow | A failed fuzz run opens an issue. GitHub's private vulnerability reporting is still off: the setting could not be changed from here (HTTP 403) |
| H3 | Fixed, tested | Copy and paste keys reach the app before egui-winit takes them |
| H4 | Fixed, tested | The photo given is the one opened |
| H5, H6 | Fixed, tested | Edits kept elsewhere carry the photo's size and a hash of its first 64 KB; the newest edits win |
| H8, M3 | Fixed, tested | Paste to all and its undo run off the UI thread, and undo leaves ratings and later edits alone |
| H9 | Fixed, tested | Photos that could not be exported are named, with the reason |
| H10, M9, M10 | Fixed, tested | One undo step per drag; the curve's switch covers its colour channels; turning while cropping keeps the crop undo returns to |
| H11, H12 | Fixed, tested | Stepping goes on from a hidden photo's place; marks touch only photos that are shown |
| H13 | Fixed, **not tried on a phone** | The missing `configChanges` were added |
| M1, M2 | Fixed, tested | The question on quitting is drawn in the window, and asks about running exports too |
| M4, M5 | Fixed, tested | Shortcuts work after Tab; modifiers are read from each key press |
| M6 | Fixed, tested | An export says what it went without: look, watermark or noise reduction |
| M7 | Fixed, tested | Edge shift and feather grow with the photo, and cost the same at any size |
| M12, M13, M14 | Fixed, type-checked for Android, **not run on a phone** | Presets and formats Android won't take as pictures go to Download/Duckfoot; an unused empty file is removed; the start-up message waits for OK |
| M15 | Fixed | No known vulnerability left (`cargo audit`). Six "unmaintained" notices have no replacement and were already accepted in `deny.toml`; `owned_ttf_parser` stays on a yanked version because the newer ones do not compile with `ab_glyph` |
| M16 | Fixed, tested | Each preset has a file of its own; an imported one never replaces yours |
| M17 | Fixed, tested | A second window starts empty and leaves the first one's session alone |
| L1–L9, L11 | Fixed | L3: Paste was already disabled with no photo open, but looked much like a live button; outlines now differ |
| L10 | Fixed | Docs corrected. STATUS.md no longer claims hands-on Windows, macOS and phone tests that nothing records. The GitHub description still mentions audio and video: that setting could not be changed from here either |

Also fixed on the way: a folder read cancelled just as it finished could still add its photos.

**Checks after the fixes:** 499 tests pass, none fail, 3 are ignored (helpers run by hand); 232 pass in the engine with HEIC on. That includes 71 GPU tests on a software GPU. Formatting and lints are clean, and the Android code type-checks. The RAW fuzzer ran 864,000 inputs in 20 minutes without a crash, hang or runaway allocation; after the last change to those checks, another 90,000 in four minutes did the same. The weekly run also failed on the photo and embedded-preview readers, for slowness: a 1 KB JPEG claiming 245 MP kept a processor busy for 30 seconds in the fuzzing build. A JPEG that nearly empty is now refused at once, and 282,000 inputs to those two readers found nothing more. The release build was then driven on Linux: hostile files opened, killed and relaunched; copy and paste keys; a photo given on the command line; closing with edits that cannot be saved; a second window.

**A second reader went over the fixes** and found six new faults in them, all fixed since: real iPhone, Leica and Ricoh DNGs could have been refused as damaged; a paste to all could be lost on a photo opened before its turn; lifting a rejection dropped the stars from another app's `.xmp`; every DNG was decoded twice; edits an earlier version kept for read-only folders were no longer found; and an old failed export could keep the window open.

**Still open**
- **Publish a release.** Run the *build* workflow with `v1.0.0` or later, try the files, and delete the old draft called `1`.
- **Two GitHub settings:** turn on *Private vulnerability reporting* (Settings → Security), which SECURITY.md already tells people to use, and correct the description.
- **Try it on a real phone:** change the font size with a photo open (H13), export a preset and a JPEG XL (M12), cancel an export and look in the gallery (M13).
- **Open a real CR3.** The new size checks were tested on made-up CR3 boxes, because no real file was available here. The same goes for iPhone ProRAW and any camera you care about.
- Native file dialogs on Windows and macOS, screen readers, signed builds, and undo for ratings and flags, as in sections 6 and 8.

### Scorecard now

| Area | Was | Now | Why |
|---|---|---|---|
| Logic | 5 | 8 | Every bug found is fixed and has a test |
| Security | 6 | 8 | File sizes are checked first, fuzz failures open an issue, no known vulnerable dependency |
| Data | 3 | 8 | The rules on which file to read, write and delete now protect the user's work |
| Reliability | 5 | 8 | A crash no longer repeats at the next launch |
| Fallbacks | 4 | 8 | Failures are named on screen instead of counted as success |
| Performance | 8 | 8 | Paste to all no longer freezes the window; still no real GPU tested |
| Observability | 4 | 7 | Fuzz failures are visible |
| UX and flow | 6 | 8 | The advertised keys work |
| Design | 8 | 8 | Contrast and overflow corrected |
| Code health | 8 | 8 | More tests; still two large files (`session.rs`, `engine.rs`) |
| Missing features | 6 | 7 | Safe start added; a published build is still missing |
| Value and sales | 4 | 5 | The README now shows the app; the download link stays empty until a release |

## 1. Original verdict: FRAGILE

The engine and the general code quality are well above average, and every automated check passes. But nobody can download the app, and there are four ordinary ways to lose photos, edits or keywords (C2–C5), all reproduced by running the code. One malformed file on the shelf also stops the app from starting until the user moves that file or edits a settings file by hand.

## 2. What this was taken to be

A free, MIT-licensed, offline RAW and photo editor for Linux, Windows, macOS and Android, written in Rust (wgpu + egui, about 68,600 lines). It is aimed at photographers who shoot RAW and at casual users on phones. It has no server, accounts, payments or network code.

**What it must never get wrong:** it must not damage originals, must not lose edits, and must not damage other apps' files.

Assumptions:
- The README is the promise to users, version 1.0.0 is meant to be public, and "download" is the first step of the core flow.
- "Data loss" is rated Critical when a normal user action causes it and nothing warns them.

**How findings are labelled**
- **CONFIRMED (run):** reproduced by running the code, either the real release binary under a virtual display or tests in a scratch copy.
- **CONFIRMED (traced):** the code path was read end to end, but not run.
- **SUSPECTED:** says what would confirm it.

## 3. Scorecard

| Area | Score | Why |
|---|---|---|
| Logic | 5 | Export, undo, navigation and copy/paste each have a real bug in a main flow |
| Security | 6 | No network and no secrets, with careful parsing; but tiny files abort the app, and six weeks of fuzz failures went unread |
| Data | 3 | Atomic writes are excellent; the rules about *which* file to read, write or delete lose work |
| Reliability | 5 | Panics are contained; memory aborts are not, and they repeat at every launch |
| Fallbacks | 4 | Several failures are reported as success or dropped |
| Performance | 8 | 33 MP decode in 50 ms; a 3,000-photo shelf stays smooth. No real GPU was tested |
| Observability | 4 | Good local logs; the project's own alarm (fuzzing) has been red for six weeks and the private report channel is off |
| UX and flow | 6 | Good first run and tour; the advertised copy/paste keys do nothing |
| Design | 8 | Consistent and polished on desktop and phone; small contrast and overflow faults |
| Code health | 8 | 0 clippy warnings, 468 tests pass, clear comments; a few tests miss what really happens |
| Missing features | 6 | Few gaps, but two are needed now |
| Value and sales | 4 | Clear pitch, dead download link, not one screenshot |

## 4. Findings

### Critical

**C1. There is nothing to download** · Value, Reliability · CONFIRMED (run) · Effort S
- **Evidence:** `releases/latest` returns 404. The only release is an unpublished draft tagged `1` from 2026-11-18. The tag `v1.0.0` exists but has no release and no build. The README's download links lead to an empty page.
- **Cause:** `.github/workflows/build.yml:634` runs `at=$(gh api … --jq .object.sha 2>/dev/null || true)`. On a 404, `gh` prints the JSON error to stdout, so `$at` is not empty and the script stops with "Tag 1 already exists on {"message":"Not Found"…". **Every manual release of a new version fails this way**, after all builds have passed. The version input is also not validated, which is how the tag became `1`.
- **Impact:** no one can use the product.
- **Fix:** use `if at=$(gh api … 2>/dev/null); then … fi`, or accept only a 40-character hex value. Reject versions that don't match `^v[0-9]+\.[0-9]+\.[0-9]+$`. Fix C2–C5 first, then release, and delete the draft `1`.

**C2. Export offers to overwrite the original photo** · Data · CONFIRMED (run) · Effort S
- **Evidence:** `export_flow.rs:84-104` suggests `{same name}.{ext}` in the photo's own folder. For `holiday.jpg` that is `holiday.jpg`. Nothing in the export path checks that source and target differ. In the test, answering the picker with that name replaced the original, with no error.
- **Impact:** the user presses Export, Save, Replace, and the original is gone. The saved edits then apply a second time on top of the exported file. The README and the welcome screen both say "Your original is never changed". This mainly hits the first export; afterwards the last export folder is remembered.
- **Fix:** suggest `{name}-edited.{ext}`. In `export_with` and in the batch queue, refuse any target that is the same file as the source (compare canonical paths, ignoring case on Windows and macOS).

**C3. Android: edits made after an export are deleted** · Data · CONFIRMED (run, phone mode on desktop) · Effort S
- **Evidence:** `session.rs:1513-1552`. An export marks the library copy for deletion, and later edits never clear that mark. In the test I exported, edited again (the new edit was on disk), then opened another photo: Duckfoot's copy of the photo and all its edits were deleted, with no message. The original in the gallery is not touched.
- **Impact:** "export, notice something, fix it, move on" loses the fix. It can also happen at the next launch. Neither PRIVACY.md nor the README mentions the deletion.
- **Fix:** remove the photo from `exported_copies` on any edit after the export. Only sweep when the saved edits match what was exported.

**C4. Lightroom/darktable ratings, labels and keywords are lost** · Data · CONFIRMED (run) · Effort S
- **Evidence:** the shelf reads marks from `.xmp`, but opening the photo replaces them with blanks (`session.rs:896-901`, the `Ok(None)` arm). One edit then saved rating 0, no label and no keywords. With "update .xmp sidecars" on, rating the photo 5 **removed the keywords and the label from Lightroom's own `.xmp` file**.
- **Impact:** with default settings, imported marks vanish from Duckfoot. With the option on, years of keywording in another app are erased one photo at a time.
- **Fix:** in the `Ok(None)` arm, start from `xmp::seed_metadata(source_file(path))`, as `ShelfFacts::read` already does. In `xmp::merge`, never clear a field that Duckfoot did not load.

**C5. If a save fails, moving to the next photo drops the edits silently** · Data, Fallbacks · CONFIRMED (run) · Effort M
- **Evidence:** `session.rs:833` (also `:551`, `:788`, `:1403`, `:1425`) ignores the result of `flush()`. `begin_editing` (`:867`) and `close_photo` (`:1470`) then clear the error. On a full disk I edited, then stepped on: no error was shown, no edits file existed, the edit was gone on return, and quitting asked nothing. The fallback folder doesn't help, because it covers only permission and read-only errors (`sidecar.rs:207`).
- **Impact:** a full disk or a dropped network share loses every edit in the session, one photo at a time.
- **Fix:** if `flush()` fails, stay on the photo and keep the error. Offer "discard and continue". The quit path already works this way.

### High

**H1. One bad file makes the app crash at every launch** · Reliability, Security · CONFIRMED (run) · Effort M
- **Evidence:** a 154-byte `.dng` found by the project's own fuzzer makes the RAW library ask for 6.4 GB. In the release binary, with a 9 GB memory cap, the app aborted, then **aborted again on both relaunches**, because `restore_session` (`lib.rs:1162`) reopens the last photo. Without a cap, the decoder grew to 12.5 GB and was killed on a 15 GB machine. A 2,150-byte JPEG claiming 65,500 × 65,500 also aborts the app: `decode_jpeg_scaled` (`preview.rs:172`) never calls `check_pixels`. `catch_unwind` cannot catch a failed allocation.
- **Impact:** a damaged card file or a hostile download locks the user out until they move the file or edit `settings.json`.
- **Fix:** (1) If the last run ended uncleanly, restore the shelf but do not open or decode anything until asked. (2) Call `check_pixels` in `decode_jpeg_scaled`. (3) Validate RAW dimensions and strip sizes against file size before calling rawler, or decode in a memory-limited child process on desktop. (4) Add both files as fuzz seeds.

**H2. The weekly fuzz job has failed six times in a row and nobody noticed** · Observability, Security · CONFIRMED (run) · Effort S
- **Evidence:** the fuzz workflow failed on Nov 22 and 29 and Dec 6, 13, 20 and 27; H1 comes from those logs. SECURITY.md presents the fuzzing as protection. It also tells people to use GitHub private reporting, which is **disabled** on the repository.
- **Fix:** have the workflow open an issue on failure. Turn on private vulnerability reporting (Settings → Security). Fix the reported inputs.

**H3. `Ctrl+C`, `Ctrl+V`, `Ctrl+Shift+V` and `Ctrl+Alt+V` do nothing** · Logic, UX · CONFIRMED (run) for C and V, traced for the others · Effort S
- **Evidence:** in the release binary, after `Ctrl+C` the Paste button stayed greyed out, and `Ctrl+V` changed nothing. `keys.rs:121,179-183,198` waits for a key press, but egui-winit turns these keys into `Event::Copy` and `Event::Paste` instead. The tests pass only because they inject an artificial key event.
- **Impact:** the main way to apply one edit to many photos is dead on the keyboard. The guide, shortcut sheet and tooltips all advertise it.
- **Fix:** catch these keys in the desktop shell before egui-winit when no text field has focus. Handling `Event::Paste` alone is not enough: it loses Shift/Alt and doesn't fire when the clipboard is empty. Test through egui-winit.

**H4. Opening a photo from the file manager or command line shows a different photo** · Logic · CONFIRMED (run) · Effort S
- **Evidence:** on second launch with `C.dng` as the argument, the app opened the previous session's `B.dng` and only shelved C. The shell calls `add_to_shelf` only (`duckfoot/src/lib.rs:532-535`).
- **Fix:** after shelving, call `open_path` on the first path, made absolute.

**H5. Edits on a card that has become read-only appear to be lost** · Data · CONFIRMED (run) · Effort S
- **Evidence:** I edited while the folder was writable, made it read-only, then edited again. The new edit went to the fallback folder, but reopening loaded the **old** one (`find_sidecar`, `sidecar.rs:223`, always prefers the file beside the photo). The changelog says these edits are kept.
- **Fix:** when both exist, use the newer one.

**H6. Edits from one card appear on another card's photos** · Data · CONFIRMED (run) · Effort M
- **Evidence:** fallback files are named only from the photo's path (`sidecar.rs:195`). After swapping in another card with the same path, a never-edited photo loaded with −3 EV from the first card. Camera file names repeat, so this is likely with write-protected cards.
- **Fix:** store the photo's size and modified time in the fallback file, and ignore it when they don't match.

**H7. The wrong photo can be exported** · Logic · CONFIRMED (run: the export was accepted with another photo open; traced: the job uses whichever photo is open) · Effort M
- **Evidence:** the Linux and Windows save picker doesn't block the main window (`platform.rs:226-245`), and the export uses whatever is open when it is answered (`export_flow.rs:36-55`). Open A, press Export, step to B, save: B is written under A's name.
- **Fix:** capture photo, edits and settings when the picker opens, and export that.

**H8. "Undo paste to all" also erases ratings and edits made since** · Data · CONFIRMED (run) · Effort M
- **Evidence:** `session.rs:500-519` restores whole old files, or deletes them. In the test, a 5-star rating given after the paste was deleted from disk.
- **Fix:** restore only the previous edits through `update_sidecar`, and skip photos edited since.

**H9. Batch export reports success for photos it exported unedited** · Fallbacks · CONFIRMED (run) · Effort S
- **Evidence:** with a damaged edits file, the batch reported `total: 1, success: 1, errors: []` and exported the photo without its edits (`batch/build.rs:48-51`). `make_virtual_copy` (`session.rs:554`) does the same.
- **Fix:** treat a read error as a failed photo, and list failed names and reasons on screen. Today only a brief count is shown.

**H10. Undo is broken for two tools** · Logic · CONFIRMED (traced) · Effort S
- **Mask range sliders** (`inspector/modules.rs:1620,1641`) add an undo step per frame. A few seconds of dragging can push all earlier history out of the 256-step limit. Fix: use `track!`.
- **Dragging colour on the photo** (`desktop/stage.rs:388`) saves the state *after* the drag, so the state before it can't be reached if Colour EQ was already on. Fix: save it at drag start.

**H11. Rejecting a photo then pressing → jumps to photo 1** · UX · CONFIRMED (run) · Effort S
- **Evidence:** with "hide rejects" on, I rejected photo 3 of 5 and pressed →: it opened photo 1 (`session.rs:731-746`). This is the core sorting workflow.
- **Fix:** find the next visible photo from the current one's position in the unfiltered order.

**H12. Marks also hit selected photos hidden by the filter** · Logic · CONFIRMED (traced) · Effort S
- **Evidence:** `select_all` only adds to the selection (`dam/selection.rs:86`), and marking uses the whole selection (`session.rs:224-259`). Select 100, filter to 10, `Ctrl+A`, `X`: all 100 are rejected. Marks have no undo.
- **Fix:** clear the selection first in `select_all`, and act only on visible photos.

**H13. Android may freeze when a system setting changes** · Reliability · SUSPECTED · Effort S
- **Evidence:** the manifest's `configChanges` lacks `fontScale`, `locale`, `layoutDirection`, `fontWeightAdjustment` and `colorMode`, so Android recreates the activity. The winit version in use doesn't handle that.
- **Would confirm:** change the font size on a phone with the app open.
- **Fix:** add those values.

**H14. Android "Open with" may lose a photo exported last session** · Data · CONFIRMED (traced) · Effort S
- **Evidence:** the importer reuses the existing library copy, which the start-up sweep (`lib.rs:1215`) then deletes.
- **Fix:** clear the mark on import (together with C3).

### Medium

| ID | Finding | Area | Status and evidence | Exact fix | Effort |
|---|---|---|---|---|---|
| M1 | Linux without `zenity`: when edits can't be saved, the "Quit anyway?" box never shows and counts as Stay, so the window can't be closed | Reliability | CONFIRMED (traced) `duckfoot/src/lib.rs:650,705` | Ask inside the app, not through a system dialog | M |
| M2 | Closing the window mid-export abandons the batch without a word | Fallbacks | CONFIRMED (traced); `shutdown` ignores the export queues | Ask, or finish first | S |
| M3 | "Paste to all" freezes the window: 1.9 s for 3,000 photos on a fast disk. It can also race with marks still being written | Performance | CONFIRMED (run) for the freeze, traced for the race; `session.rs:443` | Move it to the loader thread, after pending marks | M |
| M4 | After one press of `Tab`, almost every shortcut stops working | Accessibility | CONFIRMED (run): `Tab`, then `C` did not open crop; `keys.rs:64` | Use `text_edit_focused()` | S |
| M5 | A quick `Ctrl+S` inside one slow frame acts as plain `S` and turns on soft proofing. `Ctrl+1` could set a rating the same way | Logic | CONFIRMED (run, scripted keys); not seen at human speed | Read modifiers from each key event, not at frame end | M |
| M6 | A missing `.cube` look or a watermark that doesn't fit is left out of the export without a message | Fallbacks | CONFIRMED (traced) `engine.rs:2031`, `watermark.rs:156` | Report it as an export warning | S |
| M7 | Cutout edge settings use absolute pixels, so the saved file differs from the preview; "Save cutout" also inherits resize and watermark | Logic | CONFIRMED (traced) `rembg.rs:523,573`, `stage.rs:1132` | Scale by image size; use clean settings | M |
| M8 | "Save cutout" can start during another export, and the results are then credited to the wrong file | Logic | CONFIRMED (traced) `inspector/mod.rs:115` | Disable it while exporting | S |
| M9 | The Light section switch forgets what it turned off once a red, green or blue curve tab has been viewed | Logic | CONFIRMED (traced) `inspector/mod.rs:277`, `modules.rs` `is_on` | Switch both curve flags; don't enable on view | S |
| M10 | Rotating while cropping corrupts crop undo | Logic | CONFIRMED (traced) `stage.rs:450`, `view.rs:136` | Save the pre-crop state | S |
| M11 | Exports leave out ratings and keywords that exist only in `.xmp`, contrary to STATUS.md | Data | CONFIRMED (traced) `metadata.rs:113` | Seed as in C4 | S |
| M12 | Android preset export (maybe AVIF/JPEG XL too) tries 10,000 names on the UI thread, then fails | Logic | CONFIRMED (traced) for presets, SUSPECTED for formats; `duckfoot-android/src/lib.rs:322,421` | Write presets to app storage and share them; try on a phone | M |
| M13 | A cancelled or failed Android export leaves an empty image in the gallery | Data | CONFIRMED (traced) `:421-435` | Delete the claimed file on failure | S |
| M14 | The Android "could not start" message closes at once | Fallbacks | CONFIRMED (traced) `:83-101` | Wait for OK before returning | S |
| M15 | CI will fail on its next run: 3 new `serde_json` advisories and 1 `zbus` (Dec 2026). The `serde_json` ones aren't reachable here (the feature is off) | Security | CONFIRMED (run, `cargo audit`) | `cargo update -p serde_json -p zbus` | S |
| M16 | Presets named "B/W" and "B_W" share a file; the second replaces the first | Data | CONFIRMED (traced) `user_presets.rs:69` | Ask, or add a number | S |
| M17 | Two running copies overwrite each other's settings and edits | Data | CONFIRMED (traced) | Single-instance lock | M |

### Low

- **L1. Faint text** (`#767676`) has 4.16–4.36:1 contrast on panels; WCAG AA needs 4.5:1. Button outlines are 1.2–1.9:1. Raise faint text to about `#808080`. (Calculated)
- **L2. The empty screen speaks only to RAW users:** "Open a RAW to see its pipeline", and a format list without JPEG or HEIC. At phone width the list spills out of its box. (Seen on screen)
- **L3. Paste looks enabled with no photo open.** (Seen on screen)
- **L4. Survey shows only the first 12 selected photos** and doesn't say so. (Traced)
- **L5. Batch names that differ only in case** can overwrite each other on Windows and macOS (`renamer.rs:180`). (Traced)
- **L6. EXIF aperture and focal length** are rounded to one decimal (`exif_out.rs:144,156`). (Traced)
- **L7. Undoing a deleted snapshot** ignores write errors. (Traced)
- **L8. `--version` and `--help`** are treated as file names. (Traced)
- **L9. WebP wider than 16,383 px** probably fails. SUSPECTED; export one.
- **L10. Docs that are wrong:**
  - STATUS.md ticks "Windows/macOS smoke test" and also says those display-colour paths were never run.
  - BUILDING.md and STATUS.md disagree about device testing.
  - GUIDE.md:176-184 puts buttons where they no longer are.
  - PRIVACY.md:11-14 gives the wrong log location.
  - `duckfoot-android/src/lib.rs:10` cites a missing file.
  - `screenshot.rs:7` lists tab names that don't work.
  - The GitHub description mentions audio and video, which don't exist.
- **L11. No HEIC file in the fuzz seeds.** (Checked)

## 5. When something fails

| What fails | Now | Should |
|---|---|---|
| Disk full, share gone | Error is cleared on the next photo; edits lost | Stay on the photo and keep the error |
| Folder read-only | Saved elsewhere, but an older file wins | The newest wins |
| Different card, same path | First card's edits applied | Ignored |
| Damaged edits file, open photo | Clear message, file untouched | Keep as it is |
| Damaged edits file, batch | Exported unedited, "success" | Listed as failed |
| Damaged photo | Usually a clean error; some abort the app at every launch | Clean error, and a safe start after a crash |
| Decoder panic | Contained | Keep as it is |
| No GPU | Runs slowly on software and says so | Keep as it is |
| Missing look file or oversized watermark | Exported without it, silently | Warn |
| No `zenity` on Linux | Can't quit with unsaved edits | In-app question |
| Window closed during export | Export dropped | Ask |
| Release workflow | Fails at the last step | Publishes |
| Fuzz job finds a crash | Red run nobody sees | Opens an issue |

## 6. Missing features

- **Needed now:** a published download (C1); a safe start after a crash (H1).
- **Worth adding:** screenshots in the README (there are none, for a visual product); undo for ratings, flags and labels; an on-screen list of failed exports; signed Windows and macOS builds, since unsigned apps scare off exactly the casual users the README addresses.
- **Skip:** cloud sync, accounts, in-app updates (they would break the "no network" promise), Intel Mac builds, the audio/video tools.

## 7. Solid: leave alone

- Atomic writes, and never overwriting an edits file it can't read or that comes from a newer version.
- `catch_unwind` around decoders and workers; settings kept when they fail to parse.
- The "no network" claim: no HTTP or TLS crates and no socket use. No secrets found in the git history.
- One render path for preview and export; band seams, GPS stripping, orientation, linear-light resizing.
- Speed: 33 MP decode in 50 ms, window on screen in about 150–270 ms, 0.6 ms of CPU per idle frame with 3,000 photos.
- Release checks: pinned actions, checksums, build provenance, tests before release.
- The visual design, first-run welcome and phone layout.

**Checks that passed:** formatting; clippy with warnings as errors; workspace tests 468 passed, 0 failed, 3 ignored; the engine tests with HEIC support (223); GPU tests on a software GPU; release build with HEIC.

## 8. Not verified

| What | How to check |
|---|---|
| **Any real device: Windows, macOS, an Android phone, a physical GPU** | Install the release builds. Do open → edit → export → reopen on each |
| **Real camera files.** Only synthetic RAWs were used, so colour accuracy is untested | Open one file per supported brand beside the camera's own JPEG |
| Speed on a GPU (software rendering here: 42 ms per frame at 1500×1000) | Run the `bench` example on a normal laptop |
| Android findings H13, H14 and M12–M14 | Follow each finding's steps on a phone |
| Native file pickers, including the "Replace" prompt in C2 and H7 | Repeat by hand on each system |
| Screen readers | Try NVDA, VoiceOver and Orca |
| The draft release's files | Not downloaded; install them before publishing |
| Code read only partly: `gpu.rs`, `engine.rs` ~1150–1560, `compact.rs`, ends of `xmp`/`sky`/`keystone`/`heal` | A second read |

Note: `cargo audit` downloaded its public advisory list from RustSec's GitHub repository, which is outside the repository this session was scoped to. Nothing was sent or changed there.

## 9. Fix order

1. **C2, C3, C4, C5:** stop losing people's work. Mostly small changes.
2. **H1:** safe start plus `check_pixels`, so one file can't lock people out.
3. **H3, H4, H11:** small fixes to things everyone does daily.
4. **C1:** fix the release script, update dependencies (M15), install the builds on real devices, then publish. Not before step 1: publishing today would hand C2–C5 to users.
5. **H2:** make fuzz failures visible and turn on private reporting.
6. **H5–H10, H12:** the remaining data and undo bugs.
7. **H13, H14, M12–M14:** one Android session with a real phone.
8. README screenshots, then the other Medium and Low items.
