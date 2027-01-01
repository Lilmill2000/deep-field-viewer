//! EXIF, XMP and IPTC blocks as cameras and programs write them, the files that
//! hold them, and a reader of EXIF that shares nothing with the engine's. A
//! module by itself (`#[path = "common/blocks.rs"] mod blocks;`).
#![allow(dead_code)]

use std::collections::BTreeMap;

use dfv_engine::sniff::Kind;

/// (tag, type, count, bytes)
pub type Tag = (u16, u16, u32, Vec<u8>);

/// Numbers in one byte order.
#[derive(Clone, Copy)]
pub struct Order {
    pub little: bool,
}

impl Order {
    pub fn n16(self, v: u16) -> [u8; 2] {
        if self.little { v.to_le_bytes() } else { v.to_be_bytes() }
    }
    pub fn n32(self, v: u32) -> [u8; 4] {
        if self.little { v.to_le_bytes() } else { v.to_be_bytes() }
    }
    pub fn short(self, tag: u16, v: &[u16]) -> Tag {
        (tag, 3, v.len() as u32, v.iter().flat_map(|&v| self.n16(v)).collect())
    }
    pub fn long(self, tag: u16, v: &[u32]) -> Tag {
        (tag, 4, v.len() as u32, v.iter().flat_map(|&v| self.n32(v)).collect())
    }
    pub fn ratio(self, tag: u16, v: &[(u32, u32)]) -> Tag {
        (tag, 5, v.len() as u32, v.iter().flat_map(|&(a, b)| [self.n32(a), self.n32(b)].concat()).collect())
    }
    pub fn text(self, tag: u16, v: &str) -> Tag {
        (tag, 2, v.len() as u32 + 1, [v.as_bytes(), b"\0"].concat())
    }
    pub fn raw(self, tag: u16, v: &[u8]) -> Tag {
        (tag, 7, v.len() as u32, v.to_vec())
    }

    /// A directory at the end of `out`, its long values behind it, their offsets
    /// counted from `base` on. Answers where it is.
    pub fn dir(self, out: &mut Vec<u8>, tags: &[Tag], base: usize) -> usize {
        if out.len() % 2 == 1 {
            out.push(0);
        }
        let at = out.len();
        let mut values = at + 2 + 12 * tags.len() + 4;
        let mut tail: Vec<u8> = Vec::new();
        out.extend(self.n16(tags.len() as u16));
        for (tag, typ, count, value) in tags {
            out.extend(self.n16(*tag));
            out.extend(self.n16(*typ));
            out.extend(self.n32(*count));
            if value.len() <= 4 {
                out.extend(value);
                out.extend(&[0; 4][value.len()..]);
            } else {
                out.extend(self.n32((values - base) as u32));
                tail.extend(value);
                tail.extend(&[0][..value.len() % 2]);
                values += value.len().next_multiple_of(2);
            }
        }
        out.extend(self.n32(0));
        out.extend(tail);
        at
    }

    /// Where the entry `tag` of the directory at `at` keeps its value or offset.
    fn field(self, out: &[u8], at: usize, tag: u16) -> usize {
        (at + 2..).step_by(12).find(|&e| out[e..e + 2] == self.n16(tag)).unwrap() + 8
    }

    pub fn patch(self, out: &mut [u8], at: usize, tag: u16, value: usize) {
        let f = self.field(out, at, tag);
        out[f..f + 4].copy_from_slice(&self.n32(value as u32));
    }
}

/// How the offsets in a maker's note count: from the block's start, or from so
/// far into the note.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Base {
    Block,
    Note(usize),
}

pub struct Camera {
    pub name: &'static str,
    pub order: Order,
    pub main: Vec<Tag>,
    pub exif: Vec<Tag>,
    pub gps: Vec<Tag>,
    pub interop: Vec<Tag>,
    /// IFD1, and the small picture it leads to.
    pub preview: Vec<Tag>,
    pub thumb: Vec<u8>,
    pub note_at: usize,
    /// What stands before the note's directory, what is in that, how it counts.
    pub note: (Vec<u8>, Vec<Tag>, Base),
    /// Tags of `main` and `exif` that say how the source's samples were stored.
    pub storage: Vec<u16>,
}

pub const PLACE: &str = "NEWTOWN";

impl Camera {
    pub fn note(&self) -> Vec<u8> {
        let (head, tags, base) = &self.note;
        // (Made where it will stand, so that its offsets come out right.)
        let from = match base {
            Base::Block => self.note_at,
            Base::Note(_) => 0,
        };
        let mut out = vec![0; from];
        out.extend(head);
        assert_eq!(out.len() % 2, 0);
        self.order.dir(&mut out, tags, if let Base::Note(n) = base { *n } else { 0 });
        if self.name.starts_with("Canon") {
            // Canon's end: a TIFF header with the place where the note was written.
            out.extend(if self.order.little { b"II*\0" } else { b"MM\0*" });
            out.extend(self.order.n32(self.note_at as u32));
        }
        out.split_off(from)
    }

