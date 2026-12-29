//! DFV CHANGE (new file, P6-N3b): a macroblock's prediction and inverse transform by the
//! instructions of `simd`: `Recon::mb_plain`'s pixels. After libwebp's src/dsp/dec_sse2.c
//! (two transforms at once) and dec.c (what the predictions are).

use super::simd::{B, H};
use super::{Above, MbInfo, BPS, MB_COEFFS, U_OFF, V_OFF, YUV_SIZE, Y_OFF};

type Ws = [u8; YUV_SIZE];

#[inline(always)]
fn get4(ws: &Ws, at: usize) -> u32 {
    u32::from_le_bytes(ws[at..at + 4].try_into().unwrap())
}

#[inline(always)]
fn get8(ws: &Ws, at: usize) -> u64 {
    u64::from_le_bytes(ws[at..at + 8].try_into().unwrap())
}

#[inline(always)]
fn put4(ws: &mut Ws, at: usize, v: u32) {
    ws[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline(always)]
fn put8(ws: &mut Ws, at: usize, v: u64) {
    ws[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline(always)]
fn put16(ws: &mut Ws, at: usize, v: B) {
    B::put((&mut ws[at..at + 16]).try_into().unwrap(), v);
}

/// One pass of the transform: four results from four rows (or columns).
#[inline(always)]
fn pass([i0, i1, i2, i3]: [H; 4]) -> [H; 4] {
    let (a, b) = (H::add(i0, i2), H::sub(i0, i2));
    let c = H::sub(H::mul2(i1), H::mul1(i3));
    let d = H::add(H::mul1(i1), H::mul2(i3));
    [H::add(a, d), H::add(b, c), H::sub(b, c), H::sub(a, d)]
}

/// Two 4x4 side by side, each turned over its diagonal.
#[inline(always)]
fn turn([a, b, c, d]: [H; 4]) -> [H; 4] {
    let (x0, x1, x2, x3) = (H::lo16(a, b), H::hi16(a, b), H::lo16(c, d), H::hi16(c, d));
    let (y0, y1, y2, y3) = (H::lo32(x0, x2), H::hi32(x0, x2), H::lo32(x1, x3), H::hi32(x1, x3));
    [H::lo64(y0, y2), H::hi64(y0, y2), H::lo64(y1, y3), H::hi64(y1, y3)]
}

/// What the coefficients of two blocks add to their pixels, by rows. (They are small
/// enough for 16 bits: `MbInfo::wide`.)
#[inline(always)]
fn inverse(src: &[i16; 32]) -> [H; 4] {
    let (rows, _) = src.as_chunks::<8>();
    let [a, b, c, d] = [0, 1, 2, 3].map(|k| H::load(&rows[k]));
    let [mut i0, i1, i2, i3] = turn(pass([H::lo64(a, c), H::hi64(a, c), H::lo64(b, d), H::hi64(b, d)]));
    i0 = H::add(i0, H::splat(4));
    turn(pass([i0, i1, i2, i3]).map(H::shr3))
}

/// Two blocks side by side, by their codes.
#[inline(always)]
fn transform_two(codes: u32, src: &mut [i16; 32], ws: &mut Ws, at: usize) {
    if codes == 0 {
        return;
    }
    let rows = if codes & 0b1010 != 0 {
        let rows = inverse(src);
        src.fill(0);
        rows
    } else {
        let dc = |v: i16| u64::from(((v + 4) >> 3) as u16) * 0x0001_0001_0001_0001;
        let (a, b) = (dc(src[0]), dc(src[16]));
        (src[0], src[16]) = (0, 0);
        [H::of(a, b); 4]
    };
    for k in [0, 2] {
        let to = at + k * BPS;
        let old = B::of(get8(ws, to), get8(ws, to + BPS));
        let new = H::packu(H::add(B::up_lo(old), rows[k]), H::add(B::up_hi(old), rows[k + 1]));
        put8(ws, to, B::low(new));
        put8(ws, to + BPS, B::high(new));
    }
}

/// One block by its code.
#[inline(always)]
fn transform(code: u32, src: &mut [i16; 16], ws: &mut Ws, at: usize) {
    let (r01, r23) = match code {
        0 => return,
        1 => {
            let v = H::splat((src[0] + 4) >> 3);
            src[0] = 0;
            (v, v)
        }
        _ => {
            // (As `turn`, the second half of every number left alone.)
            let turn = |[a, b, c, d]: [H; 4]| {
                let (x, y) = (H::lo16(a, b), H::lo16(c, d));
                (H::lo32(x, y), H::hi32(x, y))
            };
            let (rows, _) = src.as_chunks::<8>();
            let (a, b) = (H::load(&rows[0]), H::load(&rows[1]));
            let (i01, i23) = turn(pass([a, H::hi64(a, a), b, H::hi64(b, b)]));
            let i0 = H::add(i01, H::splat(4));
            src.fill(0);
            turn(pass([i0, H::hi64(i01, i01), i23, H::hi64(i23, i23)]).map(H::shr3))
        }
    };
    let row = |k: usize| u64::from(get4(ws, at + k * BPS));
    let old = B::of(row(0) | row(1) << 32, row(2) | row(3) << 32);
    let new = H::packu(H::add(B::up_lo(old), r01), H::add(B::up_hi(old), r23));
    let (lo, hi) = (B::low(new), B::high(new));
    put4(ws, at, lo as u32);
    put4(ws, at + BPS, (lo >> 32) as u32);
    put4(ws, at + 2 * BPS, hi as u32);
    put4(ws, at + 3 * BPS, (hi >> 32) as u32);
}

/// `predict4`. All but two of the ways are means of two or three neighbours along the edge,
/// from the lowest pixel on the left, over the corner, to the last one above on the right.
#[inline(always)]
fn predict4(ws: &mut Ws, at: usize, mode: u8) {
    let left = |j: usize| u32::from(ws[at + j * BPS - 1]);
    let (above, corner) = (get8(ws, at - BPS), u32::from(ws[at - BPS - 1]));
    let rows: [u32; 4] = match mode {
        0 => {
            let a = above as u32;
            let sum = (a & 0xff) + (a >> 8 & 0xff) + (a >> 16 & 0xff) + (a >> 24) + left(0) + left(1) + left(2) + left(3);
            [((sum + 4) >> 3) * 0x0101_0101; 4]
        }
        1 => {
            let top = B::up_lo(B::of(u64::from(above as u32) * 0x1_0000_0001, 0));
            let [a, b, c, d] = [0, 1, 2, 3].map(|j| u64::from((left(j).wrapping_sub(corner)) as u16));
            let by = |a: u64, b: u64| H::of(a * 0x0001_0001_0001_0001, b * 0x0001_0001_0001_0001);
            let v = H::packu(H::add(top, by(a, b)), H::add(top, by(c, d)));
            let (lo, hi) = (B::low(v), B::high(v));
            [lo as u32, (lo >> 32) as u32, hi as u32, (hi >> 32) as u32]
        }
        _ => {
            // 0 L, 1 L, 2 K, 3 J, 4 I, 5 the corner, 6 to 13 those above, 14 the last again.
            let l = left(3) * 0x0101 | left(2) << 16 | left(1) << 24;
            let beside = u64::from(l) | u64::from(left(0) | corner << 8) << 32;
            let e = [beside | above << 48, above >> 16 | (above >> 56) << 48];
            let e0 = B::of(e[0], e[1]);
            let e1 = B::of(e[0] >> 8 | e[1] << 56, e[1] >> 8);
            let e2 = B::of(e[0] >> 16 | e[1] << 48, e[1] >> 16);
            // k and k + 1; k, k + 1 twice and k + 2.
            let two = B::avg(e0, e1);
            let odd = B::and(B::xor(e0, e2), B::splat(1));
            let three = B::avg(B::sub(B::avg(e0, e2), odd), e1);
            // Four of them from the `n`th on.
            let from = |v: B, n: u32| (B::low(v) >> (8 * n) | B::high(v) << (64 - 8 * n)) as u32;
            match mode {
                2 => [from(three, 5); 4],
                3 => {
                    let v = B::low(three);
                    [3, 2, 1, 0].map(|k: u32| (v >> (8 * k) & 0xff) as u32 * 0x0101_0101)
                }
                4 => {
                    let v = from(three, 6);
                    let w = B::high(three);
                    [v, v >> 8 | (w >> 16 & 0xff) as u32 * 0x0100_0000, (w & 0xffff_ffff) as u32, (w >> 8) as u32]
                }
                5 => {
                    let v = B::low(three);
                    [(v >> 32) as u32, (v >> 24) as u32, (v >> 16) as u32, (v >> 8) as u32]
                }
                6 => {
                    let (a, b) = (from(two, 5), B::low(three));
                    let c = (b >> 32) as u32;
                    [a, c, a << 8 | (b >> 24 & 0xff) as u32, c << 8 | (b >> 16 & 0xff) as u32]
                }
                7 => {
                    let (a, b) = (from(two, 6), from(three, 6));
                    let w = B::high(three);
                    [a, b, a >> 8 | (w >> 16 & 0xff) as u32 * 0x0100_0000, b >> 8 | (w >> 24 & 0xff) as u32 * 0x0100_0000]
                }
                8 => {
                    let v = B::lo8(two, three);
                    let (lo, hi) = (B::low(v), B::high(v));
                    let t = B::low(three);
                    [(hi & 0xffff) as u32 | (t >> 40 & 0xffff) as u32 * 0x1_0000, (lo >> 48) as u32 | (hi << 16) as u32, (lo >> 32) as u32, (lo >> 16) as u32]
                }
                _ => {
                    // By turns from the top left down: IJ, IJK, JK, JKL, KL, KLL, L.
                    let (a, b) = (B::low(two), B::low(three));
                    let k = |v: u64, n: u32| (v >> (8 * n) & 0xff) as u32;
                    let (x, y, z) = (k(a, 3) | k(b, 2) << 8, k(a, 2) | k(b, 1) << 8, k(a, 1) | k(b, 0) << 8);
                    let l = left(3) * 0x0101;
                    [x | y << 16, y | z << 16, z | l << 16, l | l << 16]
                }
            }
        }
    };
    for (j, v) in rows.into_iter().enumerate() {
        put4(ws, at + j * BPS, v);
    }
}

/// `true_motion` of 16 or 8 (then the second half is written as well: `put` 8).
#[inline(always)]
fn true_motion<const N: usize>(ws: &mut Ws, at: usize) {
    let above = if N == 16 { B::load(ws[at - BPS..at - BPS + 16].try_into().unwrap()) } else { B::of(get8(ws, at - BPS), 0) };
    let corner = i16::from(ws[at - BPS - 1]);
    let (lo, hi) = (B::up_lo(above), B::up_hi(above));
    for j in 0..N {
        let by = H::splat(i16::from(ws[at + j * BPS - 1]) - corner);
        if N == 16 {
            put16(ws, at + j * BPS, H::packu(H::add(lo, by), H::add(hi, by)));
        } else {
            let v = H::add(lo, by);
            put8(ws, at + j * BPS, B::low(H::packu(v, v)));
        }
    }
}

/// `predict_block`.
#[inline(always)]
fn predict<const N: usize>(ws: &mut Ws, at: usize, mode: u8, mb_x: usize, mb_y: usize) {
    if mode == 1 {
        true_motion::<N>(ws, at);
    } else {
        super::predict_block(ws, at, N, mode, mb_x, mb_y);
    }
}

/// `Recon::mb`, when the left samples are in place.
#[inline(always)]
pub(super) fn mb(ws: &mut Ws, mb_w: usize, mb_x: usize, mb_y: usize, info: &MbInfo, coeffs: &mut [i16; MB_COEFFS], above: Option<&Above>) {
    let mut bits = info.nz_y;
    if info.is_i4x4 {
        let tr = Y_OFF - BPS + 16;
        if let Some(a) = above {
            put4(ws, tr, if mb_x + 1 >= mb_w { u32::from(a.y[15]) * 0x0101_0101 } else { u32::from_le_bytes(a.y[16..20].try_into().unwrap()) });
        }
        let v = get4(ws, tr);
        for r in [4, 8, 12] {
            put4(ws, tr + r * BPS, v);
        }
        let (blocks, _) = coeffs.as_chunks_mut::<16>();
        for (n, (src, &mode)) in blocks.iter_mut().zip(&info.modes).enumerate() {
            let at = Y_OFF + (n & 3) * 4 + (n >> 2) * 4 * BPS;
            predict4(ws, at, mode);
            transform(bits >> 30, src, ws, at);
            bits <<= 2;
        }
    } else {
        predict::<16>(ws, Y_OFF, info.modes[0], mb_x, mb_y);
        if bits != 0 {
            let (pairs, _) = coeffs[..256].as_chunks_mut::<32>();
            for (n, src) in pairs.iter_mut().enumerate() {
                transform_two(bits >> 28, src, ws, Y_OFF + (n & 1) * 8 + (n >> 1) * 4 * BPS);
                bits <<= 4;
            }
        }
    }
    let (pairs, _) = coeffs[256..].as_chunks_mut::<32>();
    for (k, off) in [(0, U_OFF), (1, V_OFF)] {
        predict::<8>(ws, off, info.uv_mode, mb_x, mb_y);
        let codes = info.nz_uv >> (8 * k);
        transform_two(codes >> 4 & 15, &mut pairs[2 * k], ws, off);
        transform_two(codes & 15, &mut pairs[2 * k + 1], ws, off + 4 * BPS);
    }
}
