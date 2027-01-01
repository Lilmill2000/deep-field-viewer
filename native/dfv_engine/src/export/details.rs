//! A picture's EXIF, XMP and IPTC on their way into the new file (PHASE6_DESIGN
//! 6.4). `Details::of` is called once for each save, whichever road the pixels
//! take, before the first of them is written: it reads the blocks from the
//! source's file, has `meta` correct them for the new picture, and makes of them
//! what the format's file has. The writers put that in its place.
//!
//! A block that can't be read, or doesn't fit the format, is left out, and
//! `Saved::lost` says so. One thing makes a save fail: the drive that goes away while
//! they are read (P6-S6). The picture's own file may be the one that is written over.

use super::{extra, Lost, Refusal, Request, Steps, Why};
use crate::colour::profile_is_srgb;
use crate::how;
use crate::mapped::is_lost;
use crate::meta::{exif, iptc, wrap, xmp, Blocks, Meta, MAX_BLOCK};
use crate::sane_ppi;
use crate::store::Store;

/// What goes into the new file.
#[derive(Default)]
pub(super) struct Details {
    /// For a writer that wraps them itself: TIFF's, in whose file they are entries
    /// of its directory, and those of `extra`'s table (`Page::meta`).
    pub meta: Meta,
    /// For the others, as `meta::wrap` makes them: a JPEG's segments, with the
    /// resolution among them; a PNG's chunks; a JPEG XL's boxes. Empty: the file is
    /// as if there were no such thing.
    pub bytes: Vec<u8>,
    /// The new file's resolution: that asked for; the source's own, which some kinds
    /// say in EXIF alone; else 96.
    pub ppi: f64,
}

/// The blocks that a file of format `key` has a place for.
pub fn places(key: &str) -> Blocks {
    let (exif, xmp, iptc) = match key {
        "jpeg" | "png" | "tiff" | "jp2" | "jxr" | "psd" => (true, true, true),
        "webp" | "avif" | "heic" | "jxl" => (true, true, false),
        "gif" => (false, true, false),
        _ => (false, false, false),
    };
    Blocks { exif, xmp, iptc }
}

impl Details {
    /// Those of `store`'s picture for the save that `s` describes. What of them the
    /// new file won't have is added to `lost`, unless it was to be removed.
    pub fn of(store: &Store, req: &Request, s: &Steps, lost: &mut Vec<Lost>) -> Result<Details, Refusal> {
        let h = store.header();
        let none = Details { ppi: s.ppi, ..Details::default() };
        if req.remove.all {
            return Ok(none);
        }
        let read = how::planning(h.asked, || Meta::of_file_told(h.kind, &h.file, h.asked.page));
        let unread = read.is_err();
        let (source, long) = match read {
            Err(e) if is_lost(&e) && !store.changed() => return Err(Refusal::Load(e)),
            read => read.unwrap_or_default(),
        };
        let found = source.blocks();
        let any = found.any() || long.any();
        // (Asked once they are read: it may have been written to meanwhile.)
        if store.changed() || unread || !any && !h.file.exists() {
            lost.push(Lost::Source);
            return Ok(none);
        }
        if !any {
            return Ok(none);
        }
        // (The readers of WebP, AVIF, JPEG XL, HEIC and RAW give none, and showing a picture needs none.)
        let known = h.ppi.and_then(sane_ppi).or_else(|| exif::resolution(source.exif.as_deref()?));
        let ppi = req.ppi.or(known).unwrap_or(s.ppi);
        let mut tell = |blocks: Blocks, why| {
            if blocks.any() {
                lost.push(Lost::Details(blocks, why, req.fmt.name()));
            }
        };
        let mut meta = source.for_saving(s.out_w, s.out_h, req.remove);
        let gone = found.without(meta.blocks());
        let bad = |gone: bool, block: &Option<Vec<u8>>, sound: fn(&[u8]) -> bool| gone && !block.as_deref().is_some_and(sound);
        let damaged = Blocks {
            exif: bad(gone.exif, &source.exif, exif::is_sound),
            xmp: bad(gone.xmp, &source.xmp, xmp::is_sound),
            iptc: bad(gone.iptc, &source.iptc, iptc::is_sound),
        };
        tell(damaged, Why::Damaged);
        drop(source);
        // (A block that any program writes for any picture isn't worth a place: so a
        // file that was saved here before is saved again as ever.)
        meta.exif = meta.exif.filter(|b| !exif::is_plain(b));
        if !s.whole(h) {
            meta.exif = meta.exif.and_then(exif::off_the_ground);
        }

        let places = places(req.fmt.key);
        let mut homeless = meta.blocks().with(long).without(places);
        let long = long.without(homeless);
        // (A program that writes IPTC today writes the same into XMP.)
        homeless.iptc &= !(places.xmp && meta.xmp.is_some());
        tell(homeless, Why::NoPlace);
        meta.exif = meta.exif.filter(|_| places.exif);
        meta.xmp = meta.xmp.filter(|_| places.xmp);
        meta.iptc = meta.iptc.filter(|_| places.iptc);

        // What only this save knows. The samples are sRGB, or taken and said to be it,
        // unless the file has another profile: then that says what they are. (Of a source's
        // own floats without a profile nothing is known but what EXIF says.) A format without
        // a resolution of its own says in EXIF the one that is known.
        let srgb = s.embed.map_or(!s.untold, |icc| profile_is_srgb(icc).unwrap_or(false));
        let own = extra::of(req.fmt.key).is_some_and(|row| row.keeps.ppi);
        let says = if own || req.ppi.is_some() || known.is_some() { ppi } else { 0.0 };
        if req.fmt.key != "jpeg" {
            meta.exif = meta.exif.and_then(|b| exif::for_writer(Some(&b), says, srgb));
        }
        let (meta, (bytes, crowded)) = match req.fmt.key {
            "jpeg" => (Meta::NONE, jpeg(meta, says, srgb)),
            "png" => (Meta::NONE, gathered(meta, wrap::png)),
            "jxl" => (Meta::NONE, gathered(meta, wrap::jxl)),
            _ => (meta, Default::default()),
        };
        tell(crowded.with(long), Why::NoRoom);
        Ok(Details { meta, bytes, ppi })
    }
}

