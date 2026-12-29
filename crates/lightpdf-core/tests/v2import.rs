//! Import from LightPDF Studio 2, tested on real Chromium IndexedDB folders.
//!
//! The fixtures were written by Chromium itself, running v2's database code
//! (`lightpdf-studio`, stores docs/files/annots/folders/signatures/kv) with:
//! * `v2-profile.zip`  — a fresh database (write-ahead log only), and
//! * `v2-profile2.zip` — a long-used one (compacted, snappy-compressed .ldb tables).
//!   Both hold a 123 KB PDF that Chromium moved into an external blob file, a deleted document
//!   and an overwritten record.

use lightpdf_core::model::Kind;
use lightpdf_core::v2import;
use std::path::PathBuf;

fn unpack(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lp-v2-{name}-{}", lightpdf_core::model::uid()));
    let f = std::fs::File::open(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap();
    zip::ZipArchive::new(f).unwrap().extract(&dir).unwrap();
    dir
}

#[test]
fn reads_complete_v2_library_from_both_layouts() {
    for fixture in ["v2-profile.zip", "v2-profile2.zip"] {
        let root = unpack(fixture);
        let found = v2import::find(&[root.clone()]);
        assert_eq!(found.len(), 1, "{fixture}: database found by searching");
        let sum = v2import::summary(&found[0]).unwrap();
        assert_eq!((sum.pdfs, sum.other, sum.comments, sum.folders, sum.signatures, sum.has_settings), (2, 0, 3, 1, 2, true), "{fixture}");
        let lib = v2import::read_library(&found[0]).unwrap();
        assert!(lib.problems.is_empty(), "{fixture}: {:?}", lib.problems);

        // documents: the deleted one is gone, the overwritten one has its newest version
        assert_eq!(lib.docs.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["d1", "d2"], "{fixture}");
        let d1 = &lib.docs[0];
        assert_eq!(d1.name, "Kleiner Vertrag (neu)");
        assert_eq!((d1.folder_id.as_deref(), d1.starred, d1.opened_at), (Some("f1"), true, 1731000900000.0));
        assert!(d1.bytes.as_ref().unwrap().starts_with(b"%PDF"));
        let d2 = &lib.docs[1];
        assert_eq!(d2.name, "Großes Handbuch – Ümlaut");
        assert_eq!((d2.last_page, d2.path.as_deref()), (2, Some("/Users/x/Handbuch.pdf")));
        assert_eq!(d2.bytes.as_ref().unwrap().len(), 123049, "{fixture}: large file read from Chromium's blob store");

        // comments, exactly as v2 wrote them
        assert_eq!(d1.annots.len(), 3);
        assert_eq!(d1.bad_annots, 0);
        assert!(
            matches!(&d1.annots[0].kind, Kind::Highlight { rects, text } if rects[0] == [72.0, 715.5, 300.25, 745.0] && text.as_deref() == Some("Hello"))
        );
        assert!(matches!(&d1.annots[1].kind, Kind::Ink { paths, width, .. } if paths[0][1] == [30.5, 40.0] && *width == 2.0));
        assert_eq!(d1.annots[1].author.as_deref(), Some("Olli"));
        assert_eq!(d1.annots[1].note.as_deref(), Some("Wichtig ✓"));
        assert!(matches!(&d1.annots[2].kind, Kind::Text { text, font_size, .. } if text == "Grüße\nZeile 2" && *font_size == 14.0));

        // folders, signatures, settings
        assert_eq!(lib.folders.len(), 1);
        assert_eq!((lib.folders[0].name.as_str(), lib.folders[0].color.as_str()), ("Verträge", "#2f6bd6"));
        assert_eq!(lib.signatures.len(), 2);
        assert!(lib.signatures.iter().all(|s| s.png.starts_with(b"\x89PNG")));
        assert_eq!(lib.signatures.iter().filter(|s| s.initials).count(), 1);
        let s = lib.settings.unwrap();
        assert_eq!((s.lang.as_deref(), s.theme.as_deref(), s.author.as_deref()), (Some("de"), Some("dark"), Some("Olli")));
        assert_eq!((s.reading.as_deref(), s.sort.as_deref(), s.view.as_deref()), (Some("sepia"), Some("name"), Some("list")));
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn imported_documents_keep_editable_comments() {
    let root = unpack("v2-profile.zip");
    let lib = v2import::read_library(&v2import::find(&[root.clone()])[0]).unwrap();
    let d1 = &lib.docs[0];
    let (bytes, written) = v2import::document_bytes(d1).unwrap();
    assert!(written);
    // v3 opens it: the comments come back as editable objects, identical to v2's
    let imp = lightpdf_core::ops::import_pdf(&bytes, None).unwrap();
    assert_eq!(imp.annots.len(), 3);
    for (a, b) in d1.annots.iter().zip(&imp.annots) {
        assert_eq!(serde_json::to_value(a).unwrap(), serde_json::to_value(b).unwrap());
    }
    // documents without comments are taken over byte for byte
    let (b2, _) = v2import::document_bytes(&lib.docs[1]).unwrap();
    assert_eq!(&b2, lib.docs[1].bytes.as_ref().unwrap());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn nothing_found_in_unrelated_folders() {
    let dir = std::env::temp_dir().join(format!("lp-empty-{}", lightpdf_core::model::uid()));
    std::fs::create_dir_all(dir.join("IndexedDB/https_example_0.indexeddb.leveldb")).unwrap();
    assert!(v2import::find(&[dir.clone(), PathBuf::from("/nonexistent")]).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}
