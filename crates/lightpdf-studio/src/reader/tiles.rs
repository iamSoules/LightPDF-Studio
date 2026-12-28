//! Tiled level-of-detail page rendering — the reason zooming and panning stay smooth.
//!
//! * Pages are cut into 512 px tiles at discrete zoom levels (steps of √2). Within a level,
//!   zooming only scales textures on the GPU; a level is always rendered at least as sharp
//!   as the screen needs.
//! * Only tiles in (and just around) the viewport are requested, most central first, and the
//!   request queue is replaced whenever the view changes, so nothing stale is rendered.
//! * Every page also has a small "base" texture, drawn underneath: no white pages while
//!   flinging, and tiles of other levels fill in while the right ones arrive.
//! * Uploads to the GPU are limited per frame and the cache has a memory budget, so no single
//!   frame stalls and memory stays flat on phones.

use super::UPLOADED_PX;
use crate::storage::Reading;
use eframe::egui::{self, Color32, Pos2, Rect, TextureHandle, vec2};
use lightpdf_core::geom::PageGeom;
use lightpdf_core::render::{Bitmap, Job, RenderPool};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;

pub const TILE: u32 = 512;
/// Long side of the always-present low-resolution page texture (pixels).
const BASE_PX: f64 = 640.0;
/// Render tag marking base textures (thumbnails use `u64::MAX`).
const BASE_TAG: u64 = 1 << 62;
const UV: Rect = Rect { min: Pos2 { x: 0.0, y: 0.0 }, max: Pos2 { x: 1.0, y: 1.0 } };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    pub page: u32,
    pub lod: i8,
    pub tx: u16,
    pub ty: u16,
}

impl TileKey {
    /// page 20 bits · lod 6 · tx 12 · ty 12 · generation 8
    fn encode(&self, generation: u8) -> u64 {
        (self.page as u64 & 0xF_FFFF)
            | (((self.lod as i64 + 32) as u64 & 0x3F) << 20)
            | ((self.tx as u64 & 0xFFF) << 26)
            | ((self.ty as u64 & 0xFFF) << 38)
            | ((generation as u64) << 50)
    }
    fn decode(v: u64) -> (Self, u8) {
        (
            Self {
                page: (v & 0xF_FFFF) as u32,
                lod: (((v >> 20) & 0x3F) as i64 - 32) as i8,
                tx: ((v >> 26) & 0xFFF) as u16,
                ty: ((v >> 38) & 0xFFF) as u16,
            },
            ((v >> 50) & 0xFF) as u8,
        )
    }
}

/// Zoom level for a wanted device scale (pixels per PDF point): the next √2 step above it.
pub fn lod_for(scale: f64) -> i8 {
    ((2.0 * scale.max(1e-3).log2()).ceil() as i32).clamp(-12, 14) as i8
}

pub fn lod_scale(lod: i8) -> f64 {
    2f64.powf(lod as f64 / 2.0)
}

struct Entry {
    tex: TextureHandle,
    px: u64,
    last_used: u64,
}

struct Base {
    entry: Entry,
}

enum Pending {
    Tile(TileKey, Bitmap),
    Base(usize, Bitmap),
}

#[derive(Default)]
pub struct FrameStats {
    pub uploads: usize,
    pub tiles_drawn: usize,
    pub queued: usize,
}

pub struct Tiles {
    tiles: HashMap<TileKey, Entry>,
    bases: HashMap<usize, Base>,
    pending: VecDeque<Pending>,
    /// Tiles received but not uploaded yet (upload slots are limited per frame).
    pending_keys: HashSet<TileKey>,
    in_flight: HashSet<TileKey>,
    base_requested: HashSet<usize>,
    queued: Vec<u64>,
    frame: u64,
    used_px: u64,
    budget_px: u64,
    uploads_per_frame: usize,
    /// Changes with view rotation / reading mode: results of an older generation are dropped.
    generation: u8,
    rotation: i32,
    reading: Reading,
    pub active_lod: Option<i8>,
    pub stats: FrameStats,
}