/// The blocks as `wrap` makes them, one after the other, and those for which
/// there was no room or no memory. Each goes when it has been put in.
fn gathered(meta: Meta, wrap: fn(&Meta) -> Vec<u8>) -> (Vec<u8>, Blocks) {
    let mut out = Vec::new();
    let mut left_out = |one: Meta| {
        let wrapped = wrap(&one);
        let fits = !wrapped.is_empty() && out.len() + wrapped.len() <= MAX_BLOCK && out.try_reserve_exact(wrapped.len()).is_ok();
        if fits {
            out.extend_from_slice(&wrapped);
        }
        one.blocks().any() && !fits
    };
    let exif = left_out(Meta { exif: meta.exif, ..Meta::NONE });
    let xmp = left_out(Meta { xmp: meta.xmp, ..Meta::NONE });
    let iptc = left_out(Meta { iptc: meta.iptc, ..Meta::NONE });
    (out, Blocks { exif, xmp, iptc })
}

/// `gathered` for a JPEG, where EXIF has a size it can't pass.
fn jpeg(mut meta: Meta, ppi: f64, srgb: bool) -> (Vec<u8>, Blocks) {
    if !meta.blocks().any() {
        return Default::default();
    }
    let mut cut = false;
    let all = exif::for_writer(meta.exif.take().as_deref(), ppi, srgb);
    meta.exif = all.as_deref().and_then(|b| exif::within(b, wrap::JPEG_EXIF));
    if let Some(all) = all.filter(|b| b.len() > wrap::JPEG_EXIF) {
        cut = meta.exif.as_deref().is_none_or(|fits| exif::values(fits) < exif::values(&all));
        // (The resolution goes in whatever happens.)
        meta.exif = meta.exif.or_else(|| exif::for_writer(None, ppi, srgb));
    }
    let (out, crowded) = gathered(meta, wrap::jpeg);
    (out, Blocks { exif: cut || crowded.exif, ..crowded })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_says_who_keeps_any() {
        for row in &extra::TABLE {
            assert_eq!(row.keeps.meta, places(row.key).any(), "{}", row.key);
        }
    }
}
