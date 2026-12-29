//! UI tests: the real app, driven headlessly with synthetic touch / mouse events.
//! Above all they check that multi-touch never creates markup.

use eframe::egui::{self, Event, Pos2, TouchDeviceId, TouchId, TouchPhase, pos2};
use egui_kittest::Harness;
use lightpdf_core::lopdf::dictionary;
use lightpdf_core::model::Kind;
use lightpdf_core::{ops, pdfdoc};
use lightpdf_studio::app::{Screen, Studio};
use lightpdf_studio::platform::IncomingFile;
use lightpdf_studio::reader::{Reader, Tool};

fn fixture() -> Vec<u8> {
    let mut d = pdfdoc::new_document();
    let font =
        d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    for i in 0..3 {
        let c = format!(
            "BT /F1 24 Tf 72 720 Td (Page {} Hello World) Tj ET\nBT /F1 12 Tf 72 680 Td (The quick brown fox jumps over the lazy dog.) Tj ET",
            i + 1
        );
        pdfdoc::add_page(&mut d, [612.0, 792.0], c.into_bytes(), dictionary! { "Font" => dictionary! { "F1" => font } }).unwrap();
    }
    pdfdoc::save(&mut d).unwrap()
}

fn app() -> Harness<'static, Studio> {
    let dir = std::env::temp_dir().join(format!("lightpdf-ui-{}", lightpdf_core::model::uid()));
    let mut h = Harness::builder()
        .with_size([1000.0, 800.0])
        .with_step_dt(1.0 / 60.0)
        .with_max_steps(10_000)
        .build_eframe(move |cc| Studio::with_dir(cc, dir, false));
    h.state_mut().import_files(vec![IncomingFile { name: "Test.pdf".into(), bytes: fixture(), origin: None }], true);
    for _ in 0..400 {
        h.step();
        if let Screen::Reader(r) = &h.state().screen {
            if r.page_count() > 0 && r.canvas.width() > 100.0 {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..5 {
        h.step();
    }
    assert!(matches!(h.state().screen, Screen::Reader(_)), "document did not open");
    h
}

fn reader<'a>(h: &'a mut Harness<'static, Studio>) -> &'a mut Reader {
    match &mut h.state_mut().screen {
        Screen::Reader(r) => r,
        _ => panic!("no reader"),
    }
}

fn rd<'a>(h: &'a Harness<'static, Studio>) -> &'a Reader {
    match &h.state().screen {
        Screen::Reader(r) => r,
        _ => panic!("no reader"),
    }
}

fn touch(h: &mut Harness<'static, Studio>, id: u64, phase: TouchPhase, pos: Pos2) {
    h.event(Event::Touch { device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: Some(0.5) });
    h.step();
}

/// A point on page 1 (screen coordinates).
fn on_page(h: &Harness<'static, Studio>, fx: f32, fy: f32) -> Pos2 {
    let r = rd(h).page_rect(0).intersect(rd(h).canvas);
    pos2(r.min.x + r.width() * fx, r.min.y + r.height() * fy)
}

fn set_tool(h: &mut Harness<'static, Studio>, t: Tool) {
    reader(h).tool = t;
    h.step();
}

fn pinch(h: &mut Harness<'static, Studio>, a: Pos2, b: Pos2, spread: f32) {
    touch(h, 1, TouchPhase::Start, a);
    touch(h, 1, TouchPhase::Move, a + egui::vec2(2.0, 1.0));
    touch(h, 2, TouchPhase::Start, b);
    for i in 1..=10 {
        let d = spread * i as f32 / 10.0;
        touch(h, 1, TouchPhase::Move, a - egui::vec2(d, d));
        touch(h, 2, TouchPhase::Move, b + egui::vec2(d, d));
    }
}

#[test]
fn finger_stroke_draws_ink() {
    let mut h = app();
    set_tool(&mut h, Tool::Ink);
    let p = on_page(&h, 0.3, 0.5);
    touch(&mut h, 1, TouchPhase::Start, p);
    for i in 1..=10 {
        touch(&mut h, 1, TouchPhase::Move, p + egui::vec2(i as f32 * 12.0, (i % 3) as f32 * 5.0));
    }
    touch(&mut h, 1, TouchPhase::End, p + egui::vec2(120.0, 0.0));
    let r = rd(&h);
    assert_eq!(r.annots.len(), 1);
    let Kind::Ink { paths, .. } = &r.annots[0].kind else { panic!() };
    assert!(paths[0].len() >= 8, "stroke starts where the finger landed and has all points");
    // first point = where the finger landed
    let first = r.pdf_to_screen(0, paths[0][0]);
    assert!(first.distance(p) < 1.0, "{first:?} vs {p:?}");
}

#[test]
fn pinch_zoom_with_every_drawing_tool_leaves_no_markup() {
    let mut h = app();
    for tool in [
        Tool::Ink,
        Tool::Highlighter,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Line,
        Tool::Arrow,
        Tool::Highlight,
        Tool::Underline,
        Tool::Redact,
        Tool::Text,
        Tool::Note,
    ] {
        set_tool(&mut h, tool);
        let z0 = rd(&h).zoom;
        let (a, b) = (on_page(&h, 0.4, 0.4), on_page(&h, 0.6, 0.6));
        pinch(&mut h, a, b, 60.0);
        // lift one finger, keep moving the other (the classic "ghost stroke" case)
        touch(&mut h, 1, TouchPhase::End, a);
        for i in 1..=6 {
            touch(&mut h, 2, TouchPhase::Move, b + egui::vec2(60.0 + i as f32 * 15.0, 60.0));
        }
        touch(&mut h, 2, TouchPhase::End, b + egui::vec2(150.0, 60.0));
        h.step();
        let r = rd(&h);
        assert!(r.annots.is_empty(), "{tool:?}: pinch created {:?}", r.annots.iter().map(|a| a.type_name()).collect::<Vec<_>>());
        assert!(r.zoom > z0 * 1.2, "{tool:?}: pinch should zoom ({z0} → {})", r.zoom);
        assert!(r.editing.is_none(), "{tool:?}: no editor opened");
        reader(&mut h).zoom = z0;
        reader(&mut h).offset = egui::Vec2::ZERO;
        reader(&mut h).clamp_offset();
        h.step();
    }
}

#[test]
fn second_finger_cancels_a_stroke_in_progress() {
    let mut h = app();
    set_tool(&mut h, Tool::Ink);
    let p = on_page(&h, 0.3, 0.5);
    touch(&mut h, 1, TouchPhase::Start, p);
    for i in 1..=8 {
        touch(&mut h, 1, TouchPhase::Move, p + egui::vec2(i as f32 * 15.0, 0.0));
    }
    // a stroke is visibly in progress now; a second finger lands → must vanish completely
    touch(&mut h, 2, TouchPhase::Start, p + egui::vec2(0.0, 120.0));
    touch(&mut h, 2, TouchPhase::Move, p + egui::vec2(10.0, 140.0));
    touch(&mut h, 1, TouchPhase::End, p + egui::vec2(120.0, 0.0));
    touch(&mut h, 2, TouchPhase::End, p + egui::vec2(10.0, 140.0));
    assert!(rd(&h).annots.is_empty());
    assert!(!rd(&h).can_undo(), "nothing to undo either");
}

#[test]
fn two_finger_tap_places_nothing_single_tap_places_note() {
    let mut h = app();
    set_tool(&mut h, Tool::Note);
    let p = on_page(&h, 0.5, 0.5);
    touch(&mut h, 1, TouchPhase::Start, p);
    touch(&mut h, 2, TouchPhase::Start, p + egui::vec2(40.0, 0.0));
    touch(&mut h, 1, TouchPhase::End, p);
    touch(&mut h, 2, TouchPhase::End, p + egui::vec2(40.0, 0.0));
    assert!(rd(&h).annots.is_empty());
    touch(&mut h, 3, TouchPhase::Start, p);
    touch(&mut h, 3, TouchPhase::End, p);
    assert_eq!(rd(&h).annots.len(), 1);
    assert!(matches!(rd(&h).annots[0].kind, Kind::Note { .. }));
}

#[test]
fn eraser_pinch_erases_nothing() {
    let mut h = app();
    set_tool(&mut h, Tool::Rect);
    let p = on_page(&h, 0.4, 0.45);
    touch(&mut h, 1, TouchPhase::Start, p);
    for i in 1..=6 {
        touch(&mut h, 1, TouchPhase::Move, p + egui::vec2(i as f32 * 20.0, i as f32 * 20.0));
    }
    touch(&mut h, 1, TouchPhase::End, p + egui::vec2(120.0, 120.0));
    assert_eq!(rd(&h).annots.len(), 1);
    set_tool(&mut h, Tool::Eraser);
    let c = p + egui::vec2(60.0, 60.0);
    pinch(&mut h, c, c + egui::vec2(30.0, 30.0), 40.0);
    touch(&mut h, 1, TouchPhase::End, c);
    touch(&mut h, 2, TouchPhase::End, c);
    assert_eq!(rd(&h).annots.len(), 1, "pinching over a comment with the eraser must not erase it");
    // a deliberate single-finger swipe does erase
    touch(&mut h, 3, TouchPhase::Start, c - egui::vec2(60.0, 0.0));
    for i in 1..=8 {
        touch(&mut h, 3, TouchPhase::Move, c - egui::vec2(60.0, 0.0) + egui::vec2(i as f32 * 15.0, 0.0));
    }
    touch(&mut h, 3, TouchPhase::End, c + egui::vec2(60.0, 0.0));
    assert!(rd(&h).annots.is_empty());
}

#[test]
fn one_finger_pans_with_hand_tool_and_tap_tools() {
    let mut h = app();
    for tool in [Tool::Hand, Tool::Text] {
        set_tool(&mut h, tool);
        let y0 = rd(&h).offset.y;
        let p = on_page(&h, 0.5, 0.7);
        touch(&mut h, 1, TouchPhase::Start, p);
        for i in 1..=8 {
            touch(&mut h, 1, TouchPhase::Move, p - egui::vec2(0.0, i as f32 * 25.0));
        }
        touch(&mut h, 1, TouchPhase::End, p - egui::vec2(0.0, 200.0));
        assert!(rd(&h).offset.y < y0 - 100.0, "{tool:?}: page should scroll ({y0} → {})", rd(&h).offset.y);
        assert!(rd(&h).annots.is_empty(), "{tool:?}: scrolling must not place anything");
    }
}

#[test]
fn mouse_text_box_and_highlight_with_text() {
    let mut h = app();
    // text box: click, type, click elsewhere
    set_tool(&mut h, Tool::Text);
    let p = on_page(&h, 0.3, 0.6);
    h.event(Event::PointerMoved(p));
    h.event(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.event(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.step();
    h.step();
    assert!(rd(&h).editing.is_some(), "text editor opens");
    h.event(Event::Text("Hallo aus Rust".into()));
    h.step();
    h.step();
    reader(&mut h).commit_editing();
    let r = rd(&h);
    assert_eq!(r.annots.len(), 1);
    let Kind::Text { text, .. } = &r.annots[0].kind else { panic!() };
    assert_eq!(text, "Hallo aus Rust");

    // highlight by dragging over "Hello World" on page 1
    set_tool(&mut h, Tool::Highlight);
    reader(&mut h).request_text(0);
    for _ in 0..200 {
        h.step();
        if rd(&h).text.contains_key(&0) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // "Page 1 " ends at x≈155; drag from inside "H" to well past the end of the line
    let a = rd(&h).pdf_to_screen(0, [160.0, 728.0]);
    let b = rd(&h).pdf_to_screen(0, [330.0, 728.0]);
    h.event(Event::PointerMoved(a));
    h.event(Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    for i in 1..=6 {
        h.event(Event::PointerMoved(a + (b - a) * (i as f32 / 6.0)));
    }
    h.event(Event::PointerButton { pos: b, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.step();
    let r = rd(&h);
    let hl = r.annots.iter().find(|a| matches!(a.kind, Kind::Highlight { .. })).expect("highlight created");
    let Kind::Highlight { text, rects } = &hl.kind else { unreachable!() };
    assert_eq!(text.as_deref(), Some("Hello World"));
    assert_eq!(rects.len(), 1);
}

#[test]
fn undo_redo_and_save_roundtrip() {
    let mut h = app();
    set_tool(&mut h, Tool::Ink);
    let p = on_page(&h, 0.3, 0.5);
    for k in 0..2u64 {
        let q = p + egui::vec2(0.0, k as f32 * 40.0);
        touch(&mut h, 10 + k, TouchPhase::Start, q);
        for i in 1..=5 {
            touch(&mut h, 10 + k, TouchPhase::Move, q + egui::vec2(i as f32 * 20.0, 0.0));
        }
        touch(&mut h, 10 + k, TouchPhase::End, q + egui::vec2(100.0, 0.0));
    }
    assert_eq!(rd(&h).annots.len(), 2);
    let ctx = h.ctx.clone();
    reader(&mut h).undo(&ctx);
    assert_eq!(rd(&h).annots.len(), 1);
    reader(&mut h).redo(&ctx);
    assert_eq!(rd(&h).annots.len(), 2);
    // save via the app (background task)
    let Screen::Reader(mut r) = std::mem::replace(&mut h.state_mut().screen, Screen::Library) else { panic!() };
    let id = r.meta.id.clone();
    r.save(h.state_mut(), false);
    h.state_mut().screen = Screen::Reader(r);
    for _ in 0..300 {
        h.step();
        if !rd(&h).dirty {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!rd(&h).dirty, "saved");
    let bytes = h.state().storage.read_doc(&id).unwrap();
    let imp = ops::import_pdf(&bytes, None).unwrap();
    assert_eq!(imp.annots.len(), 2, "comments are real PDF annotations in the saved file");
}

#[test]
fn page_operations_keep_comments_on_their_pages() {
    let mut h = app();
    set_tool(&mut h, Tool::Note);
    let p = on_page(&h, 0.5, 0.5);
    touch(&mut h, 1, TouchPhase::Start, p);
    touch(&mut h, 1, TouchPhase::End, p);
    reader(&mut h).commit_editing();
    assert_eq!(rd(&h).annots[0].page, 1);
    // move page 1 to the end
    let ctx = h.ctx.clone();
    let Screen::Reader(r) = std::mem::replace(&mut h.state_mut().screen, Screen::Library) else { panic!() };
    r.page_op(&mut h.state_mut().tasks, &ctx, "test".into(), |b| ops::reorder_pages(b, &[1, 2, 0]));
    h.state_mut().screen = Screen::Reader(r);
    for _ in 0..300 {
        h.step();
        if !rd(&h).is_loading() && rd(&h).annots.first().is_some_and(|a| a.page == 3) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rd(&h).annots.len(), 1);
    assert_eq!(rd(&h).annots[0].page, 3, "the note moved with its page");
    reader(&mut h).undo(&ctx);
    // the previous document version is prepared in the background
    for _ in 0..300 {
        h.step();
        if !rd(&h).is_loading() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rd(&h).annots[0].page, 1, "page operations are undoable");
}

#[test]
fn long_press_on_comment_opens_menu_without_side_effects() {
    let mut h = app();
    set_tool(&mut h, Tool::Rect);
    let p = on_page(&h, 0.4, 0.45);
    touch(&mut h, 1, TouchPhase::Start, p);
    for i in 1..=6 {
        touch(&mut h, 1, TouchPhase::Move, p + egui::vec2(i as f32 * 20.0, i as f32 * 20.0));
    }
    touch(&mut h, 1, TouchPhase::End, p + egui::vec2(120.0, 120.0));
    set_tool(&mut h, Tool::Hand);
    let c = p + egui::vec2(60.0, 60.0);
    let y0 = rd(&h).offset.y;
    touch(&mut h, 2, TouchPhase::Start, c);
    // hold still for > 0.5 s
    let t0 = h.ctx.input(|i| i.time);
    while h.ctx.input(|i| i.time) - t0 < 0.7 {
        h.step();
    }
    assert!(rd(&h).ctx_menu.is_some(), "long press opens the context menu");
    // moving / lifting the finger afterwards does nothing
    touch(&mut h, 2, TouchPhase::Move, c + egui::vec2(0.0, -80.0));
    touch(&mut h, 2, TouchPhase::End, c + egui::vec2(0.0, -80.0));
    assert_eq!(rd(&h).offset.y, y0, "no scrolling after a long press");
    assert!(rd(&h).ctx_menu.is_some(), "menu stays open after lifting");
    assert_eq!(rd(&h).annots.len(), 1);
}

#[test]
fn right_click_opens_menu_on_desktop() {
    let mut h = app();
    set_tool(&mut h, Tool::Note);
    let p = on_page(&h, 0.5, 0.5);
    touch(&mut h, 1, TouchPhase::Start, p);
    touch(&mut h, 1, TouchPhase::End, p);
    reader(&mut h).commit_editing();
    set_tool(&mut h, Tool::Select);
    // touches were recent: wait so the mouse counts as a mouse
    let t0 = h.ctx.input(|i| i.time);
    while h.ctx.input(|i| i.time) - t0 < 1.0 {
        h.step();
    }
    let q = p + egui::vec2(6.0, 6.0);
    h.event(Event::PointerMoved(q));
    h.event(Event::PointerButton { pos: q, button: egui::PointerButton::Secondary, pressed: true, modifiers: Default::default() });
    h.event(Event::PointerButton { pos: q, button: egui::PointerButton::Secondary, pressed: false, modifiers: Default::default() });
    h.step();
    assert!(rd(&h).ctx_menu.is_some());
}

#[test]
fn double_tap_zooms_smoothly() {
    let mut h = app();
    set_tool(&mut h, Tool::Hand);
    let z0 = rd(&h).zoom;
    let p = on_page(&h, 0.5, 0.5);
    for id in [1, 2] {
        touch(&mut h, id, TouchPhase::Start, p);
        touch(&mut h, id, TouchPhase::End, p);
    }
    h.step();
    let mid = rd(&h).zoom;
    assert!(mid > z0 && mid < z0 * 2.0 * 0.99, "animates: not there at once ({z0} → {mid})");
    for _ in 0..40 {
        h.step();
    }
    let z = rd(&h).zoom;
    assert!((z / z0 - 2.0).abs() < 0.02, "ends at 2× ({z0} → {z})");
}

#[test]
fn tap_hides_and_shows_toolbars_while_reading() {
    let mut h = app();
    set_tool(&mut h, Tool::Hand);
    let p = on_page(&h, 0.5, 0.5);
    touch(&mut h, 1, TouchPhase::Start, p);
    touch(&mut h, 1, TouchPhase::End, p);
    // wait past the double-tap window
    let t0 = h.ctx.input(|i| i.time);
    while h.ctx.input(|i| i.time) - t0 < 0.5 {
        h.step();
    }
    assert!(rd(&h).hide_chrome());
    touch(&mut h, 2, TouchPhase::Start, p);
    touch(&mut h, 2, TouchPhase::End, p);
    let t0 = h.ctx.input(|i| i.time);
    while h.ctx.input(|i| i.time) - t0 < 0.5 {
        h.step();
    }
    assert!(!rd(&h).hide_chrome());
}

#[test]
fn notched_mouse_wheel_glides() {
    let mut h = app();
    let t0 = h.ctx.input(|i| i.time);
    while h.ctx.input(|i| i.time) - t0 < 1.0 {
        h.step();
    }
    let p = rd(&h).canvas.center();
    h.event(Event::PointerMoved(p));
    h.step();
    let y0 = rd(&h).offset.y;
    h.event(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, -3.0),
        modifiers: Default::default(),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.step();
    let y1 = rd(&h).offset.y;
    assert!(y1 < y0 && y1 > y0 - 120.0 * 0.9, "glides, doesn't jump ({y0} → {y1})");
    for _ in 0..60 {
        h.step();
    }
    let y2 = rd(&h).offset.y;
    assert!((y2 - (y0 - 120.0)).abs() < 1.0, "arrives exactly ({y0} → {y2})");
}

#[test]
fn phone_and_tablet_layouts_are_accessible() {
    // The harness fails if any widget lacks an accessible name. The phone layout has its own
    // header and bottom toolbar, so check it (and a tablet) explicitly.
    for (size, ppp) in [([400.0, 860.0], 3.0), ([1024.0, 1366.0], 2.0)] {
        let dir = std::env::temp_dir().join(format!("lightpdf-ui-{}", lightpdf_core::model::uid()));
        let mut h = Harness::builder()
            .with_size(size)
            .with_pixels_per_point(ppp)
            .with_step_dt(1.0 / 60.0)
            .build_eframe(move |cc| Studio::with_dir(cc, dir, false));
        h.step(); // library
        h.state_mut().import_files(vec![IncomingFile { name: "Test.pdf".into(), bytes: fixture(), origin: None }], true);
        for _ in 0..400 {
            h.step();
            if matches!(h.state().screen, Screen::Reader(_)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        for tool in [Tool::Hand, Tool::Ink, Tool::Text] {
            reader(&mut h).tool = tool;
            h.step(); // reader with its toolbars
        }
    }
}

fn unpack_v2_fixture(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lp-v2ui-{}", lightpdf_core::model::uid()));
    let f = std::fs::File::open(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../lightpdf-core/tests/fixtures").join(name))
        .unwrap();
    zip::ZipArchive::new(f).unwrap().extract(&dir).unwrap();
    dir
}

fn wait(h: &mut Harness<'static, Studio>, mut done: impl FnMut(&Studio) -> bool) {
    for _ in 0..2000 {
        h.step();
        if done(h.state()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    panic!("timed out");
}

#[test]
fn imports_everything_from_lightpdf_studio_2() {
    let root = unpack_v2_fixture("v2-profile2.zip");
    let dir = std::env::temp_dir().join(format!("lightpdf-ui-{}", lightpdf_core::model::uid()));
    let mut h = Harness::builder()
        .with_size([1000.0, 800.0])
        .with_step_dt(1.0 / 60.0)
        .with_max_steps(10_000)
        .build_eframe(move |cc| Studio::with_dir(cc, dir, false));
    h.step();

    // 1. found by searching, the question shows what's there
    let ctx = h.ctx.clone();
    h.state_mut().migration.start_scan(&ctx, vec![root.clone()], true);
    wait(&mut h, |s| s.migration.offer.is_some());
    let sum = h.state().migration.offer.as_ref().unwrap().summary.clone();
    assert_eq!((sum.pdfs, sum.comments, sum.folders, sum.signatures), (2, 3, 1, 2));

    // 2. import
    let o = h.state_mut().migration.offer.take().unwrap();
    lightpdf_studio::migrate::start_import(h.state_mut(), o.summary.source, true);
    wait(&mut h, |s| s.storage.lib.v2.imported);
    let lib = &h.state().storage.lib;
    let mut names: Vec<_> = lib.docs.iter().map(|d| d.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["Großes Handbuch – Ümlaut", "Kleiner Vertrag (neu)"]);
    let d1 = lib.docs.iter().find(|d| d.id == "d1").unwrap();
    assert_eq!((d1.folder_id.as_deref(), d1.starred, d1.pages), (Some("f1"), true, 6));
    let d2 = lib.docs.iter().find(|d| d.id == "d2").unwrap();
    assert_eq!((d2.last_page, d2.path.as_deref()), (2, None), "a v2 path that doesn't exist here is dropped");
    assert_eq!(lib.folders.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Verträge"]);
    assert_eq!(lib.signatures.len(), 2);
    for sig in &lib.signatures {
        assert!(std::fs::read(h.state().storage.signature_path(&sig.id)).unwrap().starts_with(b"\x89PNG"));
    }
    let st = &lib.settings;
    assert_eq!((st.author.as_str(), st.english, st.grid), ("Olli", false, false));
    assert_eq!(st.theme, lightpdf_studio::storage::ThemeMode::Dark);
    assert_eq!(st.reading, lightpdf_studio::storage::Reading::Sepia);
    assert_eq!(st.sort, lightpdf_studio::storage::SortBy::Name);

    // 3. the document opens with its comments as editable objects
    h.state_mut().open_doc_id("d1");
    wait(&mut h, |s| matches!(&s.screen, Screen::Reader(r) if r.page_count() > 0));
    assert_eq!(rd(&h).annots.len(), 3);
    assert!(rd(&h).annots.iter().any(|a| a.note.as_deref() == Some("Wichtig ✓")));

    // 4. importing again duplicates nothing
    let n = h.state().storage.lib.docs.len();
    lightpdf_studio::migrate::start_import(h.state_mut(), sum.source.clone(), true);
    for _ in 0..300 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    assert_eq!(h.state().storage.lib.docs.len(), n);
    assert_eq!(h.state().storage.lib.signatures.len(), 2);
    let _ = std::fs::remove_dir_all(root);
}
