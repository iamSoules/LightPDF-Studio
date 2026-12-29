//! Chromium IndexedDB on top of LevelDB: database & object-store metadata, record keys,
//! values and external blob files (Chromium's `indexed_db_leveldb_coding`).

use super::leveldb::{self, Error, varint};
use super::v8::{self, Js, Stored};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const OBJECT_STORE_DATA: u64 = 1;
const BLOB_ENTRY: u64 = 3;
const DATABASE_NAME: u8 = 201;
const OBJECT_STORE_META: u8 = 50;

/// Key prefix: (database id, object store id, index id) + the rest of the key.
fn prefix(k: &[u8]) -> Option<(u64, u64, u64, &[u8])> {
    let first = *k.first()?;
    let lens = [((first >> 5) & 7) as usize + 1, ((first >> 2) & 7) as usize + 1, (first & 3) as usize + 1];
    let mut pos = 1;
    let mut ids = [0u64; 3];
    for (i, n) in lens.iter().enumerate() {
        let b = k.get(pos..pos + n)?;
        ids[i] = b.iter().rev().fold(0u64, |a, &c| (a << 8) | c as u64);
        pos += n;
    }
    Some((ids[0], ids[1], ids[2], &k[pos..]))
}

/// UTF-16BE string preceded by its length (in code units).
fn string_with_length(b: &[u8], pos: &mut usize) -> Option<String> {
    let n = varint(b, pos).ok()? as usize;
    let raw = b.get(*pos..*pos + 2 * n)?;
    *pos += 2 * n;
    let u: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    Some(String::from_utf16_lossy(&u))
}

fn utf16be(b: &[u8]) -> String {
    let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&u)
}

fn int_le(b: &[u8]) -> u64 {
    b.iter().take(8).rev().fold(0u64, |a, &c| (a << 8) | c as u64)
}

/// Record key (an IndexedDB key) as text: strings as is, numbers formatted.
fn idb_key(b: &[u8]) -> Option<String> {
    let mut pos = 1;
    match *b.first()? {
        1 => string_with_length(b, &mut pos),
        2 | 3 => Some(f64::from_le_bytes(b.get(1..9)?.try_into().ok()?).to_string()),
        _ => None,
    }
}

pub struct Database {
    /// object store name → records (key, value)
    pub stores: BTreeMap<String, Vec<(String, Js)>>,
    /// Records that couldn't be decoded (store, key, reason).
    pub problems: Vec<String>,
}

/// Names of the databases in a LevelDB folder (name → id).
pub fn database_names(rows: &[(Vec<u8>, Vec<u8>)]) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for (k, v) in rows {
        let Some((0, 0, 0, rest)) = prefix(k) else { continue };
        if rest.first() != Some(&DATABASE_NAME) {
            continue;
        }
        let mut pos = 1;
        // origin (older Chromium), then the name; newer versions store only the name
        let first = string_with_length(rest, &mut pos);
        let name = match string_with_length(rest, &mut pos) {
            Some(n) if pos == rest.len() => Some(n),
            _ => first,
        };
        if let Some(n) = name {
            out.insert(n, int_le(v));
        }
    }
    out
}

/// Blob file of a database: `<dir>.blob/<db id hex>/<(n >> 8) & 0xff as 2 hex>/<n hex>`.
fn blob_path(blob_dir: &Path, db: u64, n: u64) -> PathBuf {
    blob_dir.join(format!("{db:x}")).join(format!("{:02x}", (n >> 8) & 0xFF)).join(format!("{n:x}"))
}

/// Blob numbers referenced by a blob-entry record (works for old and new encodings:
/// each entry starts with a kind byte followed by the blob number).
fn blob_numbers(v: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < v.len() {
        let kind = v[pos];
        pos += 1;
        let Ok(n) = varint(v, &mut pos) else { break };
        out.push(n);
        if string_with_length(v, &mut pos).is_none() {
            break; // mime type
        }
        if kind == 1 {
            // file: name, then modification time
            if string_with_length(v, &mut pos).is_none() || varint(v, &mut pos).is_err() {
                break;
            }
        } else if varint(v, &mut pos).is_err() {
            break; // size
        }
    }
    out
}

