//! Frame-time benchmark: scrolling, flinging and pinch-zooming a 40-page document,
//! measured on the UI thread (what decides whether the app stutters).
//! Run: `cargo test --release -p lightpdf-studio --test perf -- --ignored --nocapture`

use eframe::egui::{self, Event, Pos2, TouchDeviceId, TouchId, TouchPhase, pos2, vec2};
use egui_kittest::Harness;
use lightpdf_core::lopdf::dictionary;
use lightpdf_core::pdfdoc;
use lightpdf_studio::app::{Screen, Studio};
use lightpdf_studio::platform::IncomingFile;
use lightpdf_studio::reader::{Reader, UPLOADED_PX};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn heavy_doc(pages: usize) -> Vec<u8> {
    let mut d = pdfdoc::new_document();
    let font =
        d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    for p in 0..pages {
        let mut c = String::new();
        for l in 0..55 {
            c += &format!(
                "BT /F1 10 Tf 50 {} Td (Page {} line {} - Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod.) Tj ET\n",
                780 - l * 13,
                p + 1,
                l
            );
        }
        for k in 0..40 {
            c += &format!("{} {} {} rg {} {} 30 30 re f\n", (k % 5) as f32 / 5.0, 0.4, 0.7, 40 + (k % 10) * 52, 40 + (k / 10) * 40);
        }
        pdfdoc::add_page(&mut d, [612.0, 792.0], c.into_bytes(), dictionary! { "Font" => dictionary! { "F1" => font } }).unwrap();
    }
    pdfdoc::save(&mut d).unwrap()
}

struct Stats {
    frames: Vec<f64>,
    px: u64,
}

impl Stats {
    fn report(&self, name: &str) -> (f64, f64) {
        let mut v = self.frames.clone();
        v.sort_by(f64::total_cmp);
        let p = |q: f64| v[((v.len() as f64 * q) as usize).min(v.len() - 1)];
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        let over = v.iter().filter(|&&t| t > 8.0).count();
        println!(
            "{name:<34} frames {:>4}  mean {:>5.2} ms  p95 {:>5.2}  p99 {:>5.2}  max {:>6.2}  >8ms {:>3}  uploaded {:>6.1} MPx",
            v.len(),
            mean,
            p(0.95),
            p(0.99),
            v[v.len() - 1],
            over,
            self.px as f64 / 1e6
        );
        (p(0.99), v[v.len() - 1])
    }
}

fn rd<'a>(h: &'a Harness<'static, Studio>) -> &'a Reader {
    match &h.state().screen {
        Screen::Reader(r) => r,
        _ => panic!(),
    }
}

/// One frame: queue events, step once, sleep a bit like a 120 Hz display would.
fn frame(h: &mut Harness<'static, Studio>, events: Vec<Event>, st: &mut Stats) {
    for e in events {
        h.input_mut().events.push(e);
    }
    let px0 = UPLOADED_PX.load(Ordering::Relaxed);
    let t = Instant::now();
    h.step();
    st.frames.push(t.elapsed().as_secs_f64() * 1000.0);
    st.px += UPLOADED_PX.load(Ordering::Relaxed) - px0;
    std::thread::sleep(Duration::from_millis(8));
}

fn touch(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
    Event::Touch { device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: Some(0.5) }
}

