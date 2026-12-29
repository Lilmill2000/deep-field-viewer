//! DFV CHANGE (new file, P6-N3b): the loop filter by the instructions of `simd`, on the
//! macroblock as `Recon` holds it, and the filtered pixels to where the caller keeps its rows:
//! `filter_mb`'s pixels, without its window. The arithmetic on 16 positions of an edge at once
//! is after libwebp's src/dsp/dec_sse2.c.
//!
//! The macroblock is turned over its diagonal once for its four upright edges and once back;
//! libwebp does that for each of them.

#![allow(unsafe_code)]

use super::simd::{B, H};
use super::{Filter, MbInfo, Pixels, BPS, U_OFF, V_OFF, YUV_SIZE, Y_OFF};

/// Which positions along an edge are filtered: `NeedsFilter2_C`.
#[inline(always)]
fn needs([p3, p2, p1, p0]: [B; 4], [q0, q1, q2, q3]: [B; 4], thresh: B, ithresh: B) -> B {
    let within = [(p2, p1), (p1, p0), (q3, q2), (q2, q1), (q1, q0)].into_iter().fold(B::apart(p3, p2), |m, (a, b)| B::max(m, B::apart(a, b)));
    B::and(B::le(within, ithresh), needs_simple(p1, p0, q0, q1, thresh))
}

/// `NeedsFilter_C`: 4 * |p0 - q0| + |p1 - q1| <= 2 * thresh + 1, halved.
#[inline(always)]
fn needs_simple(p1: B, p0: B, q0: B, q1: B, thresh: B) -> B {
    let a = B::apart(p0, q0);
    B::le(B::plus(B::plus(a, a), B::half(B::apart(p1, q1))), thresh)
}

/// `Hev`
#[inline(always)]
fn uneven(p1: B, p0: B, q0: B, q1: B, thresh: B) -> B {
    B::gt(B::max(B::apart(p1, p0), B::apart(q1, q0)), thresh)
}

/// Pixels to signed bytes, and back.
#[inline(always)]
fn sign(a: B) -> B {
    B::xor(a, B::splat(0x80))
}

/// 3 * (q0 - p0) + `more`, of signed bytes.
#[inline(always)]
fn slope(p0: B, q0: B, more: B) -> B {
    let d = B::subs(q0, p0);
    B::adds(B::adds(B::adds(more, d), d), d)
}

/// `DoFilter2_C`'s new p0 and q0, and what went from q0.
#[inline(always)]
fn two(p0: B, q0: B, a: B) -> (B, B, B) {
    let a1 = B::eighth(B::adds(a, B::splat(4)));
    let a2 = B::eighth(B::adds(a, B::splat(3)));
    (B::adds(p0, a2), B::subs(q0, a1), a1)
}

/// `SimpleVFilter16_C`, `SimpleHFilter16_C`: the new p0 and q0.
#[inline(always)]
fn simple(p1: B, p0: B, q0: B, q1: B, thresh: B) -> (B, B) {
    let mask = needs_simple(p1, p0, q0, q1, thresh);
    let (sp, sq) = (sign(p0), sign(q0));
    let a = B::and(slope(sp, sq, B::subs(sign(p1), sign(q1))), mask);
    let (np, nq, _) = two(sp, sq, a);
    (sign(np), sign(nq))
}

/// `FilterLoop26_C`: the edge between two macroblocks.
#[inline(always)]
fn outer(p: &mut [B; 4], q: &mut [B; 4], thresh: B, ithresh: B, hev: B) {
    let mask = needs(*p, *q, thresh, ithresh);
    let hev = uneven(p[2], p[3], q[0], q[1], hev);
    let ([_, p2, p1, p0], [q0, q1, q2, _]) = (p.map(sign), q.map(sign));
    let a = B::and(slope(p0, q0, B::subs(p1, q1)), mask);
    let (p0, q0, _) = two(p0, q0, B::and(a, hev));
    // DoFilter6_C.
    let a = B::without(a, hev);
    let (lo, hi) = (H::nine(B::wide_lo(a)), H::nine(B::wide_hi(a)));
    let c = H::splat(63);
    let (lo1, hi1) = (H::add(lo, c), H::add(hi, c));
    let (lo2, hi2) = (H::add(lo1, lo), H::add(hi1, hi));
    let (lo3, hi3) = (H::add(lo2, lo), H::add(hi2, hi));
    let a3 = H::pack(H::shr7(lo1), H::shr7(hi1));
    let a2 = H::pack(H::shr7(lo2), H::shr7(hi2));
    let a1 = H::pack(H::shr7(lo3), H::shr7(hi3));
    (p[1], p[2], p[3]) = (sign(B::adds(p2, a3)), sign(B::adds(p1, a2)), sign(B::adds(p0, a1)));
    (q[0], q[1], q[2]) = (sign(B::subs(q0, a1)), sign(B::subs(q1, a2)), sign(B::subs(q2, a3)));
}