    /// The EXIF block as the camera writes it.
    pub fn block(&self) -> Vec<u8> {
        let o = self.order;
        let mut out = if o.little { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
        out.extend(o.n32(8));
        let with = |tags: &[Tag], more: &[u16]| {
            let mut all = tags.to_vec();
            all.extend(more.iter().map(|&t| o.long(t, &[0])));
            all.sort_by_key(|t| t.0);
            all
        };
        let main = o.dir(&mut out, &with(&self.main, &[0x8769, 0x8825]), 0);
        // Long texts come behind the note, as cameras put them.
        let note = self.note();
        let (long, short): (Vec<_>, Vec<_>) = self.exif.iter().cloned().partition(|t| t.3.len() > 300);
        let mut tags = with(&short, &[0xA005]);
        tags.push(o.raw(0x927C, &[]));
        tags.extend(long.iter().map(|t| (t.0, t.1, t.2, vec![])));
        tags.sort_by_key(|t| t.0);
        let exif = o.dir(&mut out, &tags, 0);
        assert!(out.len() <= self.note_at, "{}: {} before the note", self.name, out.len());
        out.resize(self.note_at, 0);
        for (tag, count, bytes) in [(0x927C, note.len() as u32, &note)].into_iter().chain(long.iter().map(|t| (t.0, t.2, &t.3))) {
            let at = out.len();
            o.patch(&mut out, exif, tag, at);
            let f = o.field(&out, exif, tag);
            out[f - 4..f].copy_from_slice(&o.n32(count));
            out.extend(bytes);
            out.extend(&[0][..bytes.len() % 2]);
        }
        let interop = o.dir(&mut out, &self.interop, 0);
        let gps = o.dir(&mut out, &self.gps, 0);
        let preview = o.dir(&mut out, &with(&self.preview, &[0x0201]), 0);
        let thumb = out.len();
        out.extend(&self.thumb);
        o.patch(&mut out, exif, 0xA005, interop);
        o.patch(&mut out, main, 0x8769, exif);
        o.patch(&mut out, main, 0x8825, gps);
        o.patch(&mut out, preview, 0x0201, thumb);
        let next = main + 2 + 12 * (self.main.len() + 2);
        out[next..next + 4].copy_from_slice(&o.n32(preview as u32));
        out
    }
}

/// 51 deg 8' 58.1234" N, 10 deg 2' 56.3412" W.
pub const LATITUDE: [(u32, u32); 3] = [(51, 1), (8, 1), (581_234, 10_000)];
pub const LONGITUDE: [(u32, u32); 3] = [(10, 1), (2, 1), (563_412, 10_000)];

/// Everything that gives the place away, in any block: the coordinates' last
/// parts as rationals in both orders, and as text; the names.
pub fn traces() -> Vec<Vec<u8>> {
    let mut all: Vec<Vec<u8>> = Vec::new();
    for v in [581_234u32, 563_412] {
        for order in [Order { little: true }, Order { little: false }] {
            all.push(order.n32(v).to_vec());
        }
    }
    for text in ["51,8.96", "10,2.93", "51.1494", "10.0489", "8.968", "2.939", PLACE, "Newtown", "Somewhere", "United States", "Grand", "USA"] {
        all.push(text.into());
    }
    all
}

pub fn found_in(data: &[u8], what: &[u8]) -> bool {
    data.windows(what.len()).any(|w| w == what)
}

pub fn places_in(data: &[u8]) -> Vec<String> {
    let mut left = traces();
    let mut found = Vec::new();
    // (In one go: a saved picture has millions of bytes.)
    let mut begins = [false; 256];
    left.iter().for_each(|t| begins[t[0] as usize] = true);
    for at in (0..data.len()).filter(|&i| begins[data[i] as usize]) {
        while let Some(i) = left.iter().position(|t| data[at..].starts_with(t)) {
            found.push(String::from_utf8_lossy(&left.swap_remove(i)).into_owned());
        }
    }
    found.sort();
    found
}

/// Six cameras, three in each byte order, each with its maker's kind of note.
pub fn cameras() -> Vec<Camera> {
    let make = |name: &'static str, little: bool, note_at: usize, head: &[u8], base: Base| {
        let o = Order { little };
        let (maker, model) = name.split_once(' ').unwrap();
        let long = format!("{model}: {}", "a long comment that goes on. ".repeat(40));
        Camera {
            name,
            order: o,
            main: vec![
                o.short(0x0100, &[6000]),
                o.long(0x0101, &[4000]),
                o.short(0x0102, &[8, 8, 8]),
                o.short(0x0103, &[6]),
                o.short(0x0106, &[6]),
                o.text(0x010E, "A bridge in the evening, \u{e9}t\u{e9} 2026"),
                o.text(0x010F, maker),
                o.text(0x0110, model),
                o.long(0x0111, &[70_000, 80_000]),
                o.short(0x0112, &[6]),
                o.short(0x0115, &[3]),
                o.ratio(0x011A, &[(72, 1)]),
                o.ratio(0x011B, &[(72, 1)]),
                o.short(0x0128, &[2]),
                o.text(0x0131, "Firmware 1.2.3"),
                o.text(0x0132, "2026:06:01 20:15:30"),
                o.text(0x013B, "An Artist"),
                o.short(0x0213, &[2]),
                o.text(0x8298, "(c) 2026 An Artist"),
                (0x9C9B, 1, 12, "Title\0".encode_utf16().flat_map(|c| c.to_le_bytes()).collect()),
            ],
            exif: vec![
                o.ratio(0x829A, &[(1, 250)]),
                o.ratio(0x829D, &[(28, 10)]),
                o.short(0x8822, &[3]),
                o.short(0x8827, &[400]),
                o.raw(0x9000, b"0232"),
                o.text(0x9003, "2026:06:01 20:15:30"),
                o.text(0x9010, "-05:00"),
                o.raw(0x9101, &[1, 2, 3, 0]),
                (0x9201, 10, 1, [o.n32(-7i32 as u32), o.n32(3)].concat()),
                o.short(0x9209, &[16]),
                o.ratio(0x920A, &[(35, 1)]),
                o.raw(0x9286, &[b"ASCII\0\0\0", long.as_bytes()].concat()),
                o.text(0x9291, "42"),
                o.raw(0xA000, b"0100"),
                o.short(0xA001, &[if little { 1 } else { 0xFFFF }]),
                o.short(0xA002, &[6000]),
                o.long(0xA003, &[4000]),
                o.raw(0xA300, &[3]),
                o.raw(0xA302, &[2, 0, 2, 0, 0, 1, 1, 2]),
                o.ratio(0xA432, &[(24, 1), (70, 1), (28, 10), (28, 10)]),
                o.text(0xA434, "24-70mm F2.8"),
                (0xA436, 129, 7, "T\u{ee}tre\0".into()),
                (0xFDE8, 12, 1, if little { 1.5f64.to_le_bytes() } else { 1.5f64.to_be_bytes() }.to_vec()),
                o.text(0xFDE9, "a tag nobody knows"),
            ],
            gps: vec![
                (0, 1, 4, vec![2, 3, 0, 0]),
                o.text(1, "N"),
                o.ratio(2, &LATITUDE),
                o.text(3, "W"),
                o.ratio(4, &LONGITUDE),
                (5, 1, 1, vec![0]),
                o.ratio(6, &[(9_712, 100)]),
                o.ratio(7, &[(1, 1), (15, 1), (30, 1)]),
                o.raw(0x1B, b"ASCII\0\0\0Grand Street"),
                o.text(0x1D, "2026:06:02"),
            ],
            interop: vec![o.text(1, "R98"), o.raw(2, b"0100"), o.short(0x1001, &[6000]), o.short(0x1002, &[4000])],
            preview: vec![o.short(0x0103, &[6]), o.short(0x0112, &[6]), o.ratio(0x011A, &[(72, 1)]), o.long(0x0202, &[4 + 900])],
            thumb: [&b"\xFF\xD8\xFF\xDB"[..], &[0x5A; 900]].concat(),
            note_at,
            note: (
                head.to_vec(),
                vec![
                    o.short(1, &(0..46).map(|v| v * 3 + 1).collect::<Vec<_>>()),
                    o.text(6, &format!("{maker} note of its own")),
                    o.long(0x0C, &[123_456]),
                    o.raw(0x39, format!("0100\0{PLACE}\0Somewhere\0United States").as_bytes()),
                    o.ratio(0x84, &[(24, 1), (70, 1), (28, 10), (28, 10)]),
                    o.raw(0x97, &(0..2400u32).map(|v| (v * 7) as u8).collect::<Vec<_>>()),
                ],
                base,
            ),
            storage: vec![0x0102, 0x0103, 0x0106, 0x0111, 0x0115, 0xA302],
        }
    };
    let apple = b"Apple iOS\0\0\x01MM";
    vec![
        make("Canon EOS 9D", true, 1500, b"", Base::Block),
        make("SONY ILCE-9M9", true, 1500, b"SONY DSC \0\0\0", Base::Block),
        make("FUJIFILM X-T9", true, 1500, b"FUJIFILM\x0C\0\0\0", Base::Note(0)),
        make("NIKON D9", false, 1500, b"Nikon\0\x02\x10\0\0MM\0*\0\0\0\x08", Base::Note(10)),
        make("Panasonic DC-S9", false, 1502, b"Panasonic\0\0\0", Base::Block),
        make("Apple iPhone 99", false, 1500, apple, Base::Note(0)),
    ]
}

