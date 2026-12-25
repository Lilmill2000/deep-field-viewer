//! The common colour conversions with SSSE3: unfiltered samples to 8-bit RGB,
//! what is transparent laid over the page colour. Each routine converts as
//! many pixels as it can a vector at a time and returns how many it did;
//! rows.rs finishes the row (and does everything at the plain CPU level) with
//! ordinary code that gives the same bytes. Of pixels with opacity they also
//! say whether all of it was whole.
#![cfg(target_arch = "x86_64")]

use std::arch::x86_64::*;

/// (c * a + p * (255 - a)) / 255, rounded, in eight 16-bit lanes: the colour
/// `c` at opacity `a` over the page `p`, all 0..255. The sum is at most
/// 255 * 255 + 127, so nothing leaves its lane.
#[inline(always)]
unsafe fn over(c: __m128i, a: __m128i, p: __m128i) -> __m128i {
    let rest = _mm_sub_epi16(_mm_set1_epi16(255), a);
    let v = _mm_add_epi16(_mm_add_epi16(_mm_mullo_epi16(c, a), _mm_mullo_epi16(p, rest)), _mm_set1_epi16(127));
    _mm_srli_epi16(_mm_add_epi16(_mm_add_epi16(v, _mm_set1_epi16(1)), _mm_srli_epi16(v, 8)), 8)
}

/// Lanes r g b a r g b a -> each colour over the page at its pixel's alpha.
#[inline(always)]
unsafe fn flatten(px: __m128i, page: __m128i) -> __m128i {
    let a = _mm_shufflehi_epi16(_mm_shufflelo_epi16(px, 0xff), 0xff);
    over(px, a, page)
}

/// The page colour in lanes r g b 0 r g b 0.
#[inline(always)]
unsafe fn page_lanes(page: [u8; 3]) -> __m128i {
    let (r, g, b) = (page[0] as i16, page[1] as i16, page[2] as i16);
    _mm_setr_epi16(r, g, b, 0, r, g, b, 0)
}

/// 8-bit RGBA over the page. 4 pixels a step; opaque stretches are only shuffled.
///
/// # Safety
/// `src` holds `w * 4` bytes and `dst` `w * 3`; the CPU has SSSE3.
#[target_feature(enable = "ssse3")]
pub unsafe fn rgba8(src: *const u8, w: usize, dst: *mut u8, page: [u8; 3]) -> (usize, bool) {
    let zero = _mm_setzero_si128();
    let mut whole = true;
    let page = page_lanes(page);
    let drop_a = _mm_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1);
    let mut x = 0;
    // 16 bytes are written for 12 wanted
    while x + 6 <= w {
        let v = _mm_loadu_si128(src.add(x * 4) as *const __m128i);
        let opaque = _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_set1_epi8(-1))) & 0x8888 == 0x8888;
        let v = if opaque {
            v
        } else {
            let lo = flatten(_mm_unpacklo_epi8(v, zero), page);
            let hi = flatten(_mm_unpackhi_epi8(v, zero), page);
            whole = false;
            _mm_packus_epi16(lo, hi)
        };
        _mm_storeu_si128(dst.add(x * 3) as *mut __m128i, _mm_shuffle_epi8(v, drop_a));
        x += 4;
    }
    (x, whole)
}