/// Reads one database (by name) of a Chromium `*.indexeddb.leveldb` folder.
pub fn read_database(leveldb_dir: &Path, name: &str) -> Result<Database, Error> {
    read_database_opts(leveldb_dir, name, true)
}

/// Like [`read_database`]; without `load_blobs`, values kept in blob files come back as
/// `Js::Undefined` (cheap: for counting).
pub fn read_database_opts(leveldb_dir: &Path, name: &str, load_blobs: bool) -> Result<Database, Error> {
    let rows = leveldb::read_all(leveldb_dir)?;
    let names = database_names(&rows);
    let Some(&db) = names.get(name) else {
        return Err(Error(format!("database {name:?} not found (found: {:?})", names.keys().collect::<Vec<_>>())));
    };
    let blob_dir = leveldb_dir.with_extension("blob");
    let blob_dir = if blob_dir.exists() {
        blob_dir
    } else {
        // "<origin>.indexeddb.leveldb" → "<origin>.indexeddb.blob"
        let s = leveldb_dir.to_string_lossy().replace(".indexeddb.leveldb", ".indexeddb.blob");
        PathBuf::from(s)
    };

    let mut store_names: BTreeMap<u64, String> = BTreeMap::new();
    let mut blobs: BTreeMap<(u64, Vec<u8>), Vec<u64>> = BTreeMap::new();
    for (k, v) in &rows {
        let Some((d, os, idx, rest)) = prefix(k) else { continue };
        if d != db {
            continue;
        }
        if os == 0 && idx == 0 && rest.first() == Some(&OBJECT_STORE_META) {
            let mut pos = 1;
            let Ok(id) = varint(rest, &mut pos) else { continue };
            if rest.get(pos) == Some(&0) {
                store_names.insert(id, utf16be(v));
            }
        } else if idx == BLOB_ENTRY {
            blobs.insert((os, rest.to_vec()), blob_numbers(v));
        }
    }

    let mut out = Database { stores: BTreeMap::new(), problems: Vec::new() };
    for (k, v) in &rows {
        let Some((d, os, idx, rest)) = prefix(k) else { continue };
        if d != db || idx != OBJECT_STORE_DATA || os == 0 {
            continue;
        }
        let store = store_names.get(&os).cloned().unwrap_or_else(|| format!("store{os}"));
        let Some(key) = idb_key(rest) else { continue };
        let mut pos = 0;
        if varint(v, &mut pos).is_err() {
            continue;
        }
        let value = match v8::decode_stored(&v[pos..]) {
            Ok(Stored::Value(js)) => Ok(js),
            Ok(Stored::InBlob { .. }) if !load_blobs => Ok(Js::Undefined),
            Ok(Stored::InBlob { size, index }) => {
                let numbers = blobs.get(&(os, rest.to_vec())).cloned().unwrap_or_default();
                let file = numbers
                    .get(index as usize)
                    .map(|&n| blob_path(&blob_dir, db, n))
                    .filter(|p| p.exists())
                    .or_else(|| find_blob_by_size(&blob_dir.join(format!("{db:x}")), size));
                match file.and_then(|p| std::fs::read(p).ok()) {
                    Some(bytes) => v8::decode(&bytes),
                    None => Err(Error(format!("blob file missing ({size} bytes)"))),
                }
            }
            Err(e) => Err(e),
        };
        match value {
            Ok(js) => out.stores.entry(store).or_default().push((key, js)),
            Err(e) => out.problems.push(format!("{store}/{key}: {e}")),
        }
    }
    Ok(out)
}

/// Fallback when the blob entry can't be decoded: the blob file with exactly that size.
fn find_blob_by_size(dir: &Path, size: u64) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let p = e.path();
            let md = e.metadata().ok()?;
            if md.is_dir() {
                stack.push(p);
            } else if md.len() == size {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_prefixes() {
        // first byte 0: one byte each
        assert_eq!(prefix(&[0, 1, 2, 1, 9]), Some((1, 2, 1, &[9u8][..])));
        // two-byte database id (bits 5-7 = 1)
        assert_eq!(prefix(&[0b0010_0000, 0x34, 0x12, 5, 3]), Some((0x1234, 5, 3, &[][..])));
    }
}
