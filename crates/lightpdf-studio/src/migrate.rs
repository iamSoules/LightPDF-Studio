//! Taking over everything from LightPDF Studio 2: documents (with their comments), folders,
//! stars, reading positions, saved signatures and settings.
//!
//! On start, v2's data is looked for in the background (Android: inside this very app, which
//! replaced v2; desktop: Electron's data folder). If found and not imported yet, the user is
//! asked once. The library menu can start it any time (desktop: also from a chosen folder).

use crate::app::Studio;
use crate::i18n::{tr, trf};
use crate::storage::{DocMeta, Folder, Reading, SavedSignature, ScrollMode, SortBy, ThemeMode};
use crate::theme;
use eframe::egui::{self, RichText};
use lightpdf_core::v2import::{self, Summary, V2Settings};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

pub struct Offer {
    pub summary: Summary,
    pub settings: bool,
}

#[derive(Default)]
pub struct Migration {
    scan: Option<(Receiver<Vec<Summary>>, bool)>,
    pub offer: Option<Offer>,
    /// Manual search found nothing (desktop: offer to choose the folder).
    pub not_found: bool,
}

impl Migration {
    /// Looks for v2 data below `roots` in the background. `manual`: the user asked (says so if
    /// nothing is found).
    pub fn start_scan(&mut self, ctx: &egui::Context, roots: Vec<PathBuf>, manual: bool) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("lightpdf-v2scan".into())
            .spawn(move || {
                let found: Vec<Summary> = v2import::find(&roots).into_iter().filter_map(|p| v2import::summary(&p).ok()).collect();
                let _ = tx.send(found);
                ctx.request_repaint();
            })
            .ok();
        self.scan = Some((rx, manual));
    }

    pub fn scanning(&self) -> bool {
        self.scan.is_some()
    }
}

fn has_content(s: &Summary) -> bool {
    s.pdfs + s.folders + s.signatures > 0
}

/// Called every frame: picks up search results, shows the questions.
pub fn ui(s: &mut Studio, ctx: &egui::Context) {
    if let Some((rx, manual)) = &s.migration.scan {
        let manual = *manual;
        if let Ok(found) = rx.try_recv() {
            s.migration.scan = None;
            // the biggest library wins if there are several (e.g. a dev and a release install)
            match found.into_iter().filter(has_content).max_by_key(|x| x.pdfs + x.folders + x.signatures) {
                Some(summary) => s.migration.offer = Some(Offer { summary, settings: true }),
                None if manual => {
                    if crate::platform::native_dialogs() {
                        s.migration.not_found = true;
                    } else {
                        s.toast(tr("Keine Daten von LightPDF Studio 2 gefunden."));
                    }
                }
                None => {}
            }
        }
    }
    offer_ui(s, ctx);
    not_found_ui(s, ctx);
}

fn offer_ui(s: &mut Studio, ctx: &egui::Context) {
    let Some(offer) = &mut s.migration.offer else { return };
    let pal = s.pal;
    let sm = &offer.summary;
    let mut action = None;
    egui::Modal::new(egui::Id::unique("v2-offer")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 40.0).min(420.0));
        ui.heading(tr("Daten aus LightPDF Studio 2 gefunden"));
        ui.add_space(4.0);
        ui.label(tr("Alles lässt sich in diese Version übernehmen – mit Kommentaren, Ordnern und Unterschriften:"));
        ui.add_space(4.0);
        let line = |ui: &mut egui::Ui, n: usize, what: &str| {
            if n > 0 {
                ui.label(format!("•  {n} {}", tr(what)));
            }
        };
        line(ui, sm.pdfs, "Dokumente");
        line(ui, sm.comments, "Kommentare");
        line(ui, sm.folders, "Ordner");
        line(ui, sm.signatures, "Unterschriften");
        if sm.other > 0 {
            ui.label(
                RichText::new(trf("{0} Word-/EPUB-Dateien werden nicht unterstützt und bleiben weg.", &[&sm.other]))
                    .small()
                    .color(pal.muted),
            );
        }
        if sm.has_settings {
            ui.checkbox(&mut offer.settings, tr("Einstellungen übernehmen (Sprache, Design, Autor …)"));
        }
        ui.label(RichText::new(tr("Die alten Daten bleiben unverändert erhalten.")).small().color(pal.muted));
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if theme::primary(ui, &pal, tr("Übernehmen")).clicked() {
                action = Some(1);
            }
            if ui.button(tr("Später")).clicked() {
                action = Some(2);
            }
            if ui.button(tr("Nicht mehr fragen")).clicked() {
                action = Some(3);
            }
        });
    });
    match action {
        Some(1) => {
            let o = s.migration.offer.take().unwrap();
            start_import(s, o.summary.source, o.settings);
        }
        Some(2) => s.migration.offer = None,
        Some(3) => {
            s.migration.offer = None;
            s.storage.lib.v2.dismissed = true;
            s.storage.save();
        }
        _ => {}
    }
}

