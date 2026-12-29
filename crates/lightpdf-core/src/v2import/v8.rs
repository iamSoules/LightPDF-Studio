//! Decoder for V8's structured-clone wire format inside Blink's envelope — the format in which
//! Chromium's IndexedDB stores JavaScript values. Covers what LightPDF Studio 2 stored:
//! objects, arrays, strings, numbers, booleans, null/undefined, dates and ArrayBuffers.

use super::leveldb::{Error, varint};

#[derive(Clone, Debug, PartialEq)]
pub enum Js {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Date(f64),
    Array(Vec<Js>),
    Object(Vec<(String, Js)>),
    Bytes(Vec<u8>),
}

impl Js {
    pub fn get(&self, key: &str) -> Option<&Js> {
        match self {
            Js::Object(p) => p.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn str(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Js::Str(s) => Some(s.clone()),
            _ => None,
        }
    }
    pub fn num(&self, key: &str) -> Option<f64> {
        match self.get(key)? {
            Js::Num(n) | Js::Date(n) => Some(*n),
            _ => None,
        }
    }
    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            Js::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// As JSON (ArrayBuffers become null) — used to deserialize comments with serde.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::Value as V;
        match self {
            Js::Undefined | Js::Null | Js::Bytes(_) => V::Null,
            Js::Bool(b) => V::Bool(*b),
            // JavaScript has only doubles; whole numbers become integers so they fit integer fields
            Js::Num(n) | Js::Date(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => V::Number((*n as i64).into()),
            Js::Num(n) | Js::Date(n) => serde_json::Number::from_f64(*n).map(V::Number).unwrap_or(V::Null),
            Js::Str(s) => V::String(s.clone()),
            Js::Array(a) => V::Array(a.iter().map(Js::to_json).collect()),
            Js::Object(p) => V::Object(p.iter().filter(|(_, v)| *v != Js::Undefined).map(|(k, v)| (k.clone(), v.to_json())).collect()),
        }
    }
}

/// What an IndexedDB record holds: a value, or a reference to a blob file (large values).
#[derive(Debug, PartialEq)]
pub enum Stored {
    Value(Js),
    /// Blink moved the serialized value into an external blob: (size, index of the blob).
    InBlob {
        size: u64,
        index: u64,
    },
}

fn err<T>(s: impl Into<String>) -> Result<T, Error> {
    Err(Error(s.into()))
}

/// Decodes the bytes of an IndexedDB value (after LevelDB's version varint).
pub fn decode_stored(b: &[u8]) -> Result<Stored, Error> {
    // Blink's IDBValueWrapper markers: 0xFF 0x11 (pseudo version) + kind
    if b.len() >= 3 && b[0] == 0xFF && b[1] == 0x11 {
        match b[2] {
            1 => {
                let mut p = 3;
                let size = varint(b, &mut p)?;
                let index = varint(b, &mut p)?;
                return Ok(Stored::InBlob { size, index });
            }
            2 => {
                let raw = snap::raw::Decoder::new().decompress_vec(&b[3..]).map_err(|e| Error(format!("snappy value: {e}")))?;
                return decode_stored(&raw);
            }
            k => return err(format!("unknown value wrapping {k}")),
        }
    }
    Ok(Stored::Value(decode(b)?))
}

/// Decodes a complete serialized value (Blink + V8 headers, then the value).
pub fn decode(b: &[u8]) -> Result<Js, Error> {
    let mut d = Decoder { b, p: 0, objects: Vec::new() };
    d.headers()?;
    d.value()
}

struct Decoder<'a> {
    b: &'a [u8],
    p: usize,
    objects: Vec<Js>,
}

