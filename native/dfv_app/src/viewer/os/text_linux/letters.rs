//! The letters built in, for a system on which no font can be found or read:
//! drawn by hand, 5 pixels wide and 7 high (2 more below the line), one in 6.

/// The size they are drawn for, in pixels to the em, and how far it is from one to the next.
pub const EM: f32 = 12.0;
pub const STEP: f32 = 6.0;
/// The rows above the line and below it.
pub const UP: f32 = 7.0;
pub const DOWN: f32 = 2.0;

/// `!` to `~`. Bit `5 * y + x` is the pixel at `x`, `y`, from the top left.
#[rustfmt::skip]
const ASCII: [u64; 94] = [
    0x100421084, 0x294a, 0x295f57d4a, 0x11f4717c4, 0x672222273, 0x593511526, 0x1084, 0x208210888,
    0x88842082, 0x9575480, 0x84f9080, 0x2218c000000, 0xf8000, 0x18c000000, 0x42222210, 0x3a33ae62e,
    0x3884210c4, 0x7c444422e, 0x3a304111f, 0x211f4a988, 0x3a3083c3f, 0x3a317844c, 0x8422221f, 0x3a317462e,
    0x1910f462e, 0x18c0018c0, 0x2218c0018c0, 0x208208888, 0x1f07c00, 0x88882082, 0x10044422e, 0x383daf62e,
    0x4631fc62e, 0x3e317c62f, 0x3a210862e, 0x3e318c62f, 0x7c217843f, 0x4217843f, 0x7a31e862e, 0x4631fc631,
    0x38842108e, 0x19284211c, 0x452519531, 0x7c2108421, 0x4631ad771, 0x4739ace71, 0x3a318c62e, 0x4217c62f,
    0x59358c62e, 0x45257c62f, 0x3e107043e, 0x10842109f, 0x3a318c631, 0x11518c631, 0x4775ac631, 0x462a22a31,
    0x108422a31, 0x7c222221f, 0x38421084e, 0x420820821, 0x39084210e, 0x4544, 0xf800000000, 0x2082,
    0x7a3e83800, 0x3e318bc21, 0x78210f800, 0x7a318fa10, 0x783f8b800, 0x84213c4c, 0xe87a318f800, 0x46318bc21,
    0x388421804, 0x64210843008, 0x24a32a421, 0x388421086, 0x56b5abc00, 0x46318bc00, 0x3a318b800, 0x10be318bc00,
    0x1087a318f800, 0x4211b400, 0x3e0e0f800, 0x304213c42, 0x7a318c400, 0x11518c400, 0x2ab5ac400, 0x454454400,
    0xe87a318c400, 0x7c4447c00, 0x208411088, 0x2108421084, 0x88441082, 0x8a8800,
];

/// What the window says besides.
#[rustfmt::skip]
const MORE: [(char, u64); 13] = [
    ('\u{b0}', 0x1926), ('\u{b7}', 0x20000), ('\u{d7}', 0x454454400), ('\u{2013}', 0xf8000),
    ('\u{2019}', 0x884), ('\u{201c}', 0x2532), ('\u{201d}', 0x2652), ('\u{2026}', 0x540000000),
    ('\u{2212}', 0xf8000), ('\u{25b6}', 0x46779c61), ('\u{25c0}', 0x431cf7310), ('\u{26a0}', 0x7e3b53884),
    ('\u{2715}', 0x22a22a20),
];

/// Where letter `c` is, if it is one of them.
pub fn place(c: char) -> Option<u16> {
    match c {
        '!'..='~' => Some(c as u16 - '!' as u16),
        _ => MORE.iter().position(|(m, _)| *m == c).map(|i| (ASCII.len() + i) as u16),
    }
}

/// The pixels of the letter at `place`, column and row.
pub fn pixels(place: u16) -> impl Iterator<Item = (u32, u32)> {
    let i = place as usize;
    let bits = ASCII.get(i).copied().or_else(|| MORE.get(i - ASCII.len()).map(|m| m.1)).unwrap_or(0);
    (0..45).filter(move |b| bits >> b & 1 == 1).map(|b| (b % 5, b / 5))
}