fn not_found_ui(s: &mut Studio, ctx: &egui::Context) {
    if !s.migration.not_found {
        return;
    }
    let pal = s.pal;
    let mut action = None;
    egui::Modal::new(egui::Id::unique("v2-notfound")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading(tr("Keine Daten von LightPDF Studio 2 gefunden."));
        ui.label(tr("Liegen sie woanders (z. B. von einem anderen Computer kopiert)? Wähle den Datenordner von LightPDF Studio 2."));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if theme::primary(ui, &pal, tr("Ordner wählen …")).clicked() {
                action = Some(true);
            }
            if ui.button(tr("Abbrechen")).clicked() {
                action = Some(false);
            }
        });
    });
    match action {
        Some(true) => {
            s.migration.not_found = false;
            if let Some(dir) = crate::platform::pick_folder(&tr("Datenordner von LightPDF Studio 2")) {
                let ctx = s.ctx.clone();
                s.migration.start_scan(&ctx, vec![dir], true);
            }
        }
        Some(false) => s.migration.not_found = false,
        None => {}
    }
}

/// Result of the background import, applied on the UI thread.
struct Imported {
    docs: Vec<DocMeta>,
    folders: Vec<Folder>,
    signatures: Vec<SavedSignature>,
    settings: Option<V2Settings>,
    already: usize,
    unsupported: Vec<String>,
    missing: Vec<String>,
    comments_lost: usize,
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, path)
}

/// Imports the v2 library at `source` (a `*.indexeddb.leveldb` folder).
pub fn start_import(s: &mut Studio, source: PathBuf, apply_settings: bool) {
    let ctx = s.ctx.clone();
    let dir = s.storage.dir.clone();
    let have_docs: HashSet<String> = s.storage.lib.docs.iter().map(|d| d.id.clone()).collect();
    let have_sigs: HashSet<String> = s.storage.lib.signatures.iter().map(|x| x.id.clone()).collect();
    s.tasks.spawn(&ctx, tr("Übernehme Daten aus LightPDF Studio 2 …"), move |p| {
        let res = (|| -> Result<Imported, String> {
            let lib = v2import::read_library(&source).map_err(|e| e.to_string())?;
            let mut out = Imported {
                docs: vec![],
                folders: vec![],
                signatures: vec![],
                settings: if apply_settings { lib.settings.clone() } else { None },
                already: 0,
                unsupported: vec![],
                missing: vec![],
                comments_lost: 0,
            };
            let n = lib.docs.len() + lib.signatures.len();
            for (i, d) in lib.docs.iter().enumerate() {
                p.set(i, n);
                if have_docs.contains(&d.id) {
                    out.already += 1;
                    continue;
                }
                if d.format != "pdf" {
                    out.unsupported.push(d.name.clone());
                    continue;
                }
                let Some((bytes, comments_written)) = v2import::document_bytes(d) else {
                    out.missing.push(d.name.clone());
                    continue;
                };
                if !comments_written {
                    out.comments_lost += d.annots.len();
                }
                write_atomic(&dir.join("docs").join(format!("{}.pdf", d.id)), &bytes).map_err(|e| e.to_string())?;
                out.docs.push(DocMeta {
                    id: d.id.clone(),
                    name: d.name.trim_end_matches(".pdf").to_string(),
                    size: bytes.len() as u64,
                    pages: crate::storage::page_count(&bytes).unwrap_or(0),
                    added_at: if d.added_at > 0.0 { d.added_at } else { lightpdf_core::model::now_ms() },
                    opened_at: d.opened_at,
                    last_page: d.last_page,
                    folder_id: d.folder_id.clone(),
                    starred: d.starred,
                    encrypted: lightpdf_core::pdfdoc::needs_password(&bytes),
                    // desktop: keep writing back to the original file if it's still there
                    path: d.path.clone().filter(|p| Path::new(p).exists()),
                });
            }
            for (i, sig) in lib.signatures.iter().enumerate() {
                p.set(lib.docs.len() + i, n);
                if have_sigs.contains(&sig.id) {
                    continue;
                }
                write_atomic(&dir.join("signatures").join(format!("{}.png", sig.id)), &sig.png).map_err(|e| e.to_string())?;
                out.signatures.push(SavedSignature { id: sig.id.clone(), initials: sig.initials, created_at: sig.created_at });
            }
            out.folders = lib
                .folders
                .iter()
                .map(|f| Folder { id: f.id.clone(), name: f.name.clone(), color: f.color.clone(), created_at: f.created_at })
                .collect();
            Ok(out)
        })();
        Box::new(move |s: &mut Studio| match res {
            Ok(imp) => apply(s, imp),
            Err(e) => s.toast_err(trf("Übernahme fehlgeschlagen: {0}", &[&e])),
        })
    });
}