impl Decoder<'_> {
    fn byte(&mut self) -> Result<u8, Error> {
        let c = *self.b.get(self.p).ok_or_else(|| Error("unexpected end of value".into()))?;
        self.p += 1;
        Ok(c)
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.p).copied()
    }
    fn varint(&mut self) -> Result<u64, Error> {
        varint(self.b, &mut self.p)
    }
    fn bytes(&mut self, n: usize) -> Result<&[u8], Error> {
        let end = self.p.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| Error("truncated value".into()))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn f64(&mut self) -> Result<f64, Error> {
        Ok(f64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }

    /// Blink: 0xFF version [0xFE trailer offset u64 + size u32]; V8: 0xFF version.
    fn headers(&mut self) -> Result<(), Error> {
        loop {
            match self.peek() {
                Some(0xFF) => {
                    self.p += 1;
                    self.varint()?;
                }
                Some(0xFE) => {
                    self.p += 1;
                    self.bytes(12)?;
                }
                Some(0) => self.p += 1, // padding
                _ => return Ok(()),
            }
        }
    }

    fn skip_padding(&mut self) {
        while self.peek() == Some(0) {
            self.p += 1;
        }
    }

    fn string_of(&mut self, tag: u8) -> Result<String, Error> {
        let n = self.varint()? as usize;
        let raw = self.bytes(n)?;
        Ok(match tag {
            b'"' => raw.iter().map(|&c| c as char).collect(), // Latin-1
            b'c' => {
                let u: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&u)
            }
            _ => String::from_utf8_lossy(raw).into_owned(),
        })
    }

    fn key(&mut self) -> Result<String, Error> {
        Ok(match self.value()? {
            Js::Str(s) => s,
            Js::Num(n) => {
                if n.fract() == 0.0 {
                    format!("{}", n as i64)
                } else {
                    n.to_string()
                }
            }
            other => return err(format!("unsupported property key {other:?}")),
        })
    }

    fn value(&mut self) -> Result<Js, Error> {
        self.skip_padding();
        let tag = self.byte()?;
        Ok(match tag {
            b'_' | b'-' => Js::Undefined,
            b'0' => Js::Null,
            b'T' => Js::Bool(true),
            b'F' => Js::Bool(false),
            b'I' => {
                let v = self.varint()?;
                Js::Num(((v >> 1) as i64 ^ -((v & 1) as i64)) as f64)
            }
            b'U' => Js::Num(self.varint()? as f64),
            b'N' => Js::Num(self.f64()?),
            b'"' | b'c' | b'S' => Js::Str(self.string_of(tag)?),
            b'D' => {
                let v = Js::Date(self.f64()?);
                self.objects.push(v.clone());
                v
            }
            b'^' => {
                let id = self.varint()? as usize;
                self.objects.get(id).cloned().ok_or_else(|| Error("bad object reference".into()))?
            }
            b'o' => {
                let id = self.objects.len();
                self.objects.push(Js::Null);
                let mut props = Vec::new();
                loop {
                    self.skip_padding();
                    if self.peek() == Some(b'{') {
                        self.p += 1;
                        self.varint()?;
                        break;
                    }
                    let k = self.key()?;
                    let v = self.value()?;
                    props.push((k, v));
                }
                let v = Js::Object(props);
                self.objects[id] = v.clone();
                v
            }
            b'A' => {
                let id = self.objects.len();
                self.objects.push(Js::Null);
                let len = self.varint()? as usize;
                let mut items = Vec::with_capacity(len.min(1 << 16));
                for _ in 0..len {
                    items.push(self.value()?);
                }
                // extra (non-index) properties, then the end tag
                loop {
                    self.skip_padding();
                    if self.peek() == Some(b'$') {
                        self.p += 1;
                        self.varint()?;
                        self.varint()?;
                        break;
                    }
                    self.key()?;
                    self.value()?;
                }
                let v = Js::Array(items);
                self.objects[id] = v.clone();
                v
            }
            b'a' => {
                let id = self.objects.len();
                self.objects.push(Js::Null);
                let len = self.varint()? as usize;
                let mut items = vec![Js::Undefined; len.min(1 << 20)];
                loop {
                    self.skip_padding();
                    if self.peek() == Some(b'@') {
                        self.p += 1;
                        self.varint()?;
                        self.varint()?;
                        break;
                    }
                    let k = self.key()?;
                    let v = self.value()?;
                    if let Ok(i) = k.parse::<usize>() {
                        if i < items.len() {
                            items[i] = v;
                        }
                    }
                }
                let v = Js::Array(items);
                self.objects[id] = v.clone();
                v
            }
            b'B' => {
                let n = self.varint()? as usize;
                let v = Js::Bytes(self.bytes(n)?.to_vec());
                self.objects.push(v.clone());
                // a typed array view may follow the buffer
                if self.peek() == Some(b'V') {
                    self.p += 1;
                    self.byte()?; // subtag
                    let off = self.varint()? as usize;
                    let len = self.varint()? as usize;
                    // newer V8 adds a flags varint
                    if matches!(self.peek(), Some(0..=3)) && self.p < self.b.len() {
                        let _ = self.varint();
                    }
                    if let Js::Bytes(all) = &v {
                        let view = Js::Bytes(all.get(off..off + len).unwrap_or(&[]).to_vec());
                        self.objects.push(view.clone());
                        return Ok(view);
                    }
                }
                v
            }
            t => return err(format!("unsupported value tag 0x{t:02x} at {}", self.p - 1)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_basic_values() {
        // {a: 1, b: "x", c: [true, null], d: 2.5}  (V8 version 15, no Blink header)
        let mut b = vec![0xFF, 0x0F, b'o'];
        b.extend_from_slice(&[b'"', 1, b'a', b'I', 2]);
        b.extend_from_slice(&[b'"', 1, b'b', b'"', 1, b'x']);
        b.extend_from_slice(&[b'"', 1, b'c', b'A', 2, b'T', b'0', b'$', 0, 2]);
        b.extend_from_slice(&[b'"', 1, b'd', b'N']);
        b.extend_from_slice(&2.5f64.to_le_bytes());
        b.extend_from_slice(&[b'{', 4]);
        let v = decode(&b).unwrap();
        assert_eq!(v.num("a"), Some(1.0));
        assert_eq!(v.str("b").as_deref(), Some("x"));
        assert_eq!(v.get("c"), Some(&Js::Array(vec![Js::Bool(true), Js::Null])));
        assert_eq!(v.num("d"), Some(2.5));
    }

    #[test]
    fn two_byte_strings_and_negative_ints() {
        let s = "Grüße ✓";
        let u: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let mut b = vec![0xFF, 0x0F, b'A', 2, b'c', u.len() as u8];
        b.extend_from_slice(&u);
        b.extend_from_slice(&[b'I', 5, b'$', 0, 2]); // -3 zigzag = 5
        assert_eq!(decode(&b).unwrap(), Js::Array(vec![Js::Str(s.into()), Js::Num(-3.0)]));
    }

    #[test]
    fn blob_marker() {
        assert_eq!(decode_stored(&[0xFF, 0x11, 0x01, 0x90, 0x03, 0x00]).unwrap(), Stored::InBlob { size: 400, index: 0 });
    }
}