impl Tiles {
    pub fn new(mobile: bool) -> Self {
        Self {
            tiles: HashMap::new(),
            bases: HashMap::new(),
            pending: VecDeque::new(),
            pending_keys: HashSet::new(),
            in_flight: HashSet::new(),
            base_requested: HashSet::new(),
            queued: Vec::new(),
            frame: 0,
            used_px: 0,
            // ~4 bytes per pixel: 160 MB on desktop, 96 MB on phones
            budget_px: if mobile { 24_000_000 } else { 40_000_000 },
            uploads_per_frame: if mobile { 3 } else { 5 },
            generation: 0,
            rotation: 0,
            reading: Reading::Normal,
            active_lod: None,
            stats: FrameStats::default(),
        }
    }

    /// Drops everything (new document, rotation or reading mode change).
    pub fn reset(&mut self, rotation: i32, reading: Reading) {
        self.tiles.clear();
        self.bases.clear();
        self.pending.clear();
        self.pending_keys.clear();
        self.in_flight.clear();
        self.base_requested.clear();
        self.queued.clear();
        self.used_px = 0;
        self.generation = self.generation.wrapping_add(1);
        self.rotation = rotation;
        self.reading = reading;
        self.active_lod = None;
    }

    pub fn ensure(&mut self, rotation: i32, reading: Reading) {
        if rotation != self.rotation || reading != self.reading {
            self.reset(rotation, reading);
        }
    }

    // ------------------------------------------------------------------ results

    /// A tile result from the render pool.
    pub fn on_tile(&mut self, key: u64, bmp: Bitmap) {
        let (k, generation) = TileKey::decode(key);
        if generation != self.generation {
            return;
        }
        self.in_flight.remove(&k);
        if !self.tiles.contains_key(&k) && self.pending_keys.insert(k) {
            self.pending.push_back(Pending::Tile(k, bmp));
        }
    }

    /// A base result; returns false if the tag isn't a base tag.
    pub fn on_render(&mut self, page: usize, rotation: i32, tag: u64, bmp: Bitmap) -> bool {
        if tag & BASE_TAG == 0 || tag == u64::MAX {
            return false;
        }
        if ((tag >> 32) & 0xFF) as u8 == self.generation && rotation == self.rotation {
            self.pending.push_back(Pending::Base(page, bmp));
        }
        true
    }

    fn upload(&mut self, ctx: &egui::Context, name: String, bmp: &Bitmap) -> Entry {
        let img = to_color_image(bmp, self.reading);
        let px = bmp.w as u64 * bmp.h as u64;
        UPLOADED_PX.fetch_add(px, Ordering::Relaxed);
        self.used_px += px;
        Entry { tex: ctx.load_texture(name, img, egui::TextureOptions::LINEAR), px, last_used: self.frame }
    }

