//! Import from LightPDF Studio 2 (React + Electron / Capacitor).
//!
//! v2 kept its whole library in the IndexedDB of its built-in Chromium: database
//! `lightpdf-studio` with the stores `docs`, `files`, `annots`, `folders`, `signatures` and `kv`.
//! Electron (desktop) and Android's WebView store IndexedDB as LevelDB files on disk, so v3
//! reads them directly — pure Rust, read-only, no export step in the old app needed. On
//! Android, v3 replaces v2 in place (same app id and key), so v2's data folder is still there.

pub mod idb;
pub mod leveldb;
pub mod v8;

use crate::model::Annotation;
use std::path::{Path, PathBuf};
use v8::Js;

pub const DB_NAME: &str = "lightpdf-studio";

#[derive(Clone, Debug, PartialEq)]
pub struct V2Doc {
    pub id: String,
    pub name: String,
    /// "pdf", "docx" or "epub"
    pub format: String,
    pub added_at: f64,
    pub opened_at: f64,
    pub last_page: usize,
    pub folder_id: Option<String>,
    pub starred: bool,
    /// Original file on disk (desktop): "Save" wrote back there.
    pub path: Option<String>,
    pub bytes: Option<Vec<u8>>,
    pub annots: Vec<Annotation>,
    /// Comments that couldn't be read (unknown shape).
    pub bad_annots: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct V2Folder {
    pub id: String,
    pub name: String,
    pub color: String,
    pub created_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct V2Signature {
    pub id: String,
    pub png: Vec<u8>,
    pub initials: bool,
    pub created_at: f64,
}

/// v2's settings, as stored (`lang`, `theme`, `author`, `reading`, `scrollMode`, `spread`,
/// `sort`, `view`); missing fields are `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct V2Settings {
    pub lang: Option<String>,
    pub theme: Option<String>,
    pub author: Option<String>,
    pub reading: Option<String>,
    pub scroll_mode: Option<String>,
    pub spread: Option<String>,
    pub sort: Option<String>,
    pub view: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct V2Library {
    pub source: PathBuf,
    pub docs: Vec<V2Doc>,
    pub folders: Vec<V2Folder>,
    pub signatures: Vec<V2Signature>,
    pub settings: Option<V2Settings>,
    /// Records that couldn't be read.
    pub problems: Vec<String>,
}

impl V2Library {
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty() && self.folders.is_empty() && self.signatures.is_empty()
    }
}

fn records<'a>(db: &'a idb::Database, store: &str) -> impl Iterator<Item = &'a (String, Js)> {
    db.stores.get(store).into_iter().flatten()
}

/// Reads a v2 library from a Chromium `*.indexeddb.leveldb` folder.
pub fn read_library(leveldb_dir: &Path) -> Result<V2Library, leveldb::Error> {
    let db = idb::read_database(leveldb_dir, DB_NAME)?;
    let mut lib = V2Library { source: leveldb_dir.to_path_buf(), problems: db.problems.clone(), ..Default::default() };
    let file = |id: &str| {
        records(&db, "files").find(|(k, _)| k == id).and_then(|(_, v)| match v {
            Js::Bytes(b) => Some(b.clone()),
            _ => None,
        })
    };
    let annots = |id: &str| -> (Vec<Annotation>, usize) {
        let Some((_, Js::Array(list))) = records(&db, "annots").find(|(k, _)| k == id) else { return (vec![], 0) };
        let mut ok = Vec::new();
        let mut bad = 0;
        for a in list {
            match serde_json::from_value::<Annotation>(a.to_json()) {
                Ok(a) => ok.push(a),
                Err(_) => bad += 1,
            }
        }
        (ok, bad)
    };
    for (key, v) in records(&db, "docs") {
        let id = v.str("id").unwrap_or_else(|| key.clone());
        let (annots, bad_annots) = annots(&id);
        lib.docs.push(V2Doc {
            name: v.str("name").unwrap_or_else(|| "Dokument".into()),
            format: v.str("format").unwrap_or_else(|| "pdf".into()),
            added_at: v.num("addedAt").unwrap_or(0.0),
            opened_at: v.num("openedAt").unwrap_or(0.0),
            last_page: v.num("lastPage").unwrap_or(0.0).max(0.0) as usize,
            folder_id: v.str("folderId"),
            starred: v.bool("starred").unwrap_or(false),
            path: v.str("path"),
            bytes: file(&id),
            annots,
            bad_annots,
            id,
        });
    }
    lib.docs.sort_by(|a, b| a.added_at.total_cmp(&b.added_at));
    for (key, v) in records(&db, "folders") {
        lib.folders.push(V2Folder {
            id: v.str("id").unwrap_or_else(|| key.clone()),
            name: v.str("name").unwrap_or_default(),
            color: v.str("color").unwrap_or_else(|| "#4c6a47".into()),
            created_at: v.num("createdAt").unwrap_or(0.0),
        });
    }
    for (key, v) in records(&db, "signatures") {
        let Some(png) = v.str("src").and_then(|s| crate::annotio::data_url_bytes(&s)) else {
            lib.problems.push(format!("signatures/{key}: no image"));
            continue;
        };
        lib.signatures.push(V2Signature {
            id: v.str("id").unwrap_or_else(|| key.clone()),
            png,
            initials: v.str("kind").as_deref() == Some("initials"),
            created_at: v.num("createdAt").unwrap_or(0.0),
        });
    }
    if let Some((_, s)) = records(&db, "kv").find(|(k, _)| k == "settings") {
        lib.settings = Some(V2Settings {
            lang: s.str("lang"),
            theme: s.str("theme"),
            author: s.str("author"),
            reading: s.str("reading"),
            scroll_mode: s.str("scrollMode"),
            spread: s.str("spread"),
            sort: s.str("sort"),
            view: s.str("view"),
        });
    }
    Ok(lib)
}