/// 16-bit RGBA: the high bytes, over the page. 2 pixels a step.
///
/// # Safety
/// `src` holds `w * 8` bytes and `dst` `w * 3`; the CPU has SSSE3.
#[target_feature(enable = "ssse3")]
pub unsafe fn rgba16(src: *const u8, w: usize, dst: *mut u8, page: [u8; 3]) -> (usize, bool) {
    let mut all = _mm_set1_epi8(-1);
    let page = page_lanes(page);
    let high = _mm_setr_epi8(0, -1, 2, -1, 4, -1, 6, -1, 8, -1, 10, -1, 12, -1, 14, -1);
    let drop_a = _mm_setr_epi8(0, 2, 4, 8, 10, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let mut x = 0;
    // 8 bytes are written for 6 wanted
    while x + 3 <= w {
        let v = _mm_shuffle_epi8(_mm_loadu_si128(src.add(x * 8) as *const __m128i), high);
        all = _mm_and_si128(all, v);
        let v = flatten(v, page);
        _mm_storel_epi64(dst.add(x * 3) as *mut __m128i, _mm_shuffle_epi8(v, drop_a));
        x += 2;
    }
    (x, _mm_movemask_epi8(_mm_cmpeq_epi8(all, _mm_set1_epi8(-1))) & 0x4040 == 0x4040)
}

/// 16-bit RGB: the high bytes. 2 pixels a step.
///
/// # Safety
/// `src` holds `w * 6` bytes and `dst` `w * 3`; the CPU has SSSE3.
#[target_feature(enable = "ssse3")]
pub unsafe fn rgb16(src: *const u8, w: usize, dst: *mut u8) -> usize {
    let high = _mm_setr_epi8(0, 2, 4, 6, 8, 10, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let mut x = 0;
    // 16 bytes are read for 12 used, 8 written for 6 wanted
    while x + 3 <= w {
        let v = _mm_loadu_si128(src.add(x * 6) as *const __m128i);
        _mm_storel_epi64(dst.add(x * 3) as *mut __m128i, _mm_shuffle_epi8(v, high));
        x += 2;
    }
    x
}

/// 8-bit grey, replicated. 5 pixels a step.
///
/// # Safety
/// `src` holds `w` bytes and `dst` `w * 3`; the CPU has SSSE3.
#[target_feature(enable = "ssse3")]
pub unsafe fn gray8(src: *const u8, w: usize, dst: *mut u8) -> usize {
    let rep = _mm_setr_epi8(0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5);
    let mut x = 0;
    while x + 8 <= w {
        let v = _mm_loadl_epi64(src.add(x) as *const __m128i);
        _mm_storeu_si128(dst.add(x * 3) as *mut __m128i, _mm_shuffle_epi8(v, rep));
        x += 5;
    }
    x
}

/// 16-bit grey: the high byte, replicated. 5 pixels a step.
///
/// # Safety
/// `src` holds `w * 2` bytes and `dst` `w * 3`; the CPU has SSSE3.
#[target_feature(enable = "ssse3")]
pub unsafe fn gray16(src: *const u8, w: usize, dst: *mut u8) -> usize {
    let rep = _mm_setr_epi8(0, 0, 0, 2, 2, 2, 4, 4, 4, 6, 6, 6, 8, 8, 8, 10);
    let mut x = 0;
    while x + 8 <= w {
        let v = _mm_loadu_si128(src.add(x * 2) as *const __m128i);
        _mm_storeu_si128(dst.add(x * 3) as *mut __m128i, _mm_shuffle_epi8(v, rep));
        x += 5;
    }
    x
}

/// 8-bit grey + alpha over a grey page of level `page`, replicated. 8 pixels a step.
///
/// # Safety
/// `src` holds `w * 2` bytes and `dst` `w * 3`; the CPU has SSSE3.
#[target_feature(enable = "ssse3")]
pub unsafe fn ga8(src: *const u8, w: usize, dst: *mut u8, page: u8) -> (usize, bool) {
    let mut all = _mm_set1_epi8(-1);
    let page = _mm_set1_epi16(page as i16);
    let rep0 = _mm_setr_epi8(0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5);
    let rep1 = _mm_setr_epi8(5, 5, 6, 6, 6, 7, 7, 7, -1, -1, -1, -1, -1, -1, -1, -1);
    let mut x = 0;
    // 32 bytes are written for 24 wanted
    while x + 11 <= w {
        let v = _mm_loadu_si128(src.add(x * 2) as *const __m128i);
        all = _mm_and_si128(all, v);
        let g = over(_mm_and_si128(v, _mm_set1_epi16(0xff)), _mm_srli_epi16(v, 8), page);
        let g = _mm_packus_epi16(g, g);
        _mm_storeu_si128(dst.add(x * 3) as *mut __m128i, _mm_shuffle_epi8(g, rep0));
        _mm_storeu_si128(dst.add(x * 3 + 16) as *mut __m128i, _mm_shuffle_epi8(g, rep1));
        x += 8;
    }
    (x, _mm_movemask_epi8(_mm_cmpeq_epi8(all, _mm_set1_epi8(-1))) & 0xAAAA == 0xAAAA)
}

/// 16-bit grey + alpha: the high bytes, over a grey page of level `page`,
/// replicated. 4 pixels a step.
///
/// # Safety
/// `src` holds `w * 4` bytes and `dst` `w * 3`; the CPU has SSSE3.
#[target_feature(enable = "ssse3")]
pub unsafe fn ga16(src: *const u8, w: usize, dst: *mut u8, page: u8) -> (usize, bool) {
    let mut all = _mm_set1_epi8(-1);
    let page = _mm_set1_epi16(page as i16);
    let grey = _mm_setr_epi8(0, -1, 4, -1, 8, -1, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let alpha = _mm_setr_epi8(2, -1, 6, -1, 10, -1, 14, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let rep = _mm_setr_epi8(0, 0, 0, 2, 2, 2, 4, 4, 4, 6, 6, 6, -1, -1, -1, -1);
    let mut x = 0;
    // 16 bytes are written for 12 wanted
    while x + 6 <= w {
        let v = _mm_loadu_si128(src.add(x * 4) as *const __m128i);
        all = _mm_and_si128(all, v);
        let g = over(_mm_shuffle_epi8(v, grey), _mm_shuffle_epi8(v, alpha), page);
        _mm_storeu_si128(dst.add(x * 3) as *mut __m128i, _mm_shuffle_epi8(g, rep));
        x += 4;
    }
    (x, _mm_movemask_epi8(_mm_cmpeq_epi8(all, _mm_set1_epi8(-1))) & 0x4444 == 0x4444)
}
