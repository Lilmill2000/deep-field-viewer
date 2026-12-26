//! HEIC and AVIF of any size made of a small one's tiles (P6-F20b, second half). A module by
//! itself (`#[path = "common/tiles.rs"] mod tiles;`).
#![allow(dead_code)]

use dfv_engine::isobmff::{Heif, Property};

pub fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&(8 + body.len() as u32).to_be_bytes()[..], kind, body].concat()
}

pub fn full(kind: &[u8; 4], version: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    bx(kind, &[&[version, 0, 0, flags], body].concat())
}

pub fn u16s(v: &[usize]) -> Vec<u8> {
    v.iter().flat_map(|&x| u16::try_from(x).unwrap().to_be_bytes()).collect()
}

pub fn u32s(v: &[usize]) -> Vec<u8> {
    v.iter().flat_map(|&x| (x as u32).to_be_bytes()).collect()
}

pub fn clap(w: usize, h: usize) -> Vec<u8> {
    bx(b"clap", &u32s(&[w, 1, h, 1, 0, 1, 0, 1]))
}

pub fn irot(n: u8) -> Vec<u8> {
    bx(b"irot", &[n])
}

pub fn imir(axis: u8) -> Vec<u8> {
    bx(b"imir", &[axis])
}

/// A coded tile of `avif_grid_alpha.avif`'s transparency, 136 x 128, through which
/// nothing can be seen (libaom, without loss).
pub const WHITE: [u8; 23] = [0x12, 0x00, 0x0A, 0x06, 0x18, 0x1D, 0xA1, 0xFF, 0xF2, 0xA8, 0x32, 0x0B, 0x10, 0x00, 0x00, 0x00, 0x9B, 0x5E, 0xC0, 0x13, 0xA7, 0x7F, 0xB8];

/// The tiles of the picture in `file` (or itself, if it isn't a grid), and of its
/// transparency, if that is a picture of its own: as many of them, by turns, as a
/// picture of `w` x `h` needs, which has `props` besides the colours of the first.
pub fn repeated(file: &[u8], size: (usize, usize), props: &[Vec<u8>]) -> Vec<u8> {
    veiled(file, size, props, None)
}

/// The same, each tile of its transparency being `veil`.
pub fn veiled(file: &[u8], (w, h): (usize, usize), props: &[Vec<u8>], veil: Option<&[u8]>) -> Vec<u8> {
    let from = Heif::parse(file).unwrap();
    let main = from.primary.unwrap();
    let place = |p: &Property| from.properties.iter().position(|q| std::ptr::eq(p, q)).unwrap() + 1;
    let ipco = file.windows(4).position(|w| w == b"ipco").unwrap();
    let ipco_end = ipco - 4 + u32::from_be_bytes(file[ipco - 4..ipco].try_into().unwrap()) as usize;
    let mut ipco = file[ipco + 4..ipco_end].to_vec();
    let mut n_props = from.properties.len();
    let mut new = |p: &[u8]| {
        ipco.extend_from_slice(p);
        n_props += 1;
        n_props
    };
    let mut own = vec![(new(&full(b"ispe", 0, 0, &u32s(&[w, h]))), false)];
    own.extend(props.iter().map(|p| (new(p), true)));
    let tiles_of = |id: u32| Some(from.references_from(b"dimg", id)).filter(|t| !t.is_empty()).unwrap_or(vec![id]);
    let (tw, th) = from.ispe(tiles_of(main)[0]).unwrap();
    let (cols, rows) = (w.div_ceil(tw as usize), h.div_ceil(th as usize));
    let layout = [&[0, 1, rows as u8 - 1, cols as u8 - 1][..], &u32s(&[w, h])].concat();
    let (mut items, mut iref, mut ipma, mut data): (Vec<(&[u8; 4], usize, usize)>, _, _, _) = (Vec::new(), Vec::new(), Vec::new(), layout.clone());
    let listed = |id: usize, props: &[(usize, bool)]| {
        let props: Vec<u8> = props.iter().flat_map(|&(p, needed)| u16s(&[p | usize::from(needed) << 15])).collect();
        [u16s(&[id]), vec![props.len() as u8 / 2], props].concat()
    };
    let alphas = from.references_to(b"auxl", main).into_iter().filter(|_| from.has_alpha(main));
    for (layer, top) in [main].into_iter().chain(alphas).enumerate() {
        items.push((b"grid", 0, layout.len()));
        let id = items.len();
        let mut mine = own.clone();
        for (p, needed) in from.properties_of(top) {
            if !matches!(p, Property::Ispe { .. } | Property::HvcC(_) | Property::Irot(_) | Property::Imir(_) | Property::Clap { .. }) && !needed {
                mine.push((place(p), needed));
            }
        }
        if layer > 0 {
            iref.extend(bx(b"auxl", &u16s(&[id, 1, 1])));
        }
        ipma.extend(listed(id, &mine));
        let mut coded = Vec::new();
        for t in tiles_of(top) {
            let bytes = veil.filter(|_| layer > 0).map_or_else(|| from.item_data(t).unwrap(), <[u8]>::to_vec);
            let props: Vec<(usize, bool)> = from.properties_of(t).into_iter().filter(|(p, _)| !matches!(p, Property::AuxC { .. })).map(|(p, needed)| (place(p), needed)).collect();
            coded.push((data.len(), bytes.len(), props, from.item(t).unwrap().kind));
            data.extend(bytes);
        }
        let first = items.len() + 1;
        // (Of very many the first few come again.)
        let n = cols * rows;
        let own = if n > 2000 { 20 } else { n };
        for i in 0..own {
            let (at, len, props, kind) = &coded[(i % cols * 5 + i / cols * 3) % coded.len()];
            items.push((if kind == b"hvc1" { b"hvc1" } else { b"av01" }, *at, *len));
            ipma.extend(listed(items.len(), props));
        }
        let to: Vec<usize> = (0..n).map(|i| first + i % own).collect();
        iref.extend(bx(b"dimg", &[u16s(&[id, to.len()]), u16s(&to)].concat()));
    }
    let count = u16s(&[items.len()]);
    let infe = items.iter().enumerate().flat_map(|(i, item)| full(b"infe", 2, u8::from(i > 0), &[&u16s(&[i + 1, 0])[..], item.0, &[0]].concat()));
    let iinf = full(b"iinf", 0, 0, &[count.clone(), infe.collect()].concat());
    let iprp = bx(b"iprp", &[bx(b"ipco", &ipco), full(b"ipma", 0, 1, &[u32s(&[items.len()]), ipma].concat())].concat());
    let meta = |start: usize| {
        let iloc = items.iter().enumerate().flat_map(|(i, item)| [u16s(&[i + 1, 0, 1]), u32s(&[start + item.1, item.2])].concat());
        let iloc = full(b"iloc", 0, 0, &[&[0x44, 0], &count[..], &iloc.collect::<Vec<u8>>()].concat());
        let hdlr = full(b"hdlr", 0, 0, &[&[0; 4][..], b"pict", &[0; 13]].concat());
        full(b"meta", 0, 0, &[hdlr, full(b"pitm", 0, 0, &[0, 1]), iloc, iinf.clone(), full(b"iref", 0, 0, &iref), iprp.clone()].concat())
    };
    let ftyp = bx(b"ftyp", if from.item(tiles_of(main)[0]).unwrap().kind == *b"hvc1" { b"heic\0\0\0\0mif1heic" } else { b"avif\0\0\0\0mif1avif" });
    let start = ftyp.len() + meta(0).len() + 8;
    [ftyp, meta(start), bx(b"mdat", &data)].concat()
}