/// What a v2 library contains (for the "found your data" question), without loading files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub source: PathBuf,
    pub pdfs: usize,
    /// Word / EPUB documents (v3 can't open them).
    pub other: usize,
    pub comments: usize,
    pub folders: usize,
    pub signatures: usize,
    pub has_settings: bool,
}

pub fn summary(leveldb_dir: &Path) -> Result<Summary, leveldb::Error> {
    let db = idb::read_database_opts(leveldb_dir, DB_NAME, false)?;
    let mut s = Summary { source: leveldb_dir.to_path_buf(), ..Default::default() };
    for (_, d) in records(&db, "docs") {
        if d.str("format").is_none_or(|f| f == "pdf") {
            s.pdfs += 1;
        } else {
            s.other += 1;
        }
    }
    for (_, a) in records(&db, "annots") {
        if let Js::Array(list) = a {
            s.comments += list.len();
        }
    }
    s.folders = records(&db, "folders").count();
    s.signatures = records(&db, "signatures").count();
    s.has_settings = records(&db, "kv").any(|(k, _)| k == "settings");
    Ok(s)
}

/// The PDF for v3: v2 kept comments next to the file, v3 keeps them in the PDF (as real
/// annotations with `/LPData`, so they stay editable). Returns the bytes and whether the
/// comments could be written (not possible for password-protected files).
pub fn document_bytes(doc: &V2Doc) -> Option<(Vec<u8>, bool)> {
    let bytes = doc.bytes.clone()?;
    if doc.annots.is_empty() {
        return Some((bytes, true));
    }
    match crate::ops::export_pdf(&bytes, &doc.annots, &crate::ops::ExportOpts::default()) {
        Ok(out) => Some((out, true)),
        Err(_) => Some((bytes, false)),
    }
}

/// Chromium IndexedDB folders that contain a v2 library, searched below `roots`.
pub fn find(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in roots {
        let mut stack = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if name.ends_with(".indexeddb.leveldb") {
                    let has = leveldb::read_all(&p).map(|rows| idb::database_names(&rows).contains_key(DB_NAME)).unwrap_or(false);
                    if has && !out.contains(&p) {
                        out.push(p);
                    }
                } else if depth < 4 && !name.starts_with('.') {
                    stack.push((p, depth + 1));
                }
            }
        }
    }
    out
}

/// Where v2 kept its data, for the current platform's v3 data folder.
/// * Android: `<app data>/app_webview/…/IndexedDB` (v3 replaced v2 in place, same app)
/// * Desktop: Electron's user data folder (`LightPDF Studio`, or `lightpdf-studio` for dev runs)
pub fn default_roots(config_dir: Option<&Path>, android_files_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(files) = android_files_dir {
        if let Some(app) = files.parent() {
            roots.push(app.join("app_webview"));
        }
    }
    if let Some(cfg) = config_dir {
        for name in ["LightPDF Studio", "lightpdf-studio"] {
            roots.push(cfg.join(name));
        }
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots() {
        let r = default_roots(Some(Path::new("/cfg")), Some(Path::new("/data/user/0/org.lightpdf.studio/files")));
        assert_eq!(r[0], PathBuf::from("/data/user/0/org.lightpdf.studio/app_webview"));
        assert_eq!(r[1], PathBuf::from("/cfg/LightPDF Studio"));
    }
}