fn apply(s: &mut Studio, imp: Imported) {
    let lib = &mut s.storage.lib;
    let (n_docs, n_sigs) = (imp.docs.len(), imp.signatures.len());
    let mut n_folders = 0;
    for f in imp.folders {
        if !lib.folders.iter().any(|x| x.id == f.id) {
            lib.folders.push(f);
            n_folders += 1;
        }
    }
    for d in imp.docs {
        if !lib.docs.iter().any(|x| x.id == d.id) {
            lib.docs.push(d);
        }
    }
    for sig in imp.signatures {
        if !lib.signatures.iter().any(|x| x.id == sig.id) {
            lib.signatures.push(sig);
        }
    }
    if let Some(v) = &imp.settings {
        apply_settings(&mut lib.settings, v);
    }
    lib.v2.imported = true;
    s.storage.save();
    if imp.settings.is_some() {
        s.settings_changed();
    }
    let mut msg = trf("Übernommen: {0} Dokumente, {1} Ordner, {2} Unterschriften", &[&n_docs, &n_folders, &n_sigs]);
    if imp.already > 0 {
        msg += &format!(" · {}", trf("{0} waren schon da", &[&imp.already]));
    }
    s.toast(msg);
    if !imp.unsupported.is_empty() {
        s.toast(trf("Nicht übernommen (Word/EPUB): {0}", &[&imp.unsupported.join(", ")]));
    }
    if !imp.missing.is_empty() {
        s.toast_err(trf("Ohne Datei, nicht übernommen: {0}", &[&imp.missing.join(", ")]));
    }
    if imp.comments_lost > 0 {
        s.toast_err(trf("{0} Kommentare in kennwortgeschützten PDFs konnten nicht übernommen werden.", &[&imp.comments_lost]));
    }
}

/// v2's settings → v3's.
pub fn apply_settings(t: &mut crate::storage::Settings, v: &V2Settings) {
    match v.lang.as_deref() {
        Some("en") => t.english = true,
        Some("de") => t.english = false,
        _ => {}
    }
    match v.theme.as_deref() {
        Some("light") => t.theme = ThemeMode::Light,
        Some("dark") => t.theme = ThemeMode::Dark,
        Some("system") => t.theme = ThemeMode::System,
        _ => {}
    }
    if let Some(a) = v.author.as_deref().filter(|a| !a.trim().is_empty()) {
        t.author = a.to_string();
    }
    match v.reading.as_deref() {
        Some("normal") => t.reading = Reading::Normal,
        Some("night") => t.reading = Reading::Night,
        Some("sepia") => t.reading = Reading::Sepia,
        _ => {}
    }
    match v.scroll_mode.as_deref() {
        Some("vertical") | Some("wrapped") => t.scroll_mode = ScrollMode::Vertical,
        Some("horizontal") => t.scroll_mode = ScrollMode::Horizontal,
        Some("page") => t.scroll_mode = ScrollMode::Page,
        _ => {}
    }
    if let Some(sp) = v.spread.as_deref() {
        t.spread = sp != "none";
    }
    match v.sort.as_deref() {
        Some("recent") => t.sort = SortBy::Recent,
        Some("added") => t.sort = SortBy::Added,
        Some("name") => t.sort = SortBy::Name,
        Some("size") => t.sort = SortBy::Size,
        _ => {}
    }
    match v.view.as_deref() {
        Some("grid") => t.grid = true,
        Some("list") => t.grid = false,
        _ => {}
    }
}