/// A block's directories as this reader sees them: (directory, tag) to (type,
/// count, bytes).
pub type Read = BTreeMap<(&'static str, u16), (u16, u32, Vec<u8>)>;

/// Read `block` strictly: anything that isn't as the standard says is a failure
/// of the test. Orders are checked, and that no directory follows IFD0.
pub fn read(block: &[u8]) -> Read {
    read_with(block, false)
}

/// The same, of a block that may have a small picture in IFD1.
pub fn read_with(block: &[u8], preview: bool) -> Read {
    let little = match &block[..4] {
        b"II*\0" => true,
        b"MM\0*" => false,
        other => panic!("not a TIFF structure: {other:?}"),
    };
    let n = |at: usize, len: usize| block[at..at + len].iter().enumerate().fold(0usize, |v, (i, &b)| v | (b as usize) << (8 * if little { i } else { len - 1 - i }));
    let mut out = Read::new();
    let mut todo = vec![("main", n(4, 4))];
    while let Some((name, at)) = todo.pop() {
        assert!(at % 2 == 0 && at >= 8, "{name} at {at}");
        let count = n(at, 2);
        let mut before = 0;
        for e in (0..count).map(|i| at + 2 + 12 * i) {
            let (tag, typ, count) = (n(e, 2), n(e + 2, 2), n(e + 4, 4));
            assert!(tag >= before, "{name}: {tag:04X} after {before:04X}");
            before = tag;
            let width = [0, 1, 1, 2, 4, 8, 1, 1, 2, 4, 8, 4, 8].get(typ).copied().unwrap_or(if typ == 129 { 1 } else { 0 });
            assert!(width > 0, "{name} {tag:04X}: type {typ}");
            let size = width * count;
            let from = if size <= 4 { e + 8 } else { n(e + 8, 4) };
            // (A maker's note stays where it was, even at an odd place.)
            assert!(size <= 4 || from % 2 == 0 || tag == 0x927C, "{name} {tag:04X} at {from}");
            let sub = match tag {
                0x8769 => "exif",
                0x8825 => "gps",
                0xA005 => "interop",
                _ => "",
            };
            if name != "gps" && !sub.is_empty() {
                assert_eq!((typ, count), (4, 1));
                todo.push((sub, n(e + 8, 4)));
            } else {
                out.entry((name, tag as u16)).or_insert((typ as u16, count as u32, block[from..from + size].to_vec()));
            }
        }
        assert!(preview || n(at + 2 + 12 * count, 4) == 0, "{name}: a directory follows");
    }
    out
}

/// Where the maker's note of `block` lies.
pub fn note_at(block: &[u8]) -> Option<usize> {
    let note = read(block).get(&("exif", 0x927C))?.2.clone();
    block.windows(note.len()).position(|w| w == note)
}

/// What the directory inside a maker's note at `at` leads to, its values read
/// where its offsets point.
pub fn follow(block: &[u8], camera: &Camera, at: usize) -> Vec<(u16, Vec<u8>)> {
    let (head, tags, base) = &camera.note;
    let from = if let Base::Note(n) = base { at + n } else { 0 };
    let dir = at + head.len();
    let n = |at: usize| u32::from_le_bytes(block[at..at + 4].try_into().unwrap());
    let n = |at: usize| if camera.order.little { n(at) } else { n(at).swap_bytes() } as usize;
    let entries = tags.iter().enumerate().map(|(i, t)| {
        let field = dir + 2 + 12 * i + 8;
        let at = if t.3.len() <= 4 { field } else { from + n(field) };
        (t.0, block.get(at..at + t.3.len()).unwrap_or_default().to_vec())
    });
    entries.collect()
}

/// An XMP packet as Photoshop writes one, with a place in it in every way.
pub fn packet() -> String {
    let core = "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/";
    let ext = "http://iptc.org/std/Iptc4xmpExt/2008-02-29/";
    format!(
        r#"<?xpacket begin="{bom}" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 9.1">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <!-- taken in Newtown -->
  <rdf:Description rdf:about=""
    xmlns:tiff="http://ns.adobe.com/tiff/1.0/"
    xmlns:exif="http://ns.adobe.com/exif/1.0/"
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:xmpG="http://ns.adobe.com/xap/1.0/g/img/"
    xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"
    xmlns:core="{core}"
    xmlns:ext="{ext}"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmlns:q="http://ns.adobe.com/exif&#x2F;1.0/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:drone="http://www.dji.com/drone-dji/1.0/"
   tiff:Orientation="6"
   tiff:ImageWidth='6000'
   tiff:BitsPerSample="16"
   exif:GPSLatitude="51,8.968N"
   q:GPSLongitude = "10,2.939W"
   exif:PixelXDimension="6000"
   exif:FNumber="28/10"
   drone:AbsoluteAltitude="+97.12 USA"
   photoshop:City="Newtown"
   photoshop:Headline="A &quot;bridge&quot; &gt; a road"
   crs:Exposure2012="+1.35"
   xmp:Rating="5">
   <tiff:ImageLength>4000</tiff:ImageLength>
   <q:PixelYDimension>4000</q:PixelYDimension>
   <exif:GPSTimeStamp>2026-06-02T01:15:30Z</exif:GPSTimeStamp>
   <photoshop:State>Somewhere</photoshop:State>
   <core:Location>Grand Street</core:Location>
   <core:CountryCode>USA</core:CountryCode>
   <ext:LocationShown><rdf:Bag><rdf:li rdf:parseType="Resource"><ext:City>Newtown</ext:City></rdf:li></rdf:Bag></ext:LocationShown>
   <ext:ArtworkOrObject><rdf:Bag><rdf:li ext:AOTitle="Statue" ext:City="Newtown"><exif:GPSAreaInformation/></rdf:li></rdf:Bag></ext:ArtworkOrObject>
   <xmp:Thumbnails><rdf:Alt><rdf:li rdf:parseType="Resource"><xmpG:image>/9j/4AAQSkZJRgABAgEASABIAAD</xmpG:image></rdf:li></rdf:Alt></xmp:Thumbnails>
   <crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurvePV2012>
   <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Br&#xFC;cke &amp; <![CDATA[<River>]]></rdf:li></rdf:Alt></dc:title>
   <dc:creator><rdf:Seq><rdf:li>An Artist</rdf:li></rdf:Seq></dc:creator>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
{pad}
<?xpacket end="w"?>"#,
        bom = '\u{feff}',
        pad = " ".repeat(2000),
    )
}

/// IPTC records with a caption, keywords, and the place.
pub fn records() -> Vec<u8> {
    let set = |record: u8, number: u8, value: &[u8]| [&[0x1C, record, number][..], &(value.len() as u16).to_be_bytes(), value].concat();
    [
        set(1, 90, b"\x1B%G"),
        set(2, 0, &[0, 4]),
        set(2, 5, b"A bridge"),
        set(2, 25, b"bridge"),
        set(2, 25, b"evening"),
        set(2, 90, b"Newtown"),
        set(2, 92, b"Grand Street"),
        set(2, 95, b"Somewhere"),
        set(2, 100, b"USA"),
        set(2, 101, b"United States"),
        set(2, 120, "Die Br\u{fc}cke am Abend".as_bytes()),
    ]
    .concat()
}

pub fn resource(id: u16, body: &[u8]) -> Vec<u8> {
    // (With a name, which nothing that is looked for has.)
    let name: &[u8] = if id == 1005 { b"\x04res \0" } else { b"\0\0" };
    [b"8BIM", &id.to_be_bytes()[..], name, &(body.len() as u32).to_be_bytes(), body, &[0][..body.len() % 2]].concat()
}

pub fn segment(marker: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    [&[0xFF, marker][..], &(body.len() as u16 + 2).to_be_bytes(), &body].concat()
}

pub fn chunk(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    // (The sum isn't looked at by the finder.)
    [&(body.len() as u32).to_be_bytes()[..], name, body, &[0; 4]].concat()
}

/// A zlib stream that holds `data` as it is.
pub fn stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut parts = data.chunks(65_535).peekable();
    while let Some(p) = parts.next() {
        out.push(parts.peek().is_none() as u8);
        out.extend((p.len() as u16).to_le_bytes());
        out.extend((!(p.len() as u16)).to_le_bytes());
        out.extend(p);
    }
    let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &v| ((a + v as u32) % 65_521, (b + a + v as u32) % 65_521));
    out.extend((b << 16 | a).to_be_bytes());
    out
}

