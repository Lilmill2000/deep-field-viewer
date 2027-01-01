//! DFV CHANGE (new file, P6-R5z): a row of the usual correction, which moves pixels (bicubic, by a
//! grid that nowhere shrinks the picture enough to need more samples) and changes nothing else.
//! What [`super::stream`] does for it a run at a time, in vectors ([`crate::vectors`]) that go from
//! the positions to the sample without a stop in memory. The same operations on every sample in
//! the same order, so the same bits.

use super::stream::Window;
use crate::vectors::Lanes;

/// Room past the end of a row's planes, for the last vector.
pub(super) const PAST: usize = 8;

/// The grid at one row.
pub(super) struct Line<'a> {
    /// Its nodes, `[x, y]`, for each channel; the first's are all three's when `shared`.
    pub nodes: &'a [Vec<[f32; 2]>; 3],
    pub shared: bool,
    /// Pixels from one to the next.
    pub cell: usize,
}

/// Makes one row: its pixels to `out`, as three planes with [`PAST`] more, and to `outside` those
/// that the image does not cover, for each set of positions of which that is so. By vectors that
/// the CPU has to have.
type Make = unsafe fn(&Window, &Line<'_>, usize, &mut [Vec<f32>; 3], &mut Vec<usize>);

/// By the widest vectors this CPU has.
fn best() -> Make {
    #[cfg(target_arch = "x86_64")]
    return if crate::own::wide() { row_avx2 } else { row_of::<crate::vectors::Sse2> };
    #[cfg(target_arch = "aarch64")]
    return row_of::<crate::vectors::Neon>;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    return row_of::<crate::vectors::Plain>;
}

/// See [`Make`].
pub(super) fn row(win: &Window, line: &Line<'_>, width: usize, out: &mut [Vec<f32>; 3], outside: &mut Vec<usize>) {
    // SAFETY: `best` names what the CPU has.
    unsafe { best()(win, line, width, out, outside) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn row_avx2(win: &Window, line: &Line<'_>, width: usize, out: &mut [Vec<f32>; 3], outside: &mut Vec<usize>) {
    // SAFETY: the caller's.
    unsafe { row_of::<crate::vectors::Wide>(win, line, width, out, outside) }
}

/// The four weights of a sample at fraction `f`, as `stream::Lanes` has them.
#[inline(always)]
unsafe fn weights<V: Lanes>(f: V) -> [V; 4] {
    // SAFETY: the caller's.
    unsafe {
        let half = V::splat(0.5);
        [
            V::splat(-0.5).mul(f).add(V::splat(1.0)).mul(f).add(V::splat(-0.5)).mul(f),
            V::splat(1.5).mul(f).add(V::splat(-2.5)).mul(f).mul(f).add(V::splat(1.0)),
            V::splat(-1.5).mul(f).add(V::splat(2.0)).mul(f).add(half).mul(f),
            half.mul(f).add(V::splat(-0.5)).mul(f).mul(f),
        ]
    }
}

/// The whole number at or below each of `v`, also as `f32`.
#[inline(always)]
unsafe fn floor<V: Lanes>(v: V) -> (V::Whole, V) {
    // SAFETY: the caller's.
    unsafe {
        let whole = V::cut(v);
        // (One less where that is above: a comparison is -1.)
        let whole = V::plus(whole, v.lt(V::float(whole)));
        (whole, V::float(whole))
    }
}

/// The samples at `p`, in the lanes `moved` those `step` further.
#[inline(always)]
unsafe fn taps<V: Lanes>(p: *const f32, step: isize, moved: V::Whole) -> V {
    // SAFETY: the caller's.
    unsafe { if step == 0 { V::load(p) } else { V::pick(moved, V::load(p.offset(step)), V::load(p)) } }
}

/// The bicubic sums of `V::N` neighbours, the first's samples from `p` on.
#[inline(always)]
unsafe fn sum<V: Lanes>(p: *const f32, stride: usize, (step, moved): (isize, V::Whole), wx: &[V; 4], wy: &[V; 4]) -> V {
    // SAFETY: the caller's.
    unsafe {
        let mut products = *wx;
        for (i, product) in products.iter_mut().enumerate() {
            let p = p.add(i);
            let mut column = taps::<V>(p, step, moved).mul(wy[0]);
            for (j, wy) in wy.iter().enumerate().skip(1) {
                column = column.add(taps::<V>(p.add(j * stride), step, moved).mul(*wy));
            }
            *product = column.mul(*product);
        }
        let [a, b, c, d] = products;
        a.add(c).add(b.add(d))
    }
}

/// # Safety
/// The CPU has the vectors `V`.
#[inline(always)]
unsafe fn row_of<V: Lanes>(win: &Window, line: &Line<'_>, width: usize, out: &mut [Vec<f32>; 3], outside: &mut Vec<usize>) {
    let (w, h, stride, n) = (win.width, win.height, 3 * win.width, V::N);
    let (first, data) = win.held();
    let cell = line.cell;
    assert!(cell.is_power_of_two() && n <= PAST && out.iter().all(|p| p.len() >= width + PAST));
    let channels = if line.shared { 1 } else { 3 };
    assert!(line.nodes[..channels].iter().all(|n| n.len() > width.div_ceil(cell)));
    let all = (1u32 << n) - 1;
    let each = 1.0 / cell as f32;
    // A position this far inside has its samples so, whichever of its vector it is.
    let (right, bottom) = (w as f32 - 12.0, h as f32 - 4.0);
    // SAFETY: the bounds above; `data` is only read where it is asserted to reach.
    unsafe {
        let count: [i32; PAST] = std::array::from_fn(|i| i as i32);
        let count = V::whole(count.as_ptr());
        for (node, x) in (0..width).step_by(cell).enumerate() {
            let here = cell.min(width - x);
            let mut c = 0;
            while c < 3 {
                // One set of positions may be for all three.
                let to = if line.shared { 3 } else { c + 1 };
                let (a, b) = (line.nodes[c][node], line.nodes[c][node + 1]);
                let inside = |p: [f32; 2]| p[0] >= 4.0 && p[0] <= right && p[1] >= 4.0 && p[1] <= bottom;
                if cell < n || !inside(a) || !inside(b) {
                    edge(win, (a, b, each), (x, here), (c, to), out, outside);
                    c = to;
                    continue;
                }
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                // Where a picture is drawn in or out, one of a vector's lanes every few pixels
                // does not lie one further than the last; and one every many is in another row.
                let (near, under) = (if dx < cell as f32 { -1 } else { 1 }, if dy < 0.0 { -1 } else { 1 });
                let mut k = 0;
                while k < here {
                    let f = V::float(V::plus(V::spread(k as i32), count)).mul(V::splat(each));
                    let (u, v) = (V::splat(a[0]).add(V::splat(dx).mul(f)), V::splat(a[1]).add(V::splat(dy).mul(f)));
                    let ((bx, fx), (by, fy)) = (floor(u), floor(v));
                    let (wx, wy) = (weights(u.sub(fx)), weights(v.sub(fy)));
                    let (x0, y0) = (V::first(bx), V::first(by));
                    let beside = V::plus(V::spread(x0), count);
                    let (level, together) = (V::same(by, V::spread(y0)), V::same(bx, beside));
                    let mut moved = (0, together);
                    let mut fast = true;
                    if V::bits(V::both(level, together)) != all {
                        if V::bits(level) == all {
                            moved = (near as isize, V::same(bx, V::plus(beside, V::spread(near))));
                            fast = V::bits(together) | V::bits(moved.1) == all;
                        } else {
                            moved = (under as isize * stride as isize, V::same(by, V::spread(y0 + under)));
                            fast = V::bits(together) == all && V::bits(level) | V::bits(moved.1) == all;
                        }
                    }
                    if fast {
                        for (c, out) in out.iter_mut().enumerate().take(to).skip(c) {
                            let start = (y0 as usize - 1 - first) * stride + c * w + x0 as usize - 1;
                            let least = start as isize + moved.0.min(0);
                            assert!(least >= 0 && start as isize + moved.0.max(0) + (3 * stride + n + 3) as isize <= data.len() as isize);
                            sum(data.as_ptr().add(start), stride, moved, &wx, &wy).store(out.as_mut_ptr().add(x + k));
                        }
                    } else {
                        let mut each = [[0f32; PAST]; 8];
                        for (to, from) in each.iter_mut().zip(wx.into_iter().chain(wy)) {
                            from.store(to.as_mut_ptr());
                        }
                        let mut whole = [[0i32; PAST]; 2];
                        V::put(bx, whole[0].as_mut_ptr());
                        V::put(by, whole[1].as_mut_ptr());
                        for (c, out) in out.iter_mut().enumerate().take(to).skip(c) {
                            for i in 0..n.min(here - k) {
                                let at = (whole[0][i] as isize - 1, whole[1][i] as isize - 1);
                                out[x + k + i] = win.sample_4x4(c, at, &each, i);
                            }
                        }
                    }
                    k += n;
                }
                c = to;
            }
        }
    }
}

/// Pixels `x..x + here` of channels `c..to`, of the cell between nodes `a` and `b`, one at a
/// time: at the edges of the image, whose samples are repeated, and beyond.
#[cold]
#[inline(never)]
fn edge(
    win: &Window,
    (a, b, each): ([f32; 2], [f32; 2], f32),
    (x, here): (usize, usize),
    (c, to): (usize, usize),
    out: &mut [Vec<f32>; 3],
    outside: &mut Vec<usize>,
) {
    let (w, h) = (win.width as f32, win.height as f32);
    for k in 0..here {
        let f = k as f32 * each;
        let (u, v) = (a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f);
        if !(u >= -0.5 && u <= w - 0.5 && v >= -0.5 && v <= h - 0.5) {
            outside.push(x + k);
        }
        for (c, out) in out.iter_mut().enumerate().take(to).skip(c) {
            out[x + k] = win.bicubic(c, [u, v]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind of vector gives the same bits: `stream`'s tests hold the best to the others.
    #[test]
    fn all_vectors_give_the_same_bits() {
        let (w, h) = (300usize, 60usize);
        let mut win = Window::new(w, h, 1.0);
        win.cover(0, h, &mut |_, _, out| {
            for (i, v) in out.iter_mut().enumerate() {
                *v = ((i as u32).wrapping_mul(2_654_435_761) >> 7) as f32 / 3.0e7 - 0.1;
            }
            Ok(())
        })
        .unwrap();
        for (cell, shared, (sx, sy)) in [(16, false, (1.03, 0.02)), (8, true, (0.95, -0.06)), (4, false, (1.1, 0.0))] {
            for y in [-3.0f32, 0.4, 7.9, 30.0, 58.0] {
                let nodes = std::array::from_fn(|c| {
                    let at = |i: usize| (i * cell) as f32;
                    (0..=w.div_ceil(cell)).map(|i| [at(i) * sx - 3.0 + c as f32 * 0.3, y + at(i) * sy]).collect()
                });
                let line = Line { nodes: &nodes, shared, cell };
                let made = |make: Make| {
                    let mut out: [Vec<f32>; 3] = std::array::from_fn(|_| vec![0.0; w + PAST]);
                    let mut outside = Vec::new();
                    // SAFETY: only what the CPU has is asked for below.
                    unsafe { make(&win, &line, w - 5, &mut out, &mut outside) };
                    (out.map(|p| p[..w - 5].iter().map(|v| v.to_bits()).collect::<Vec<_>>()), outside)
                };
                let want = made(row_of::<crate::vectors::Plain>);
                assert!(made(best()) == want, "{cell} {y}");
                #[cfg(target_arch = "x86_64")]
                assert!(made(row_of::<crate::vectors::Sse2>) == want, "{cell} {y}");
            }
        }
    }
}
