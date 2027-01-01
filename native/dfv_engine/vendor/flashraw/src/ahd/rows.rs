//! DFV CHANGE (new file, P6-R5z): the method of [`super`] a row at a time. The planes of a chunk
//! took a megabyte, which each step went over once; here a row goes through all steps as soon as
//! the rows below it that it needs are there, so that what is held is a few rows, in the core's
//! nearest cache. And it is written in vectors ([`crate::vectors`]): what the compiler made of the
//! loops took three times as long. The same operations in the same order on every sample, so the
//! same pixels.

use super::{CHUNK, HALO, Plan};
use crate::room::zeros;
use crate::vectors::Lanes;

/// More than a chunk's columns: a vector may reach past the last one.
const PAST: usize = 8;
/// Samples a held row has room for.
const ROOM: usize = CHUNK + 2 * HALO + PAST;
/// Rows held of a plane: row `i` is in place `i % HELD`.
const HELD: usize = 4;

type Row = [f32; ROOM];

/// Steps of one row to its neighbours, lightness and chroma: to the right, down, down-right, down-left.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Steps {
    l: [Row; 4],
    c: [Row; 4],
}

/// What is held of one candidate.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Candidate {
    /// Green, and the mosaic without it.
    g: [Row; HELD],
    diff: [Row; HELD],
    /// Red and blue.
    rb: [[Row; HELD]; 2],
    /// Lightness and the two of chroma.
    lab: [[Row; 2]; 3],
    steps: [Steps; 2],
    /// Homogeneity, counted downwards from 0.
    hom: [[i32; ROOM]; HELD],
    /// The sum of three rows of it.
    sums: [i32; ROOM],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Held {
    of: [Candidate; 2],
    eps: [Row; 2],
    out: [Row; 3],
}

// SAFETY: plain numbers, whose bits may all be 0.
unsafe impl crate::room::Zero for Held {}

/// Receives row `y` (from 0) and columns `c0..` of the band, as red, green and blue.
pub(crate) type RowSink<'a> = dyn FnMut(usize, usize, &mut [&mut [f32]; 3]) + 'a;

/// Makes one chunk, by vectors that the CPU has to have.
pub(super) type Make = unsafe fn(&Plan, &Chunk<'_>, &mut Held, &mut RowSink<'_>);

/// By the widest vectors this CPU has.
fn best() -> Make {
    #[cfg(target_arch = "x86_64")]
    return if crate::own::wide() { Plan::chunk_avx2 } else { Plan::chunk_rows::<crate::vectors::Sse2> };
    #[cfg(target_arch = "aarch64")]
    return Plan::chunk_rows::<crate::vectors::Neon>;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    return Plan::chunk_rows::<crate::vectors::Plain>;
}