/// A brotli stream that holds `data` (up to 64 KB) as it is.
fn brotli(data: &[u8]) -> Vec<u8> {
    let head = (data.len() as u32 - 1) << 4 | 1 << 20;
    [&head.to_le_bytes()[..3], data, &[3]].concat()
}

pub fn bmff(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32 + 8).to_be_bytes()[..], name, body].concat()
}

fn full(name: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
    bmff(name, &[&[version, 0, 0, 0], body].concat())
}

/// A HEIF file with a picture item of nothing, an EXIF and an XMP item.
fn heif(brand: &[u8; 4], exif: &[u8], xmp: &[u8]) -> Vec<u8> {
    let exif = [&b"\0\0\0\x06Exif\0\0"[..], exif].concat();
    let build = |start: usize| {
        let infe = |id: u8, kind: &[u8; 4], more: &[u8]| full(b"infe", 2, &[&[0, id, 0, 0][..], kind, more].concat());
        let items = [infe(1, if brand == b"avif" { b"av01" } else { b"hvc1" }, b"\0"), infe(2, b"Exif", b"\0"), infe(3, b"mime", b"\0application/rdf+xml\0\0")];
        let place = |id: u8, at: usize, len: usize| [&[0, id, 0, 0, 0, 1][..], &(at as u32).to_be_bytes(), &(len as u32).to_be_bytes()].concat();
        let iloc = [&[0x44, 0, 0, 3][..], &place(1, start, 1), &place(2, start, exif.len()), &place(3, start + exif.len(), xmp.len())].concat();
        let cdsc = |from: u8| bmff(b"cdsc", &[0, from, 0, 1, 0, 1]);
        let meta = [
            full(b"hdlr", 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0"),
            full(b"pitm", 0, &[0, 1]),
            full(b"iinf", 0, &[&[0, 3][..], &items.concat()].concat()),
            full(b"iloc", 0, &iloc),
            full(b"iref", 0, &[cdsc(2), cdsc(3)].concat()),
        ];
        [bmff(b"ftyp", &[&brand[..], b"\0\0\0\0", brand, b"mif1"].concat()), full(b"meta", 0, &meta.concat())].concat()
    };
    let head = build(0).len() + 8;
    [build(head), bmff(b"mdat", &[&exif, xmp].concat())].concat()
}

/// ImageMagick's text form of a profile.
fn in_hex(name: &str, body: &[u8]) -> Vec<u8> {
    let digits: String = body.iter().enumerate().map(|(i, b)| format!("{b:02x}{}", if i % 36 == 35 { "\n" } else { "" })).collect();
    format!("\n{name}\n{:8}\n{digits}\n", body.len()).into_bytes()
}

/// An extended packet in a JPEG: the main part names the rest, which lies in
/// parts of 3,000 bytes, not in order, with a stranger's between them.
pub fn extended(main: &str, rest: &str) -> Vec<u8> {
    let id = b"0123456789ABCDEF0123456789ABCDEF";
    let named = main.replacen(
        "<rdf:Description ",
        &format!("<rdf:Description xmlns:xmpNote=\"http://ns.adobe.com/xmp/note/\" xmpNote:HasExtendedXMP=\"{}\" ", String::from_utf8_lossy(id)),
        1,
    );
    let ext = b"http://ns.adobe.com/xmp/extension/\0";
    let part = |id: &[u8], at: usize, p: &[u8]| segment(0xE1, &[ext, id, &(rest.len() as u32).to_be_bytes(), &(at as u32).to_be_bytes(), p]);
    let mut parts: Vec<_> = rest.as_bytes().chunks(3000).enumerate().map(|(i, p)| part(id, i * 3000, p)).collect();
    parts.reverse();
    parts.insert(1, part(&[b'F'; 32], 0, b"of another packet"));
    [segment(0xE1, &[b"http://ns.adobe.com/xap/1.0/\0", named.as_bytes()]), parts.concat()].concat()
}

const JPEG_END: &[u8] = b"\xFF\xDA\0\x08\x01\x01\0\0\x3F\0\0\xFF\xD9";

/// A zlib stream that holds `data`, packed as tightly as deflate goes.
pub fn deflated(data: &[u8]) -> Vec<u8> {
    let mut len = libz_rs_sys::compressBound_z(data.len());
    let mut out = vec![0; len];
    // SAFETY: both pointers have as many bytes behind them as is said.
    let answer = unsafe { libz_rs_sys::compress2_z(out.as_mut_ptr(), &mut len, data.as_ptr(), data.len(), 9) };
    assert_eq!(answer, 0);
    out.truncate(len);
    out
}

/// 40 MB of zeros in brotli's 67 bytes, more than any block may have
/// (imagecodecs.brotli_encode(bytes(40 << 20), level=11)).
pub const BROTLI_BOMB: &[u8] = b"\xCB\xFF\xFF\x3F\xF8\x27\x00\xE2\xB1\x40\x20\xF7\xFE\x8F\xFF\xFF\x7F\xF0\x4F\x00\xC4\x61\x11\x80\xEE\xFD\x1F\xFF\xFF\xFF\xE0\x9F\x00\x88\xC3\x02\x00\xDD\xFB\x3F\xFE\xFF\xFF\xC1\x3F\x01\x10\x87\x05\x00\xBA\xF7\x7F\xF9\xFF\xFF\x87\x7F\x02\x20\x0E\x0B\x00\x74\xEF\xFF\x00";

/// `n` namespaces that nothing uses.
pub fn namespaces(n: usize) -> String {
    (0..n).map(|i| format!(" xmlns:n{i:03}='http://example.com/{i:03}/'")).collect()
}

/// Files made to keep a reader busy: what it is, its kind, the file. Small for
/// the work they ask for, or with much of what is looked through more than once.
pub fn crafted() -> Vec<(&'static str, Kind, Vec<u8>)> {
    let jxl = |boxes: Vec<u8>, sound: &[u8]| [&bmff(b"JXL ", b"\r\n\x87\n")[..], &bmff(b"ftyp", b"jxl \0\0\0\0jxl "), sound, &boxes, &bmff(b"jxlc", &[0xFF, 0x0A, 0, 0])].concat();
    let both = |n: usize, body: &[u8]| [&b"Exif"[..], b"xml "].map(|name| bmff(b"brob", &[name, body].concat())).concat().repeat(n);
    let png = |chunk: Vec<u8>, n: usize| [&b"\x89PNG\r\n\x1A\n"[..], &self::chunk(b"IHDR", &[0; 13]), &chunk.repeat(n), &self::chunk(b"IEND", b"")].concat();
    let zeros = deflated(&vec![0; 40 << 20]);
    let text = |name: &[u8; 4], head: &[u8], body: &[u8]| chunk(name, &[head, body].concat());
    // A profile of 10 MB, in digits, that holds nothing that is looked for.
    let digits = deflated(&[b"\nexif\n10000000\n", &vec![b'0'; 20_000_000][..]].concat());
    let nodes = |names: usize, n: usize| {
        let head = format!("<x:xmpmeta xmlns:x='adobe:ns:meta/'{}><r:RDF xmlns:r='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>", namespaces(names));
        [&head, &"<r:D/>".repeat(n), "</r:RDF></x:xmpmeta>"].concat()
    };
    let jpeg = |xmp: Vec<u8>| [&b"\xFF\xD8"[..], &xmp, JPEG_END].concat();
    let strangers = segment(0xE1, &[b"http://ns.adobe.com/xmp/extension/\0", &[b'F'; 32], &[0, 0, 0, 9, 0, 0, 0, 0, b'x']]);
    let main = extended(&packet(), " ");
    vec![
        ("JPEG XL, 10 brotli bombs", Kind::JpegXl, jxl(both(5, BROTLI_BOMB), b"")),
        ("JPEG XL, 2,000 brotli bombs", Kind::JpegXl, jxl(both(1000, BROTLI_BOMB), b"")),
        ("JPEG XL, 400,000 packed boxes of nothing", Kind::JpegXl, jxl(both(200_000, b"\xFF"), b"")),
        ("JPEG XL, 50 bombs behind EXIF", Kind::JpegXl, jxl(both(25, BROTLI_BOMB), &bmff(b"Exif", &[&[0; 4][..], &cameras()[0].block()].concat()))),
        ("PNG, 100 bombs for XMP", Kind::Png, png(text(b"iTXt", b"XML:com.adobe.xmp\0\x01\0\0\0", &zeros), 100)),
        ("PNG, 1,000 bombs for XMP", Kind::Png, png(text(b"iTXt", b"XML:com.adobe.xmp\0\x01\0\0\0", &zeros), 1000)),
        ("PNG, 100 bombs for profiles, zTXt", Kind::Png, png(text(b"zTXt", b"Raw profile type exif\0\0", &zeros), 100)),
        ("PNG, 100 bombs for profiles, iTXt", Kind::Png, png(text(b"iTXt", b"Raw profile type xmp\0\x01\0\0\0", &zeros), 100)),
        ("PNG, 8 profiles of zeros", Kind::Png, png(text(b"zTXt", b"Raw profile type exif\0\0", &digits), 8)),
        ("PNG, 1,000 packed texts of nothing", Kind::Png, png(text(b"iTXt", b"XML:com.adobe.xmp\0\x01\0\0\0", b"\x78"), 1000)),
        ("PNG, a profile of 40 MB in digits", Kind::Png, png(text(b"tEXt", b"Raw profile type exif\0", &[b"\nexif\n40000000\n", &vec![b'0'; 80_000_000][..]].concat()), 1)),
        ("JPEG, 200,000 nodes in 250 namespaces", Kind::Jpeg, jpeg(extended(&packet(), &nodes(250, 200_000)))),
        ("JPEG, 200,000 nodes in one", Kind::Jpeg, jpeg(extended(&packet(), &nodes(0, 200_000)))),
        ("JPEG, 100,000 parts of another packet", Kind::Jpeg, jpeg([main, strangers.repeat(100_000)].concat())),
        ("HEIC, 989 EXIF items, 700,000 references", Kind::Heif, crowded(b"Exif", 989, 700_000)),
        ("HEIC, 989 texts, 700,000 references", Kind::Heif, crowded(b"mime", 989, 700_000)),
    ]
}

/// A HEIC of `items` items of the kind, and references from the first of them to
/// what isn't the picture shown.
fn crowded(kind: &[u8; 4], items: u16, references: usize) -> Vec<u8> {
    let infe = |id: u16, kind: &[u8; 4]| full(b"infe", 2, &[&id.to_be_bytes()[..], &[0, 0], kind, b"\0text/plain\0\0"].concat());
    let mut list = infe(1, b"hvc1");
    let mut iloc = [&[0x44, 0][..], &(items + 1).to_be_bytes()].concat();
    for id in 1..=items + 1 {
        iloc.extend([&id.to_be_bytes()[..], &[0, 0, 0, 1, 0, 0, 0, 16, 0, 0, 0, 200]].concat());
    }
    list.extend((2..=items + 1).flat_map(|id| infe(id, kind)));
    let meta = [
        full(b"hdlr", 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0"),
        full(b"pitm", 0, &[0, 1]),
        full(b"iinf", 0, &[&(items + 1).to_be_bytes()[..], &list].concat()),
        full(b"iloc", 0, &iloc),
        full(b"iref", 0, &bmff(b"cdsc", &[0, 2, 0, 1, 0, 3]).repeat(references)),
    ];
    [bmff(b"ftyp", b"heic\0\0\0\0heicmif1"), full(b"meta", 0, &meta.concat()), bmff(b"mdat", &[0; 64])].concat()
}

/// Files of every kind that can hold the blocks: what it is, its kind, the
/// file. `exif`, `xmp` and `iptc` go in as they are, where the kind has room.
pub fn files(exif: &[u8], xmp: &[u8], iptc: &[u8]) -> Vec<(&'static str, Kind, Vec<u8>)> {
    let little = exif.starts_with(b"II");
    let o = Order { little };
    let app = |parts: &[&[u8]]| segment(0xE1, parts);
    let photoshop = [resource(1005, &[0; 16]), resource(1028, iptc)].concat();
    let jpeg = |segments: &[Vec<u8>]| [&b"\xFF\xD8"[..], &segment(0xE0, &[b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"]), &segments.concat(), JPEG_END].concat();
    let xap: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
    let whole = jpeg(&[app(&[b"Exif\0\0", exif]), app(&[xap, xmp]), segment(0xED, &[b"Photoshop 3.0\0", &photoshop])]);
    let png = |chunks: &[Vec<u8>]| [&b"\x89PNG\r\n\x1A\n"[..], &chunk(b"IHDR", &[0; 13]), &chunk(b"IDAT", &[0; 9]), &chunks.concat(), &chunk(b"IEND", b"")].concat();
    let head = |b: &[u8]| b[..4].to_vec();
    // The block with more tags in IFD0: a TIFF. (IFD0 anew at its end.)
    let as_tiff = |magic: &[u8; 4], more: &[Tag]| {
        let mut out = exif.to_vec();
        let mut tags: Vec<Tag> = read_main(exif, o);
        tags.extend(more.iter().cloned());
        tags.sort_by_key(|t| t.0);
        let at = o.dir(&mut out, &tags, 0);
        out[4..8].copy_from_slice(&o.n32(at as u32));
        out[..4].copy_from_slice(magic);
        out
    };
    let xmp_tag = (0x02BC, 1, xmp.len() as u32, xmp.to_vec());
    let blocks = [xmp_tag.clone(), o.raw(0x83BB, iptc)];
    let tiff = as_tiff(&head(exif).try_into().unwrap(), &blocks);
    let mut turned = iptc.to_vec();
    turned.resize(iptc.len().next_multiple_of(4), 0);
    turned.chunks_exact_mut(4).for_each(|c| c.reverse());
    let numbers = (0x83BB, 4, turned.len() as u32 / 4, turned);
    let psd = |id: u16| {
        let all = [resource(1005, &[0; 16]), resource(1028, iptc), resource(id, exif), resource(1060, xmp)].concat();
        [&b"8BPS\0\x01\0\0\0\0\0\0\0\x03\0\0\0\x01\0\0\0\x01\0\x08\0\x03"[..], &[0; 4], &(all.len() as u32).to_be_bytes(), &all, &[0; 8]].concat()
    };
    let riff = |chunks: &[(&[u8; 4], &[u8])]| {
        let body: Vec<u8> = chunks.iter().flat_map(|(n, b)| [&n[..], &(b.len() as u32).to_le_bytes(), b, &[0][..b.len() % 2]].concat()).collect();
        [b"RIFF", &(body.len() as u32 + 4).to_le_bytes()[..], b"WEBP", &body].concat()
    };
    let uuid = |id: &[u8], body: &[u8]| bmff(b"uuid", &[id, body].concat());
    let xmp_id = b"\xBE\x7A\xCF\xCB\x97\xA9\x42\xE8\x9C\x71\x99\x94\x91\xE3\xAF\xAC";
    let jp2 = |exif_id: &[u8], iptc_id: &[u8]| {
        [bmff(b"jP  ", b"\r\n\x87\n"), bmff(b"ftyp", b"jp2 \0\0\0\0jp2 "), uuid(iptc_id, iptc), uuid(exif_id, exif), uuid(xmp_id, xmp), bmff(b"jp2c", &[0; 9])].concat()
    };
    let jxl = |boxes: &[Vec<u8>]| [bmff(b"JXL ", b"\r\n\x87\n"), bmff(b"ftyp", b"jxl \0\0\0\0jxl "), boxes.concat(), bmff(b"jxlc", &[0xFF, 0x0A, 0, 0])].concat();
    let after = [&[0; 4][..], exif].concat();
    let gif = {
        let magic: Vec<u8> = std::iter::once(1).chain((0..=255).rev()).chain([0]).collect();
        [&b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xFF\xFF\xFF\x21\xFE\x03hi!\0\x21\xFF\x0BXMP DataXMP"[..], xmp, &magic, b"\x2C\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3B"].concat()
    };
    let raf = {
        let mut out = b"FUJIFILMCCD-RAW 0201".to_vec();
        out.resize(84, 0);
        out.extend(148u32.to_be_bytes());
        out.extend((whole.len() as u32).to_be_bytes());
        out.resize(148, 0);
        [out, whole.clone()].concat()
    };
    let rw2 = {
        let o = Order { little: true };
        let mut out = b"IIU\0\x18\0\0\0".to_vec();
        out.resize(24, 0);
        o.dir(&mut out, &[o.raw(1, b"0400"), o.short(2, &[6000]), o.raw(0x2E, &whole), o.text(0x010F, "Panasonic")], 0);
        out
    };
    let mrw = {
        let parts = [&b"\0PRD\0\0\0\x18"[..], &[7; 24], b"\0TTW", &(exif.len() as u32).to_be_bytes(), exif].concat();
        [&b"\0MRM"[..], &(parts.len() as u32).to_be_bytes(), &parts].concat()
    };
    let mut all = vec![
        ("JPEG, APP1 and APP13", Kind::Jpeg, whole),
        ("PNG, eXIf and iTXt after IDAT", Kind::Png, png(&[chunk(b"eXIf", exif), chunk(b"iTXt", &[&b"XML:com.adobe.xmp\0\0\0\0\0"[..], xmp].concat())])),
        ("PNG, iTXt compressed", Kind::Png, png(&[chunk(b"iTXt", &[&b"XML:com.adobe.xmp\0\x01\0en\0XMP\0"[..], &stored(xmp)].concat())])),
        (
            "PNG, ImageMagick's texts",
            Kind::Png,
            png(&[
                chunk(b"zTXt", &[&b"Raw profile type exif\0\0"[..], &stored(&in_hex("exif", &[b"Exif\0\0", exif].concat()))].concat()),
                chunk(b"tEXt", &[&b"Raw profile type iptc\0"[..], &in_hex("iptc", &photoshop)].concat()),
                chunk(b"iTXt", &[&b"Raw profile type xmp\0\x01\0\0\0"[..], &stored(&in_hex("xmp", xmp))].concat()),
            ]),
        ),
        ("PNG, ImageMagick's APP1", Kind::Png, png(&[chunk(b"tEXt", &[&b"Raw profile type APP1\0"[..], &in_hex("generic profile", &[xap, xmp].concat())].concat())])),
        ("TIFF", Kind::Tiff, tiff.clone()),
        ("TIFF, IPTC as numbers", Kind::Tiff, as_tiff(&head(exif).try_into().unwrap(), &[xmp_tag, numbers])),
        ("TIFF, Photoshop's block", Kind::Tiff, as_tiff(&head(exif).try_into().unwrap(), &[o.raw(0x8649, &[&photoshop[..], &resource(1060, xmp)].concat())])),
        ("TIFF-shaped RAW", Kind::Raw, tiff),
        ("WebP", Kind::Webp, riff(&[(b"VP8X", &[0x0C, 0, 0, 0, 0, 0, 0, 0, 0, 0]), (b"VP8L", &[0x2F; 5]), (b"EXIF", exif), (b"XMP ", xmp)])),
        ("WebP, Exif first", Kind::Webp, riff(&[(b"VP8X", &[0; 10]), (b"EXIF", &[b"Exif\0\0", exif].concat())])),
        ("AVIF", Kind::Avif, heif(b"avif", exif, xmp)),
        ("HEIC", Kind::Heif, heif(b"heic", exif, xmp)),
        ("JPEG XL", Kind::JpegXl, jxl(&[bmff(b"Exif", &after), bmff(b"xml ", xmp)])),
        ("PSD, 1058", Kind::Psd, psd(1058)),
        ("PSD, 1059", Kind::Psd, psd(1059)),
        ("JPEG 2000, exiftool's boxes", Kind::Jpeg2k, jp2(b"JpgTiffExif->JP2", b"\x33\xC7\xA4\xD2\xB8\x1D\x47\x23\xA0\xBA\xF1\xA3\xE0\x97\xAD\x38")),
        ("JPEG 2000, Photoshop's boxes", Kind::Jpeg2k, jp2(b"\x05\x37\xCD\xAB\x9D\x0C\x44\x31\xA7\x2A\xFA\x56\x1F\x2A\x11\x3E", b"\x09\xA1\x4E\x97\xC0\xB4\x42\xE0\xBE\xBF\x36\xDF\x6F\x0C\xE3\x6F")),
        ("GIF", Kind::Gif, gif),
        ("Fujifilm RAF", Kind::Raw, raf),
        ("Panasonic RW2", Kind::Raw, rw2),
        ("Minolta MRW", Kind::Raw, mrw),
    ];
    if exif.len() < 65_536 && xmp.len() < 65_536 {
        all.push(("JPEG XL, brotli", Kind::JpegXl, jxl(&[bmff(b"brob", &[&b"Exif"[..], &brotli(&after)].concat()), bmff(b"brob", &[&b"xml "[..], &brotli(xmp)].concat())])));
    }
    if little {
        all.push(("Olympus ORF", Kind::Raw, as_tiff(b"IIRO", &blocks)));
        all.push(("JPEG XR", Kind::JpegXr, as_tiff(b"II\xBC\x01", &blocks)));
        all.push(("Canon CR3", Kind::Raw, cr3(exif, xmp, xmp_id)));
    }
    all
}

/// IFD0 of `exif` as it stands, pointers included.
fn read_main(exif: &[u8], o: Order) -> Vec<Tag> {
    let n16 = |at: usize| {
        let v = u16::from_le_bytes(exif[at..at + 2].try_into().unwrap());
        if o.little { v } else { v.swap_bytes() }
    };
    let n32 = |at: usize| {
        let v = u32::from_le_bytes(exif[at..at + 4].try_into().unwrap());
        if o.little { v } else { v.swap_bytes() }
    };
    let at = n32(4) as usize;
    let entry = |i: usize| {
        let e = at + 2 + 12 * i;
        let (tag, typ, count) = (n16(e), n16(e + 2), n32(e + 4));
        let size = [0, 1, 1, 2, 4, 8, 1, 1, 2, 4, 8, 4, 8][typ as usize] * count as usize;
        let from = if size <= 4 { e + 8 } else { n32(e + 8) as usize };
        (tag, typ, count, exif[from..from + size].to_vec())
    };
    (0..n16(at) as usize).map(entry).collect()
}

/// A CR3's boxes with the block's directories as Canon keeps them: each a TIFF
/// structure of its own.
fn cr3(exif: &[u8], xmp: &[u8], xmp_id: &[u8]) -> Vec<u8> {
    let o = Order { little: true };
    let tiff = |tags: &[Tag]| {
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        o.dir(&mut out, tags, 0);
        out
    };
    let all = read_with(exif, true);
    let part = |dir: &str| all.iter().filter(|(k, _)| k.0 == dir && k.1 != 0x927C).map(|(k, v)| (k.1, v.0, v.1, v.2.clone())).collect::<Vec<_>>();
    let note = tiff(&[o.short(1, &[5; 46]), o.text(6, "Canon EOS R9")]);
    let canon = [&b"\x85\xC0\xB6\x87\x82\x0F\x11\xE0\x81\x11\xF4\xCE\x46\x2B\x6A\x48"[..], &bmff(b"CNCV", b"CanonCR3"), &bmff(b"CMT1", &tiff(&part("main"))), &bmff(b"CMT2", &tiff(&part("exif"))), &bmff(b"CMT3", &note), &bmff(b"CMT4", &tiff(&part("gps")))].concat();
    [bmff(b"ftyp", b"crx \0\0\0\x01crx isom"), bmff(b"moov", &bmff(b"uuid", &canon)), bmff(b"uuid", &[xmp_id, xmp].concat()), bmff(b"mdat", &[0; 64])].concat()
}
