//! What the supervisor and a worker say to each other: lines of `key=value`, an empty one
//! at the end, 4 KB at the most. What a worker says is not to be trusted: it may have been
//! taken over by its picture (ENGINE_DESIGN 4).

/// Bytes of one message.
pub const MOST: usize = 4096;

/// Letters of one value that is for people.
pub const WORDS: usize = 500;

/// A message that was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said(Vec<(String, String)>);

/// It is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Garbled;

impl Said {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, value)| &**value)
    }

    /// The number of that name, if it is one and no more than `most`.
    pub fn number(&self, key: &str, most: u64) -> Result<u64, Garbled> {
        let text = self.get(key).filter(|text| text.len() <= 20 && text.bytes().all(|b| b.is_ascii_digit()));
        text.and_then(|text| text.parse().ok()).filter(|n| *n <= most).ok_or(Garbled)
    }
}

/// `text` without control characters, and no longer than `WORDS`.
pub fn words(text: &str) -> String {
    text.chars().take(WORDS).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// The message that says `pairs`; None if it is too long for one.
pub fn message(pairs: &[(&str, &str)]) -> Option<Vec<u8>> {
    let mut out = String::new();
    for (key, value) in pairs {
        out.extend(key.chars().chain(['=']));
        out.extend(value.chars().map(|c| if c.is_control() { ' ' } else { c }));
        out.push('\n');
    }
    out.push('\n');
    (out.len() <= MOST).then(|| out.into_bytes())
}

/// The first message in `got`, which is taken out of it; None while its end isn't there.
pub fn take(got: &mut Vec<u8>) -> Result<Option<Said>, Garbled> {
    match got.windows(2).position(|two| two == b"\n\n") {
        Some(end) if end + 2 <= MOST => {
            let said = read(&got[..=end])?;
            got.drain(..end + 2);
            Ok(Some(said))
        }
        None if got.len() < MOST => Ok(None),
        _ => Err(Garbled),
    }
}

/// The lines of one message, without the empty one.
pub fn read(lines: &[u8]) -> Result<Said, Garbled> {
    let text = std::str::from_utf8(lines).map_err(|_| Garbled)?;
    let mut all: Vec<(String, String)> = Vec::new();
    for line in text.strip_suffix('\n').ok_or(Garbled)?.split('\n') {
        let (key, value) = line.split_once('=').ok_or(Garbled)?;
        let named = !key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
        if !named || all.iter().any(|(k, _)| k == key) {
            return Err(Garbled);
        }
        all.push((key.into(), value.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()));
    }
    Ok(Said(all))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let mut got = message(&[("ask", "width=256&fit=cover"), ("note", "Zwei\nZeilen = ä\u{85}"), ("empty", "")]).unwrap();
        got.extend(message(&[("next", "18446744073709551615")]).unwrap());
        let first = take(&mut got).unwrap().unwrap();
        assert_eq!(first.get("ask"), Some("width=256&fit=cover"));
        assert_eq!(first.get("note"), Some("Zwei Zeilen = ä "));
        assert_eq!((first.get("empty"), first.get("none")), (Some(""), None));
        let next = take(&mut got).unwrap().unwrap();
        assert_eq!(next.number("next", u64::MAX), Ok(u64::MAX));
        assert_eq!(next.number("next", u64::MAX - 1), Err(Garbled));
        assert!(got.is_empty());
    }

    #[test]
    fn half_of_one_is_waited_for_but_not_for_ever() {
        let whole = message(&[("width", "12")]).unwrap();
        for n in 0..whole.len() {
            assert_eq!(take(&mut whole[..n].to_vec()), Ok(None));
        }
        assert_eq!(take(&mut vec![b'a'; MOST - 1]), Ok(None));
        assert_eq!(take(&mut vec![b'a'; MOST]), Err(Garbled));
        assert!(message(&[("a", &"x".repeat(MOST))]).is_none());
    }

    #[test]
    fn what_is_none() {
        let bad: [&[u8]; 9] =
            [b"\n\n", b"width\n\n", b"=1\n\n", b"Width=1\n\n", b"a=1\na=2\n\n", b"a=\xff\n\n", b"a=1\r\nb\n\n", b" a=1\n\n", b"a=1\n=\n\n"];
        for bad in bad {
            assert_eq!(take(&mut bad.to_vec()), Err(Garbled), "{bad:?}");
        }
        let said = read(b"a=-1\nb=1e3\nc=\nd= 1\ne=99999999999999999999\nf=+1\n").unwrap();
        for key in ["a", "b", "c", "d", "e", "f", "g"] {
            assert_eq!(said.number(key, u64::MAX), Err(Garbled), "{key}");
        }
    }

    /// A million messages with a few bytes changed: none of them ends the supervisor.
    #[test]
    fn changed_at_random() {
        let good = message(&[("width", "640"), ("height", "480"), ("mime", "image/jpeg"), ("pages", "1"), ("note", "ä")]).unwrap();
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % n
        };
        for _ in 0..1_000_000 {
            let mut got = good.clone();
            for _ in 0..=next(4) {
                let at = next(got.len());
                match next(3) {
                    0 => got[at] = next(256) as u8,
                    1 => _ = got.remove(at),
                    _ => got.insert(at, b"\n=\0a"[next(4)]),
                }
            }
            if let Ok(Some(said)) = take(&mut got) {
                assert!(!said.get("note").unwrap_or("").contains(char::is_control));
                let _ = said.number("width", 1 << 20);
            }
        }
    }
}
