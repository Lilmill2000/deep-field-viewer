use crate::Renderer;
use ab_glyph_rasterizer::{Rasterizer, point};
use kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use rustc_hash::FxHashMap;
use std::sync::{Arc, OnceLock};
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{self, ImageAlphaType, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, PixelMetadata, Pixmap, RenderContext, Tint, TintMode};

const SUBPIXEL_STEPS: f64 = 4.0;
const MAX_CACHED_SIZE: f64 = 128.0;

pub(crate) type GlyphCache = FxHashMap<GlyphKey, Option<Arc<Cover>>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GlyphKey {
    glyph: u128,
    hinted: bool,
    linear: [u64; 4],
    subpixel: u8,
}

/// DFV CHANGE: how much of each pixel a letter covers; the picture of it that vello takes is
/// made when vello is to draw it (`plain.rs`).
pub(crate) struct Cover {
    pub(crate) width: u16,
    pub(crate) height: u16,
    /// Where it begins, from the letter's place on.
    x: i32,
    y: i32,
    /// Row by row, once for each colour, and nothing after the last pixel until `STEP` bytes
    /// are full.
    pub(crate) data: Vec<[u8; STEP]>,
    pixmap: OnceLock<Arc<Pixmap>>,
}

/// Bytes of a row that are drawn at once: 16 pixels of three colours.
pub(crate) const STEP: usize = 48;

impl Cover {
    /// Its place on the page when it begins at `x` and `y`.
    pub(crate) fn at(&self, x: i32, y: i32) -> Rect {
        let (x, y) = (f64::from(x), f64::from(y));
        Rect::new(x, y, x + f64::from(self.width), y + f64::from(self.height))
    }

    /// The steps of a row.
    pub(crate) fn steps(&self) -> usize {
        (usize::from(self.width) * 3).div_ceil(STEP)
    }

    pub(crate) fn row(&self, y: usize) -> &[u8] {
        let steps = self.steps();
        &self.data[y * steps..][..steps].as_flattened()[..usize::from(self.width) * 3]
    }

    fn pixmap(&self) -> Arc<Pixmap> {
        let made = || {
            let rows = (0..self.height).flat_map(|y| self.row(y.into()).as_chunks::<3>().0);
            let data = rows.flat_map(|a| [0, 0, 0, a[0]]).collect();
            let is = PixelMetadata {
                may_have_transparency: true,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
            };
            Arc::new(Pixmap::from_parts(data, self.width, self.height, is))
        };
        self.pixmap.get_or_init(made).clone()
    }

    /// Has vello draw what lies in `at` of it.
    pub(crate) fn fill(&self, ctx: &mut RenderContext, at: Rect, (x, y): (i32, i32), color: AlphaColor<Srgb>) {
        ctx.set_transform(Affine::translate((f64::from(x), f64::from(y))));
        ctx.set_paint_transform(Affine::IDENTITY);
        ctx.set_paint(Image {
            image: ImageSource::Pixmap(self.pixmap()),
            sampler: ImageSampler {
                x_extend: peniko::Extend::Pad,
                y_extend: peniko::Extend::Pad,
                quality: ImageQuality::Low,
                alpha: 1.0,
            },
        });
        let tint = color != BLACK;
        if tint {
            ctx.set_tint(Some(Tint {
                color,
                mode: TintMode::AlphaMask,
            }));
        }
        ctx.fill_rect(&(at - kurbo::Vec2::new(f64::from(x), f64::from(y))));
        if tint {
            ctx.set_tint(None);
        }
    }
}

impl Renderer<'_> {
    /// DFV CHANGE: finds or makes the coverage of a letter, and where on the page that begins;
    /// `Some(None)`: there is nothing to it, `None`: it is too big for this.
    pub(crate) fn cover(
        &self,
        glyph: u128,
        hinted: bool,
        outline: &BezPath,
        transform: Affine,
    ) -> Option<Option<(Arc<Cover>, i32, i32)>> {
        let [a, b, c, d, e, f] = transform.as_coeffs();
        let steps = (e * SUBPIXEL_STEPS).round() as i64;
        let x = steps.div_euclid(SUBPIXEL_STEPS as i64) as i32;
        let subpixel = steps.rem_euclid(SUBPIXEL_STEPS as i64) as u8;
        let y = f.round() as i32;
        let key = GlyphKey {
            glyph,
            hinted,
            linear: [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()],
            subpixel,
        };

        let cached = self.global.glyph_cache.borrow().get(&key).cloned();
        let cached = match cached {
            Some(cached) => cached,
            None => {
                let offset = f64::from(subpixel) / SUBPIXEL_STEPS;
                let rasterized = rasterize(outline, Affine::new([a, b, c, d, offset, 0.0]))?.map(Arc::new);
                self.global
                    .glyph_cache
                    .borrow_mut()
                    .insert(key, rasterized.clone());
                rasterized
            }
        };

        Some(cached.map(|cover| {
            let (x, y) = (x.saturating_add(cover.x), y.saturating_add(cover.y));
            (cover, x, y)
        }))
    }
}

fn rasterize(outline: &BezPath, transform: Affine) -> Option<Option<Cover>> {
    let path = transform * outline.clone();
    let bbox = path.bounding_box();

    if bbox.width() > MAX_CACHED_SIZE || bbox.height() > MAX_CACHED_SIZE {
        return None;
    }

    if bbox.is_zero_area() {
        return Some(None);
    }

    let x0 = bbox.x0.floor();
    let y0 = bbox.y0.floor();
    let width = (bbox.x1.ceil() - x0) as u16;
    let height = (bbox.y1.ceil() - y0) as u16;

    let mut rasterizer = Rasterizer::new(usize::from(width), usize::from(height));
    let to_point = |p: Point| point((p.x - x0) as f32, (p.y - y0) as f32);
    let mut start = Point::ZERO;
    let mut last = Point::ZERO;

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                if last != start {
                    rasterizer.draw_line(to_point(last), to_point(start));
                }
                start = p;
                last = p;
            }
            PathEl::LineTo(p) => {
                rasterizer.draw_line(to_point(last), to_point(p));
                last = p;
            }
            PathEl::QuadTo(p1, p2) => {
                rasterizer.draw_quad(to_point(last), to_point(p1), to_point(p2));
                last = p2;
            }
            PathEl::CurveTo(p1, p2, p3) => {
                rasterizer.draw_cubic(to_point(last), to_point(p1), to_point(p2), to_point(p3));
                last = p3;
            }
            PathEl::ClosePath => {
                if last != start {
                    rasterizer.draw_line(to_point(last), to_point(start));
                }
                last = start;
            }
        }
    }

    if last != start {
        rasterizer.draw_line(to_point(last), to_point(start));
    }

    // DFV CHANGE
    let mut cover = Cover {
        width,
        height,
        x: x0 as i32,
        y: y0 as i32,
        data: Vec::new(),
        pixmap: OnceLock::new(),
    };
    let stride = cover.steps() * STEP;
    cover.data = vec![[0; STEP]; cover.steps() * usize::from(height)];
    let data = cover.data.as_flattened_mut();
    let wide = usize::from(width);
    rasterizer.for_each_pixel(|idx, coverage| {
        let at = idx / wide * stride + idx % wide * 3;
        data[at..at + 3].fill((coverage.min(1.0) * 255.0).round() as u8);
    });

    Some(Some(cover))
}