fn open(size: [f32; 2], ppp: f32) -> Harness<'static, Studio> {
    let dir = std::env::temp_dir().join(format!("lightpdf-perf-{}", lightpdf_core::model::uid()));
    let mut h = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(ppp)
        .with_step_dt(1.0 / 120.0)
        .with_max_steps(100_000)
        .build_eframe(move |cc| Studio::with_dir(cc, dir, false));
    h.state_mut().import_files(vec![IncomingFile { name: "Heavy.pdf".into(), bytes: heavy_doc(40), origin: None }], true);
    for _ in 0..2000 {
        h.step();
        if let Screen::Reader(r) = &h.state().screen {
            if r.page_count() > 0 && r.canvas.width() > 100.0 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // let the first pages render
    let mut warm = Stats { frames: vec![], px: 0 };
    for _ in 0..120 {
        frame(&mut h, vec![], &mut warm);
    }
    h
}

fn scenario(name: &str, size: [f32; 2], ppp: f32) -> Vec<(f64, f64)> {
    println!("--- {name} ({}×{} pt @ {ppp}x)", size[0], size[1]);
    let mut h = open(size, ppp);
    let c = rd(&h).canvas.center();
    let mut out = vec![];

    // 1. fling down the document
    let mut st = Stats { frames: vec![], px: 0 };
    frame(&mut h, vec![touch(1, TouchPhase::Start, c + vec2(0.0, 200.0))], &mut st);
    for i in 1..=8 {
        frame(&mut h, vec![touch(1, TouchPhase::Move, c + vec2(0.0, 200.0 - i as f32 * 45.0))], &mut st);
    }
    frame(&mut h, vec![touch(1, TouchPhase::End, c + vec2(0.0, -160.0))], &mut st);
    for _ in 0..150 {
        frame(&mut h, vec![], &mut st);
    }
    out.push(st.report("fling scroll"));

    // 2. slow continuous drag (reading)
    let mut st = Stats { frames: vec![], px: 0 };
    frame(&mut h, vec![touch(2, TouchPhase::Start, c + vec2(0.0, 250.0))], &mut st);
    for i in 1..=120 {
        frame(&mut h, vec![touch(2, TouchPhase::Move, c + vec2(0.0, 250.0 - i as f32 * 4.0))], &mut st);
    }
    frame(&mut h, vec![touch(2, TouchPhase::End, c + vec2(0.0, -230.0))], &mut st);
    for _ in 0..60 {
        frame(&mut h, vec![], &mut st);
    }
    out.push(st.report("slow drag"));

    // 3. pinch zoom in ×4, hold, settle
    let mut st = Stats { frames: vec![], px: 0 };
    let (a, b) = (c - vec2(40.0, 40.0), c + vec2(40.0, 40.0));
    frame(&mut h, vec![touch(3, TouchPhase::Start, a), touch(4, TouchPhase::Start, b)], &mut st);
    for i in 1..=60 {
        let d = i as f32 * 2.5;
        frame(&mut h, vec![touch(3, TouchPhase::Move, a - vec2(d, d)), touch(4, TouchPhase::Move, b + vec2(d, d))], &mut st);
    }
    frame(&mut h, vec![touch(3, TouchPhase::End, a - vec2(150.0, 150.0)), touch(4, TouchPhase::End, b + vec2(150.0, 150.0))], &mut st);
    for _ in 0..200 {
        frame(&mut h, vec![], &mut st);
    }
    println!("   zoom now {:.2}", rd(&h).zoom);
    out.push(st.report("pinch zoom ×4 + settle"));

    // 4. pan around while zoomed in
    let mut st = Stats { frames: vec![], px: 0 };
    frame(&mut h, vec![touch(5, TouchPhase::Start, c)], &mut st);
    for i in 1..=100 {
        let t = i as f32 / 100.0 * std::f32::consts::TAU;
        frame(&mut h, vec![touch(5, TouchPhase::Move, c + vec2(t.sin() * 150.0, (t * 2.0).sin() * 150.0))], &mut st);
    }
    frame(&mut h, vec![touch(5, TouchPhase::End, c)], &mut st);
    for _ in 0..100 {
        frame(&mut h, vec![], &mut st);
    }
    out.push(st.report("pan while zoomed"));

    // 5. pinch back out fast
    let mut st = Stats { frames: vec![], px: 0 };
    let (a, b) = (c - vec2(160.0, 160.0), c + vec2(160.0, 160.0));
    frame(&mut h, vec![touch(6, TouchPhase::Start, a), touch(7, TouchPhase::Start, b)], &mut st);
    for i in 1..=30 {
        let d = i as f32 * 5.0;
        frame(&mut h, vec![touch(6, TouchPhase::Move, a + vec2(d, d)), touch(7, TouchPhase::Move, b - vec2(d, d))], &mut st);
    }
    frame(&mut h, vec![touch(6, TouchPhase::End, c), touch(7, TouchPhase::End, c)], &mut st);
    for _ in 0..150 {
        frame(&mut h, vec![], &mut st);
    }
    out.push(st.report("pinch out + settle"));
    let _ = pos2(0.0, 0.0);
    let _ = egui::Vec2::ZERO;
    out
}

#[test]
#[ignore]
fn frame_times() {
    scenario("phone", [400.0, 860.0], 3.0);
    scenario("tablet", [1024.0, 1366.0], 2.0);
    scenario("desktop", [1280.0, 800.0], 1.0);
}