/// All that this CPU has.
#[cfg(test)]
pub(super) fn kinds() -> Vec<(&'static str, Make)> {
    let mut kinds: Vec<(&'static str, Make)> = vec![("plain", Plan::chunk_rows::<crate::vectors::Plain>), ("best", best())];
    #[cfg(target_arch = "x86_64")]
    kinds.push(("SSE2", Plan::chunk_rows::<crate::vectors::Sse2>));
    kinds
}

impl Plan {
    /// Develop rows `y0..y1` and columns `xa..xb` as [`Plan::develop_chunks`] does, handing over
    /// a row of a chunk at a time, `out(y - y0, c0, planes)`, which the receiver may change.
    pub(crate) fn develop_rows(
        &self,
        w: usize,
        (y0, y1): (usize, usize),
        (xa, xb): (usize, usize),
        wb: &[f32; 4],
        fetch: &mut dyn FnMut(usize, &mut [f32]),
        out: &mut RowSink<'_>,
    ) {
        self.develop_rows_by(best(), w, (y0, y1), (xa, xb), wb, fetch, out)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn develop_rows_by(
        &self,
        make: Make,
        w: usize,
        (y0, y1): (usize, usize),
        (xa, xb): (usize, usize),
        wb: &[f32; 4],
        fetch: &mut dyn FnMut(usize, &mut [f32]),
        out: &mut RowSink<'_>,
    ) {
        let (nr, nc) = (y1 - y0, xb - xa);
        assert!(y0 >= HALO && xa >= HALO && xb + HALO <= w);
        let (er, bw) = (nr + 2 * HALO, nc + 2 * HALO);
        // The balanced mosaic of the band, clipped at the white level like the output.
        let stride = bw + PAST;
        let mut m = zeros::<f32>(er * stride);
        let mut row = zeros::<f32>(w);
        for (i, line) in m.chunks_exact_mut(stride).enumerate() {
            let y = y0 + i - HALO;
            fetch(y, &mut row);
            let gain = [0, 1].map(|k| wb[self.col[(y & 1) * 2 + ((xa + HALO + k) & 1)] as usize]);
            let clip = self.clip;
            for (d, s) in line[..bw].chunks_mut(2).zip(row[xa - HALO..].chunks(2)) {
                for ((d, s), gain) in d.iter_mut().zip(s).zip(gain) {
                    let v = s * gain;
                    *d = if v < clip { v } else { clip };
                }
            }
        }
        let mut held = zeros::<Held>(1);
        for c0 in (0..nc).step_by(CHUNK) {
            let at = Chunk { m: &m[c0..], stride, er, cw: CHUNK.min(nc - c0), c0, y0, x0: xa + c0 };
            // SAFETY: `best` and `kinds` name what the CPU has.
            unsafe { make(self, &at, &mut held[0], out) };
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn chunk_avx2(&self, at: &Chunk<'_>, held: &mut Held, out: &mut RowSink<'_>) {
        // SAFETY: the caller's.
        unsafe { self.chunk_rows::<crate::vectors::Wide>(at, held, out) }
    }

    /// # Safety
    /// The CPU has the vectors `V`.
    #[inline(always)]
    unsafe fn chunk_rows<V: Lanes>(&self, at: &Chunk<'_>, held: &mut Held, out: &mut RowSink<'_>) {
        let (er, ec) = (at.er, at.cw + 2 * HALO);
        // Every vector starts at a column below `ec - 2`, in a row with `PAST` more, and reads no
        // further than two columns and two rows from there.
        assert!(V::N <= PAST && ec + PAST <= ROOM && at.stride >= ec && at.m.len() >= (er - 1) * at.stride + ec + PAST);
        let Held { of, eps, out: done } = held;
        let xs = |from: usize| (from..ec - from).step_by(V::N);
        // SAFETY: (all below) the bounds just asserted; the rows of a plane are apart.
        unsafe {
            let (half, quarter, two, zero) = (V::splat(0.5), V::splat(0.25), V::splat(2.0), V::splat(0.0));
            for i in 2..er + 1 {
                // 1. Green along the row and along the column, and the mosaic without it.
                if i < er - 2 {
                    let own = self.greens::<V>(at.y0 + HALO + i, at.x0 + HALO + 2);
                    let m = at.m.as_ptr().add(i * at.stride);
                    let [gh, gv] = [0, 1].map(|d| of[d].g[i % HELD].as_mut_ptr());
                    let [dh, dv] = [0, 1].map(|d| of[d].diff[i % HELD].as_mut_ptr());
                    let s = at.stride;
                    for x in xs(2) {
                        let p = m.add(x);
                        let c = V::load(p);
                        let twice = two.mul(c);
                        let mut both = [c; 2];
                        for (v, near) in both.iter_mut().zip([1, s]) {
                            let (a, b) = (V::load(p.sub(near)), V::load(p.add(near)));
                            let (a2, b2) = (V::load(p.sub(2 * near)), V::load(p.add(2 * near)));
                            let mean = a.add(b).mul(half).add(twice.sub(a2).sub(b2).mul(quarter));
                            *v = V::pick(own, c, mean.max(a.min(b)).min(a.max(b)));
                        }
                        let [h, v] = both;
                        h.store(gh.add(x));
                        v.store(gv.add(x));
                        c.sub(h).store(dh.add(x));
                        c.sub(v).store(dv.add(x));
                    }
                }
                // 2. Red and blue of the row above by colour differences, then lightness and chroma.
                if i >= 4 && i < er - 2 {
                    let i = i - 1;
                    let own = self.greens::<V>(at.y0 + HALO + i, at.x0 + HALO + 3);
                    // The colour this row has samples of, and the other.
                    let here = self.beside_green(at.y0 + HALO + i);
                    let m = at.m.as_ptr().add(i * at.stride);
                    for of in of.iter_mut() {
                        let g = of.g[i % HELD].as_ptr();
                        let [above, along, below] = [i - 1, i, i + 1].map(|i| of.diff[i % HELD].as_ptr());
                        let [r, b] = &mut of.rb;
                        let (near, far) = if here == 0 { (r, b) } else { (b, r) };
                        let (near, far) = (near[i % HELD].as_mut_ptr(), far[i % HELD].as_mut_ptr());
                        let [l, a, b] = of.lab.each_mut().map(|p| p[i % 2].as_mut_ptr());
                        for x in xs(3) {
                            let green = V::load(g.add(x));
                            let corners = on::<V>(above, x - 1).add(on(above, x + 1)).add(on(below, x - 1)).add(on(below, x + 1));
                            let diag = green.add(quarter.mul(corners));
                            let row = green.add(half.mul(on::<V>(along, x - 1).add(on(along, x + 1))));
                            let col = green.add(half.mul(on::<V>(above, x).add(on(below, x))));
                            let n = V::pick(own, row, V::load(m.add(x)));
                            let f = V::pick(own, col, diag);
                            n.store(near.add(x));
                            f.store(far.add(x));
                            let (n, sg, f) = (n.max(zero).sqrt(), green.max(zero).sqrt(), f.max(zero).sqrt());
                            let (sr, sb) = if here == 0 { (n, f) } else { (f, n) };
                            sr.add(two.mul(sg)).add(sb).mul(quarter).store(l.add(x));
                            sr.sub(sg).store(a.add(x));
                            sb.sub(sg).store(b.add(x));
                        }
                    }
                }
                // 3. The steps of the row above that one to its neighbours.
                if i >= 6 && i < er - 2 {
                    let i = i - 2;
                    for of in of.iter_mut() {
                        let [l, a, b] = of.lab.each_ref().map(|p| [i, i + 1].map(|i| p[i % 2].as_ptr()));
                        let to = &mut of.steps[i % 2];
                        let (sl, sc) = (to.l.each_mut().map(|r| r.as_mut_ptr()), to.c.each_mut().map(|r| r.as_mut_ptr()));
                        for x in xs(4) {
                            let (l0, a0, b0) = (V::load(l[0].add(x)), V::load(a[0].add(x)), V::load(b[0].add(x)));
                            for (k, (down, at)) in [(0, x + 1), (1, x), (1, x + 1), (1, x - 1)].into_iter().enumerate() {
                                V::load(l[down].add(at)).sub(l0).abs().store(sl[k].add(x));
                                let (a, b) = (V::load(a[down].add(at)).sub(a0), V::load(b[down].add(at)).sub(b0));
                                a.mul(a).add(b.mul(b)).store(sc[k].add(x));
                            }
                        }
                    }
                }
                // 4. Its thresholds, and how many of its eight neighbours are within them.
                if i >= 7 && i < er - 2 {
                    let i = i - 2;
                    let (now, last) = (i % 2, (i - 1) % 2);
                    let [el, ec] = eps.each_mut().map(|r| r.as_mut_ptr());
                    {
                        let (h, v0, v1) = (&of[0].steps[now], &of[1].steps[last], &of[1].steps[now]);
                        for (h, v0, v1, to) in [(&h.l, &v0.l, &v1.l, el), (&h.c, &v0.c, &v1.c, ec)] {
                            let (h, v0, v1) = (h[0].as_ptr(), v0[1].as_ptr(), v1[1].as_ptr());
                            for x in xs(5) {
                                let along = on::<V>(h, x - 1).max(on(h, x));
                                along.min(on::<V>(v0, x).max(on(v1, x))).store(to.add(x));
                            }
                        }
                    }
                    for of in of.iter_mut() {
                        let (p, q) = (&of.steps[last], &of.steps[now]);
                        let hom = of.hom[i % HELD].as_mut_ptr();
                        for x in xs(5) {
                            let (el, ec) = (V::load(el.add(x)), V::load(ec.add(x)));
                            let to = (el, ec);
                            let above = V::plus(V::plus(near(p, 2, x - 1, to), near(p, 1, x, to)), near(p, 3, x + 1, to));
                            let beside = V::plus(near(q, 0, x - 1, to), near(q, 0, x, to));
                            let below = V::plus(V::plus(near(q, 3, x, to), near(q, 1, x, to)), near(q, 2, x, to));
                            V::put(V::plus(V::plus(above, beside), below), hom.add(x));
                        }
                    }
                }
                // 5. The candidates of the row above that blended by their summed homogeneity.
                if i >= HALO + 3 && i - 3 < er - HALO {
                    let i = i - 3;
                    for of in of.iter_mut() {
                        let [u, c, d] = [i - 1, i, i + 1].map(|i| of.hom[i % HELD].as_ptr());
                        for x in xs(5) {
                            let sum = V::plus(V::plus(V::whole(u.add(x)), V::whole(c.add(x))), V::whole(d.add(x)));
                            V::put(sum, of.sums.as_mut_ptr().add(x));
                        }
                    }
                    let one = V::splat(1.0);
                    let [r, g, b] = done.each_mut().map(|r| r.as_mut_ptr());
                    let of = &*of;
                    let k = i % HELD;
                    let planes = [(&of[0].rb[0][k], &of[1].rb[0][k], r), (&of[0].g[k], &of[1].g[k], g), (&of[0].rb[1][k], &of[1].rb[1][k], b)];
                    for x in xs(HALO) {
                        let (h, v) = (three::<V>(&of[0].sums, x), three::<V>(&of[1].sums, x));
                        let all = h.add(v);
                        // (Both are counted downwards.)
                        let w = V::pick(zero.le(all), half, h.div(all));
                        let rest = one.sub(w);
                        for (a, b, to) in planes {
                            w.mul(on(a.as_ptr(), x)).add(rest.mul(on(b.as_ptr(), x))).store(to.add(x));
                        }
                    }
                    out(i - HALO, at.c0, &mut done.each_mut().map(|r| &mut r[HALO..HALO + at.cw]));
                }
            }
        }
    }

    /// The lanes that are green from column `x` of row `y` on.
    #[inline(always)]
    unsafe fn greens<V: Lanes>(&self, y: usize, x: usize) -> V::Whole {
        let at: [i32; PAST] = std::array::from_fn(|k| -i32::from(self.col[(y & 1) * 2 + ((x + k) & 1)] == 1));
        // SAFETY: the caller's; no more lanes than that.
        unsafe { V::whole(at.as_ptr()) }
    }

    /// The colour of row `y` that is not green.
    fn beside_green(&self, y: usize) -> u8 {
        let row = &self.col[(y & 1) * 2..][..2];
        if row[0] == 1 { row[1] } else { row[0] }
    }
}

// (No closures for these: one inside a function compiled for AVX2 is itself not.)

/// The values from `p[x]` on.
#[inline(always)]
unsafe fn on<V: Lanes>(p: *const f32, x: usize) -> V {
    // SAFETY: the caller's.
    unsafe { V::load(p.add(x)) }
}

/// Where the steps in direction `k` from `x` on are within both thresholds.
#[inline(always)]
unsafe fn near<V: Lanes>(s: &Steps, k: usize, x: usize, to: (V, V)) -> V::Whole {
    // SAFETY: the caller's.
    unsafe { V::both(on::<V>(s.l[k].as_ptr(), x).le(to.0), on::<V>(s.c[k].as_ptr(), x).le(to.1)) }
}

/// The sum of each count from `x` on with those beside it.
#[inline(always)]
unsafe fn three<V: Lanes>(v: &[i32; ROOM], x: usize) -> V {
    // SAFETY: the caller's.
    unsafe {
        let p = v.as_ptr().add(x);
        V::float(V::plus(V::plus(V::whole(p.sub(1)), V::whole(p)), V::whole(p.add(1))))
    }
}

/// One column chunk of a band.
pub(super) struct Chunk<'a> {
    /// The balanced mosaic from the chunk's first column on (`HALO` before the first it makes).
    m: &'a [f32],
    stride: usize,
    /// Rows of it.
    er: usize,
    /// Columns made.
    cw: usize,
    /// The first of them in the band, and the frame's row and column of the first made.
    c0: usize,
    y0: usize,
    x0: usize,
}