/// `FilterLoop24_C`: an edge inside, before `at`.
#[inline(always)]
fn inner(v: &mut [B; 16], at: usize, thresh: B, ithresh: B, hev: B) {
    let (p, q) = (&v[at - 4..at], &v[at..at + 4]);
    let (p, q): ([B; 4], [B; 4]) = (p.try_into().unwrap(), q.try_into().unwrap());
    let mask = needs(p, q, thresh, ithresh);
    let hev = uneven(p[2], p[3], q[0], q[1], hev);
    let (p1, p0, q0, q1) = (sign(p[2]), sign(p[3]), sign(q[0]), sign(q[1]));
    // DoFilter2_C where it is uneven, DoFilter4_C elsewhere.
    let a = B::and(slope(p0, q0, B::and(B::subs(p1, q1), hev)), mask);
    let (p0, q0, a1) = two(p0, q0, a);
    // (a1 + 1) >> 1, of -16 to 15.
    let a3 = B::sub(B::half(B::sub(a1, B::splat(0x7f))), B::splat(0x40));
    let a3 = B::without(a3, hev);
    (v[at - 2], v[at - 1]) = (sign(B::adds(p1, a3)), sign(p0));
    (v[at], v[at + 1]) = (sign(q0), sign(B::subs(q1, a3)));
}

/// 16 rows of 16 to 16 columns, or back.
#[inline(always)]
fn turn16(mut v: [B; 16]) -> [B; 16] {
    for _ in 0..4 {
        let mut to = v;
        for k in 0..8 {
            (to[2 * k], to[2 * k + 1]) = (B::lo8(v[k], v[k + 8]), B::hi8(v[k], v[k + 8]));
        }
        v = to;
    }
    v
}

/// Two 8 x 8 side by side, each turned over its diagonal.
#[inline(always)]
fn turn8(v: &[B; 8]) -> [B; 8] {
    let half = |x: B, y: B, z: B, w: B| {
        let (p, q, r, s) = (B::lo16(x, y), B::hi16(x, y), B::lo16(z, w), B::hi16(z, w));
        [B::lo32(p, r), B::hi32(p, r), B::lo32(q, s), B::hi32(q, s)]
    };
    let (u, w) = (
        half(B::lo8(v[0], v[1]), B::lo8(v[2], v[3]), B::lo8(v[4], v[5]), B::lo8(v[6], v[7])),
        half(B::hi8(v[0], v[1]), B::hi8(v[2], v[3]), B::hi8(v[4], v[5]), B::hi8(v[6], v[7])),
    );
    [
        B::lo64(u[0], w[0]),
        B::hi64(u[0], w[0]),
        B::lo64(u[1], w[1]),
        B::hi64(u[1], w[1]),
        B::lo64(u[2], w[2]),
        B::hi64(u[2], w[2]),
        B::lo64(u[3], w[3]),
        B::hi64(u[3], w[3]),
    ]
}

/// The 4 columns before `at`, 16 rows of them, as columns.
///
/// # Safety
/// They are there, for `at(row)`, and nobody writes them.
#[inline(always)]
unsafe fn columns(at: impl Fn(usize) -> *mut u8) -> [B; 4] {
    let four = |r: usize| u64::from(unsafe { at(r).sub(4).cast::<u32>().read_unaligned() });
    let x = [0, 4, 8, 12].map(|r| B::of(four(r) | four(r + 1) << 32, four(r + 2) | four(r + 3) << 32));
    let (a, b, c, d) = (B::lo8(x[0], x[2]), B::hi8(x[0], x[2]), B::lo8(x[1], x[3]), B::hi8(x[1], x[3]));
    let (a, b, c, d) = (B::lo8(a, c), B::hi8(a, c), B::lo8(b, d), B::hi8(b, d));
    let (a, b, c, d) = (B::lo8(a, c), B::hi8(a, c), B::lo8(b, d), B::hi8(b, d));
    [B::lo8(a, c), B::hi8(a, c), B::lo8(b, d), B::hi8(b, d)]
}

/// `columns`, back to where they were.
///
/// # Safety
/// As `columns`, and nobody reads them either.
#[inline(always)]
unsafe fn put_columns(at: impl Fn(usize) -> *mut u8, v: [B; 4]) {
    let (a, b, c, d) = (B::lo8(v[0], v[1]), B::hi8(v[0], v[1]), B::lo8(v[2], v[3]), B::hi8(v[2], v[3]));
    for (k, x) in [B::lo16(a, c), B::hi16(a, c), B::lo16(b, d), B::hi16(b, d)].into_iter().enumerate() {
        for (j, v) in [B::low(x) as u32, (B::low(x) >> 32) as u32, B::high(x) as u32, (B::high(x) >> 32) as u32].into_iter().enumerate() {
            unsafe { at(4 * k + j).sub(4).cast::<u32>().write_unaligned(v) };
        }
    }
}