    /// Moves a few received bitmaps to the GPU (bounded per frame), most useful first.
    fn upload_pending(&mut self, ctx: &egui::Context, visible: &HashSet<usize>) {
        // tiles of a level the view has left are dropped, not uploaded
        let active = self.active_lod;
        let keys = &mut self.pending_keys;
        self.pending.retain(|p| match p {
            Pending::Tile(k, _) if Some(k.lod) != active => {
                keys.remove(k);
                false
            }
            _ => true,
        });
        // bases of visible pages first (they prevent white pages), then tiles of the active level
        let mut order: Vec<usize> = (0..self.pending.len()).collect();
        order.sort_by_key(|&i| match &self.pending[i] {
            Pending::Base(p, _) => {
                if visible.contains(p) {
                    0
                } else {
                    3
                }
            }
            Pending::Tile(k, _) => {
                if Some(k.lod) == active && visible.contains(&(k.page as usize)) {
                    1
                } else {
                    2
                }
            }
        });
        let take: Vec<usize> = order.into_iter().take(self.uploads_per_frame).collect();
        let mut items: Vec<Pending> = Vec::new();
        let mut keep = VecDeque::new();
        for (i, p) in std::mem::take(&mut self.pending).into_iter().enumerate() {
            if take.contains(&i) { items.push(p) } else { keep.push_back(p) }
        }
        self.pending = keep;
        for p in items {
            match p {
                Pending::Tile(k, bmp) => {
                    self.pending_keys.remove(&k);
                    let e = self.upload(ctx, format!("t{}:{}:{}:{}", k.page, k.lod, k.tx, k.ty), &bmp);
                    if let Some(old) = self.tiles.insert(k, e) {
                        self.used_px -= old.px;
                    }
                }
                Pending::Base(page, bmp) => {
                    let e = self.upload(ctx, format!("b{page}"), &bmp);
                    if let Some(old) = self.bases.insert(page, Base { entry: e }) {
                        self.used_px -= old.entry.px;
                    }
                }
            }
            self.stats.uploads += 1;
        }
        if !self.pending.is_empty() {
            ctx.request_repaint();
        }
        // results nobody needs any more (scrolled far away) are dropped instead of uploaded
        if self.pending.len() > 64 {
            let keys = &mut self.pending_keys;
            self.pending.retain(|p| match p {
                Pending::Base(page, _) => visible.contains(page),
                Pending::Tile(k, _) => {
                    let keep = visible.contains(&(k.page as usize));
                    if !keep {
                        keys.remove(k);
                    }
                    keep
                }
            });
        }
    }

    fn evict(&mut self) {
        if self.used_px <= self.budget_px {
            return;
        }
        let frame = self.frame;
        let mut list: Vec<(u64, TileKey)> =
            self.tiles.iter().filter(|(_, e)| e.last_used + 2 < frame).map(|(k, e)| (e.last_used, *k)).collect();
        list.sort();
        for (_, k) in list {
            if self.used_px <= self.budget_px * 9 / 10 {
                break;
            }
            if let Some(e) = self.tiles.remove(&k) {
                self.used_px -= e.px;
            }
        }
        if self.used_px > self.budget_px {
            let mut bases: Vec<(u64, usize)> =
                self.bases.iter().filter(|(_, b)| b.entry.last_used + 2 < frame).map(|(p, b)| (b.entry.last_used, *p)).collect();
            bases.sort();
            for (_, p) in bases {
                if self.used_px <= self.budget_px * 9 / 10 {
                    break;
                }
                if let Some(b) = self.bases.remove(&p) {
                    self.used_px -= b.entry.px;
                    self.base_requested.remove(&p);
                }
            }
        }
    }

    // ------------------------------------------------------------------ per frame

