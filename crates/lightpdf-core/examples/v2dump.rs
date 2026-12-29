//! Prints what's in a LightPDF Studio 2 IndexedDB folder: `cargo run --example v2dump -- <dir>.indexeddb.leveldb`
fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("leveldb dir"));
    let rows = lightpdf_core::v2import::leveldb::read_all(&dir).unwrap();
    println!("{} live records; databases: {:?}", rows.len(), lightpdf_core::v2import::idb::database_names(&rows));
    let db = lightpdf_core::v2import::idb::read_database(&dir, "lightpdf-studio").unwrap();
    for (store, recs) in &db.stores {
        for (k, v) in recs {
            let mut s = format!("{:?}", v.to_json());
            if let lightpdf_core::v2import::v8::Js::Bytes(b) = v {
                s = format!("<{} bytes, starts {:?}>", b.len(), String::from_utf8_lossy(&b[..8.min(b.len())]));
            }
            println!("{store}/{k}: {}", &s[..s.len().min(160)]);
        }
    }
    println!("problems: {:?}", db.problems);
}
