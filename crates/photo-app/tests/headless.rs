//! The whole app, driven frame by frame with no window and no GPU.
//!
//! wgpu's no-op backend supplies a real `Device` and `Queue` whose work goes nowhere, so
//! everything the app does short of producing pixels runs for real: the loader's threads,
//! decoding, the upload from the decode thread, `Engine::load_uploaded`, and egui laying
//! out every panel. Pixel correctness is `photo-engine`'s `bench` example's job.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use photo_app::categories::{Category, Chip};
use photo_app::compact::Tab;
use photo_app::dam::FolderBookmark;
use photo_app::platform::{Platform, Request, Response};
use photo_app::{Gpu, PhotoApp};

struct Headless {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: RwLock<egui_wgpu::Renderer>,
    ctx: egui::Context,
}

impl Headless {
    fn new() -> Self {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::NOOP;
        desc.backend_options.noop.enable = true;
        let instance = wgpu::Instance::new(desc);
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .expect("the no-op adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("a no-op device");
        let renderer = RwLock::new(egui_wgpu::Renderer::new(
            &device,
            wgpu::TextureFormat::Rgba8Unorm,
            egui_wgpu::RendererOptions::default(),
        ));
        let ctx = egui::Context::default();
        photo_app::theme::apply(&ctx);
        Self {
            device,
            queue,
            renderer,
            ctx,
        }
    }

    fn gpu(&self) -> Gpu<'_> {
        Gpu {
            device: &self.device,
            queue: &self.queue,
            renderer: &self.renderer,
        }
    }

    /// One frame at 1440×900, the way the desktop shell runs one.
    fn frame(&self, app: &mut PhotoApp, input: egui::RawInput) -> egui::FullOutput {
        self.frame_sized(app, egui::vec2(1440.0, 900.0), input)
    }