    /// Decides what to render and uploads what arrived.
    /// `pages`: (index, screen rect, geometry) of pages near the viewport (with margin).
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        pool: &RenderPool,
        pages: &[(usize, Rect, PageGeom)],
        viewport: Rect,
        zoom: f32,
        ppp: f32,
        settled: bool,
    ) {
        self.frame += 1;
        self.stats = FrameStats::default();
        let want = zoom as f64 * ppp as f64;
        let target = lod_for(want);
        // switch level only when the user stopped zooming (pinching keeps the current tiles)
        if settled || self.active_lod.is_none() {
            self.active_lod = Some(target);
        }
        let lod = self.active_lod.unwrap();
        let s = lod_scale(lod);
        let visible: HashSet<usize> = pages.iter().filter(|p| p.1.intersects(viewport)).map(|p| p.0).collect();

        self.upload_pending(ctx, &visible);

        // bases for pages near the viewport
        for (i, _, g) in pages {
            if let Some(b) = self.bases.get_mut(i) {
                b.entry.last_used = self.frame; // near the viewport: keep
                continue;
            }
            if self.base_requested.insert(*i) {
                let bs = (BASE_PX / g.width().max(g.height())).min(want.max(0.25));
                pool.submit(Job::Render {
                    page: *i,
                    scale: bs,
                    rotation: self.rotation,
                    region: None,
                    tag: BASE_TAG | ((self.generation as u64) << 32) | *i as u64,
                });
            }
        }

        // While zooming towards another level, request nothing: the current tiles are just
        // scaled, and the new level is rendered as soon as the gesture settles.
        let changing = target != lod;
        // tiles of the active level in the viewport (+ a quarter screen around it)
        let margin = viewport.size() * 0.25;
        let area = viewport.expand2(margin);
        let center = viewport.center();
        let mut wanted: Vec<(f32, TileKey, Rect)> = Vec::new();
        for (i, pr, g) in pages.iter().filter(|_| !changing) {
            let vis = pr.intersect(area);
            if !vis.is_positive() {
                continue;
            }
            let (wpx, hpx) = ((g.width() * s).ceil(), (g.height() * s).ceil());
            // a page that the base already shows sharply needs no tiles
            if self.bases.get(i).is_some_and(|_| (BASE_PX / g.width().max(g.height())) >= s * 0.999) {
                continue;
            }
            let k = s as f32 / zoom; // screen points → tile pixels
            let x0 = (((vis.min.x - pr.min.x) * k) / TILE as f32).floor().max(0.0) as u32;
            let y0 = (((vis.min.y - pr.min.y) * k) / TILE as f32).floor().max(0.0) as u32;
            let x1 = ((((vis.max.x - pr.min.x) * k) / TILE as f32).ceil() as u32).min((wpx as u32).div_ceil(TILE));
            let y1 = ((((vis.max.y - pr.min.y) * k) / TILE as f32).ceil() as u32).min((hpx as u32).div_ceil(TILE));
            for ty in y0..y1 {
                for tx in x0..x1 {
                    let key = TileKey { page: *i as u32, lod, tx: tx as u16, ty: ty as u16 };
                    let r = tile_screen_rect(*pr, zoom, s, tx, ty, wpx, hpx);
                    if let Some(e) = self.tiles.get_mut(&key) {
                        e.last_used = self.frame;
                        continue;
                    }
                    if self.in_flight.contains(&key) || self.pending_keys.contains(&key) {
                        continue;
                    }
                    // on screen beats margin; then distance to the centre
                    let on_screen = if r.intersects(viewport) { 0.0 } else { 1e6 };
                    wanted.push((on_screen + r.center().distance_sq(center), key, r));
                }
            }
        }
        wanted.sort_by(|a, b| a.0.total_cmp(&b.0));
        wanted.truncate(96);
        let keys: Vec<u64> = wanted.iter().map(|w| w.1.encode(self.generation)).collect();
        if keys != self.queued {
            let jobs = wanted
                .iter()
                .map(|(_, k, _)| {
                    let g = pages.iter().find(|p| p.0 == k.page as usize).unwrap().2;
                    let (wpx, hpx) = ((g.width() * s).ceil(), (g.height() * s).ceil());
                    let x0 = (k.tx as u32 * TILE) as f64;
                    let y0 = (k.ty as u32 * TILE) as f64;
                    let x1 = ((k.tx as u32 + 1) * TILE) as f64;
                    let y1 = ((k.ty as u32 + 1) * TILE) as f64;
                    Job::Tile {
                        page: k.page as usize,
                        scale: s,
                        rotation: self.rotation,
                        region: [x0 / s, y0 / s, x1.min(wpx) / s, y1.min(hpx) / s],
                        key: k.encode(self.generation),
                    }
                })
                .collect();
            let removed = pool.set_tile_queue(jobs);
            // jobs that were still queued (not yet picked by a worker) are no longer in flight
            for r in removed {
                self.in_flight.remove(&TileKey::decode(r).0);
            }
            for w in &wanted {
                self.in_flight.insert(w.1);
            }
            self.queued = keys;
        }
        self.stats.queued = self.queued.len();
        self.evict();
    }

    /// Draws a page: base underneath, other levels as fill-in, the active level on top.
    pub fn paint_page(&mut self, painter: &egui::Painter, page: usize, pr: Rect, g: &PageGeom, zoom: f32, clip: Rect, tint: Color32) {
        if let Some(b) = self.bases.get_mut(&page) {
            b.entry.last_used = self.frame;
            painter.image(b.entry.tex.id(), pr, UV, tint);
        }
        let active = self.active_lod;
        let mut list: Vec<(i32, TileKey)> = self
            .tiles
            .keys()
            .filter(|k| k.page as usize == page)
            .map(|k| (if Some(k.lod) == active { i32::MAX } else { -(k.lod as i32 - active.unwrap_or(0) as i32).abs() }, *k))
            .collect();
        list.sort_by_key(|x| x.0);
        for (_, k) in list {
            let s = lod_scale(k.lod);
            let (wpx, hpx) = ((g.width() * s).ceil(), (g.height() * s).ceil());
            let r = tile_screen_rect(pr, zoom, s, k.tx as u32, k.ty as u32, wpx, hpx);
            if !r.intersects(clip) {
                continue;
            }
            let e = self.tiles.get_mut(&k).unwrap();
            if Some(k.lod) == active {
                e.last_used = self.frame;
            }
            painter.image(e.tex.id(), r, UV, tint);
            self.stats.tiles_drawn += 1;
        }
    }

    pub fn memory_mb(&self) -> f64 {
        self.used_px as f64 * 4.0 / 1e6
    }
}

