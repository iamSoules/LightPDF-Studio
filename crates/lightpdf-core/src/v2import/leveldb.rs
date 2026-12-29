//! Read-only LevelDB reader (the storage engine behind Chromium's IndexedDB).
//!
//! Only what's needed to read a closed or idle database completely: the MANIFEST (which
//! files are live), write-ahead logs and sorted tables (with Snappy), merged so that the
//! newest version of every key wins and deleted keys disappear. No ordering comparator is
//! needed because the whole database is scanned.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

fn err<T>(s: impl Into<String>) -> Result<T, Error> {
    Err(Error(s.into()))
}

pub fn varint(b: &[u8], pos: &mut usize) -> Result<u64, Error> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let Some(&c) = b.get(*pos) else { return err("truncated varint") };
        *pos += 1;
        v |= ((c & 0x7F) as u64) << shift;
        if c & 0x80 == 0 {
            return Ok(v);
        }
    }
    err("varint too long")
}

fn slice<'a>(b: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], Error> {
    let end = pos.checked_add(n).filter(|&e| e <= b.len()).ok_or_else(|| Error("truncated".into()))?;
    let s = &b[*pos..end];
    *pos = end;
    Ok(s)
}

fn length_prefixed<'a>(b: &'a [u8], pos: &mut usize) -> Result<&'a [u8], Error> {
    let n = varint(b, pos)? as usize;
    slice(b, pos, n)
}

/// Records of a LevelDB log file (also the MANIFEST format): 32 KiB blocks of fragments.
fn log_records(data: &[u8]) -> Vec<Vec<u8>> {
    const BLOCK: usize = 32768;
    let mut out = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut pos = 0;
    while pos + 7 <= data.len() {
        let left_in_block = BLOCK - pos % BLOCK;
        if left_in_block < 7 {
            pos += left_in_block; // trailer padding
            continue;
        }
        let len = u16::from_le_bytes([data[pos + 4], data[pos + 5]]) as usize;
        let kind = data[pos + 6];
        let start = pos + 7;
        if kind == 0 && len == 0 {
            // preallocated / zeroed rest of a block
            pos += left_in_block;
            continue;
        }
        let Some(frag) = data.get(start..start + len) else { break };
        match kind {
            1 => out.push(frag.to_vec()), // FULL
            2 => cur = frag.to_vec(),     // FIRST
            3 => cur.extend_from_slice(frag),
            4 => {
                cur.extend_from_slice(frag);
                out.push(std::mem::take(&mut cur));
            }
            _ => {}
        }
        pos = start + len;
    }
    out
}

/// One version of a key: sequence number and value (None = deleted).
type Versions = HashMap<Vec<u8>, (u64, Option<Vec<u8>>)>;

fn put(map: &mut Versions, key: &[u8], seq: u64, value: Option<Vec<u8>>) {
    match map.get(key) {
        Some((s, _)) if *s >= seq => {}
        _ => {
            map.insert(key.to_vec(), (seq, value));
        }
    }
}

/// Applies the WriteBatches of a write-ahead log.
fn read_log(data: &[u8], map: &mut Versions) {
    for rec in log_records(data) {
        if rec.len() < 12 {
            continue;
        }
        let seq = u64::from_le_bytes(rec[0..8].try_into().unwrap());
        let count = u32::from_le_bytes(rec[8..12].try_into().unwrap());
        let mut pos = 12;
        for i in 0..count as u64 {
            let Some(&tag) = rec.get(pos) else { break };
            pos += 1;
            let Ok(key) = length_prefixed(&rec, &mut pos) else { break };
            let value = if tag == 1 {
                match length_prefixed(&rec, &mut pos) {
                    Ok(v) => Some(v.to_vec()),
                    Err(_) => break,
                }
            } else {
                None
            };
            put(map, key, seq + i, value);
        }
    }
}

fn read_block(file: &[u8], offset: u64, size: u64) -> Result<Vec<u8>, Error> {
    let (o, s) = (offset as usize, size as usize);
    let Some(raw) = file.get(o..o + s) else { return err("block out of range") };
    let kind = *file.get(o + s).ok_or_else(|| Error("missing block trailer".into()))?;
    match kind {
        0 => Ok(raw.to_vec()),
        1 => snap::raw::Decoder::new().decompress_vec(raw).map_err(|e| Error(format!("snappy: {e}"))),
        k => err(format!("unsupported block compression {k}")),
    }
}