    /// One frame on a screen of `size` points.
    fn frame_sized(
        &self,
        app: &mut PhotoApp,
        size: egui::Vec2,
        input: egui::RawInput,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..input
        };
        let gpu = self.gpu();
        let mut output = self.ctx.run_ui(input, |ui| app.update(ui, &gpu));
        // What the shell does with textures, so none leak or trip egui's checks.
        let mut delta = std::mem::take(&mut output.textures_delta);
        {
            let mut renderer = self.renderer.write().unwrap();
            for (id, deltas) in &delta.set {
                for d in deltas {
                    renderer.update_texture(&self.device, &self.queue, *id, d);
                }
            }
            for id in &delta.free {
                renderer.free_texture(id);
            }
        }
        delta.clear();
        output
    }

    /// Run frames until the app has nothing in flight, or panic after `limit`.
    fn settle(&self, app: &mut PhotoApp, limit: Duration) {
        let started = Instant::now();
        loop {
            self.frame(app, Default::default());
            if !app.is_busy() {
                return;
            }
            assert!(started.elapsed() < limit, "still busy after {limit:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The app with no platform: tests must not write settings or a session marker into the
/// real user's configuration.
fn quiet_app(h: &Headless) -> PhotoApp {
    PhotoApp::with_platform(&h.gpu(), Box::new(photo_app::platform::NoPlatform))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("duckfoot-headless-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A small but real DNG — mosaic, colour matrix, embedded preview — via rawler's writer.
fn write_dng(path: &Path, w: usize, h: usize) {
    use rawler::decoders::Camera;
    use rawler::dng::writer::DngWriter;
    use rawler::dng::{CropMode, DngCompression, DngPhotometricConversion, DNG_VERSION_V1_4};
    use rawler::imgop::xyz::Illuminant;
    use rawler::rawimage::{BlackLevel, CFAConfig, RawPhotometricInterpretation, WhiteLevel};
    use rawler::{RawImage, RawImageData, CFA};

    let data = (0..w * h)
        .map(|i| 512 + ((i % w) * 12000 / w) as u16)
        .collect();
    let cfa = CFA::new("RGGB");
    let camera = Camera {
        cfa: cfa.clone(),
        ..Default::default()
    };
    let mut color_matrix = HashMap::new();
    color_matrix.insert(
        Illuminant::D65,
        vec![
            0.7460, -0.2365, -0.0588, -0.5687, 1.3442, 0.2474, -0.0624, 0.1156, 0.6584,
        ],
    );
    let raw = RawImage {
        camera: camera.clone(),
        make: "SONY".into(),
        model: "ILCE-7M4".into(),
        clean_make: "Sony".into(),
        clean_model: "ILCE-7M4".into(),
        width: w,
        height: h,
        cpp: 1,
        bps: 14,
        wb_coeffs: [2.4, 1.0, 1.6, f32::NAN],
        whitelevel: WhiteLevel::new(vec![16383]),
        blacklevel: BlackLevel::new(&[512u16; 4], 2, 2, 1),
        xyz_to_cam: [[0.0; 3]; 4],
        photometric: RawPhotometricInterpretation::Cfa(CFAConfig::new(&cfa, &camera.plane_color)),
        active_area: None,
        crop_area: None,
        blackareas: Vec::new(),
        orientation: rawler::Orientation::Normal,
        data: RawImageData::Integer(data),
        color_matrix,
        dng_tags: HashMap::new(),
        fuji_rotation_width: None,
    };
    let preview = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        (w / 2) as u32,
        (h / 2) as u32,
        image::Rgb([120, 110, 100]),
    ));
    let mut buf = Cursor::new(Vec::new());
    let mut dng = DngWriter::new(&mut buf, DNG_VERSION_V1_4).unwrap();
    let mut sub = dng.subframe(0);
    sub.raw_image(
        &raw,
        CropMode::Best,
        DngCompression::Uncompressed,
        DngPhotometricConversion::Original,
        1,
    )
    .unwrap();
    sub.finalize().unwrap();
    let mut prev = dng.subframe(1);
    prev.preview(&preview, 0.9).unwrap();
    prev.finalize().unwrap();
    dng.load_base_tags(&raw).unwrap();
    dng.close().unwrap();
    std::fs::write(path, buf.into_inner()).unwrap();
}

#[test]
fn raws_and_jpegs_open_through_the_upload_thread() {
    let dir = scratch_dir("open");
    let (raw, jpeg) = (dir.join("a.dng"), dir.join("b.jpg"));
    write_dng(&raw, 640, 426);
    image::RgbImage::from_pixel(600, 400, image::Rgb([200, 100, 50]))
        .save(&jpeg)
        .unwrap();

    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());

    // Shelving opens the first photo; the thumbnails build alongside.
    app.add_to_shelf(&h.gpu(), vec![raw.clone(), jpeg.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    assert_eq!(app.loaded_path(), Some(raw.as_path()));

    // A JPEG takes the raster upload; a second RAW of the same size would reuse the pooled
    // mosaic, which a return to the first exercises.
    app.open_path(&h.gpu(), jpeg.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    assert_eq!(app.loaded_path(), Some(jpeg.as_path()));

    app.open_path(&h.gpu(), raw.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    assert_eq!(app.loaded_path(), Some(raw.as_path()));

    // A file that is not a RAW fails in place, naming the file once. The controls went to
    // it when it was chosen, and stay there with nothing to act on; nothing is written.
    let broken = dir.join("c.dng");
    std::fs::write(&broken, b"II*\0not really a raw file").unwrap();
    app.open_path(&h.gpu(), broken.clone());
    h.settle(&mut app, Duration::from_secs(30));
    let error = app.error().expect("no error shown");
    assert_eq!(error.matches("c.dng").count(), 1, "{error}");
    assert_eq!(app.loaded_path(), Some(broken.as_path()));
    assert!(!app.is_photo_ready());
    app.edit(|s| s.exposure.params.ev = 1.0);
    app.flush();
    assert!(
        photo_engine::find_sidecar(&broken).is_none(),
        "a photo that never decoded is not written to"
    );
    // And the photo that did open is one step away.
    app.open_path(&h.gpu(), raw.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    assert!(app.is_photo_ready());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_large_roll_paints_only_the_tiles_in_view() {
    let dir = scratch_dir("roll");
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());

    let count_shapes = |app: &mut PhotoApp| {
        // Two frames: egui settles some layout on the first after a change.
        h.frame(app, Default::default());
        h.frame(app, Default::default()).shapes.len()
    };
    let empty = count_shapes(&mut app);

    // Files that do not exist: each thumbnail fails fast, and the tiles are placeholders.
    let few: Vec<PathBuf> = (0..20).map(|i| dir.join(format!("{i:05}.arw"))).collect();
    let many: Vec<PathBuf> = (20..2000)
        .map(|i| dir.join(format!("{i:05}.arw")))
        .collect();
    // Nothing loads, so nothing is opened; only the shelf and filmstrip grow.
    app.add_to_shelf(&h.gpu(), few);
    h.settle(&mut app, Duration::from_secs(30));
    let with_20 = count_shapes(&mut app);

    app.add_to_shelf(&h.gpu(), many);
    h.settle(&mut app, Duration::from_secs(60));
    let started = Instant::now();
    let with_2000 = count_shapes(&mut app);
    let frame = started.elapsed() / 2;

    assert_eq!(app.shelf.len(), 2000);
    // A 1440-wide window shows about a dozen tiles. Twenty already overflow it, so
    // another 1980 must add nothing to the filmstrip — only the shelf list, which is
    // a separate panel, can grow.
    let filmstrip_growth = with_2000.saturating_sub(with_20);
    println!(
        "shapes: empty {empty}, 20 photos {with_20}, 2000 photos {with_2000}; frame {frame:?}"
    );
    assert!(
        filmstrip_growth < 2000,
        "2000 photos painted {with_2000} shapes against {with_20} for 20: tiles out of view \
         are being drawn"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A platform the test answers for, recording what the app asked of it.
#[derive(Clone, Default)]
struct FakePlatform(std::sync::Arc<std::sync::Mutex<FakeState>>);

#[derive(Default)]
struct FakeState {
    requests: Vec<Request>,
    answers: Vec<Response>,
    leaves: usize,
    /// A dialog is open, as far as the app is told.
    busy: bool,
}

impl FakePlatform {
    fn answer(&self, response: Response) {
        self.0.lock().unwrap().answers.push(response);
    }
}

impl Platform for FakePlatform {
    fn request(&mut self, request: Request) {
        self.0.lock().unwrap().requests.push(request);
    }

    fn poll(&mut self) -> Vec<Response> {
        std::mem::take(&mut self.0.lock().unwrap().answers)
    }

    fn bookmarks(&self) -> Vec<FolderBookmark> {
        vec![FolderBookmark {
            name: "Library".into(),
            path: PathBuf::from("/library"),
        }]
    }

    fn leave(&mut self) {
        self.0.lock().unwrap().leaves += 1;
    }

    fn busy(&self) -> bool {
        self.0.lock().unwrap().busy
    }
}

fn key(key: egui::Key) -> egui::RawInput {
    egui::RawInput {
        events: vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
        ..Default::default()
    }
}

/// The Android shell answers pickers some frames after they were asked, from another
/// activity; the app must act on an answer whenever it arrives.
#[test]
fn platform_answers_and_back_are_handled() {
    let dir = scratch_dir("platform");
    let raw = dir.join("picked.dng");
    write_dng(&raw, 640, 426);

    let h = Headless::new();
    let platform = FakePlatform::default();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
    assert_eq!(app.folder_tree.bookmarks[0].name, "Library");
    h.frame(&mut app, Default::default());

    app.compact_tab = Some(Tab::Library);
    platform.answer(Response::OpenImage(raw.clone()));
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    assert_eq!(app.loaded_path(), Some(raw.as_path()));
    // A photo opened from the picker is there to be edited: the phone goes to Edit.
    assert_eq!(app.compact_tab, Some(Tab::Edit));

    platform.answer(Response::BatchOutputDir(dir.join("out")));
    h.frame(&mut app, Default::default());
    assert_eq!(app.batch_output_dir, Some(dir.join("out")));

    // Back closes what is open before it leaves the app.
    app.batch_dialog_open = true;
    h.frame(&mut app, key(egui::Key::BrowserBack));
    assert!(!app.batch_dialog_open);
    assert_eq!(platform.0.lock().unwrap().leaves, 0);
    h.frame(&mut app, key(egui::Key::BrowserBack));
    assert_eq!(platform.0.lock().unwrap().leaves, 1);

    assert!(platform.0.lock().unwrap().requests.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn pointer(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        events,
        ..Default::default()
    }
}

/// Press at `from`, move to `to` over a few frames, release.
fn drag(h: &Headless, app: &mut PhotoApp, from: egui::Pos2, to: egui::Pos2) {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    h.frame(app, pointer(vec![egui::Event::PointerMoved(from)]));
    h.frame(app, pointer(vec![button(from, true)]));
    for i in 1..=8 {
        let p = from + (to - from) * (i as f32 / 8.0);
        h.frame(app, pointer(vec![egui::Event::PointerMoved(p)]));
    }
    h.frame(app, pointer(vec![button(to, false)]));
    h.frame(app, Default::default());
}

#[test]
fn a_crop_is_framed_then_applied_or_cancelled() {
    let dir = scratch_dir("crop");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    let full = app.stack().geometry.crop;
    assert!(full.is_full_frame());

    // The stage sits between the side panels; a drag across its middle lands on the photo.
    let (from, to) = (egui::pos2(560.0, 330.0), egui::pos2(760.0, 470.0));

    // Esc throws the framing away.
    h.frame(&mut app, key(egui::Key::C));
    assert!(app.is_cropping());
    drag(&h, &mut app, from, to);
    assert!(
        !app.stack().geometry.crop.is_full_frame(),
        "the drag did not frame a crop"
    );
    h.frame(&mut app, key(egui::Key::Escape));
    assert!(!app.is_cropping());
    assert_eq!(app.stack().geometry.crop, full);

    // Enter keeps it, and editing carries on in the cropped view.
    h.frame(&mut app, key(egui::Key::C));
    drag(&h, &mut app, from, to);
    let framed = app.stack().geometry.crop;
    h.frame(&mut app, key(egui::Key::Enter));
    assert!(!app.is_cropping());
    assert_eq!(app.stack().geometry.crop, framed);
    for _ in 0..3 {
        h.frame(&mut app, Default::default());
    }

    // Back in, a drag inside the crop slides it without resizing it.
    h.frame(&mut app, key(egui::Key::C));
    drag(
        &h,
        &mut app,
        egui::pos2(640.0, 400.0),
        egui::pos2(600.0, 380.0),
    );
    let moved = app.stack().geometry.crop;
    assert!((moved.width - framed.width).abs() < 1e-4);
    assert!((moved.height - framed.height).abs() < 1e-4);
    assert!(
        moved.x < framed.x && moved.y < framed.y,
        "{framed:?} -> {moved:?}"
    );
    h.frame(&mut app, key(egui::Key::Enter));

    // Each applied session is a single undo step, however many drags it took.
    let undo = pointer(vec![
        egui::Event::ModifiersChanged(egui::Modifiers::COMMAND),
        egui::Event::Key {
            key: egui::Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        },
    ]);
    let release = || pointer(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
    h.frame(&mut app, undo.clone());
    h.frame(&mut app, release());
    assert_eq!(app.stack().geometry.crop, framed);
    h.frame(&mut app, undo);
    h.frame(&mut app, release());
    assert_eq!(app.stack().geometry.crop, full);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A phone upright and on its side, in points.
const PORTRAIT: egui::Vec2 = egui::vec2(412.0, 892.0);
const LANDSCAPE: egui::Vec2 = egui::vec2(892.0, 412.0);

/// A tap: press and release at one point, over a few frames, as a finger's comes in.
fn tap(h: &Headless, app: &mut PhotoApp, size: egui::Vec2, at: egui::Pos2) {
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    h.frame_sized(app, size, pointer(vec![egui::Event::PointerMoved(at)]));
    h.frame_sized(app, size, pointer(vec![button(true)]));
    h.frame_sized(app, size, pointer(vec![button(false)]));
    h.frame_sized(app, size, pointer(vec![egui::Event::PointerGone]));
}

/// The centre of category `i` in the bottom bar (portrait) or right rail (landscape).
fn cell_centre(size: egui::Vec2, i: usize) -> egui::Pos2 {
    let n = Category::ALL.len() as f32;
    if size.x > size.y {
        let rail = photo_app::compact::NAV_RAIL;
        let top = photo_app::compact::TOP_BAR; // under the top bar
        let cell = (size.y - top) / n;
        egui::pos2(size.x - rail / 2.0, top + cell * (i as f32 + 0.5))
    } else {
        let bar = photo_app::compact::NAV_BAR;
        let cell = size.x / n;
        egui::pos2(cell * (i as f32 + 0.5), size.y - bar / 2.0)
    }
}

/// Phones get the navigation-bar layout either way up; every sheet lays out with a photo
/// open. The bar's groups open the Edit sheet (Looks its looks), and the top bar's back
/// arrow is the Library where there is a shelf.
#[test]
fn the_phone_layout_shows_every_sheet_and_the_bar_picks_a_category() {
    let dir = scratch_dir("phone");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 640, 426);
    write_dng(&b, 640, 426);

    let h = Headless::new();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(FakePlatform::default()));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);

    for size in [PORTRAIT, LANDSCAPE] {
        for tab in Tab::ALL {
            app.compact_tab = Some(tab);
            let out = h.frame_sized(&mut app, size, Default::default());
            assert!(!out.shapes.is_empty(), "{tab:?} at {size:?} drew nothing");
        }
        for (i, cat) in Category::ALL.into_iter().enumerate() {
            app.compact_tab = Some(Tab::Library);
            h.frame_sized(&mut app, size, Default::default());
            tap(&h, &mut app, size, cell_centre(size, i));
            // Looks opens its looks; the others the Edit sheet.
            let sheet = if cat == Category::Looks {
                Tab::Presets
            } else {
                Tab::Edit
            };
            assert_eq!(app.compact_tab, Some(sheet), "tapping {cat:?} at {size:?}");
            assert_eq!(app.compact_category, cat, "tapping {cat:?} at {size:?}");
            // Tapping the open category again gives the stage the whole screen.
            tap(&h, &mut app, size, cell_centre(size, i));
            assert_eq!(app.compact_tab, None, "closing {cat:?} at {size:?}");
        }
        // The top bar's back arrow is the Library, and from there back to editing.
        let back = egui::pos2(8.0 + 22.0, photo_app::compact::TOP_BAR / 2.0);
        app.compact_tab = Some(Tab::Edit);
        h.frame_sized(&mut app, size, Default::default());
        tap(&h, &mut app, size, back);
        assert_eq!(app.compact_tab, Some(Tab::Library), "back at {size:?}");
        tap(&h, &mut app, size, back);
        assert_eq!(app.compact_tab, Some(Tab::Edit), "back again at {size:?}");
    }

    // Every module's controls lay out alone in the Edit sheet.
    app.compact_tab = Some(Tab::Edit);
    app.compact_controls_open = true;
    for id in photo_app::InspectorSectionId::all() {
        app.compact_module = *id;
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    // And every chip, under the ruler or open in its place.
    for cat in Category::ALL {
        for chip in cat.chips() {
            app.choose_chip(*chip);
            h.frame_sized(&mut app, PORTRAIT, Default::default());
            assert_eq!(app.current_chip(), Some(*chip));
            assert_eq!(app.compact_category, cat);
        }
    }
    assert_eq!(app.error(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a touch screen has instead of keys: back closes the sheet before it leaves, select
/// mode replaces Ctrl-click, and a swipe across the photo steps to the next one.
#[test]
fn back_select_mode_and_swipe_work_without_a_keyboard() {
    let dir = scratch_dir("touch");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 640, 426);
    write_dng(&b, 640, 426);

    let h = Headless::new();
    let platform = FakePlatform::default();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(a.as_path()));

    // Back: select mode first, then the sheet, and only then the app.
    app.select_mode = true;
    app.compact_tab = Some(Tab::Library);
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    assert!(!app.select_mode);
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    assert_eq!(app.compact_tab, None);
    assert_eq!(platform.0.lock().unwrap().leaves, 0);
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    assert_eq!(platform.0.lock().unwrap().leaves, 1);

    // A swipe to the left across the photo, with the whole screen to the stage.
    let (from, to) = (egui::pos2(330.0, 450.0), egui::pos2(90.0, 460.0));
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    h.frame_sized(
        &mut app,
        PORTRAIT,
        pointer(vec![egui::Event::PointerMoved(from)]),
    );
    h.frame_sized(&mut app, PORTRAIT, pointer(vec![button(from, true)]));
    for i in 1..=8 {
        let p = from + (to - from) * (i as f32 / 8.0);
        h.frame_sized(
            &mut app,
            PORTRAIT,
            pointer(vec![egui::Event::PointerMoved(p)]),
        );
    }
    h.frame_sized(&mut app, PORTRAIT, pointer(vec![button(to, false)]));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(
        app.loaded_path(),
        Some(b.as_path()),
        "the swipe did not step"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Upright, the sheet is only as tall as what it holds, so the photo keeps most of the
/// screen: the ruler under its chips leaves it well over half, and a tool open in the
/// ruler's place over half too.
#[test]
fn the_tools_sheet_stays_low() {
    let dir = scratch_dir("low_sheet");
    let a = dir.join("a.dng");
    write_dng(&a, 640, 426);

    let h = Headless::new();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(FakePlatform::default()));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(
        app.compact_tab,
        Some(Tab::Edit),
        "the first photo opens to editing"
    );
    assert_eq!(
        app.current_chip(),
        Some(Chip::Knob(photo_app::InspectorSectionId::Exposure, 0)),
        "…on the ruler, turning exposure"
    );

    // The sheet takes its content's height a frame after the content changes.
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    let ruler = app.stage_size().y;
    assert!(
        ruler > PORTRAIT.y * 0.6,
        "the ruler should leave the photo well over half the screen, got {ruler}"
    );

    // Exposure's own controls, from the ⋯ beside its value.
    app.compact_controls_open = true;
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    let open = app.stage_size().y;
    assert!(
        open > PORTRAIT.y * 0.5,
        "one tool should leave the photo over half the screen, got {open}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_touch_slider_tap_and_drag() {
    let ctx = egui::Context::default();
    photo_app::theme::apply(&ctx);
    photo_app::widgets::set_touch(&ctx, true);

    let mut value = 0.0f32;
    // Frame 1: render a rail from -2.0 to 2.0, width 200.0, default 0.0
    let input1 = egui::RawInput {
        time: Some(0.0),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(400.0, 300.0),
        )),
        ..Default::default()
    };
    let mut out1 = ctx.run_ui(input1, |ui| {
        photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
    });
    out1.textures_delta.clear();

    // Frame 2: tap at x=150 on the rail (right of centre x=100): a tap on touch is as
    // often a scroll being stopped as a value being chosen, so it leaves the value alone.
    let tap_pos = egui::pos2(150.0, 19.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let input2 = egui::RawInput {
        time: Some(0.05),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(400.0, 300.0),
        )),
        events: vec![
            egui::Event::PointerMoved(tap_pos),
            button(tap_pos, true),
            button(tap_pos, false),
        ],
        ..Default::default()
    };
    let mut out2 = ctx.run_ui(input2, |ui| {
        photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
    });
    out2.textures_delta.clear();
    assert_eq!(
        value, 0.0,
        "a tap must not move a touch slider, got {value}"
    );

    // Double click to reset: after 1 second, two clicks within 0.15s
    let input_d1 = egui::RawInput {
        time: Some(2.0),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(400.0, 300.0),
        )),
        events: vec![
            egui::Event::PointerMoved(tap_pos),
            button(tap_pos, true),
            button(tap_pos, false),
        ],
        ..Default::default()
    };
    let mut out_d1 = ctx.run_ui(input_d1, |ui| {
        photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
    });
    out_d1.textures_delta.clear();

    let input_d2 = egui::RawInput {
        time: Some(2.1),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(400.0, 300.0),
        )),
        events: vec![button(tap_pos, true), button(tap_pos, false)],
        ..Default::default()
    };
    let mut out_d2 = ctx.run_ui(input_d2, |ui| {
        photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
    });
    out_d2.textures_delta.clear();
    assert_eq!(value, 0.0, "double-click should reset to default 0.0");

    // Vertical swipe across the slider (user trying to scroll drawer):
    // Start at (100, 19), swipe vertically down to (100, 70)
    let p_start = egui::pos2(100.0, 19.0);
    let mut out_v1 = ctx.run_ui(
        egui::RawInput {
            time: Some(3.0),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events: vec![egui::Event::PointerMoved(p_start), button(p_start, true)],
            ..Default::default()
        },
        |ui| {
            photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
        },
    );
    out_v1.textures_delta.clear();

    let p_down = egui::pos2(100.0, 70.0);
    let mut out_v2 = ctx.run_ui(
        egui::RawInput {
            time: Some(3.05),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events: vec![egui::Event::PointerMoved(p_down), button(p_down, false)],
            ..Default::default()
        },
        |ui| {
            photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
        },
    );
    out_v2.textures_delta.clear();
    assert_eq!(
        value, 0.0,
        "vertical scroll drag should NOT change slider value"
    );

    // Horizontal drag across the slider:
    // Start at (100, 19), drag horizontally to (180, 19)
    let mut out_h1 = ctx.run_ui(
        egui::RawInput {
            time: Some(4.0),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events: vec![egui::Event::PointerMoved(p_start), button(p_start, true)],
            ..Default::default()
        },
        |ui| {
            photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
        },
    );
    out_h1.textures_delta.clear();

    let p_right = egui::pos2(180.0, 19.0);
    let mut out_h2 = ctx.run_ui(
        egui::RawInput {
            time: Some(4.05),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events: vec![egui::Event::PointerMoved(p_right)],
            ..Default::default()
        },
        |ui| {
            photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
        },
    );
    out_h2.textures_delta.clear();
    assert!(
        value > 1.0,
        "horizontal drag should slide value, got {value}"
    );
    // Relative: 80 px of a 4-unit rail about 200 px wide is about +1.6 from 0, not the
    // absolute position under the finger (+1.6 too here, so check it moved by the drag).
    assert!(value < 2.0, "a drag moved it past its travel: {value}");

    let mut out_h3 = ctx.run_ui(
        egui::RawInput {
            time: Some(4.10),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events: vec![button(p_right, false)],
            ..Default::default()
        },
        |ui| {
            photo_app::widgets::rail(ui, &mut value, -2.0..=2.0, 200.0, 0.0);
        },
    );
    out_h3.textures_delta.clear();
}

/// A sideways drag at `y` from `x0` to `x1`, as a finger's comes in over a few frames.
fn flick(h: &Headless, app: &mut PhotoApp, y: f32, x0: f32, x1: f32) {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let from = egui::pos2(x0, y);
    let to = egui::pos2(x1, y);
    h.frame_sized(
        app,
        PORTRAIT,
        pointer(vec![egui::Event::PointerMoved(from)]),
    );
    h.frame_sized(app, PORTRAIT, pointer(vec![button(from, true)]));
    for i in 1..=8 {
        let p = from + (to - from) * (i as f32 / 8.0);
        h.frame_sized(app, PORTRAIT, pointer(vec![egui::Event::PointerMoved(p)]));
    }
    h.frame_sized(app, PORTRAIT, pointer(vec![button(to, false)]));
    h.frame_sized(app, PORTRAIT, pointer(vec![egui::Event::PointerGone]));
}

/// Swiping moves between values from an open tool and between groups on the nav bar;
/// the scope and filmic are in the Tools grid and draw flat; a look from Looks applies and
/// "original" takes it off; the tour closes with back.
#[test]
fn phone_swipes_presets_and_tour() {
    use photo_app::InspectorSectionId as M;
    let dir = scratch_dir("swipes");
    let a = dir.join("a.dng");
    write_dng(&a, 640, 426);

    let h = Headless::new();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(FakePlatform::default()));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.compact_tab, Some(Tab::Edit));
    assert_eq!(
        app.tour_step(),
        None,
        "no settings directory, so no tour on its own"
    );

    // The scope and filmic are in the Tools grid.
    for id in [M::Scope, M::Filmic3D] {
        assert!(Category::Tools.chips().contains(&Chip::Tool(id)));
    }

    // A flick to the left across the exposure tool's controls (below its header, where
    // the auto tone chip leaves room) moves on to the chip after exposure.
    app.compact_module = M::Exposure;
    app.compact_controls_open = true;
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    let sheet_top = app.sheet_rect().top();
    flick(&h, &mut app, sheet_top + 46.0 + 22.0, 330.0, 190.0);
    assert_eq!(
        app.current_chip(),
        Some(Chip::Knob(M::Tonal, 0)),
        "a flick left is the next chip"
    );

    // Along the nav bar, a flick left moves one group on, and right comes back.
    flick(&h, &mut app, PORTRAIT.y - 24.0, 330.0, 150.0);
    assert_eq!(app.compact_category, Category::Crop);
    assert_eq!(app.compact_tab, Some(Tab::Edit));
    flick(&h, &mut app, PORTRAIT.y - 24.0, 100.0, 300.0);
    assert_eq!(app.compact_category, Category::Tune);
    assert_eq!(
        app.current_chip(),
        Some(Chip::Knob(M::Tonal, 0)),
        "back where it was in Tune"
    );

    // The scope and filmic lay out (flat) on the phone.
    for id in [M::Scope, M::Filmic3D] {
        app.choose_chip(Chip::Tool(id));
        h.frame_sized(&mut app, PORTRAIT, Default::default());
        assert_eq!(app.compact_module, id);
    }

    // Looks: the second tile is the first look ("vivid"); the first is "original".
    app.choose_chip(Chip::Looks);
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    let sheet_top = app.sheet_rect().top();
    // Under the looks / snapshots / history chips (Looks has no tool header).
    let row = sheet_top + 4.0 + 34.0 + 4.0 + 24.0;
    let before = app.stack().clone();
    tap(&h, &mut app, PORTRAIT, egui::pos2(14.0 + 78.0 + 36.0, row));
    assert!(app.stack().vibrance.enabled, "vivid turns vibrance on");
    assert!(app.stack().vibrance.params.vibrance > 0.3);
    assert_eq!(
        app.stack().exposure,
        before.exposure,
        "a look leaves exposure alone"
    );
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    // The strength slider has come in under the tiles, and the sheet grown up to fit it.
    let row = app.sheet_rect().top() + 4.0 + 34.0 + 4.0 + 24.0;
    tap(&h, &mut app, PORTRAIT, egui::pos2(50.0, row));
    assert_eq!(app.stack(), &before, "original takes the look back off");

    // The tour: shown on request, closed by back.
    app.start_tour();
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    assert_eq!(app.tour_step(), Some(0));
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    assert_eq!(app.tour_step(), None);

    assert_eq!(app.error(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// U-01: the controls move to a photo the moment it is chosen, showing its own saved
/// edits or defaults; the photo left behind is saved on the way out.
#[test]
fn sliders_reset_to_the_chosen_photo_before_it_decodes() {
    let dir = scratch_dir("u01");
    let (a, b, c) = (dir.join("a.dng"), dir.join("b.dng"), dir.join("c.dng"));
    for p in [&a, &b, &c] {
        write_dng(p, 320, 214);
    }
    // B was edited in an earlier session.
    let mut saved_b = photo_engine::PhotoStack::default();
    saved_b.exposure.params.ev = -0.5;
    photo_engine::save_sidecar(&b, &saved_b).unwrap();

    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone(), c.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(a.as_path()));
    app.edit(|s| s.exposure.params.ev = 1.0);

    // Choosing B: on this very call, before any frame has run B's decode, the controls
    // show B's saved value, and A's edit is on disk.
    app.open_path(&h.gpu(), b.clone());
    assert_eq!(app.loaded_path(), Some(b.as_path()));
    // B may well be on the stage already, prepared while A was looked at (see
    // the_next_photo_is_ready_before_it_is_chosen); C, below, is the one that decodes.
    assert_eq!(app.stack().exposure.params.ev, -0.5);
    let a_disk = photo_engine::load_sidecar(&a)
        .unwrap()
        .expect("A saved on leaving");
    assert_eq!(a_disk.exposure.params.ev, 1.0);

    // C has no edits: everything reads its default at once.
    app.open_path(&h.gpu(), c.clone());
    assert_eq!(app.stack().exposure.params.ev, 0.0);
    assert!(
        photo_engine::find_sidecar(&c).is_none(),
        "passing through a photo writes nothing"
    );
    assert_eq!(
        photo_engine::load_sidecar(&b).unwrap().unwrap(),
        saved_b,
        "B, passed through without an edit, is untouched"
    );

    // An edit made while C decodes is C's, and is on screen once C lands.
    app.edit(|s| s.exposure.params.ev = 0.7);
    h.settle(&mut app, Duration::from_secs(30));
    assert!(app.is_photo_ready());
    assert_eq!(app.loaded_path(), Some(c.as_path()));
    assert_eq!(app.stack().exposure.params.ev, 0.7);
    app.flush();
    assert_eq!(
        photo_engine::load_sidecar(&c)
            .unwrap()
            .unwrap()
            .exposure
            .params
            .ev,
        0.7
    );
    assert_eq!(
        photo_engine::load_sidecar(&a)
            .unwrap()
            .unwrap()
            .exposure
            .params
            .ev,
        1.0,
        "A is not touched by edits made after leaving it"
    );

    // Back to A: its edit comes back with it.
    app.open_path(&h.gpu(), a.clone());
    assert_eq!(app.stack().exposure.params.ev, 1.0);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edits_are_saved_a_moment_after_they_stop() {
    let dir = scratch_dir("autosave");
    let a = dir.join("a.dng");
    write_dng(&a, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));

    app.edit(|s| s.exposure.params.ev = 0.4);
    h.frame(&mut app, Default::default());
    assert!(
        photo_engine::find_sidecar(&a).is_none(),
        "not while still settling"
    );
    std::thread::sleep(Duration::from_millis(1100));
    h.frame(&mut app, Default::default());
    assert_eq!(
        photo_engine::load_sidecar(&a)
            .unwrap()
            .unwrap()
            .exposure
            .params
            .ev,
        0.4
    );

    // A reset is an edit too: it is saved, not left to come back from the old sidecar.
    app.reset_to_default();
    app.flush();
    assert_eq!(
        photo_engine::load_sidecar(&a)
            .unwrap()
            .unwrap()
            .exposure
            .params
            .ev,
        0.0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rating_an_unopened_photo_writes_no_stack() {
    let dir = scratch_dir("rating");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));

    app.set_rating_for_path(&b, 4);
    // Shown at once; written off the UI thread.
    assert_eq!(app.shelf.get(&b).unwrap().metadata.rating, 4);
    h.settle(&mut app, Duration::from_secs(30));
    let data = photo_engine::load_sidecar_full(&b).unwrap().unwrap();
    assert_eq!(data.metadata.rating, 4);
    assert_eq!(
        data.stack, None,
        "a stack here would pin the photo's orientation before anything read it"
    );

    // A sidecar this build cannot read is shown as an error and never written over.
    let sidecar = photo_engine::sidecar_path(&a);
    std::fs::write(&sidecar, b"{ damaged").unwrap();
    app.open_path(&h.gpu(), b.clone());
    app.open_path(&h.gpu(), a.clone());
    assert!(app.error().is_some_and(|e| e.contains("a.dng")));
    app.edit(|s| s.exposure.params.ev = 1.0);
    app.set_rating_for_path(&a, 2);
    app.flush();
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"{ damaged");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn paste_to_all_keeps_each_photos_framing_and_can_be_taken_back() {
    let dir = scratch_dir("paste");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));

    app.edit(|s| {
        s.exposure.params.ev = 0.8;
        s.geometry.quarter_turns = 1;
        s.geometry.crop = photo_engine::Crop {
            x: 0.1,
            y: 0.1,
            width: 0.5,
            height: 0.5,
        };
    });
    app.copy_adjustments();
    app.paste_to_all_in_shelf();
    h.settle(&mut app, Duration::from_secs(30));
    let pasted = photo_engine::load_sidecar(&b).unwrap().unwrap();
    assert_eq!(pasted.exposure.params.ev, 0.8, "the look travels");
    assert_eq!(pasted.geometry.quarter_turns, 0, "the rotation does not");
    assert!(pasted.geometry.crop.is_full_frame(), "nor the crop");

    assert!(app.can_undo_paste_to_all());
    app.undo_paste_to_all();
    h.settle(&mut app, Duration::from_secs(30));
    assert!(
        photo_engine::find_sidecar(&b).is_none(),
        "B had no sidecar before the paste"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_and_snapshots_stay_with_their_photo() {
    let dir = scratch_dir("perphoto");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));

    app.edit(|s| s.exposure.params.ev = 0.5);
    app.take_snapshot("bright");
    app.open_path(&h.gpu(), b.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert!(app.snapshots.is_empty(), "A's snapshot is not offered on B");
    assert!(!app.undo(), "B has nothing to undo");

    // Back on A, its snapshot and its undo step are there again.
    app.open_path(&h.gpu(), a.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.snapshots.len(), 1);
    assert_eq!(app.snapshots[0].0, "bright");
    assert!(app.undo(), "A's edit can still be undone");
    assert_eq!(app.stack().exposure.params.ev, 0.0);

    // And the snapshot is in A's sidecar, for the next session.
    let data = photo_engine::load_sidecar_full(&a).unwrap().unwrap();
    assert_eq!(data.snapshots.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_drop_of_several_files_shelves_them_all_and_stepping_follows_the_filter() {
    let dir = scratch_dir("drop");
    let paths: Vec<PathBuf> = ["a.dng", "b.dng", "c.dng"]
        .iter()
        .map(|n| dir.join(n))
        .collect();
    for p in &paths {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    for p in &paths {
        app.drop_file(p.clone());
    }
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.shelf.len(), 3, "every dropped file is shelved");
    assert_eq!(app.loaded_path(), Some(paths[0].as_path()));

    // Picks only: a and c. → from a goes to c, skipping the hidden b.
    app.set_flag_for_path(&paths[0], photo_engine::Flag::Pick);
    app.set_flag_for_path(&paths[2], photo_engine::Flag::Pick);
    app.filter.flag = photo_app::dam::FlagFilter::PicksOnly;
    h.frame(&mut app, key(egui::Key::ArrowRight));
    assert_eq!(app.loaded_path(), Some(paths[2].as_path()));
    h.settle(&mut app, Duration::from_secs(30));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn escape_mid_drag_puts_the_stack_back() {
    let dir = scratch_dir("escdrag");
    let a = dir.join("a.dng");
    write_dng(&a, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    let before = app.stack().clone();

    // A real drag, held on the stage; while it is held the value moves, as a slider's does
    // frame by frame.
    let at = egui::pos2(700.0, 450.0);
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    h.frame(
        &mut app,
        pointer(vec![egui::Event::PointerMoved(at), press(at, true)]),
    );
    for dx in [10.0, 20.0, 30.0] {
        h.frame(
            &mut app,
            pointer(vec![egui::Event::PointerMoved(at + egui::vec2(dx, 0.0))]),
        );
    }
    assert!(h.ctx.dragged_id().is_some(), "the drag is held");
    app.edit(|s| s.exposure.params.ev = 1.3);
    let mut esc = key(egui::Key::Escape);
    esc.events
        .insert(0, egui::Event::PointerMoved(at + egui::vec2(40.0, 0.0)));
    h.frame(&mut app, esc);
    assert_eq!(
        app.stack(),
        &before,
        "Esc restored the stack from before the drag"
    );
    assert!(!app.undo(), "and the drag's undo step went with it");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removing_from_the_shelf_can_be_taken_back() {
    let dir = scratch_dir("remove");
    let (a, b, c) = (dir.join("a.dng"), dir.join("b.dng"), dir.join("c.dng"));
    for p in [&a, &b, &c] {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone(), c.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.selection.select_all(&[a.clone(), b.clone(), c.clone()]);

    app.remove_from_shelf(std::slice::from_ref(&b));
    assert_eq!(app.shelf.len(), 2);
    assert!(
        !app.selection.is_selected(&b),
        "a removed photo leaves the selection"
    );
    assert!(b.exists(), "the file itself is never touched");

    app.undo_remove_from_shelf();
    let order: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
    assert_eq!(order, vec![a, b, c], "back where it was");
    h.settle(&mut app, Duration::from_secs(30));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removing_the_open_photo_takes_it_off_the_stage() {
    let dir = scratch_dir("remove-open");
    let (a, b, c) = (dir.join("a.dng"), dir.join("b.dng"), dir.join("c.dng"));
    for p in [&a, &b, &c] {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone(), c.clone()]);
    app.open_path(&h.gpu(), b.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert!(app.is_photo_ready());

    app.remove_from_shelf(std::slice::from_ref(&b));
    assert!(!app.is_photo_ready(), "gone from the stage at once");
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(
        app.loaded_path(),
        Some(c.as_path()),
        "the next photo takes its place"
    );
    assert!(app.is_photo_ready());

    app.remove_from_shelf(std::slice::from_ref(&c));
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(a.as_path()), "or the one before it");

    app.clear_shelf();
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(
        app.loaded_path(),
        None,
        "an empty shelf leaves an empty stage"
    );
    assert!(!app.is_photo_ready());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_photo_stands_in_for_itself_until_its_pixels_are_on_the_stage() {
    let dir = scratch_dir("stand-in");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    for p in [&a, &b] {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    app.open_path(&h.gpu(), a.clone());
    h.settle(&mut app, Duration::from_secs(30));
    app.open_path(&h.gpu(), b.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.stand_in_for_tests(), None, "the photo replaced it");

    app.open_path(&h.gpu(), a.clone());
    assert_eq!(
        app.stand_in_for_tests(),
        Some(a.as_path()),
        "its thumbnail, the moment it is chosen"
    );
    h.settle(&mut app, Duration::from_secs(30));
    assert!(app.is_photo_ready());
    assert_eq!(app.stand_in_for_tests(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_stage_is_never_empty_between_photos() {
    let dir = scratch_dir("never-empty");
    let photos: Vec<PathBuf> = (0..4).map(|i| dir.join(format!("{i}.dng"))).collect();
    for p in &photos {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), photos.clone());
    app.open_path(&h.gpu(), photos[0].clone());
    h.settle(&mut app, Duration::from_secs(30));
    // Forward (prepared ahead), then a jump back (decoded), then forward again.
    for (step, i) in [1, 2, 0, 3, 1].into_iter().enumerate() {
        app.open_path(&h.gpu(), photos[i].clone());
        assert!(
            !app.stage_empty_for_tests(),
            "step {step}: empty when chosen"
        );
        let started = Instant::now();
        loop {
            h.frame(&mut app, Default::default());
            assert!(!app.stage_empty_for_tests(), "step {step}: empty mid-open");
            if !app.is_busy() && app.is_photo_ready() {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
        h.settle(&mut app, Duration::from_secs(30));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every step of the desktop tour points at a part of the window that is on screen, at
/// a laptop's size and a large monitor's, so no step's card floats over nothing.
#[test]
fn every_desk_tour_step_has_something_to_point_at() {
    let dir = scratch_dir("desk-tour");
    let photo = dir.join("a.dng");
    write_dng(&photo, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.open_path(&h.gpu(), photo.clone());
    h.settle(&mut app, Duration::from_secs(30));
    for size in [egui::vec2(1280.0, 720.0), egui::vec2(1920.0, 1080.0)] {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        for step in 0..app.desk_tour_len() {
            app.show_desk_tour_step(step);
            h.frame_sized(&mut app, size, Default::default());
            h.frame_sized(&mut app, size, Default::default());
            let target = app.desk_tour_target();
            assert!(
                target.is_some_and(|t| t.is_positive() && screen.contains_rect(t)),
                "step {step} at {size:?} points at {target:?}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_next_photo_is_ready_before_it_is_chosen() {
    let dir = scratch_dir("prefetch");
    let (a, b, c) = (dir.join("a.dng"), dir.join("b.dng"), dir.join("c.dng"));
    for p in [&a, &b, &c] {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone(), c.clone()]);
    app.open_path(&h.gpu(), a.clone());
    h.settle(&mut app, Duration::from_secs(30));

    // A step on from A: on screen on this very call, with nothing to decode.
    app.open_path(&h.gpu(), b.clone());
    assert!(app.is_photo_ready(), "B was prepared while A was open");
    // C was not: it decodes.
    app.open_path(&h.gpu(), c.clone());
    assert!(!app.is_photo_ready());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(c.as_path()));
    assert!(app.is_photo_ready());
    assert_eq!(app.error(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clear_shelf_removes_all_and_undo_restores_all() {
    let dir = scratch_dir("clear-shelf");
    let (a, b, c) = (dir.join("a.dng"), dir.join("b.dng"), dir.join("c.dng"));
    for p in [&a, &b, &c] {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone(), c.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.shelf.len(), 3);

    app.clear_shelf();
    assert_eq!(app.shelf.len(), 0);
    assert_eq!(app.selection.count(), 0);

    app.undo_remove_from_shelf();
    assert_eq!(app.shelf.len(), 3);
    let order: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
    assert_eq!(
        order,
        vec![a, b, c],
        "all photos restored back to shelf in order"
    );
    h.settle(&mut app, Duration::from_secs(30));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A platform with somewhere to keep settings, and nothing else.
struct RememberingPlatform(PathBuf);

impl Platform for RememberingPlatform {
    fn request(&mut self, _request: Request) {}
    fn poll(&mut self) -> Vec<Response> {
        Vec::new()
    }
    fn settings_dir(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

#[test]
fn the_shelf_and_the_open_photo_come_back_on_the_next_launch() {
    let dir = scratch_dir("session");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        // A first run: skip the welcome, which takes the keys while it shows.
        h.frame(&mut app, key(egui::Key::Escape));
        app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
        h.settle(&mut app, Duration::from_secs(30));
        app.open_path(&h.gpu(), b.clone());
        h.settle(&mut app, Duration::from_secs(30));
        app.set_ui_scale(1.15);
        app.shutdown();
    }
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings)));
    h.settle(&mut app, Duration::from_secs(30));
    let shelf: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
    assert_eq!(shelf, vec![a, b.clone()]);
    assert_eq!(
        app.loaded_path(),
        Some(b.as_path()),
        "the photo left open is open"
    );
    assert!(
        (h.ctx.zoom_factor() - 1.15).abs() < 1e-3,
        "the text size came back"
    );
    assert_eq!(
        app.error(),
        None,
        "a clean shutdown leaves no unclean-exit notice"
    );
    h.ctx.set_zoom_factor(1.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn question_mark_shows_the_shortcuts_and_keys_wait_behind_it() {
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    let text = |t: &str| egui::RawInput {
        events: vec![egui::Event::Text(t.into())],
        ..Default::default()
    };
    h.frame(&mut app, text("?"));
    assert!(app.shortcuts_open);
    // Behind the sheet a shortcut does nothing but the sheet's own keys.
    let split = app.split_active;
    h.frame(&mut app, key(egui::Key::Backslash));
    assert_eq!(app.split_active, split);
    assert!(app.shortcuts_open);
    h.frame(&mut app, key(egui::Key::Escape));
    assert!(!app.shortcuts_open);
    h.frame(&mut app, key(egui::Key::F1));
    assert!(app.shortcuts_open);
    h.frame(&mut app, text("?"));
    assert!(!app.shortcuts_open);
}

#[test]
fn same_as_previous_carries_the_last_photos_look_but_not_its_framing() {
    let dir = scratch_dir("previous");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert!(
        !app.can_same_as_previous(),
        "the first photo has no previous"
    );

    app.edit(|s| {
        s.exposure.params.ev = 0.7;
        s.geometry.rotate_right();
    });
    app.open_path(&h.gpu(), b.clone());
    h.settle(&mut app, Duration::from_secs(30));
    let framing = app.stack().geometry;
    app.same_as_previous();
    assert_eq!(app.stack().exposure.params.ev, 0.7);
    assert_eq!(app.stack().geometry, framing, "B keeps its own rotation");
    assert!(app.undo(), "one undo step");
    assert_eq!(app.stack().exposure.params.ev, 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_deleted_snapshot_comes_back_from_the_notice() {
    let dir = scratch_dir("snapdelete");
    let a = dir.join("a.dng");
    write_dng(&a, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.take_snapshot("one");
    app.edit(|s| s.exposure.params.ev = 0.3);
    app.take_snapshot("two");
    app.delete_snapshot(0);
    assert_eq!(app.snapshots.len(), 1);
    assert_eq!(
        photo_engine::load_sidecar_full(&a)
            .unwrap()
            .unwrap()
            .snapshots
            .len(),
        1
    );
    app.undo_delete_snapshot();
    let names: Vec<&str> = app.snapshots.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["one", "two"], "back where it was");
    assert_eq!(
        photo_engine::load_sidecar_full(&a)
            .unwrap()
            .unwrap()
            .snapshots
            .len(),
        2
    );
    app.recall_snapshot(0);
    assert_eq!(app.stack().exposure.params.ev, 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_photo_stays_on_the_shelf_and_the_filter_comes_back() {
    let dir = scratch_dir("missing");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        // A first run: skip the welcome, which takes the keys while it shows.
        h.frame(&mut app, key(egui::Key::Escape));
        app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
        h.settle(&mut app, Duration::from_secs(30));
        app.filter.sort_descending = true;
        app.shutdown();
    }
    // The drive with b on it is unplugged.
    std::fs::remove_file(&b).unwrap();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings)));
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.shelf.len(), 2, "b is still shelved");
    let missing: Vec<bool> = app.shelf.iter().map(|it| it.missing).collect();
    assert_eq!(missing, [false, true]);
    assert!(app.filter.sort_descending, "the sort came back");
    // Opening it says why instead of failing a decode; stepping goes past it.
    app.open_path(&h.gpu(), b.clone());
    assert_eq!(app.loaded_path(), Some(a.as_path()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_screen_reader_is_told_what_each_control_is() {
    let dir = scratch_dir("accesskit");
    let a = dir.join("a.dng");
    write_dng(&a, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    h.ctx.enable_accesskit();
    h.frame(&mut app, Default::default());
    let output = h.frame(&mut app, Default::default());
    let update = output
        .platform_output
        .accesskit_update
        .expect("a tree once a reader asked");
    let labels: Vec<(String, Option<f64>)> = update
        .nodes
        .iter()
        .filter_map(|(_, n)| n.label().map(|l| (l.to_string(), n.numeric_value())))
        .collect();
    let has = |want: &str| labels.iter().any(|(l, _)| l == want);
    for want in ["Export", "Duckfoot menu", "a.dng"] {
        assert!(has(want), "no {want:?} among {labels:?}");
    }
    // A slider says its name and its value, not its position along the rail.
    let temp = labels
        .iter()
        .find(|(l, _)| l == "temp (K)")
        .expect("the WB slider");
    assert!(temp.1.is_some_and(|v| v > 1000.0), "{temp:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_first_run_welcomes_once_and_enter_starts_the_tour() {
    let dir = scratch_dir("welcome");
    let settings = dir.join("settings");
    let h = Headless::new();
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        assert!(app.welcome_showing(), "a first run opens on the welcome");
        h.frame(&mut app, key(egui::Key::Enter));
        assert!(!app.welcome_showing());
        assert_eq!(app.desk_tour_showing(), Some(0), "Enter takes the tour");
        // Esc ends the tour, which counts as seen.
        h.frame(&mut app, key(egui::Key::Escape));
        assert_eq!(app.desk_tour_showing(), None);
        app.shutdown();
    }
    let app = PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings)));
    assert!(!app.welcome_showing(), "the welcome shows once");
    // Without settings every run would be the first, so none is.
    let app = PhotoApp::with_platform(&h.gpu(), Box::new(photo_app::platform::NoPlatform));
    assert!(!app.welcome_showing());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ctrl_e_opens_the_export_settings_and_they_are_remembered() {
    let dir = scratch_dir("exportsettings");
    let settings = dir.join("settings");
    let a = dir.join("a.dng");
    write_dng(&a, 320, 214);
    let h = Headless::new();
    let ctrl_e = egui::RawInput {
        events: vec![
            egui::Event::ModifiersChanged(egui::Modifiers::COMMAND),
            egui::Event::Key {
                key: egui::Key::E,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
        ],
        ..Default::default()
    };
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        // A first run: skip the welcome, which takes the keys while it shows.
        h.frame(&mut app, key(egui::Key::Escape));
        app.add_to_shelf(&h.gpu(), vec![a.clone()]);
        h.settle(&mut app, Duration::from_secs(30));
        h.frame(&mut app, ctrl_e);
        assert!(app.export_dialog_open);
        h.frame(
            &mut app,
            pointer(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]),
        );
        h.frame(&mut app, key(egui::Key::Escape));
        assert!(!app.export_dialog_open);
        app.export_settings.format = photo_engine::ExportFormat::Tiff;
        app.export_settings.depth = photo_engine::BitDepth::Sixteen;
        app.export_settings.sizing = photo_engine::Resize::LongEdge(3000);
        app.shutdown();
    }
    let app = PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings)));
    assert_eq!(app.export_settings.format, photo_engine::ExportFormat::Tiff);
    assert_eq!(app.export_settings.depth, photo_engine::BitDepth::Sixteen);
    assert_eq!(
        app.export_settings.sizing,
        photo_engine::Resize::LongEdge(3000)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn paste_carries_only_the_chosen_modules_and_the_choice_is_remembered() {
    let dir = scratch_dir("selectivepaste");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let ctrl_shift_v = egui::RawInput {
        events: vec![
            egui::Event::ModifiersChanged(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT),
            egui::Event::Key {
                key: egui::Key::V,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            },
        ],
        ..Default::default()
    };
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        // A first run: skip the welcome, which takes the keys while it shows.
        h.frame(&mut app, key(egui::Key::Escape));
        app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
        h.settle(&mut app, Duration::from_secs(30));
        h.frame(&mut app, ctrl_shift_v);
        assert!(app.paste_picker_open);
        h.frame(
            &mut app,
            pointer(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]),
        );
        // Behind the picker, keys wait; Esc closes it.
        h.frame(&mut app, key(egui::Key::ArrowRight));
        assert_eq!(app.loaded_path(), Some(a.as_path()));
        h.frame(&mut app, key(egui::Key::Escape));
        assert!(!app.paste_picker_open);

        app.edit(|s| {
            s.exposure.params.ev = 0.8;
            s.vignette.enabled = true;
            s.vignette.params.amount = -0.5;
            s.geometry.rotate_right();
        });
        app.copy_adjustments();
        app.paste_set
            .set(photo_app::InspectorSectionId::Vignette, false);
        app.paste_set
            .set(photo_app::InspectorSectionId::Geometry, true);
        app.open_path(&h.gpu(), b.clone());
        h.settle(&mut app, Duration::from_secs(30));
        app.paste_adjustments();
        assert_eq!(app.stack().exposure.params.ev, 0.8);
        assert!(!app.stack().vignette.enabled, "the vignette was left out");
        assert_eq!(
            app.stack().geometry.quarter_turns,
            1,
            "the framing was asked for"
        );
        app.shutdown();
    }
    let app = PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings)));
    assert!(!app
        .paste_set
        .carries(photo_app::InspectorSectionId::Vignette));
    assert!(app
        .paste_set
        .carries(photo_app::InspectorSectionId::Geometry));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_saved_preset_applies_elsewhere_survives_a_restart_and_can_go() {
    let dir = scratch_dir("userpresets");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        // A first run: skip the welcome, which takes the keys while it shows.
        h.frame(&mut app, key(egui::Key::Escape));
        app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
        h.settle(&mut app, Duration::from_secs(30));
        app.edit(|s| {
            s.vibrance.enabled = true;
            s.vibrance.params.vibrance = 0.3;
            s.exposure.params.ev = 1.2;
        });
        app.paste_set
            .set(photo_app::InspectorSectionId::Exposure, false);
        app.save_user_preset("Soft colour");
        assert_eq!(app.user_presets.len(), 1);
        app.open_path(&h.gpu(), b.clone());
        h.settle(&mut app, Duration::from_secs(30));
        app.apply_user_preset(0);
        assert!(app.stack().vibrance.enabled);
        assert_eq!(
            app.stack().exposure.params.ev,
            0.0,
            "exposure was not carried"
        );
        assert!(app.undo(), "one undo step");
        assert!(!app.stack().vibrance.enabled);
        app.shutdown();
    }
    let mut app =
        PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
    h.frame(&mut app, Default::default());
    assert_eq!(app.user_presets.len(), 1);
    assert_eq!(app.user_presets[0].1.name, "Soft colour");
    // A file from elsewhere comes in under its own name.
    let file = dir.join("shared.duckfoot-preset");
    std::fs::write(
        &file,
        photo_app::user_presets::UserPreset::new(
            "Shared",
            Default::default(),
            &photo_engine::PhotoStack::default(),
        )
        .to_json(),
    )
    .unwrap();
    app.import_preset(&file);
    let names: Vec<String> = app
        .user_presets
        .iter()
        .map(|(_, p)| p.name.clone())
        .collect();
    assert_eq!(names, ["Shared", "Soft colour"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_chosen_mask_is_dragged_on_the_stage_in_one_undo_step() {
    use photo_engine::local::{Mask, Shape};
    let dir = scratch_dir("masks");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| {
        s.local.enabled = true;
        let mut m = Mask::radial([0.5, 0.5], 0.1);
        m.adjust.exposure = 1.0;
        s.local.params.masks.push(m);
    });
    app.selected_mask = Some(0);
    h.frame(&mut app, Default::default());
    let frame = app.stage_frame().expect("the stage is drawn");
    let centre = frame.center();
    let undo_depth = app.history_len();
    drag(&h, &mut app, centre, centre + egui::vec2(60.0, 0.0));
    let Shape::Radial { centre: c, .. } = app.stack().local.params.masks[0].shape else {
        panic!("not radial")
    };
    let want = 0.5 + 60.0 / frame.width();
    assert!(
        (c[0] - want).abs() < 0.02 && (c[1] - 0.5).abs() < 0.02,
        "moved to {c:?}"
    );
    assert_eq!(
        app.history_len(),
        undo_depth + 1,
        "one undo step for the drag"
    );
    // Esc puts the handles away; a drag then pans or does nothing, never moves it.
    h.frame(&mut app, key(egui::Key::Escape));
    assert_eq!(app.selected_mask, None);
    let before = app.stack().local.params.masks[0].clone();
    drag(&h, &mut app, centre, centre + egui::vec2(60.0, 0.0));
    assert_eq!(app.stack().local.params.masks[0], before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_brush_mask_is_painted_by_dragging_and_erased_the_same_way() {
    use photo_engine::local::{Mask, Shape};
    let dir = scratch_dir("brush");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| {
        s.local.enabled = true;
        s.local.params.masks.push(Mask::brush());
    });
    app.selected_mask = Some(0);
    h.frame(&mut app, Default::default());
    let frame = app.stage_frame().expect("the stage is drawn");
    let dabs = |app: &PhotoApp| match &app.stack().local.params.masks[0].shape {
        Shape::Brush { dabs } => dabs.clone(),
        _ => panic!("not a brush"),
    };
    let depth = app.history_len();
    let (a, b) = (
        frame.center() - egui::vec2(80.0, 0.0),
        frame.center() + egui::vec2(80.0, 0.0),
    );
    drag(&h, &mut app, a, b);
    let painted = dabs(&app);
    assert!(painted.len() > 5, "{} dabs", painted.len());
    assert!(painted.iter().all(|d| !d.erase));
    assert_eq!(app.history_len(), depth + 1, "a stroke is one undo step");
    // Along the drag, left to right.
    assert!(painted.first().unwrap().at[0] < painted.last().unwrap().at[0]);

    app.brush.erase = true;
    drag(&h, &mut app, a, b);
    let after = dabs(&app);
    assert!(after.len() > painted.len());
    assert!(after[painted.len()..].iter().all(|d| d.erase));
    assert!(app.undo());
    assert_eq!(dabs(&app), painted);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tap_heals_a_spot_and_its_source_can_be_dragged() {
    let dir = scratch_dir("heal");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.healing = true;
    h.frame(&mut app, Default::default());
    let frame = app.stage_frame().expect("the stage is drawn");
    let at = frame.center() + egui::vec2(-40.0, 10.0);
    let depth = app.history_len();
    tap(&h, &mut app, egui::vec2(1440.0, 900.0), at);
    h.frame(&mut app, Default::default());
    let spots = &app.stack().heal.params.spots;
    assert_eq!(spots.len(), 1, "the tap healed nothing");
    assert!(app.stack().heal.enabled);
    assert_eq!(app.selected_spot, Some(0));
    assert_eq!(app.history_len(), depth + 1);
    let spot = spots[0];
    let want = [
        (at.x - frame.left()) / frame.width(),
        (at.y - frame.top()) / frame.height(),
    ];
    assert!((spot.dst[0] - want[0]).abs() < 0.01 && (spot.dst[1] - want[1]).abs() < 0.01);

    // Its source, dragged, moves; the spot stays.
    let src = egui::pos2(
        frame.left() + spot.src[0] * frame.width(),
        frame.top() + spot.src[1] * frame.height(),
    );
    drag(&h, &mut app, src, src + egui::vec2(0.0, 30.0));
    let moved = app.stack().heal.params.spots[0];
    assert_eq!(moved.dst, spot.dst);
    assert!(
        moved.src[1] > spot.src[1] + 0.02,
        "{:?} -> {:?}",
        spot.src,
        moved.src
    );
    h.frame(&mut app, key(egui::Key::Escape));
    assert!(!app.healing);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_fixed_aspect_holds_through_handles_and_a_drag_outside_straightens() {
    use photo_app::crop_tool::Aspect;
    let dir = scratch_dir("cropaspect");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));

    h.frame(&mut app, key(egui::Key::C));
    app.set_crop_aspect(Aspect::Ratio(1, 1));
    h.frame(&mut app, Default::default());
    let frame = app.stage_frame().expect("the stage drew the frame");
    let square = |c: photo_engine::Crop| (c.width * 640.0) / (c.height * 426.0);
    let c = app.stack().geometry.crop;
    assert!((square(c) - 1.0).abs() < 0.01, "{c:?}");

    // The bottom-right corner, dragged up and in: still square, top-left where it was.
    let corner = frame.min
        + egui::vec2(
            (c.x + c.width) * frame.width(),
            (c.y + c.height) * frame.height(),
        );
    drag(&h, &mut app, corner, corner - egui::vec2(60.0, 20.0));
    let resized = app.stack().geometry.crop;
    assert!((square(resized) - 1.0).abs() < 0.02, "{resized:?}");
    assert!(resized.width < c.width);
    assert!((resized.x - c.x).abs() < 1e-3 && (resized.y - c.y).abs() < 1e-3);

    // X turns the shape; a square turned is a square.
    h.frame(&mut app, key(egui::Key::X));
    assert!((square(app.stack().geometry.crop) - 1.0).abs() < 0.02);
    app.set_crop_aspect(Aspect::Ratio(3, 2));
    h.frame(&mut app, key(egui::Key::X));
    assert_eq!(app.crop_aspect, Aspect::Ratio(2, 3));

    // Outside the crop, a drag turns the photo, as its own undo step.
    let left = egui::pos2(frame.left() + 6.0, frame.center().y);
    drag(&h, &mut app, left, left + egui::vec2(0.0, 60.0));
    let turned = app.stack().geometry.straighten_deg;
    assert!(turned.abs() > 1.0, "straighten {turned}");
    h.frame(&mut app, key(egui::Key::Enter));
    assert!(!app.is_cropping());
    assert!(app.undo(), "the crop session");
    assert!(app.undo(), "the turn");
    assert_eq!(app.stack().geometry.straighten_deg, 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn w_then_a_click_on_the_photo_takes_one_white_balance_pick() {
    let dir = scratch_dir("eyedropper");
    let raw = dir.join("a.dng");
    write_dng(&raw, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    h.frame(&mut app, Default::default());
    let before = app.stack().white_balance.clone();

    h.frame(&mut app, key(egui::Key::W));
    assert!(app.picking_wb);
    // A quarter across: the ramp's middle has red near its clip once balanced, which the
    // dropper rightly refuses.
    let frame = app.stage_frame().expect("the stage drew the frame");
    let at = egui::pos2(frame.left() + frame.width() * 0.25, frame.center().y);
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    h.frame(
        &mut app,
        pointer(vec![egui::Event::PointerMoved(at), button(true)]),
    );
    h.frame(&mut app, pointer(vec![button(false)]));
    h.frame(&mut app, Default::default());
    assert!(!app.picking_wb, "one pick, then the dropper is put down");
    // The headless device has no GPU behind it, so the patch reads back empty and the pick
    // is refused (the GPU suite checks the balance it finds); the click was taken as a pick.
    let said = app.status_notification.as_ref().map(|(m, _)| m.as_str());
    assert!(matches!(said, Some(m) if m.contains("balance")), "{said:?}");
    assert_eq!(
        app.stack().white_balance,
        before,
        "a refused pick changes nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every pair of widgets drawn over one another on the page: egui's own record of the
/// last frame, each widget's hit area clipped to what is visible. Floating layers (windows,
/// menus, tooltips, toasts) sit over the page by design and are left out, and a widget
/// wholly inside another (a button in its panel) is containment, not overlap.
fn overlapping_controls(h: &Headless, app: &mut PhotoApp, size: egui::Vec2) -> Vec<String> {
    overlaps_in(h, app, size, false)
}

/// [`overlapping_controls`]; with `same_layer`, only widgets on one layer are compared, so
/// an open dialog is checked against itself and not against the page it floats over.
fn overlaps_in(
    h: &Headless,
    app: &mut PhotoApp,
    size: egui::Vec2,
    same_layer: bool,
) -> Vec<String> {
    h.ctx.enable_accesskit();
    // Settled: the phone layout places its parts by where they were the frame before,
    // and its sheet eases to its height.
    for _ in 0..12 {
        h.frame_sized(app, size, Default::default());
    }
    let output = h.frame_sized(app, size, Default::default());
    // Names from the accessibility tree, for a readable report.
    let names: std::collections::HashMap<u64, String> = output
        .platform_output
        .accesskit_update
        .map(|u| {
            u.nodes
                .iter()
                .filter_map(|(id, n)| n.label().map(|l| (id.0, l.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let name = |id: egui::Id| {
        names
            .get(&id.value())
            .cloned()
            .unwrap_or_else(|| format!("{id:?}"))
    };
    // What is drawn, not where a finger may land: `widgets::allocate_control` gives a
    // touch control a hit area (its id `.with("hit")`) grown past what it paints, which
    // may reach under a neighbour, as touch targets are meant to; egui gives the tap to
    // the nearest. Those are left out and the painted rectangle compared instead.
    let widgets: Vec<(egui::Id, egui::Rect, egui::LayerId)> = h.ctx.viewport(|v| {
        let all: Vec<&egui::WidgetRect> = v
            .prev_pass
            .widgets
            .layers()
            .filter(|(layer, _)| {
                matches!(layer.order, egui::Order::Background | egui::Order::Middle)
            })
            .flat_map(|(_, ws)| ws.iter())
            .collect();
        let hits: std::collections::HashSet<egui::Id> =
            all.iter().map(|w| w.id.with("hit")).collect();
        all.into_iter()
            // Resize grips (the panels', the phone's side sheet's) are thin strips laid
            // along an edge, over what they resize, on purpose.
            .filter(|w| w.interact_rect.width().min(w.interact_rect.height()) > 12.0)
            .filter(|w| w.interact_rect.is_positive() && !hits.contains(&w.id))
            .map(|w| (w.id, w.interact_rect, w.layer_id))
            .collect()
    });
    let mut out = Vec::new();
    for (i, (ida, a, la)) in widgets.iter().enumerate() {
        for (idb, b, lb) in &widgets[i + 1..] {
            if same_layer && la != lb {
                continue;
            }
            let o = a.intersect(*b);
            // Within a point: a frame and the scroll area inside it can differ by the
            // hairline between them.
            let contains =
                |outer: &egui::Rect, inner: &egui::Rect| outer.expand(1.5).contains_rect(*inner);
            let contained = contains(a, b) || contains(b, a);
            // A resizable window's corner grips: small squares centred on its corners.
            let corner_grip = |grip: &egui::Rect, of: &egui::Rect| {
                grip.width() <= 24.0
                    && grip.height() <= 24.0
                    && [
                        of.left_top(),
                        of.right_top(),
                        of.left_bottom(),
                        of.right_bottom(),
                    ]
                    .iter()
                    .any(|c| (grip.center() - *c).length() < 2.0)
            };
            let contained = contained || corner_grip(a, b) || corner_grip(b, a);
            if o.width() > 1.5 && o.height() > 1.5 && !contained {
                out.push(format!(
                    "{:?} {a:?} overlaps {:?} {b:?}",
                    name(*ida),
                    name(*idb)
                ));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn no_controls_overlap_on_any_screen() {
    let dir = scratch_dir("overlap");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    let mut found = Vec::new();
    let mut check = |app: &mut PhotoApp, what: &str, size: egui::Vec2| {
        for o in overlapping_controls(&h, app, size) {
            found.push(format!("{what} {size:?}: {o}"));
        }
    };
    let desktops = [
        egui::vec2(1440.0, 900.0),
        egui::vec2(1280.0, 720.0),
        egui::vec2(1024.0, 768.0),
    ];
    for size in desktops {
        check(&mut app, "desktop", size);
    }
    app.looks_open = true;
    app.info_open = true;
    // Soft proofing, its gamut chip beside it on the stage toolbar.
    app.proofing = true;
    for size in desktops {
        check(&mut app, "looks + info + proofing", size);
    }
    app.proofing = false;
    app.preset_draft = Some("Evening".into());
    for size in desktops {
        check(&mut app, "looks + naming a preset", size);
    }
    app.preset_draft = None;
    app.looks_open = false;
    app.info_open = false;
    // A local mask chosen, its card open, and its handles on the stage.
    app.edit(|s| {
        s.local.enabled = true;
        s.local
            .params
            .masks
            .push(photo_engine::local::Mask::radial([0.5, 0.5], 0.15));
        s.local
            .params
            .masks
            .push(photo_engine::local::Mask::linear([0.5, 0.0], [0.5, 0.4]));
        s.local
            .params
            .masks
            .push(photo_engine::local::Mask::brush());
    });
    app.selected_mask = Some(0);
    let layout = app.inspector_sections.clone();
    for s in &mut app.inspector_sections {
        s.collapsed = s.id != photo_app::InspectorSectionId::Local;
    }
    for size in desktops {
        check(&mut app, "a mask chosen", size);
    }
    app.compact_tab = Some(Tab::Edit);
    app.compact_module = photo_app::InspectorSectionId::Local;
    for size in [egui::vec2(412.0, 892.0), egui::vec2(360.0, 740.0)] {
        check(&mut app, "phone, a mask chosen", size);
    }
    app.selected_mask = Some(2);
    for size in [egui::vec2(412.0, 892.0), egui::vec2(360.0, 740.0)] {
        check(&mut app, "phone, a brush chosen", size);
    }
    app.compact_tab = None;
    app.selected_mask = None;
    // Healing, with a spot chosen.
    app.edit(|s| {
        s.heal.enabled = true;
        s.heal
            .params
            .spots
            .push(photo_engine::heal::Spot::new([0.4, 0.5], [0.6, 0.5], 0.02));
    });
    app.healing = true;
    app.selected_spot = Some(0);
    for s in &mut app.inspector_sections {
        s.collapsed = s.id != photo_app::InspectorSectionId::Heal;
    }
    for size in desktops {
        check(&mut app, "healing", size);
    }
    app.compact_tab = Some(Tab::Edit);
    app.compact_module = photo_app::InspectorSectionId::Heal;
    for size in [egui::vec2(412.0, 892.0), egui::vec2(360.0, 740.0)] {
        check(&mut app, "phone, healing", size);
    }
    app.compact_tab = None;
    app.healing = false;
    app.selected_spot = None;
    app.inspector_sections = layout;
    // Every card open at once, scrolled through by the detector's clip.
    let layout = app.inspector_sections.clone();
    for s in &mut app.inspector_sections {
        s.collapsed = false;
        s.visible = true;
    }
    for size in desktops {
        check(&mut app, "every card open", size);
    }
    app.inspector_sections = layout;
    app.begin_crop();
    for size in desktops {
        check(&mut app, "cropping", size);
    }
    h.frame(&mut app, key(egui::Key::Escape));
    // The phone, upright and on its side, with each sheet open.
    for tab in Tab::ALL {
        app.compact_tab = Some(tab);
        for size in [
            egui::vec2(412.0, 892.0),
            egui::vec2(892.0, 412.0),
            egui::vec2(360.0, 740.0),
        ] {
            check(&mut app, tab.label(), size);
        }
    }
    // The Presets sheet naming a preset.
    app.compact_tab = Some(Tab::Presets);
    app.preset_draft = Some("Evening".into());
    for size in [egui::vec2(412.0, 892.0), egui::vec2(360.0, 740.0)] {
        check(&mut app, "presets + naming", size);
    }
    app.preset_draft = None;
    // The Export sheet with the paste picker open.
    app.compact_tab = Some(Tab::Export);
    app.paste_picker_open = true;
    for size in [egui::vec2(412.0, 892.0), egui::vec2(360.0, 740.0)] {
        check(&mut app, "export + paste picker", size);
    }
    app.paste_picker_open = false;
    // The Library sheet with the photo's info card open.
    app.compact_tab = Some(Tab::Library);
    app.info_open = true;
    for size in [egui::vec2(412.0, 892.0), egui::vec2(360.0, 740.0)] {
        check(&mut app, "library + info", size);
    }
    app.info_open = false;
    // Each module on its own, on the narrowest phone.
    app.compact_tab = Some(Tab::Edit);
    for &id in photo_app::InspectorSectionId::all() {
        app.compact_module = id;
        check(&mut app, id.title(), egui::vec2(360.0, 740.0));
    }
    app.compact_tab = None;
    check(&mut app, "phone, no sheet", egui::vec2(412.0, 892.0));

    // Dialogs, each against itself.
    let mut in_dialog = |app: &mut PhotoApp, what: &str, size: egui::Vec2| {
        for o in overlaps_in(&h, app, size, true) {
            found.push(format!("{what} {size:?}: {o}"));
        }
    };
    app.export_dialog_open = true;
    for size in desktops {
        in_dialog(&mut app, "export dialog", size);
    }
    app.export_dialog_open = false;
    app.batch_dialog_open = true;
    for size in desktops {
        in_dialog(&mut app, "batch dialog", size);
    }
    app.batch_dialog_open = false;
    app.shortcuts_open = true;
    for size in desktops {
        in_dialog(&mut app, "shortcuts", size);
    }
    app.shortcuts_open = false;
    app.paste_picker_open = true;
    for size in desktops {
        in_dialog(&mut app, "paste picker", size);
    }
    app.paste_picker_open = false;
    for f in &found {
        eprintln!("{f}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(found.is_empty(), "{} overlaps", found.len());
}

#[test]
fn straightening_keeps_the_crop_on_the_photo_unless_told_not_to() {
    use photo_app::crop_tool::covered;
    let dir = scratch_dir("constrain");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));

    app.edit(|s| s.geometry.straighten_deg = 8.0);
    h.frame(&mut app, Default::default());
    let c = app.stack().geometry.crop;
    assert!(!c.is_full_frame(), "the corners would show");
    assert!(covered(c, 8.0, (640.0, 426.0)), "{c:?}");
    // One edit: undo takes back the turn and the crop it caused together.
    assert!(app.undo());
    h.frame(&mut app, Default::default());
    assert!(app.stack().geometry.crop.is_full_frame());
    assert_eq!(app.stack().geometry.straighten_deg, 0.0);

    app.set_constrain_crop(false);
    app.edit(|s| s.geometry.straighten_deg = 8.0);
    h.frame(&mut app, Default::default());
    assert!(
        app.stack().geometry.crop.is_full_frame(),
        "left as it is when off"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_reaches_back_past_a_restart() {
    let dir = scratch_dir("persistent-undo");
    let raw = dir.join("a.dng");
    let settings = dir.join("settings");
    write_dng(&raw, 320, 214);
    let h = Headless::new();
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        // A first run: skip the welcome, which takes the keys while it shows.
        h.frame(&mut app, key(egui::Key::Escape));
        app.open_path(&h.gpu(), raw.clone());
        h.settle(&mut app, Duration::from_secs(30));
        app.edit(|s| s.exposure.params.ev = 0.5);
        app.edit(|s| s.exposure.params.ev = 1.0);
        app.shutdown();
    }
    let mut app =
        PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
    h.frame(&mut app, Default::default());
    app.open_path(&h.gpu(), raw.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.stack().exposure.params.ev, 1.0);
    assert!(app.undo(), "the saved history came back");
    assert_eq!(app.stack().exposure.params.ev, 0.5);
    assert!(app.undo());
    assert_eq!(app.stack().exposure.params.ev, 0.0);
    assert!(!app.undo(), "and no further than the first edit");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_virtual_copy_is_edited_apart_and_found_again_with_its_folder() {
    let dir = scratch_dir("virtual-copies");
    let raw = dir.join("a.dng");
    let settings = dir.join("settings");
    write_dng(&raw, 320, 214);
    let h = Headless::new();
    let mut app =
        PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| s.exposure.params.ev = 0.5);
    app.make_virtual_copy(&h.gpu(), &raw);
    h.settle(&mut app, Duration::from_secs(30));
    let copy = dir.join("a (v2).dng");
    assert_eq!(app.loaded_path(), Some(copy.as_path()));
    assert_eq!(app.error(), None, "the copy opens its photo");
    assert_eq!(
        app.stack().exposure.params.ev,
        0.5,
        "starts from the photo's edits"
    );
    assert!(!app.undo(), "with a history of its own");
    app.edit(|s| s.exposure.params.ev = -1.0);
    let names: Vec<_> = app.shelf.iter().map(|it| it.name.clone()).collect();
    assert_eq!(names, ["a.dng", "a (v2).dng"]);
    app.open_path(&h.gpu(), raw.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(
        app.stack().exposure.params.ev,
        0.5,
        "the photo kept its own"
    );
    app.shutdown();

    // A folder read again finds the copy from its sidecar, after its photo.
    let mut app =
        PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
    h.frame(&mut app, Default::default());
    app.open_session_folder(&h.gpu(), dir.clone());
    h.settle(&mut app, Duration::from_secs(30));
    let paths: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
    assert_eq!(paths, [raw.clone(), copy.clone()]);
    app.open_path(&h.gpu(), copy);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.stack().exposure.params.ev, -1.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_watched_folder_brings_in_new_photos_and_marks_gone_ones() {
    let dir = scratch_dir("watch");
    let settings = dir.join("settings");
    let roll = dir.join("roll");
    std::fs::create_dir_all(&roll).unwrap();
    let (a, b) = (roll.join("a.dng"), roll.join("b.dng"));
    write_dng(&a, 320, 214);
    let h = Headless::new();
    {
        let mut app =
            PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
        h.frame(&mut app, Default::default());
        // A first run: skip the welcome, which takes the keys while it shows.
        h.frame(&mut app, key(egui::Key::Escape));
        app.open_session_folder(&h.gpu(), roll.clone());
        h.settle(&mut app, Duration::from_secs(30));
        write_dng(&b, 320, 214);
        app.rescan_folders_now(&h.gpu());
        let paths: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
        assert_eq!(
            paths,
            [a.clone(), b.clone()],
            "the new photo joined the shelf"
        );
        // Taken off the shelf, it stays off: it is not new any more.
        app.remove_from_shelf(std::slice::from_ref(&b));
        app.rescan_folders_now(&h.gpu());
        assert_eq!(app.shelf.len(), 1);
        std::fs::remove_file(&a).unwrap();
        app.rescan_folders_now(&h.gpu());
        assert!(app.shelf[0].missing, "a photo whose file went is missing");
        write_dng(&a, 320, 214);
        app.rescan_folders_now(&h.gpu());
        assert!(!app.shelf[0].missing, "and back when it is");
        // A filter kept under a name.
        app.filter.rating = photo_app::dam::RatingFilter::MinStars(3);
        app.saved_filters
            .push(photo_app::dam::SavedFilter::new("keepers", &app.filter));
        app.shutdown();
    }
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings)));
    h.frame(&mut app, Default::default());
    assert_eq!(app.saved_filters.len(), 1);
    assert_eq!(app.saved_filters[0].name, "keepers");
    // The folder is still watched after a restart, once its listing (read off the UI
    // thread) is back: what it held then is the baseline, not news.
    h.settle(&mut app, Duration::from_secs(30));
    let c = roll.join("c.dng");
    write_dng(&c, 320, 214);
    app.rescan_folders_now(&h.gpu());
    assert!(app.shelf.iter().any(|it| it.path == c));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_opens_off_the_ui_thread_with_its_folders_and_marks() {
    let dir = scratch_dir("recursive");
    let settings = dir.join("settings");
    let roll = dir.join("roll");
    let (day1, day2, hidden) = (
        roll.join("day1"),
        roll.join("day1/evening"),
        roll.join(".cache"),
    );
    for d in [&day1, &day2, &hidden] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (a, b, c, h) = (
        roll.join("a.dng"),
        day1.join("b.dng"),
        day2.join("c.dng"),
        hidden.join("h.dng"),
    );
    for p in [&a, &b, &c, &h] {
        write_dng(p, 160, 107);
    }
    // b was labelled and rated before; its sidecar says so.
    photo_engine::update_sidecar(&b, |d| {
        d.metadata.rating = 3;
        d.metadata.color_label = Some("green".into());
    })
    .unwrap();
    let h_ = Headless::new();
    let mut app = PhotoApp::with_platform(&h_.gpu(), Box::new(RememberingPlatform(settings)));
    h_.frame(&mut app, Default::default());
    app.open_session_folder(&h_.gpu(), roll.clone());
    assert!(app.shelf.is_empty(), "the folder is read off the UI thread");
    h_.settle(&mut app, Duration::from_secs(30));
    let paths: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
    assert_eq!(
        paths,
        [a.clone(), b.clone(), c.clone()],
        "hidden folders are skipped"
    );
    let item = app.shelf.iter().find(|it| it.path == b).unwrap();
    assert!(!item.pending);
    assert_eq!(
        item.metadata.rating, 3,
        "its marks were read in the background"
    );

    // Shelved and marked at once, before its facts arrive: the label it had is kept.
    app.remove_from_shelf(std::slice::from_ref(&b));
    app.add_to_shelf(&h_.gpu(), vec![b.clone()]);
    assert!(app.shelf.iter().find(|it| it.path == b).unwrap().pending);
    app.selection.select_single(b.clone());
    app.set_rating_for_selection(5);
    h_.settle(&mut app, Duration::from_secs(30));
    let data = photo_engine::load_sidecar_full(&b).unwrap().unwrap();
    assert_eq!(data.metadata.rating, 5);
    assert_eq!(data.metadata.color_label.as_deref(), Some("green"));
    let item = app.shelf.get(&b).unwrap();
    assert_eq!(
        item.metadata.rating, 5,
        "the late read of its facts did not undo it"
    );
    assert_eq!(item.metadata.color_label.as_deref(), Some("green"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A phone's platform: photos picked are copied into a library of the app's own.
struct LibraryPlatform(PathBuf);

impl Platform for LibraryPlatform {
    fn request(&mut self, _request: Request) {}
    fn poll(&mut self) -> Vec<Response> {
        Vec::new()
    }
    fn library_dir(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

/// Frames until the Library screen has read the library.
fn storage_read(h: &Headless, app: &mut PhotoApp) -> Vec<PathBuf> {
    let started = Instant::now();
    loop {
        h.frame(app, Default::default());
        if let Some(entries) = app.storage.as_ref().and_then(|v| v.entries.as_ref()) {
            return entries.iter().map(|e| e.path.clone()).collect();
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the library was never read"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_library_lists_its_copies_and_deletes_them_but_not_the_open_one() {
    let dir = scratch_dir("library-storage");
    let library = dir.join("library");
    std::fs::create_dir_all(library.join("Camera")).unwrap();
    let (a, b, c) = (
        library.join("a.dng"),
        library.join("Camera/b.dng"),
        library.join("c.dng"),
    );
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    write_dng(&c, 320, 214);
    let h = Headless::new();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(LibraryPlatform(library.clone())));
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.open_path(&h.gpu(), b.clone());
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| s.exposure.params.ev = 0.5);
    app.make_virtual_copy(&h.gpu(), &b);
    h.settle(&mut app, Duration::from_secs(30));
    app.open_path(&h.gpu(), a.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert!(photo_engine::find_sidecar(&b).is_some());

    app.open_storage();
    let mut listed = storage_read(&h, &mut app);
    listed.sort();
    assert_eq!(listed, [b.clone(), a.clone(), c.clone()]);
    // Laid out without overlaps, upright and on the narrowest phone.
    app.compact_tab = Some(Tab::Library);
    for size in [egui::vec2(412.0, 892.0), egui::vec2(360.0, 740.0)] {
        let found = overlapping_controls(&h, &mut app, size);
        assert!(found.is_empty(), "library storage {size:?}: {found:?}");
    }

    // b goes with its sidecars and its copy; the open photo stays, however asked.
    app.delete_copies(&[a.clone(), b.clone()]);
    let listed = storage_read(&h, &mut app);
    assert!(!b.exists());
    assert!(photo_engine::find_sidecar(&b).is_none());
    assert!(photo_engine::find_sidecar(&library.join("Camera/b (v2).dng")).is_none());
    assert!(a.exists(), "the open photo is kept");
    let mut listed = listed;
    listed.sort();
    assert_eq!(listed, [a.clone(), c.clone()]);
    let shelved: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
    assert_eq!(
        shelved,
        std::slice::from_ref(&a),
        "b and its copy left the shelf"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Records the gesture exclusions the app asks for.
#[derive(Clone, Default)]
struct GesturePlatform(std::sync::Arc<std::sync::Mutex<Vec<Vec<[i32; 4]>>>>);

impl Platform for GesturePlatform {
    fn request(&mut self, _request: Request) {}
    fn poll(&mut self) -> Vec<Response> {
        Vec::new()
    }
    fn exclude_gestures(&mut self, rects: &[[i32; 4]]) {
        self.0.lock().unwrap().push(rects.to_vec());
    }
}

#[test]
fn the_phone_keeps_its_swipe_strips_from_the_system_back_gesture() {
    let dir = scratch_dir("gestures");
    let raw = dir.join("a.dng");
    write_dng(&raw, 320, 214);
    let h = Headless::new();
    let platform = GesturePlatform::default();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
    let phone = egui::vec2(412.0, 892.0);
    h.frame_sized(&mut app, phone, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.compact_tab = Some(Tab::Edit);
    // A tool open, with the row under it that steps between tools.
    app.compact_controls_open = true;
    for _ in 0..6 {
        h.frame_sized(&mut app, phone, Default::default());
    }
    let last = platform
        .0
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("asked once");
    let ppp = h.ctx.pixels_per_point();
    let height = (phone.y * ppp).round() as i32;
    // The tab bar along the bottom, full width, and the row stepping tools above it.
    assert_eq!(last.len(), 2, "{last:?}");
    assert!(
        last.iter().any(|r| r[3] >= height - 1 && r[0] <= 0),
        "{last:?}"
    );
    assert!(
        last.iter().all(|r| (r[3] - r[1]) as f32 <= 200.0 * ppp),
        "{last:?}"
    );
    // Asked only when they change.
    let asks = platform.0.lock().unwrap().len();
    h.frame_sized(&mut app, phone, Default::default());
    assert_eq!(platform.0.lock().unwrap().len(), asks);
    // A desktop-sized window takes nothing from the system.
    for _ in 0..3 {
        h.frame_sized(&mut app, egui::vec2(1280.0, 720.0), Default::default());
    }
    assert_eq!(platform.0.lock().unwrap().last(), Some(&Vec::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The native textures (the photo's) a frame's shapes draw with.
fn user_textures(output: &egui::FullOutput) -> Vec<egui::TextureId> {
    let mut ids: Vec<egui::TextureId> = output
        .shapes
        .iter()
        .map(|s| s.shape.texture_id())
        .filter(|id| matches!(id, egui::TextureId::User(_)))
        .collect();
    ids.dedup();
    ids
}

#[test]
fn a_new_surface_format_keeps_the_photo_and_its_edits() {
    let dir = scratch_dir("renderer-replaced");
    let raw = dir.join("a.dng");
    write_dng(&raw, 320, 214);
    let mut h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| s.exposure.params.ev = 0.7);
    let before = h.frame(&mut app, Default::default());
    assert!(!user_textures(&before).is_empty(), "the photo is drawn");

    // What the shell does when the window's surface changes format: a renderer and an
    // egui context of their own, and the app told so.
    h.renderer = RwLock::new(egui_wgpu::Renderer::new(
        &h.device,
        wgpu::TextureFormat::Bgra8Unorm,
        egui_wgpu::RendererOptions::default(),
    ));
    h.ctx = egui::Context::default();
    photo_app::theme::apply(&h.ctx);
    app.renderer_replaced();
    let mut after = h.frame(&mut app, Default::default());
    for _ in 0..3 {
        after = h.frame(&mut app, Default::default());
    }
    assert_eq!(app.loaded_path(), Some(raw.as_path()));
    assert_eq!(app.stack().exposure.params.ev, 0.7);
    let drawn = user_textures(&after);
    assert!(!drawn.is_empty(), "the photo is drawn again");
    let renderer = h.renderer.read().unwrap();
    for id in drawn {
        assert!(
            renderer.texture(&id).is_some(),
            "{id:?} is registered with the new renderer"
        );
    }
    drop(renderer);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_long_folder_read_shows_its_progress_and_can_be_cancelled() {
    let dir = scratch_dir("cancel-read");
    let _ = std::fs::remove_dir_all(&dir);
    // Hundreds of folders: the file thread asks whether to go on before each one, so a
    // cancel sent straight after the request lands long before the read is through.
    let png = {
        let mut bytes = Vec::new();
        image::RgbImage::new(4, 4)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    };
    for i in 0..300 {
        let sub = dir.join(format!("roll {i:03}"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.png"), &png).unwrap();
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    // Cancelled before a frame has passed: the file thread cannot have finished.
    app.open_session_folder(&h.gpu(), dir.clone());
    app.cancel_reading();
    h.settle(&mut app, Duration::from_secs(30));
    assert!(
        app.shelf.is_empty(),
        "a cancelled read shelves nothing: {} shelved, status {:?}",
        app.shelf.len(),
        app.status_notification
    );
    let said = app.status_notification.as_ref().map(|(m, _)| m.as_str());
    assert_eq!(said, Some("Stopped reading the folder"));

    // Asked again and left alone, it says how far it has got, then finishes.
    app.open_session_folder(&h.gpu(), dir.clone());
    h.frame(&mut app, Default::default());
    let said = app.status_notification.as_ref().map(|(m, _)| m.clone());
    assert!(
        said.as_deref()
            .is_some_and(|m| m.starts_with("Reading ") || m.starts_with("Added ")),
        "{said:?}"
    );
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(
        app.shelf.len(),
        256,
        "the first 256 folders that hold photos"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A finger down at the first point, through the rest a frame each (egui's clock moves
/// a sixtieth of a second a frame), held `still` frames at the end, then up.
fn touch_path(h: &Headless, app: &mut PhotoApp, points: &[egui::Pos2], still: usize) {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let first = points[0];
    let last = *points.last().unwrap();
    h.frame_sized(
        app,
        PORTRAIT,
        pointer(vec![egui::Event::PointerMoved(first)]),
    );
    h.frame_sized(app, PORTRAIT, pointer(vec![button(first, true)]));
    for p in &points[1..] {
        h.frame_sized(app, PORTRAIT, pointer(vec![egui::Event::PointerMoved(*p)]));
    }
    for _ in 0..still {
        h.frame_sized(app, PORTRAIT, Default::default());
    }
    h.frame_sized(app, PORTRAIT, pointer(vec![button(last, false)]));
    h.frame_sized(app, PORTRAIT, pointer(vec![egui::Event::PointerGone]));
}

/// `n` points from `from` to `to`.
fn line(from: egui::Pos2, to: egui::Pos2, n: usize) -> Vec<egui::Pos2> {
    (0..=n)
        .map(|i| from + (to - from) * (i as f32 / n as f32))
        .collect()
}

#[test]
fn on_a_phone_the_photo_is_the_edit_sheets_control() {
    let dir = scratch_dir("on-photo");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.compact_tab = Some(Tab::Edit);
    app.compact_module = photo_app::InspectorSectionId::Exposure;
    // In the grid of tools the photo is only the photo; inside one, it is its control.
    app.compact_controls_open = true;
    for _ in 0..6 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    assert_eq!(app.photo_value(), Some("EV"));
    let centre = egui::pos2(PORTRAIT.x / 2.0, 220.0);

    // Right across the photo, quickly: exposure goes up, in one undo step.
    let ev0 = app.stack().exposure.params.ev;
    touch_path(
        &h,
        &mut app,
        &line(
            centre - egui::vec2(120.0, 0.0),
            centre + egui::vec2(120.0, 0.0),
            8,
        ),
        0,
    );
    let ev1 = app.stack().exposure.params.ev;
    assert!(ev1 > ev0 + 0.5, "EV {ev0} → {ev1}");
    assert!(app.undo());
    assert_eq!(
        app.stack().exposure.params.ev,
        ev0,
        "one step undoes the whole slide"
    );
    assert!(app.redo());

    // Slowly, the same distance changes it a quarter as much.
    let before = app.stack().exposure.params.ev;
    touch_path(
        &h,
        &mut app,
        &line(centre, centre - egui::vec2(60.0, 0.0), 40),
        0,
    );
    let slow = before - app.stack().exposure.params.ev;
    // Fast, 60 points would be about 1 EV.
    assert!(slow > 0.0 && slow < 0.35, "a slow slide moved EV by {slow}");

    // Up to choose the next value, down for the one before.
    touch_path(
        &h,
        &mut app,
        &line(centre, centre - egui::vec2(0.0, 50.0), 8),
        0,
    );
    assert_eq!(app.photo_value(), Some("black"));
    touch_path(
        &h,
        &mut app,
        &line(centre, centre + egui::vec2(0.0, 50.0), 8),
        0,
    );
    assert_eq!(app.photo_value(), Some("EV"));

    // Double-tap: EV back where it started.
    touch_path(&h, &mut app, &[centre], 0);
    touch_path(&h, &mut app, &[centre], 0);
    assert_eq!(app.stack().exposure.params.ev, 0.0);

    // Held: the original shows until the finger lets go.
    let button = |pressed| egui::Event::PointerButton {
        pos: centre,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    h.frame_sized(
        &mut app,
        PORTRAIT,
        pointer(vec![egui::Event::PointerMoved(centre)]),
    );
    h.frame_sized(&mut app, PORTRAIT, pointer(vec![button(true)]));
    for _ in 0..40 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    assert!(app.showing_original());
    h.frame_sized(&mut app, PORTRAIT, pointer(vec![button(false)]));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    assert!(!app.showing_original());

    // A module with nothing to turn: a sideways flick on the photo moves to the next.
    app.compact_module = photo_app::InspectorSectionId::ToneCurve;
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    touch_path(
        &h,
        &mut app,
        &line(
            centre + egui::vec2(100.0, 0.0),
            centre - egui::vec2(100.0, 0.0),
            6,
        ),
        0,
    );
    assert_ne!(app.compact_module, photo_app::InspectorSectionId::ToneCurve);

    // Under the ruler, up and down walk Tune's Light, from one module to the next: three
    // steps up from exposure is past highlights and shadows, to whites.
    use photo_app::InspectorSectionId as M;
    app.choose_chip(Chip::Knob(M::Exposure, 0));
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    touch_path(
        &h,
        &mut app,
        &line(centre, centre - egui::vec2(0.0, 140.0), 14),
        0,
    );
    assert_eq!(app.current_chip(), Some(Chip::Knob(M::Tonal, 2)));
    assert_eq!(app.compact_module, M::Tonal);
    assert_eq!(app.photo_value(), Some("whites"));
    // …and sideways turns what it landed on.
    let whites = app.stack().tonal.params.whites;
    touch_path(
        &h,
        &mut app,
        &line(
            centre - egui::vec2(120.0, 0.0),
            centre + egui::vec2(120.0, 0.0),
            8,
        ),
        0,
    );
    assert!(app.stack().tonal.params.whites > whites);

    // Up to open the list, then the same finger left: the list's next tab, Colour, on
    // its first value. Right again, back to Light's first.
    let up = centre - egui::vec2(0.0, 50.0);
    let mut path = line(centre, up, 6);
    path.extend(line(up, up - egui::vec2(80.0, 0.0), 8));
    touch_path(&h, &mut app, &path, 0);
    assert_eq!(app.current_chip(), Some(Chip::Knob(M::WhiteBalance, 0)));
    let mut path = line(centre, up, 6);
    path.extend(line(up, up + egui::vec2(80.0, 0.0), 8));
    touch_path(&h, &mut app, &path, 0);
    assert_eq!(app.current_chip(), Some(Chip::Knob(M::Exposure, 0)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A phone's platform: one photo at a time, with settings kept between launches, and
/// (when it has one) a library its picked photos are copied into.
#[derive(Clone)]
struct PhonePlatform(
    PathBuf,
    std::sync::Arc<std::sync::Mutex<Vec<Response>>>,
    Option<PathBuf>,
);

impl Platform for PhonePlatform {
    fn request(&mut self, _request: Request) {}
    fn poll(&mut self) -> Vec<Response> {
        std::mem::take(&mut self.1.lock().unwrap())
    }
    fn settings_dir(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }
    fn library_dir(&self) -> Option<PathBuf> {
        self.2.clone()
    }
    fn single_photo(&self) -> bool {
        true
    }
}

/// Settle, then wait for a background export to finish.
fn settle_export(h: &Headless, app: &mut PhotoApp) {
    h.settle(app, Duration::from_secs(30));
    let started = Instant::now();
    while !app.export_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "export still running"
        );
        h.frame(app, Default::default());
        std::thread::sleep(Duration::from_millis(5));
    }
    h.frame(app, Default::default());
}

/// Wait until `path` is gone (the library's deletions run off the UI thread).
fn gone(h: &Headless, app: &mut PhotoApp, path: &Path) -> bool {
    let started = Instant::now();
    while path.exists() && started.elapsed() < Duration::from_secs(10) {
        h.frame(app, Default::default());
        std::thread::sleep(Duration::from_millis(5));
    }
    !path.exists()
}

/// A phone's photo editor keeps no gallery: once a photo is exported, its library copy
/// (and sidecar) goes as soon as another replaces it, in this session or the next. One
/// never exported, or edited since its export, stays, so its edits come back if it is
/// picked again.
#[test]
fn a_phone_deletes_an_exported_copy_once_it_is_left() {
    let dir = scratch_dir("exported-copies");
    let settings = dir.join("settings");
    let library = dir.join("library");
    let out = dir.join("out");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let (a, b, c) = (
        library.join("a.dng"),
        library.join("b.dng"),
        library.join("c.dng"),
    );
    for p in [&a, &b, &c] {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let answers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let platform = PhonePlatform(settings.clone(), answers.clone(), Some(library.clone()));
    let say = |r: Response| answers.lock().unwrap().push(r);
    {
        let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
        h.frame(&mut app, Default::default());

        // A, edited and exported; it stays while it is open.
        say(Response::OpenImage(a.clone()));
        h.settle(&mut app, Duration::from_secs(30));
        app.edit(|s| s.exposure.params.ev = 0.5);
        say(Response::ExportImage(out.join("a.jpg")));
        settle_export(&h, &mut app);
        assert!(out.join("a.jpg").exists(), "the export was written");
        assert!(a.exists(), "the open photo is kept");

        // B replaces it: A's copy and its sidecar go.
        say(Response::OpenImage(b.clone()));
        h.settle(&mut app, Duration::from_secs(30));
        assert!(gone(&h, &mut app, &a), "A's copy is deleted");
        assert!(photo_engine::find_sidecar(&a).is_none(), "…and its sidecar");
        assert_eq!(app.error(), None);

        // C replaces B, which was never exported: B stays, edits and all.
        app.edit(|s| s.exposure.params.ev = 0.25);
        say(Response::OpenImage(c.clone()));
        h.settle(&mut app, Duration::from_secs(30));
        assert!(b.exists(), "a copy never exported is kept");

        // C exported, then the app closed with it open.
        say(Response::ExportImage(out.join("c.jpg")));
        settle_export(&h, &mut app);
        assert!(c.exists());
        app.shutdown();
    }
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform));
    h.settle(&mut app, Duration::from_secs(30));
    for _ in 0..20 {
        h.frame(&mut app, Default::default());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(c.exists(), "launching alone deletes nothing");
    say(Response::OpenImage(b.clone()));
    h.settle(&mut app, Duration::from_secs(30));
    assert!(gone(&h, &mut app, &c), "C goes once B is opened");
    assert!(b.exists());
    assert_eq!(app.error(), None);

    // B exported, then edited on: the export does not show those edits, so B stays. So it
    // does when they were made while the export was being written, or a launch later.
    say(Response::ExportImage(out.join("b.jpg")));
    settle_export(&h, &mut app);
    app.edit(|s| s.exposure.params.ev = 0.9);
    write_dng(&a, 320, 214);
    say(Response::OpenImage(a.clone()));
    h.settle(&mut app, Duration::from_secs(30));
    say(Response::ExportImage(out.join("a2.jpg")));
    h.frame(&mut app, Default::default());
    app.edit(|s| s.exposure.params.ev = 0.8);
    settle_export(&h, &mut app);
    say(Response::OpenImage(b.clone()));
    h.settle(&mut app, Duration::from_secs(30));
    for _ in 0..20 {
        h.frame(&mut app, Default::default());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(a.exists() && b.exists(), "edited since their exports");
    let ev = |p: &Path| {
        let saved = photo_engine::load_sidecar(p).unwrap().unwrap();
        saved.exposure.params.ev
    };
    assert_eq!((ev(&a), ev(&b)), (0.8, 0.9));
    let _ = std::fs::remove_dir_all(&dir);
}

/// One photo at a time: a photo picked replaces the one open (its edits saved), nothing
/// else sits on a shelf to step to, and the next launch starts empty.
#[test]
fn a_phone_edits_one_photo_and_starts_the_next_session_empty() {
    let dir = scratch_dir("one-photo");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let answers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let platform = PhonePlatform(settings.clone(), answers.clone(), None);
    {
        let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
        h.frame(&mut app, Default::default());
        assert!(app.single_photo());
        answers.lock().unwrap().push(Response::OpenImage(a.clone()));
        h.settle(&mut app, Duration::from_secs(30));
        assert_eq!(app.loaded_path(), Some(a.as_path()));
        app.edit(|s| {
            s.exposure.enabled = true;
            s.exposure.params.ev = 0.5;
        });

        // The next one picked takes its place, and a's edit is kept in its sidecar.
        answers.lock().unwrap().push(Response::OpenImage(b.clone()));
        h.settle(&mut app, Duration::from_secs(30));
        assert_eq!(app.loaded_path(), Some(b.as_path()));
        let shelf: Vec<_> = app.shelf.iter().map(|it| it.path.clone()).collect();
        assert_eq!(shelf, vec![b.clone()], "only the photo being edited");
        let saved = photo_engine::load_sidecar(&a).unwrap().expect("a's edits");
        assert_eq!(saved.exposure.params.ev, 0.5);
        app.shutdown();
    }
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform));
    h.settle(&mut app, Duration::from_secs(30));
    assert!(app.shelf.is_empty(), "the next session starts empty");
    assert_eq!(app.loaded_path(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_tour_waits_for_each_gesture_and_keeps_clear_of_what_it_points_at() {
    let dir = scratch_dir("tour-gestures");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 640, 426);
    write_dng(&b, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    let settle = |app: &mut PhotoApp| {
        for _ in 0..6 {
            h.frame_sized(app, PORTRAIT, Default::default());
        }
    };

    // Every card sits clear of what it points at, upright and on the narrowest phone.
    for size in [PORTRAIT, egui::vec2(360.0, 740.0)] {
        for step in 0..app.tour_len() {
            app.show_tour_step(step);
            for _ in 0..8 {
                h.frame_sized(&mut app, size, Default::default());
            }
            if app.tour_step() != Some(step) {
                continue;
            }
            let (card, target) = app.tour_card().expect("a card");
            assert!(
                !target.is_positive() || !card.intersects(target),
                "{size:?} step {step}: card {card:?} covers {target:?}"
            );
            assert!(
                card.bottom() <= size.y && card.top() >= 0.0,
                "{size:?} step {step}: card {card:?} off screen"
            );
        }
    }

    app.start_tour();
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(0));
    // Nothing happens: it waits.
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(0));
    // A category: on.
    tap(&h, &mut app, PORTRAIT, cell_centre(PORTRAIT, 1));
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(1));

    let stage = app.tour_card().expect("card").1;
    let centre = stage.center();
    // Up or down: chosen (up, as exposure is the top of its list).
    touch_path(
        &h,
        &mut app,
        &line(centre, centre - egui::vec2(0.0, 50.0), 8),
        0,
    );
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(2));
    // Sideways: changed.
    touch_path(
        &h,
        &mut app,
        &line(centre, centre + egui::vec2(100.0, 0.0), 8),
        0,
    );
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(3));
    // Double tap: put back.
    touch_path(&h, &mut app, &[centre], 0);
    touch_path(&h, &mut app, &[centre], 0);
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(4));
    // Hold: compared.
    touch_path(&h, &mut app, &[centre], 40);
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(5));
    // A tool from the strip.
    let strip = app.tour_card().expect("card").1;
    assert!(strip.is_positive(), "the strip is pointed at");
    tap(
        &h,
        &mut app,
        PORTRAIT,
        egui::pos2(strip.left() + 150.0, strip.center().y),
    );
    settle(&mut app);
    assert_eq!(app.tour_step(), Some(6), "the last card");
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    settle(&mut app);
    assert_eq!(app.tour_step(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where each bar to check is: its name and rect.
type Bars<'a> = dyn Fn(&egui::Context, &PhotoApp) -> Vec<(&'static str, egui::Rect)> + 'a;

/// Each bar's items off its midline, or of another height than their neighbours'
/// (G-01): `(bar name, bar rect)` for the bars to check.
fn misaligned(h: &Headless, app: &mut PhotoApp, size: egui::Vec2, bars: &Bars<'_>) -> Vec<String> {
    h.ctx.enable_accesskit();
    for _ in 0..12 {
        h.frame_sized(app, size, Default::default());
    }
    let output = h.frame_sized(app, size, Default::default());
    let names: HashMap<u64, String> = output
        .platform_output
        .accesskit_update
        .map(|u| {
            u.nodes
                .iter()
                .filter_map(|(id, n)| n.label().map(|l| (id.0, l.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let widgets: Vec<(egui::Id, egui::Rect)> = h.ctx.viewport(|v| {
        v.prev_pass
            .widgets
            .layers()
            .filter(|(layer, _)| {
                matches!(layer.order, egui::Order::Background | egui::Order::Middle)
            })
            .flat_map(|(_, ws)| ws.iter())
            .filter(|w| w.sense.senses_click() || w.sense.senses_drag())
            // Clipped to what shows: a card's widget scrolled under a bar is not in it.
            .filter(|w| w.interact_rect.is_positive())
            .map(|w| (w.id, w.rect.intersect(w.interact_rect.expand(0.5))))
            .collect()
    });
    let mut out = Vec::new();
    for (bar, rect) in bars(&h.ctx, app) {
        if !rect.is_positive() {
            continue;
        }
        let items: Vec<&(egui::Id, egui::Rect)> = widgets
            .iter()
            .filter(|(_, r)| {
                rect.contains(r.center())
                    && r.height() < rect.height() - 1.0
                    && r.width() < rect.width() * 0.6
            })
            .collect();
        for (id, r) in &items {
            let off = r.center().y - rect.center().y;
            if off.abs() > 1.0 {
                let name = names
                    .get(&id.value())
                    .cloned()
                    .unwrap_or_else(|| format!("{id:?}"));
                out.push(format!(
                    "{bar}: {name:?} {r:?} is {off:+.1} off the midline"
                ));
            }
        }
    }
    out
}

#[test]
fn every_bar_sits_on_one_line() {
    let dir = scratch_dir("bars");
    let raw = dir.join("a.dng");
    write_dng(&raw, 640, 426);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![raw.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    let panel = |ctx: &egui::Context, id: &str| {
        egui::containers::panel::PanelState::load(ctx, egui::Id::new(id))
            .map_or(egui::Rect::NOTHING, |s| s.outer_rect)
    };
    let mut found = Vec::new();
    for size in [egui::vec2(1440.0, 900.0), egui::vec2(1024.0, 768.0)] {
        found.extend(misaligned(&h, &mut app, size, &|ctx, _| {
            vec![
                ("top bar", panel(ctx, "top")),
                ("stage toolbar", panel(ctx, "stage_toolbar")),
                ("status bar", panel(ctx, "status")),
            ]
        }));
    }
    for tab in [Tab::Library, Tab::Edit] {
        app.compact_tab = Some(tab);
        for size in [PORTRAIT, egui::vec2(360.0, 740.0)] {
            found.extend(misaligned(&h, &mut app, size, &|ctx, app| {
                vec![
                    ("phone top bar", panel(ctx, "compact_top")),
                    ("tab bar", panel(ctx, "compact_nav")),
                    ("module strip", app.strip_rect()),
                ]
            }));
        }
    }
    for f in &found {
        eprintln!("{f}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        found.is_empty(),
        "{} items off their bar's line",
        found.len()
    );
}

/// A batch of `n` small PNGs, each exported to PNG in `out`.
fn batch_jobs(dir: &std::path::Path, n: usize) -> Vec<photo_app::batch::ExportJob> {
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    (0..n)
        .map(|i| {
            let src = dir.join(format!("in{i}.png"));
            image::RgbImage::from_fn(32, 24, |x, y| {
                image::Rgb([x as u8 * 8, y as u8 * 10, i as u8])
            })
            .save(&src)
            .unwrap();
            let mut recipe = photo_app::batch::ExportRecipe::default_recipes().remove(0);
            recipe.settings = photo_engine::ExportSettings::new(photo_engine::ExportFormat::Png);
            recipe.subfolder = None;
            photo_app::batch::ExportJob {
                source_path: src,
                stack: photo_engine::PhotoStack::default(),
                crop: photo_engine::Crop::default(),
                output_path: out.join(format!("out{i}.png")),
                recipe,
                touchups: Vec::new(),
            }
        })
        .collect()
}

fn finish(q: &mut photo_app::batch::ExportQueue) -> photo_app::batch::ExportStatus {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(done) = q.take_finished() {
            return done;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the batch never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn a_batch_writes_every_photo_and_a_cancel_stops_it_early() {
    use photo_app::batch::{ExportQueue, ExportStatus};
    let h = Headless::new();
    let dir = std::env::temp_dir().join(format!("duckfoot-batch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut q = ExportQueue::new(h.device.clone(), h.queue.clone());

    q.start_batch(batch_jobs(&dir, 6));
    match finish(&mut q) {
        ExportStatus::Finished {
            total,
            success,
            errors,
            ..
        } => {
            assert_eq!((total, success), (6, 6), "{errors:?}");
        }
        other => panic!("{other:?}"),
    }
    for i in 0..6 {
        assert!(
            dir.join(format!("out/out{i}.png")).is_file(),
            "out{i}.png missing"
        );
    }

    let more = dir.join("more");
    std::fs::create_dir_all(&more).unwrap();
    q.start_batch(batch_jobs(&more, 60));
    q.cancel();
    match finish(&mut q) {
        ExportStatus::Finished {
            total,
            success,
            errors,
            ..
        } => {
            assert_eq!(total, 60);
            assert!(success < 60, "a cancel stopped nothing");
            assert!(
                errors.is_empty(),
                "a cancel was reported as failures: {errors:?}"
            );
            // What was written is whole, and nothing else was.
            let written = std::fs::read_dir(more.join("out")).unwrap().count();
            assert_eq!(written, success, "files left that no photo finished");
        }
        other => panic!("{other:?}"),
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_edit_from_before_v2_offers_the_update_and_it_can_be_undone() {
    use photo_engine::params::Rendering;
    let h = Headless::new();
    let dir = std::env::temp_dir().join(format!("duckfoot-v1-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let photo = dir.join("old.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([120, 90, 60]))
        .save(&photo)
        .unwrap();
    // A sidecar as an earlier build wrote it: no `rendering`.
    let mut stack = serde_json::to_value(photo_engine::PhotoStack::default()).unwrap();
    stack.as_object_mut().unwrap().remove("rendering");
    let old: photo_engine::PhotoStack = serde_json::from_value(stack).unwrap();
    photo_engine::save_sidecar(&photo, &old).unwrap();

    let mut app = quiet_app(&h);
    app.open_path(&h.gpu(), photo.clone());
    assert_eq!(app.stack().rendering, Rendering::V1);
    // And still up once the photo has landed.
    h.settle(&mut app, Duration::from_secs(30));
    assert!(app.is_photo_ready());
    let (msg, button) = app.notice_for_tests().expect("no notice for an old edit");
    assert!(msg.contains("older colour math"), "{msg}");
    assert_eq!(button, Some("update"));

    app.press_notice_for_tests();
    assert_eq!(app.stack().rendering, Rendering::V2);
    assert!(app.undo());
    assert_eq!(
        app.stack().rendering,
        Rendering::V1,
        "the update is not one undo step"
    );

    // A new edit says nothing.
    let fresh = dir.join("new.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([10, 20, 30]))
        .save(&fresh)
        .unwrap();
    app.open_path(&h.gpu(), fresh);
    assert!(
        app.notice_for_tests()
            .is_none_or(|(m, _)| !m.contains("older colour math")),
        "a new edit was offered the update"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_screen_follows_the_systems_profile_for_the_monitor() {
    use photo_engine::gamut::{OutputSpace, Screen};
    let h = Headless::new();
    let mut app = quiet_app(&h);
    // Until the shell has looked, and while not asked to, the screen is sRGB.
    app.set_system_display(Ok(Some((
        "Display P3".into(),
        photo_engine::icc::display_p3_profile().to_vec(),
    ))));
    assert_eq!(app.screen_for_tests().0, Screen::SRGB);
    app.follow_system_display_for_tests(true);
    let (screen, note) = app.screen_for_tests();
    assert_eq!(note, None);
    let p3 = Screen::of(OutputSpace::DisplayP3).from_srgb;
    for (row, want) in screen.from_srgb.iter().zip(p3) {
        for (a, b) in row.iter().zip(want) {
            assert!((a - b).abs() < 2e-3, "{:?} for {p3:?}", screen.from_srgb);
        }
    }
    // The window reaches a monitor the system has nothing for: sRGB, and why.
    app.set_system_display(Ok(None));
    let (screen, note) = app.screen_for_tests();
    assert_eq!(screen, Screen::SRGB);
    assert!(note.is_some_and(|n| n.contains("no profile")));
}

/// A chip names what the ruler turns, or opens a tool in the ruler's place; back from a
/// tool is the ruler again before it closes the sheet. The cutout is a tool too, and back
/// closes it first.
#[test]
fn a_chip_opens_its_tool_and_back_returns_to_the_ruler() {
    use photo_app::InspectorSectionId as M;
    let dir = scratch_dir("chips");
    let a = dir.join("a.dng");
    write_dng(&a, 640, 426);
    let h = Headless::new();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(FakePlatform::default()));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    assert!(!app.compact_controls_open);
    assert_eq!(app.compact_category, Category::Tune);

    // Tune's bar is Light · Colour · Detail: a tap on Colour jumps to its first value.
    let strip = app.strip_rect();
    tap(
        &h,
        &mut app,
        PORTRAIT,
        egui::pos2(strip.center().x, strip.center().y),
    );
    assert_eq!(app.current_chip(), Some(Chip::Knob(M::WhiteBalance, 0)));
    assert!(!app.compact_controls_open);

    // Dragging the ruler to the left turns it up, and is one undo step.
    app.choose_chip(Chip::Knob(M::Tonal, 0));
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    let ruler_y = strip.top() - 1.0 - photo_app::categories::RULER_H / 2.0;
    let before = app.stack().tonal.params.highlights;
    flick(&h, &mut app, ruler_y, 300.0, 120.0);
    let after = app.stack().tonal.params.highlights;
    assert!(
        after > before + 0.05,
        "highlights went from {before} to {after}"
    );
    app.undo();
    assert_eq!(app.stack().tonal.params.highlights, before);

    // Up the ruler walks Light's list without lifting the thumb, and turns nothing.
    let x = PORTRAIT.x / 2.0;
    touch_path(
        &h,
        &mut app,
        &line(
            egui::pos2(x, ruler_y + 20.0),
            egui::pos2(x, ruler_y - 50.0),
            8,
        ),
        0,
    );
    assert_eq!(
        app.current_chip(),
        Some(Chip::Knob(M::Tonal, 2)),
        "two steps up from highlights is whites"
    );
    // Light's list ends at grain: more steps up stay there, not on into Colour.
    app.choose_chip(Chip::Knob(M::Grain, 0));
    for _ in 0..3 {
        h.frame_sized(&mut app, PORTRAIT, Default::default());
    }
    touch_path(
        &h,
        &mut app,
        &line(
            egui::pos2(x, ruler_y + 20.0),
            egui::pos2(x, ruler_y - 50.0),
            8,
        ),
        0,
    );
    assert_eq!(app.current_chip(), Some(Chip::Knob(M::Grain, 0)));
    // Drifting left on the ruler while choosing: Colour's tab, nothing turned.
    let vignette = app.stack().vignette.params.amount;
    let mut path = line(
        egui::pos2(x, ruler_y + 20.0),
        egui::pos2(x, ruler_y - 20.0),
        6,
    );
    path.extend(line(
        egui::pos2(x, ruler_y - 20.0),
        egui::pos2(x - 80.0, ruler_y - 20.0),
        8,
    ));
    touch_path(&h, &mut app, &path, 0);
    assert_eq!(app.current_chip(), Some(Chip::Knob(M::WhiteBalance, 0)));
    assert_eq!(app.stack().vignette.params.amount, vignette);
    // A swipe left along the bar under the ruler: the next tab, Detail.
    flick(&h, &mut app, strip.center().y, 300.0, 120.0);
    assert_eq!(app.current_chip(), Some(Chip::Knob(M::Clarity, 0)));
    assert_eq!(app.stack().tonal.params.highlights, before);

    // A tool opens in the grid's place; back is the grid again, the sheet still open.
    app.choose_chip(Chip::Tool(M::ToneCurve));
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    assert!(app.compact_controls_open, "the tile opens its tool");
    assert_eq!(app.compact_module, M::ToneCurve);
    assert_eq!(app.compact_category, Category::Tools);
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    assert!(!app.compact_controls_open, "back is the grid again");
    assert_eq!(
        app.compact_tab,
        Some(Tab::Edit),
        "…with the sheet still open"
    );

    // Looks is a group of its own: back closes it.
    app.choose_chip(Chip::Looks);
    h.frame_sized(&mut app, PORTRAIT, Default::default());
    assert_eq!(app.compact_tab, Some(Tab::Presets));
    assert_eq!(app.compact_category, Category::Looks);
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    assert_eq!(app.compact_tab, None);

    app.choose_chip(Chip::Cutout);
    h.frame_sized(&mut app, PORTRAIT, key(egui::Key::BrowserBack));
    assert!(!app.cutout_studio.open, "back closes the cutout first");
    assert_eq!(app.compact_tab, Some(Tab::Edit));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An export runs off the UI thread and can be stopped: a cancelled export leaves no
/// file and no error, and the next one is written.
#[test]
fn an_export_can_be_cancelled_and_writes_nothing() {
    let dir = scratch_dir("export-cancel");
    let settings = dir.join("settings");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let a = dir.join("a.dng");
    // Large enough that its decode on the export's thread outlasts one frame.
    write_dng(&a, 3000, 2000);
    let h = Headless::new();
    let answers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let platform = PhonePlatform(settings, answers.clone(), None);
    let say = |r: Response| answers.lock().unwrap().push(r);
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform));
    h.frame(&mut app, Default::default());
    say(Response::OpenImage(a.clone()));
    h.settle(&mut app, Duration::from_secs(30));

    say(Response::ExportImage(out.join("a.jpg")));
    h.frame(&mut app, Default::default());
    assert!(!app.export_finished(), "the export started");
    app.cancel_export();
    settle_export(&h, &mut app);
    assert!(
        !out.join("a.jpg").exists(),
        "a cancelled export wrote its file"
    );
    assert_eq!(app.error(), None);

    say(Response::ExportImage(out.join("a.jpg")));
    settle_export(&h, &mut app);
    assert!(out.join("a.jpg").exists(), "the next export was written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Marking many photos writes their sidecars off the UI thread, in order; opening one
/// still being written waits for it, so the editor never reads, then writes back, the
/// marks from before.
#[test]
fn marks_written_in_the_background_are_there_when_a_photo_opens() {
    let dir = scratch_dir("background-marks");
    let paths: Vec<PathBuf> = (0..40).map(|i| dir.join(format!("p{i}.png"))).collect();
    for p in &paths {
        image::RgbImage::new(16, 12).save(p).unwrap();
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), paths.clone());
    h.settle(&mut app, Duration::from_secs(30));

    for p in &paths {
        app.selection.selected.insert(p.clone());
    }
    app.set_rating_for_selection(3);
    app.set_rating_for_selection(5);
    // Opened before anything settled.
    let last = paths.last().unwrap().clone();
    app.open_path(&h.gpu(), last.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.shelf.get(&last).unwrap().metadata.rating, 5);
    app.flush();
    for p in &paths {
        let data = photo_engine::load_sidecar_full(p).unwrap().unwrap();
        assert_eq!(data.metadata.rating, 5, "{}", p.display());
    }
    assert_eq!(app.error(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Choosing a folder shows only its photos: stepping through the shelf skips the rest.
#[test]
fn a_folder_chosen_narrows_the_shelf_to_it() {
    let dir = scratch_dir("folder-filter");
    let (one, two) = (dir.join("one"), dir.join("two"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    let paths = [one.join("a.png"), one.join("b.png"), two.join("c.png")];
    for p in &paths {
        image::RgbImage::new(16, 12).save(p).unwrap();
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), paths.to_vec());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(paths[0].as_path()));

    // Only "two" shown: c is alone in it, so there is nothing to step back to.
    app.filter.folder = Some(two.clone());
    app.open_path(&h.gpu(), paths[2].clone());
    h.settle(&mut app, Duration::from_secs(30));
    h.frame(&mut app, key(egui::Key::ArrowLeft));
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(
        app.loaded_path(),
        Some(paths[2].as_path()),
        "stepped out of the folder"
    );

    app.filter.folder = None;
    h.frame(&mut app, key(egui::Key::ArrowLeft));
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(paths[1].as_path()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Survey (`N`): marks go to the photo framed, not the whole selection; ← → move the
/// frame; Esc leaves, and marks go to the selection again.
#[test]
fn a_survey_marks_only_the_photo_framed() {
    let dir = scratch_dir("survey");
    let paths: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("p{i}.png"))).collect();
    for p in &paths {
        image::RgbImage::new(32, 24).save(p).unwrap();
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), paths.clone());
    h.settle(&mut app, Duration::from_secs(30));
    for p in &paths {
        app.selection.selected.insert(p.clone());
    }
    let stars = |app: &PhotoApp| -> Vec<u8> {
        paths
            .iter()
            .map(|p| app.shelf.get(p).unwrap().metadata.rating)
            .collect()
    };

    h.frame(&mut app, key(egui::Key::N));
    // The open photo (the first) is framed.
    h.frame(&mut app, key(egui::Key::Num3));
    assert_eq!(stars(&app), [3, 0, 0]);
    h.frame(&mut app, key(egui::Key::ArrowRight));
    h.frame(&mut app, key(egui::Key::Num5));
    assert_eq!(stars(&app), [3, 5, 0]);
    assert_eq!(
        app.loaded_path(),
        Some(paths[0].as_path()),
        "the stage did not step"
    );

    h.frame(&mut app, key(egui::Key::Escape));
    h.frame(&mut app, key(egui::Key::Num1));
    assert_eq!(
        stars(&app),
        [1, 1, 1],
        "out of the survey, the selection is marked"
    );
    h.settle(&mut app, Duration::from_secs(30));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Marks another application left in an `.xmp` survive opening the photo, editing it and
/// changing one of them, in the shelf, in the `.xmp` and in Duckfoot's own sidecar.
#[test]
fn marks_from_another_app_survive_being_opened_and_edited() {
    let dir = scratch_dir("lrmarks");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let marks = photo_engine::AssetMetadata {
        rating: 4,
        color_label: Some("green".into()),
        keywords: vec!["harbour".into()],
        ..Default::default()
    };
    let packet = photo_engine::xmp::packet(&photo_engine::xmp::ExportXmp {
        marks: Some(&marks),
        ..Default::default()
    })
    .unwrap();
    std::fs::write(dir.join("a.xmp"), &packet).unwrap();

    let h = Headless::new();
    let mut app = quiet_app(&h);
    app.settings_for_tests().xmp_sidecars = true;
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![b.clone(), a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.open_path(&h.gpu(), a.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.shelf.get(&a).unwrap().metadata, marks, "opening it");
    app.edit(|s| s.exposure.params.ev = 0.5);
    assert!(app.flush());
    let saved = photo_engine::load_sidecar_full(&a).unwrap().unwrap();
    assert_eq!(saved.metadata, marks, "saving an edit");

    // Another application changes a keyword; then the rating is changed here.
    std::fs::write(dir.join("a.xmp"), packet.replace("harbour", "lighthouse")).unwrap();
    app.set_rating_for_path(&a, 2);
    let xmp = std::fs::read_to_string(dir.join("a.xmp")).unwrap();
    let now = photo_engine::xmp::parse(&xmp).unwrap().marks().unwrap();
    assert_eq!(now.rating, 2);
    assert_eq!(now.keywords, ["lighthouse"], "the .xmp's own keyword stays");
    assert_eq!(now.color_label.as_deref(), Some("green"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Edits that cannot be written keep their photo open, whatever would have closed it, until
/// the user says to go on without them; and even then undo finds them again.
#[test]
fn a_photo_whose_edits_cannot_be_saved_is_not_left_silently() {
    let dir = scratch_dir("nosave");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    // A folder where the sidecar goes: the write fails, for root too.
    let block = photo_engine::sidecar_path(&a);
    std::fs::create_dir_all(block.join("x")).unwrap();
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| s.exposure.params.ev = 1.5);

    app.open_path(&h.gpu(), b.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(a.as_path()), "stayed put");
    assert!(app.error().unwrap().contains("Could not save"));
    assert_eq!(app.stack().exposure.params.ev, 1.5);
    app.clear_shelf();
    app.remove_from_shelf(std::slice::from_ref(&a));
    app.make_virtual_copy(&h.gpu(), &a);
    assert_eq!(app.shelf.len(), 2, "nothing was taken off or copied");
    assert!(!app.shutdown(), "nor may the window close");

    // On without them.
    app.open_path(&h.gpu(), b.clone());
    app.press_notice_for_tests();
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(b.as_path()));
    assert_eq!(app.error(), None);
    // Back again: undo reaches them, and once the folder is clear they save.
    app.open_path(&h.gpu(), a.clone());
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.stack().exposure.params.ev, 0.0);
    app.undo();
    assert_eq!(app.stack().exposure.params.ev, 1.5);
    app.open_path(&h.gpu(), b.clone());
    assert_eq!(app.loaded_path(), Some(a.as_path()));
    std::fs::remove_dir_all(&block).unwrap();
    app.open_path(&h.gpu(), b.clone());
    assert_eq!(app.loaded_path(), Some(b.as_path()));
    assert_eq!(app.error(), None);
    let saved = photo_engine::load_sidecar(&a).unwrap().unwrap();
    assert_eq!(saved.exposure.params.ev, 1.5);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Taking a paste to all back takes back the paste, and nothing done since: not a rating,
/// nor an edit made on top of it.
#[test]
fn undoing_a_paste_to_all_keeps_what_was_done_since() {
    let dir = scratch_dir("pasteundo");
    let ps: Vec<PathBuf> = (1..=4).map(|i| dir.join(format!("p{i}.dng"))).collect();
    for p in &ps {
        write_dng(p, 320, 214);
    }
    let ev = |p: &Path| {
        let data = photo_engine::load_sidecar_full(p).unwrap();
        data.and_then(|d| d.stack).map(|s| s.exposure.params.ev)
    };
    let mut own = photo_engine::PhotoStack::default();
    own.exposure.params.ev = -0.5;
    photo_engine::save_sidecar(&ps[3], &own).unwrap();
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), ps.clone());
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| s.exposure.params.ev = 1.0);
    app.copy_adjustments();
    // A rating asked for just before, still being written, is kept too.
    app.set_rating_for_path(&ps[1], 3);
    app.paste_to_all_in_shelf();
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.notice_for_tests().unwrap().0, "Pasted onto 4 photos");
    assert_eq!(ev(&ps[1]), Some(1.0));
    assert_eq!(ev(&ps[3]), Some(1.0));

    app.set_rating_for_path(&ps[3], 5);
    app.open_path(&h.gpu(), ps[2].clone());
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| s.exposure.params.ev = 1.7);
    app.open_path(&h.gpu(), ps[0].clone());
    h.settle(&mut app, Duration::from_secs(30));

    app.undo_paste_to_all();
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.error(), None);
    let said = app.notice_for_tests().unwrap().0;
    assert!(said.contains("1 edited since"), "{said}");
    let rating = |p: &Path| {
        let data = photo_engine::load_sidecar_full(p).unwrap().unwrap();
        data.metadata.rating
    };
    assert_eq!((ev(&ps[1]), rating(&ps[1])), (None, 3), "back to unedited");
    assert_eq!(ev(&ps[2]), Some(1.7), "edited since: left alone");
    assert_eq!((ev(&ps[3]), rating(&ps[3])), (Some(-0.5), 5));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Opened while a paste to it is still waiting on a slow disk, a photo gets the paste once
/// it is written, rather than saving its older edits over it; and gives it back.
#[test]
fn a_photo_opened_before_its_paste_was_written_gets_it() {
    let dir = scratch_dir("pasteearly");
    let ps: Vec<PathBuf> = (1..=2).map(|i| dir.join(format!("p{i}.dng"))).collect();
    for p in &ps {
        write_dng(p, 320, 214);
    }
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), ps.clone());
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| s.exposure.params.ev = 1.0);
    app.copy_adjustments();
    let open_stalled = |app: &mut PhotoApp, p: &Path| {
        app.open_path(&h.gpu(), p.to_path_buf());
        let start = std::time::Instant::now();
        while app.loaded_path() != Some(p) {
            assert!(start.elapsed() < Duration::from_secs(30), "never opened");
            h.frame(app, Default::default());
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let disk = app.stall_the_disk_for_tests();
    app.paste_to_all_in_shelf();
    open_stalled(&mut app, &ps[1]);
    assert_eq!(app.stack().exposure.params.ev, 0.0, "not written yet");
    drop(disk);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.stack().exposure.params.ev, 1.0, "the paste arrives");

    app.open_path(&h.gpu(), ps[0].clone());
    h.settle(&mut app, Duration::from_secs(30));
    let disk = app.stall_the_disk_for_tests();
    app.undo_paste_to_all();
    open_stalled(&mut app, &ps[1]);
    assert_eq!(app.stack().exposure.params.ev, 1.0);
    drop(disk);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.stack().exposure.params.ev, 0.0, "and goes again");
    assert_eq!(app.error(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A window told to close while marks are being written closes once they are, whatever an
/// earlier export did.
#[test]
fn an_export_that_failed_earlier_does_not_hold_the_window_open() {
    let dir = scratch_dir("quitafterfail");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.fail_an_export_for_tests();
    let disk = app.stall_the_disk_for_tests();
    app.set_rating_for_path(&b, 3);
    assert!(!app.request_close(), "a rating is being written");
    drop(disk);
    let start = std::time::Instant::now();
    while app.is_asking_to_quit() && start.elapsed() < Duration::from_secs(30) {
        h.frame(&mut app, Default::default());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.quitting());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A photo whose sidecar cannot be read is not copied as if it had no edits.
#[test]
fn a_photo_with_a_damaged_sidecar_is_not_copied_unedited() {
    let dir = scratch_dir("copydamaged");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    std::fs::write(photo_engine::sidecar_path(&b), b"{ damaged").unwrap();
    let h = Headless::new();
    let mut app = quiet_app(&h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.make_virtual_copy(&h.gpu(), &b);
    assert_eq!(app.shelf.len(), 2);
    assert!(app.error().is_some_and(|e| e.contains("b.dng")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A JPEG exported as a JPEG: the name offered is not the photo's own, nor any file's, and
/// choosing the photo itself anyway is refused.
#[test]
fn an_export_never_replaces_the_original() {
    let dir = scratch_dir("exportoriginal");
    let a = dir.join("a.jpg");
    image::RgbImage::new(64, 48).save(&a).unwrap();
    std::fs::write(dir.join("a-edited.jpg"), b"an earlier export").unwrap();
    let original = std::fs::read(&a).unwrap();
    let h = Headless::new();
    let platform = FakePlatform::default();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.ask_to_export_for_tests(&h.ctx);
    let asked = platform.0.lock().unwrap().requests.pop();
    let Some(Request::ExportImage { dir: at, name }) = asked else {
        panic!("{asked:?}");
    };
    assert_eq!((at, name.as_str()), (dir.clone(), "a-edited-2.jpg"));

    #[cfg(unix)]
    let link = {
        let link = dir.join("link.jpg");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let link = a.clone();
    for target in [a.clone(), link] {
        platform.answer(Response::ExportImage(target));
        settle_export(&h, &mut app);
        assert!(std::fs::read(&a).unwrap() == original, "original replaced");
        let said = app.export_failure_for_tests().expect("refused");
        assert!(said.contains("original"), "{said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The window stays live behind a desktop's file dialog: what is exported is the photo the
/// dialog was opened for, as it was then, and asking for anything else meanwhile changes
/// nothing.
#[test]
fn an_export_is_of_the_photo_it_was_asked_for() {
    let dir = scratch_dir("exportasked");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    image::RgbImage::new(64, 48).save(&a).unwrap();
    image::RgbImage::new(30, 90).save(&b).unwrap();
    let h = Headless::new();
    let platform = FakePlatform::default();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(a.as_path()));
    app.ask_to_export_for_tests(&h.ctx);
    platform.0.lock().unwrap().busy = true;

    app.open_path(&h.gpu(), b.clone());
    h.settle(&mut app, Duration::from_secs(30));
    app.ask_to_export_for_tests(&h.ctx);
    assert_eq!(platform.0.lock().unwrap().requests.len(), 1, "one dialog");

    platform.0.lock().unwrap().busy = false;
    let out = dir.join("out.png");
    platform.answer(Response::ExportImage(out.clone()));
    settle_export(&h, &mut app);
    assert_eq!(app.export_failure_for_tests(), None);
    assert_eq!(image::image_dimensions(&out).unwrap(), (64, 48), "not B");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `key` with `modifiers`, and nothing held any more by the end of the frame.
fn chord(k: egui::Key, modifiers: egui::Modifiers) -> egui::RawInput {
    let mut input = key(k);
    let egui::Event::Key { modifiers: m, .. } = &mut input.events[0] else {
        unreachable!()
    };
    *m = modifiers;
    input
}

fn shelve(h: &Headless, name: &str, n: usize) -> (PathBuf, Vec<PathBuf>, PhotoApp) {
    let dir = scratch_dir(name);
    let ps: Vec<PathBuf> = (1..=n).map(|i| dir.join(format!("p{i}.dng"))).collect();
    for p in &ps {
        write_dng(p, 320, 214);
    }
    let mut app = quiet_app(h);
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), ps.clone());
    h.settle(&mut app, Duration::from_secs(30));
    (dir, ps, app)
}

/// Culling with the rejects hidden: each one goes from the filmstrip as it is rejected, and
/// the next key press goes on from where it was, not back to the first photo.
#[test]
fn stepping_on_from_a_hidden_photo_goes_on_from_its_place() {
    let h = Headless::new();
    let (dir, ps, mut app) = shelve(&h, "culling", 5);
    app.filter.flag = photo_app::dam::FlagFilter::HideRejects;
    for (key_pressed, want) in [(egui::Key::ArrowRight, 3), (egui::Key::ArrowLeft, 1)] {
        app.open_path(&h.gpu(), ps[2].clone());
        h.settle(&mut app, Duration::from_secs(30));
        h.frame(&mut app, key(egui::Key::X));
        h.settle(&mut app, Duration::from_secs(30));
        h.frame(&mut app, key(key_pressed));
        h.settle(&mut app, Duration::from_secs(30));
        assert_eq!(
            app.loaded_path(),
            Some(ps[want].as_path()),
            "{key_pressed:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ctrl+A is what is shown, and a mark goes on nothing that is not.
#[test]
fn marks_go_only_on_selected_photos_that_are_shown() {
    let h = Headless::new();
    let (dir, ps, mut app) = shelve(&h, "marked", 4);
    for p in &ps {
        app.selection.selected.insert(p.clone());
    }
    app.filter.search_query = "p2".into();
    app.set_rating_for_selection(5);
    h.settle(&mut app, Duration::from_secs(30));
    let ratings = |app: &PhotoApp| -> Vec<u8> {
        ps.iter()
            .map(|p| app.shelf.get(p).unwrap().metadata.rating)
            .collect()
    };
    // P1 is open, so on screen; P3 and P4 are nowhere to be seen.
    assert_eq!(ratings(&app), [5, 5, 0, 0]);
    h.frame(&mut app, chord(egui::Key::A, egui::Modifiers::COMMAND));
    assert_eq!(app.selection.count(), 1, "only what is shown");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A quick Ctrl+Z is over before its frame is drawn, and a button reached with Tab does not
/// take every other shortcut with it.
#[test]
fn shortcuts_read_their_own_modifiers_and_work_past_a_focused_button() {
    let h = Headless::new();
    let (dir, ps, mut app) = shelve(&h, "shortcuts", 2);
    app.edit(|s| s.exposure.params.ev = 1.0);
    h.frame(&mut app, chord(egui::Key::Z, egui::Modifiers::COMMAND));
    assert_eq!(app.stack().exposure.params.ev, 0.0, "undone");

    for _ in 0..3 {
        h.frame(&mut app, key(egui::Key::Tab));
    }
    assert!(
        h.ctx.memory(|m| m.focused()).is_some(),
        "Tab reached a button"
    );
    h.frame(&mut app, key(egui::Key::Num4));
    assert_eq!(app.shelf.get(&ps[0]).unwrap().metadata.rating, 4);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A flip while framing is its own undo step, back to the photo as it was before framing
/// began, and Cancel takes the flipped photo back to its old crop.
#[test]
fn a_flip_while_cropping_keeps_the_crop_undo_returns_to() {
    let h = Headless::new();
    let (dir, _, mut app) = shelve(&h, "cropflip", 1);
    let crop = |x, y, width, height| photo_engine::Crop {
        x,
        y,
        width,
        height,
    };
    app.edit(|s| s.geometry.crop = crop(0.0, 0.0, 0.5, 1.0));
    let before = app.stack().clone();
    app.begin_crop();
    app.edit(|s| s.geometry.crop = crop(0.2, 0.2, 0.2, 0.2));
    let steps = app.history_len();
    h.frame(&mut app, key(egui::Key::H));
    assert_eq!(app.history_len(), steps + 1);
    h.frame(&mut app, key(egui::Key::Escape));
    assert!(!app.is_cropping());
    let flipped = app.stack().geometry.crop;
    assert_eq!(
        (flipped.x, flipped.width),
        (0.5, 0.5),
        "the old crop, flipped"
    );
    app.undo();
    assert_eq!(*app.stack(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// After a run that ended badly the shelf comes back, but nothing is opened or decoded
/// until the user says so: a photo that ended it would end every launch after it.
#[test]
fn a_bad_ending_is_not_repeated_by_opening_its_photo_again() {
    let dir = scratch_dir("badending");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let launch =
        || PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
    {
        let mut app = launch();
        h.frame(&mut app, key(egui::Key::Escape));
        app.add_to_shelf(&h.gpu(), vec![a.clone(), b.clone()]);
        app.open_path(&h.gpu(), b.clone());
        h.settle(&mut app, Duration::from_secs(30));
        app.edit(|s| s.exposure.params.ev = 0.5);
        app.flush();
        // Gone without shutdown.
    }
    for _ in 0..2 {
        let mut app = launch();
        h.settle(&mut app, Duration::from_secs(30));
        assert_eq!(app.shelf.len(), 2);
        assert_eq!(app.loaded_path(), None, "not opened by itself");
        assert_eq!(app.thumbnails_for_tests(), 0, "nor decoded");
        let said = app.notice_for_tests().unwrap().0;
        assert!(said.contains("b.dng"), "{said}");
    }
    let mut app = launch();
    h.settle(&mut app, Duration::from_secs(30));
    app.press_notice_for_tests();
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.loaded_path(), Some(b.as_path()));
    assert!(app.thumbnails_for_tests() > 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A second Duckfoot leaves the first one's session and settings alone.
#[test]
fn a_second_window_does_not_take_over_the_first_ones_session() {
    let dir = scratch_dir("second");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let launch =
        || PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
    let mut first = launch();
    h.frame(&mut first, key(egui::Key::Escape));
    first.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut first, Duration::from_secs(30));
    first.flush();

    let mut second = launch();
    h.settle(&mut second, Duration::from_secs(30));
    assert!(second.shelf.is_empty());
    second.add_to_shelf(&h.gpu(), vec![b]);
    h.settle(&mut second, Duration::from_secs(30));
    second.set_ui_scale(1.3);
    assert!(second.request_close());
    drop(second);

    assert!(first.request_close());
    drop(first);
    let mut again = launch();
    h.settle(&mut again, Duration::from_secs(30));
    assert_eq!(again.loaded_path(), Some(a.as_path()), "closed cleanly");
    assert_eq!(again.settings_for_tests().ui_scale, 1.0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Photos given on the command line are opened, over the last session's, wherever the
/// command was run.
#[test]
fn a_photo_on_the_command_line_is_the_one_opened() {
    let dir = scratch_dir("cmdline");
    let settings = dir.join("settings");
    let (a, b) = (dir.join("a.dng"), dir.join("b.dng"));
    write_dng(&a, 320, 214);
    write_dng(&b, 320, 214);
    let h = Headless::new();
    let launch =
        || PhotoApp::with_platform(&h.gpu(), Box::new(RememberingPlatform(settings.clone())));
    let mut app = launch();
    h.frame(&mut app, key(egui::Key::Escape));
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert!(app.request_close());
    drop(app);

    let mut app = launch();
    app.open_from_outside(vec![b.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    assert_eq!(app.shelf.len(), 2);
    assert_eq!(app.loaded_path(), Some(b.as_path()));

    // A relative path is kept as an absolute one, so it is there next time.
    let here = std::env::current_dir().unwrap();
    app.open_from_outside(vec!["no-such-photo.dng".into()]);
    h.frame(&mut app, Default::default());
    let last = &app.shelf.iter().last().unwrap().path;
    assert_eq!(*last, here.join("no-such-photo.dng"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Closing waits for an export and then goes by itself; with edits that cannot be saved it
/// asks, and either answer works.
#[test]
fn closing_waits_for_an_export_and_asks_about_unsaved_edits() {
    let h = Headless::new();
    let dir = scratch_dir("closing");
    let a = dir.join("a.dng");
    write_dng(&a, 640, 426);
    let platform = FakePlatform::default();
    let open = || {
        let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
        h.frame(&mut app, Default::default());
        app.add_to_shelf(&h.gpu(), vec![a.clone()]);
        h.settle(&mut app, Duration::from_secs(30));
        app
    };
    let mut app = open();
    platform.answer(Response::ExportImage(dir.join("out.png")));
    h.frame(&mut app, Default::default());
    assert!(!app.export_finished());
    assert!(!app.request_close(), "an export is being written");
    settle_export(&h, &mut app);
    h.frame(&mut app, Default::default());
    assert!(app.quitting(), "closes once it is done");
    assert!(dir.join("out.png").exists());
    drop(app);

    let mut app = open();
    std::fs::create_dir_all(photo_engine::sidecar_path(&a)).unwrap();
    app.edit(|s| s.exposure.params.ev = 0.5);
    assert!(!app.request_close());
    h.frame(&mut app, Default::default());
    app.answer_quit_for_tests(false);
    assert!(!app.quitting() && !app.is_asking_to_quit());
    assert_eq!(app.stack().exposure.params.ev, 0.5);
    assert!(!app.request_close());
    app.answer_quit_for_tests(true);
    assert!(app.quitting());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An export that had to leave something out says what: a look whose file is gone, a
/// watermark too long for the size it is written at.
#[test]
fn an_export_missing_its_look_or_watermark_says_so() {
    let h = Headless::new();
    let dir = scratch_dir("incomplete");
    let a = dir.join("a.png");
    image::RgbImage::new(200, 40).save(&a).unwrap();
    let platform = FakePlatform::default();
    let mut app = PhotoApp::with_platform(&h.gpu(), Box::new(platform.clone()));
    h.frame(&mut app, Default::default());
    app.add_to_shelf(&h.gpu(), vec![a.clone()]);
    h.settle(&mut app, Duration::from_secs(30));
    app.edit(|s| {
        s.look.enabled = true;
        s.look.params.path = Some(dir.join("gone.cube").to_string_lossy().into_owned());
    });
    let mark = photo_engine::watermark::Watermark {
        text: photo_engine::watermark::ShortText::new(&"A very long name indeed ".repeat(4)),
        size: 20.0,
        ..Default::default()
    };
    app.export_settings.watermark = Some(mark);
    let out = dir.join("out.png");
    platform.answer(Response::ExportImage(out.clone()));
    settle_export(&h, &mut app);
    assert!(out.exists());
    let said = app.error().expect("said so");
    assert!(
        said.contains("gone.cube") && said.contains("watermark"),
        "{said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
