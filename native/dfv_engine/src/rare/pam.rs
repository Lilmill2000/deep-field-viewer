//! PAM (Netpbm's P7): `formats._read_pam` (formats.py:953-994).

use super::{check_room, incomplete, Array, Got, Read, Tone, Values};
use crate::budget::Budget;
use crate::first_look::HEAD_BYTES;
use crate::small::{pnm::py_int, said};

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|i| i + from)
}

/// `bytes.splitlines()`: lines split at \n, \r and \r\n.
fn lines(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\n' => {
                out.push(&b[at..i]);
                at = i + 1;
            }
            b'\r' => {
                out.push(&b[at..i]);
                if b.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                at = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if at < b.len() {
        out.push(&b[at..]);
    }
    out
}

fn space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn strip(b: &[u8]) -> &[u8] {
    let s = b.iter().position(|&c| !space(c)).unwrap_or(b.len());
    let e = b.iter().rposition(|&c| !space(c)).map_or(s, |i| i + 1);
    &b[s..e.max(s)]
}

/// `line.split(None, 1)`: the first word and the rest (None: fewer than two words).
fn two_words(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let s = strip_start(line);
    let n = s.iter().position(|&c| space(c))?;
    let rest = strip_start(&s[n..]);
    (!rest.is_empty()).then_some((&s[..n], rest))
}

fn strip_start(b: &[u8]) -> &[u8] {
    &b[b.iter().position(|&c| !space(c)).unwrap_or(b.len())..]
}

/// What the header of a PAM says.
pub(crate) struct Head {
    pub width: usize,
    pub height: usize,
    pub count: usize,
    most: u32,
    what: Vec<u8>,
    /// Where the samples start.
    pub start: usize,
}

impl Head {
    /// Bytes a sample.
    pub fn size(&self) -> usize {
        if self.most > 255 { 2 } else { 1 }
    }

    /// The header for `rows` of this picture's rows.
    pub fn text(&self, rows: usize) -> Vec<u8> {
        let mut text = format!("P7\nWIDTH {}\nHEIGHT {rows}\nDEPTH {}\nMAXVAL {}\nTUPLTYPE ", self.width, self.count, self.most).into_bytes();
        text.extend_from_slice(&self.what);
        text.extend_from_slice(b"\nENDHDR\n");
        text
    }
}

pub(crate) fn head(data: &[u8]) -> Result<Head, crate::small::Refused> {
    let head = &data[..data.len().min(HEAD_BYTES)];
    let end = find(head, b"ENDHDR", 0);
    let start = end.and_then(|e| find(head, b"\n", e)).map_or(0, |i| i + 1);
    let Some(end) = end.filter(|_| head.starts_with(b"P7") && start != 0) else { return Err(said("not a PAM file")) };
    let mut fields: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for line in lines(&head[..end]).into_iter().skip(1) {
        if let Some((key, value)) = two_words(line) {
            if line.starts_with(b"#") {
                continue;
            }
            let key = key.to_ascii_uppercase();
            let value = strip(value).to_ascii_uppercase();
            match fields.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.extend_from_slice(&value),
                None => fields.push((key, value)),
            }
        }
    }
    let field = |k: &[u8]| fields.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_slice());
    let int = |k: &[u8]| field(k).and_then(py_int);
    let (Some(width), Some(height), Some(count), Some(most)) = (int(b"WIDTH"), int(b"HEIGHT"), int(b"DEPTH"), int(b"MAXVAL")) else {
        return Err(said("the PAM header lacks a size"));
    };
    if width < 1 || height < 1 || !(1..=64).contains(&count) || !(1..=65535).contains(&most) {
        return Err(said("the PAM header makes no sense"));
    }
    let what = field(b"TUPLTYPE").unwrap_or(b"").to_vec();
    Ok(Head { width: width as usize, height: height as usize, count: count as usize, most: most as u32, what, start })
}

/// `_read_pam`: a header of named values ending in ENDHDR, then the
/// samples. TUPLTYPE says what the channels are; one that ends in _ALPHA
/// has transparency last.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let head = head(data)?;
    let size = head.size();
    let Head { width, height, count, most, what, start } = head;
    check_room(width, height, count * size, budget, "PAM")?;
    let need = start as u128 + width as u128 * height as u128 * count as u128 * size as u128;
    if need > data.len() as u128 {
        return Err(incomplete("PAM", data.len() as u64, need));
    }
    let colours = if what.starts_with(b"RGB") || (what.is_empty() && count >= 3) { 3 } else { 1 };
    let alpha = what.ends_with(b"_ALPHA") && count > colours;
    if count < colours {
        return Err(said("the PAM file has fewer channels than its TUPLTYPE names"));
    }
    let keep = colours + alpha as usize;
    let n = width * height;
    let raster = &data[start..start + n * count * size];
    let depth = 32 - most.leading_zeros();
    let odd = most != (1 << depth) - 1;
    // an odd top value (1000, say): spread to the type's full range
    let full = if most > 255 { 65535 } else { 255 };
    let spread = |v: u32| if odd { v.min(most) * full / most } else { v };
    let values = if size == 1 {
        let mut v = super::zeroed::<u8>(n * keep)?;
        for p in 0..n {
            for k in 0..keep {
                v[p * keep + k] = spread(raster[p * count + k] as u32) as u8;
            }
        }
        Values::U8(v)
    } else {
        let mut v = super::zeroed::<u16>(n * keep)?;
        for p in 0..n {
            for k in 0..keep {
                let at = (p * count + k) * 2;
                v[p * keep + k] = spread(u16::from_be_bytes([raster[at], raster[at + 1]]) as u32) as u16;
            }
        }
        Values::U16(v)
    };
    let mut got = Got::new(Array { width: width as usize, height: height as usize, channels: keep, values });
    got.kind = Some("PAM".into());
    got.tone = Tone { depth: if odd { None } else { Some(depth) }, ..Tone::default() };
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_as_python_splits_them() {
        assert_eq!(lines(b"a\r\nb\rc\nd"), vec![&b"a"[..], b"b", b"c", b"d"]);
        assert_eq!(two_words(b"  WIDTH   12 "), Some((&b"WIDTH"[..], &b"12 "[..])));
        assert_eq!(two_words(b"ENDHDR"), None);
    }
}