/// `Recon::finish`: `filter_mb` on the macroblock in `ws`, put to `to`. `above`: the same of the one above it.
///
/// # Safety
/// `Recon::finish`'s.
#[inline(always)]
pub(super) unsafe fn finish(ws: &[u8; YUV_SIZE], info: &MbInfo, filter: Filter, mb_x: usize, mb_y: usize, to: Pixels, above: Pixels) {
    let mut rows = [B::splat(0); 16];
    for (j, r) in rows.iter_mut().enumerate() {
        *r = B::load(ws[Y_OFF + j * BPS..Y_OFF + j * BPS + 16].try_into().unwrap());
    }
    let mut uv = [B::splat(0); 8];
    for (j, r) in uv.iter_mut().enumerate() {
        let get = |at: usize| u64::from_le_bytes(ws[at + j * BPS..at + j * BPS + 8].try_into().unwrap());
        *r = B::of(get(U_OFF), get(V_OFF));
    }
    // SAFETY (all below): inside of what the caller gives.
    let y_at = |j: usize| unsafe { to.y.add(j * to.y_stride) };
    let uv_at = |j: usize| unsafe { if j < 8 { to.u.add(j * to.uv_stride) } else { to.v.add((j - 8) * to.uv_stride) } };
    if info.f_limit > 0 && filter != Filter::None {
        let (thresh, more) = (B::splat(info.f_limit), B::splat(info.f_limit + 4));
        let (it, hev) = (B::splat(info.f_ilevel), B::splat(info.hev_thresh));
        let above_y = |k: usize| unsafe { above.y.add((12 + k) * above.y_stride).cast::<[u8; 16]>() };
        if filter == Filter::Simple {
            if mb_x > 0 || info.f_inner {
                let mut c = turn16(rows);
                if mb_x > 0 {
                    let mut l = unsafe { columns(y_at) };
                    (l[3], c[0]) = simple(l[2], l[3], c[0], c[1], more);
                    unsafe { put_columns(y_at, l) };
                }
                if info.f_inner {
                    for at in [4, 8, 12] {
                        simple_inside(&mut c, at, thresh);
                    }
                }
                rows = turn16(c);
            }
            if mb_y > 0 {
                let (p1, p0) = unsafe { (B::load(&*above_y(2)), B::load(&*above_y(3))) };
                let (p0, q0) = simple(p1, p0, rows[0], rows[1], more);
                rows[0] = q0;
                unsafe { B::put(&mut *above_y(3), p0) };
            }
            if info.f_inner {
                for at in [4, 8, 12] {
                    simple_inside(&mut rows, at, thresh);
                }
            }
        } else {
            if mb_x > 0 || info.f_inner {
                let (mut c, mut d) = (turn16(rows), turn8(&uv));
                if mb_x > 0 {
                    let mut l = unsafe { columns(y_at) };
                    outer(&mut l, c.first_chunk_mut().unwrap(), more, it, hev);
                    unsafe { put_columns(y_at, l) };
                    let mut l = unsafe { columns(uv_at) };
                    outer(&mut l, d.first_chunk_mut().unwrap(), more, it, hev);
                    unsafe { put_columns(uv_at, l) };
                }
                if info.f_inner {
                    for at in [4, 8, 12] {
                        inner(&mut c, at, thresh, it, hev);
                    }
                    inside_uv(&mut d, thresh, it, hev);
                }
                (rows, uv) = (turn16(c), turn8(&d));
            }
            if mb_y > 0 {
                let mut p = [0, 1, 2, 3].map(|k| unsafe { B::load(&*above_y(k)) });
                outer(&mut p, rows.first_chunk_mut().unwrap(), more, it, hev);
                (1..4).for_each(|k| unsafe { B::put(&mut *above_y(k), p[k]) });
                let at = |p: *mut u8, k: usize| unsafe { p.add((4 + k) * above.uv_stride).cast::<u64>() };
                let mut p = [0, 1, 2, 3].map(|k| unsafe { B::of(at(above.u, k).read_unaligned(), at(above.v, k).read_unaligned()) });
                outer(&mut p, uv.first_chunk_mut().unwrap(), more, it, hev);
                for k in 1..4 {
                    unsafe { at(above.u, k).write_unaligned(B::low(p[k])) };
                    unsafe { at(above.v, k).write_unaligned(B::high(p[k])) };
                }
            }
            if info.f_inner {
                for at in [4, 8, 12] {
                    inner(&mut rows, at, thresh, it, hev);
                }
                inside_uv(&mut uv, thresh, it, hev);
            }
        }
    }
    for (j, r) in rows.into_iter().enumerate() {
        B::put(unsafe { &mut *y_at(j).cast() }, r);
    }
    for (j, r) in uv.into_iter().enumerate() {
        unsafe { uv_at(j).cast::<u64>().write_unaligned(B::low(r)) };
        unsafe { uv_at(j + 8).cast::<u64>().write_unaligned(B::high(r)) };
    }
}

#[inline(always)]
fn simple_inside(v: &mut [B; 16], at: usize, thresh: B) {
    (v[at - 1], v[at]) = simple(v[at - 2], v[at - 1], v[at], v[at + 1], thresh);
}

/// The edge in the middle of U and V.
#[inline(always)]
fn inside_uv(v: &mut [B; 8], thresh: B, it: B, hev: B) {
    let mut w = [B::splat(0); 16];
    w[..8].copy_from_slice(v);
    inner(&mut w, 4, thresh, it, hev);
    v.copy_from_slice(&w[..8]);
}