/// Entries (key, value) of a table block (prefix-compressed keys, restart array at the end).
fn block_entries(block: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Error> {
    if block.len() < 4 {
        return err("short block");
    }
    let restarts = u32::from_le_bytes(block[block.len() - 4..].try_into().unwrap()) as usize;
    let end = block.len().checked_sub(4 + 4 * restarts).ok_or_else(|| Error("bad restarts".into()))?;
    let mut out = Vec::new();
    let mut key: Vec<u8> = Vec::new();
    let mut pos = 0;
    while pos < end {
        let shared = varint(block, &mut pos)? as usize;
        let unshared = varint(block, &mut pos)? as usize;
        let vlen = varint(block, &mut pos)? as usize;
        if shared > key.len() {
            return err("bad key sharing");
        }
        key.truncate(shared);
        key.extend_from_slice(slice(block, &mut pos, unshared)?);
        let v = slice(block, &mut pos, vlen)?;
        out.push((key.clone(), v.to_vec()));
    }
    Ok(out)
}

/// Reads a sorted table (.ldb / .sst).
fn read_table(file: &[u8], map: &mut Versions) -> Result<(), Error> {
    if file.len() < 48 {
        return err("table too short");
    }
    let footer = &file[file.len() - 48..];
    if footer[40..48] != 0xdb4775248b80fb57u64.to_le_bytes() {
        return err("not a LevelDB table");
    }
    let mut pos = 0;
    let _meta_off = varint(footer, &mut pos)?;
    let _meta_size = varint(footer, &mut pos)?;
    let index_off = varint(footer, &mut pos)?;
    let index_size = varint(footer, &mut pos)?;
    let index = read_block(file, index_off, index_size)?;
    for (_, handle) in block_entries(&index)? {
        let mut p = 0;
        let off = varint(&handle, &mut p)?;
        let size = varint(&handle, &mut p)?;
        let block = read_block(file, off, size)?;
        for (ikey, value) in block_entries(&block)? {
            if ikey.len() < 8 {
                continue;
            }
            let (user, trailer) = ikey.split_at(ikey.len() - 8);
            let t = u64::from_le_bytes(trailer.try_into().unwrap());
            let (seq, kind) = (t >> 8, (t & 0xFF) as u8);
            put(map, user, seq, if kind == 1 { Some(value) } else { None });
        }
    }
    Ok(())
}

/// Live table files and the log number, from the MANIFEST named in CURRENT.
fn manifest(dir: &Path) -> Option<(BTreeSet<u64>, u64)> {
    let current = std::fs::read_to_string(dir.join("CURRENT")).ok()?;
    let data = std::fs::read(dir.join(current.trim())).ok()?;
    let mut files = BTreeSet::new();
    let mut log_number = 0;
    for rec in log_records(&data) {
        let mut pos = 0;
        while pos < rec.len() {
            let tag = varint(&rec, &mut pos).ok()?;
            match tag {
                1 => {
                    length_prefixed(&rec, &mut pos).ok()?; // comparator
                }
                2 => log_number = varint(&rec, &mut pos).ok()?,
                3 | 4 | 9 => {
                    varint(&rec, &mut pos).ok()?;
                }
                5 => {
                    varint(&rec, &mut pos).ok()?;
                    length_prefixed(&rec, &mut pos).ok()?;
                }
                6 => {
                    varint(&rec, &mut pos).ok()?;
                    let n = varint(&rec, &mut pos).ok()?;
                    files.remove(&n);
                }
                7 => {
                    varint(&rec, &mut pos).ok()?; // level
                    let n = varint(&rec, &mut pos).ok()?;
                    varint(&rec, &mut pos).ok()?; // size
                    length_prefixed(&rec, &mut pos).ok()?;
                    length_prefixed(&rec, &mut pos).ok()?;
                    files.insert(n);
                }
                _ => return None,
            }
        }
    }
    Some((files, log_number))
}

fn file_number(name: &str) -> Option<u64> {
    name.split('.').next()?.parse().ok()
}

/// All live key/value pairs of a LevelDB directory.
pub fn read_all(dir: &Path) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Error> {
    let live = manifest(dir);
    let mut map = Versions::new();
    let mut names: Vec<String> =
        std::fs::read_dir(dir).map_err(|e| Error(e.to_string()))?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let mut tables = 0;
    for name in names {
        let Some(n) = file_number(&name) else { continue };
        let path = dir.join(&name);
        if name.ends_with(".ldb") || name.ends_with(".sst") {
            // stale tables (compacted away but not deleted) must not resurrect old data
            if live.as_ref().is_some_and(|(files, _)| !files.contains(&n)) {
                continue;
            }
            let data = std::fs::read(&path).map_err(|e| Error(e.to_string()))?;
            read_table(&data, &mut map).map_err(|e| Error(format!("{name}: {e}")))?;
            tables += 1;
        } else if name.ends_with(".log") {
            if live.as_ref().is_some_and(|(_, log)| n < *log) {
                continue;
            }
            let data = std::fs::read(&path).map_err(|e| Error(e.to_string()))?;
            read_log(&data, &mut map);
        }
    }
    let _ = tables;
    let mut out: Vec<(Vec<u8>, Vec<u8>)> = map.into_iter().filter_map(|(k, (_, v))| v.map(|v| (k, v))).collect();
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints() {
        let b = [0xAC, 0x02, 0x05];
        let mut p = 0;
        assert_eq!(varint(&b, &mut p).unwrap(), 300);
        assert_eq!(varint(&b, &mut p).unwrap(), 5);
        assert!(varint(&b, &mut p).is_err());
    }

    #[test]
    fn log_fragments_across_blocks() {
        // a record split into FIRST/LAST fragments across a block boundary
        let payload: Vec<u8> = (0..40000u32).map(|i| i as u8).collect();
        let mut data = Vec::new();
        let first = 32768 - 7;
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&(first as u16).to_le_bytes());
        data.push(2);
        data.extend_from_slice(&payload[..first]);
        let rest = payload.len() - first;
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(&(rest as u16).to_le_bytes());
        data.push(4);
        data.extend_from_slice(&payload[first..]);
        assert_eq!(log_records(&data), vec![payload]);
    }
}