/// Screen rect of a tile (clipped to the page's pixel size).
fn tile_screen_rect(pr: Rect, zoom: f32, s: f64, tx: u32, ty: u32, wpx: f64, hpx: f64) -> Rect {
    let k = zoom as f64 / s; // tile pixels → screen points
    let x0 = (tx * TILE) as f64;
    let y0 = (ty * TILE) as f64;
    let x1 = (((tx + 1) * TILE) as f64).min(wpx);
    let y1 = (((ty + 1) * TILE) as f64).min(hpx);
    Rect::from_min_max(pr.min + vec2((x0 * k) as f32, (y0 * k) as f32), pr.min + vec2((x1 * k) as f32, (y1 * k) as f32))
}

/// Bitmap → egui image; night mode is applied here (once, not per frame).
pub fn to_color_image(bmp: &Bitmap, reading: Reading) -> egui::ColorImage {
    let size = [bmp.w as usize, bmp.h as usize];
    let pixels: Vec<Color32> = if reading == Reading::Night {
        bmp.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let (r, g, b) = (255 - p[0], 255 - p[1], 255 - p[2]);
                Color32::from_rgb((r as u16 * 235 / 255 + 14) as u8, (g as u16 * 230 / 255 + 14) as u8, (b as u16 * 220 / 255 + 12) as u8)
            })
            .collect()
    } else {
        // pages are rendered on white (opaque), so premultiplied == straight alpha
        bmp.rgba.as_chunks::<4>().0.iter().map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])).collect()
    };
    egui::ColorImage::new(size, pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_roundtrip() {
        for k in [TileKey { page: 0, lod: -12, tx: 0, ty: 0 }, TileKey { page: 99_999, lod: 14, tx: 4095, ty: 77 }] {
            for gen_ in [0u8, 7, 255] {
                assert_eq!(TileKey::decode(k.encode(gen_)), (k, gen_));
            }
        }
    }

    #[test]
    fn levels_are_never_blurry() {
        for w in [0.3, 1.0, 1.4, 2.0, 2.5, 3.0, 7.9] {
            let s = lod_scale(lod_for(w));
            assert!(s >= w * 0.999 && s < w * 1.42, "{w} → {s}");
        }
    }
}
