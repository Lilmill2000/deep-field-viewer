/*!
A crate for rendering PDF files.

This crate allows you to render pages of a PDF file into bitmaps. It is supposed to be relatively
lightweight, since we do not have any dependencies on the GPU. All the rendering happens on the CPU.

The ultimate goal of this crate is to be a *feature-complete* and *performant* PDF rasterizer.
While there is still work to be done on both fronts, this crate is currently the most comprehensive and feature-complete
implementation of a PDF rasterizer in pure Rust. This claim is supported by the fact that we currently
include over 1500 PDF files in our regression test suite. The majority of those have been scraped
from the `pdf.js` and `PDFBOX` test suites and therefore represent a very large and diverse sample
of PDF files.

There are still some limitations, including lack of support for isolated and knockout
transparency groups as well as a range of smaller features. But you should be able to render the vast majority
of PDF files without too many issues.

## Safety
This crate forbids unsafe code via a crate-level attribute.

## Examples
For usage examples, see the [example](https://github.com/LaurenzV/hayro/tree/main/hayro/examples) in
the GitHub repository.

## Cargo features
This crate has two default features:
- `embed-fonts`: See the description of [`hayro-interpret`](https://docs.rs/hayro-interpret/latest/hayro_interpret/#cargo-features) for more information.
- `embed-cmaps`: See the description of [`hayro-interpret`](https://docs.rs/hayro-interpret/latest/hayro_interpret/#cargo-features) for more information.
*/

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use fearless_simd::Level;
use glyph_cache::GlyphCache;
use hayro_interpret::Device;
use hayro_interpret::FillRule;
use hayro_interpret::InterpreterCache;
use hayro_interpret::InterpreterSettings;
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::util::{RectExt, TransformExt};
use hayro_interpret::{BlendMode, Context, DrawMode, DrawProps, ImageDrawProps, Paint, SoftMask};
use hayro_interpret::{ClipPath, interpret_page};
use kurbo::{Affine, BezPath, Rect, Shape};
use pic_scale::Scaler;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;

pub use plain::Plain;

pub use hayro_interpret;
pub use hayro_interpret::hayro_syntax;
pub use kurbo;
pub use vello_cpu;

use vello_cpu::color::palette::css::{TRANSPARENT, WHITE};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{Compose, Fill, Mix};
use vello_cpu::{Mask, Pixmap, RenderContext, peniko};

mod clip;
mod glyph;
mod glyph_cache;
mod image;
mod mask;
mod paint;
mod path;
mod plain;
mod tiling;

type OutlineCache = FxHashMap<(u128, u32), Option<Rc<BezPath>>>;

pub(crate) struct GlobalState {
    level: Level,
    outline_cache: Rc<RefCell<OutlineCache>>,
    glyph_cache: Rc<RefCell<GlyphCache>>,
    image_sizes: Rc<RefCell<image::Sizes>>, // DFV CHANGE
    scaler: Scaler,
    force_image_interpolation: bool,
    aliasing_threshold: Option<u8>,
    hinting: bool,
    glyph_caching: bool,
}

impl GlobalState {
    pub(crate) fn new(cache: &RenderCache<'_>, settings: &RenderSettings) -> Self {
        Self {
            level: Level::new(),
            outline_cache: cache.outline_cache.clone(),
            glyph_cache: cache.glyph_cache.clone(),
            image_sizes: cache.image_sizes.clone(),
            scaler: Scaler::new(image::RESAMPLING_FUNCTION),
            force_image_interpolation: settings.force_image_interpolation,
            aliasing_threshold: settings.aliasing_threshold,
            hinting: settings.hinting,
            glyph_caching: settings.glyph_caching,
        }
    }
}

pub(crate) struct Renderer<'a> {
    global: &'a GlobalState,
    pub(crate) ctx: &'a mut RenderContext,
    pub(crate) inside_pattern: bool,
    pub(crate) soft_mask_cache: FxHashMap<u128, Mask>,
    pub(crate) in_type3_glyph: bool,
    // DFV CHANGE, for `plain.rs`: what is written down, if this is the page itself; the clips
    // there are, and in how many groups what is drawn now is.
    pub(crate) plain: Option<Plain>,
    pub(crate) clips: Vec<plain::Clip>,
    pub(crate) groups: u32,
    // DFV CHANGE: the rows that are drawn (`render_into`); none: all of them.
    pub(crate) rows: Option<Range<u16>>,
    // DFV CHANGE: what is drawn now isn't in those (`is_left_out`), and the masks and tiles of such
    // that have been looked through (`NOWHERE`).
    pub(crate) unseen: bool,
    pub(crate) looked: FxHashSet<(u128, [u64; 6])>,
}

/// DFV CHANGE: no rows at all. A mask or a tile that is only for what isn't seen is gone through for
/// these: nothing of it is made or kept, but it is found out whether there is something in it that
/// is too much for any page (`path_in_bounds`), which must be the same whatever rows are drawn.
pub(crate) const NOWHERE: Range<u16> = u16::MAX..u16::MAX;

impl<'r> Renderer<'r> {
    pub(crate) fn new(ctx: &'r mut RenderContext, global: &'r GlobalState) -> Self {
        Self {
            global,
            ctx,
            inside_pattern: false,
            soft_mask_cache: FxHashMap::default(),
            in_type3_glyph: false,
            plain: None,
            clips: Vec::new(),
            groups: 0,
            rows: None,
            unseen: false,
            looked: FxHashSet::default(),
        }
    }

    /// DFV CHANGE: nothing within `bbox`, which has some pixels more than what is drawn, is in the
    /// rows that are drawn.
    pub(crate) fn misses_rows(&self, bbox: Rect) -> bool {
        let none = |rows: &Range<u16>| bbox.y1 < rows.start.into() || bbox.y0 > rows.end.into();
        self.rows.as_ref().is_some_and(none)
    }

    fn misses_target(&self, bbox: Rect) -> bool {
        let target = Rect::new(0.0, 0.0, self.ctx.width() as f64, self.ctx.height() as f64);
        !bbox.overlaps(target)
    }

    fn child_context(&self, width: u16, height: u16) -> RenderContext {
        let mut ctx =
            RenderContext::new_with(width, height, derive_settings(self.ctx.render_settings()));
        ctx.set_aliasing_threshold(self.global.aliasing_threshold);
        ctx
    }

    fn apply_draw_props(&mut self, props: &DrawProps<'_>) {
        self.ctx.set_transform(props.transform);
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode));
    }

    fn apply_image_props(&mut self, props: &ImageDrawProps<'_>) {
        self.ctx.set_transform(props.transform);
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode));
    }
}

/// DFV CHANGE: what a shape within `bbox` may colour, with a line's corners. A line thinner than
/// a pixel is drawn as wide as one (`set_stroke_properties`), and its corners are as long.
fn drawn_box(bbox: Rect, transform: Affine, draw_mode: &DrawMode) -> Rect {
    let wide = match draw_mode {
        DrawMode::Stroke(stroke) | DrawMode::FillAndStroke(_, stroke) => {
            let pixel = f64::from(path::max_factor(&transform)).recip();
            let width = f64::from(stroke.line_width.abs()).max(if pixel.is_finite() { pixel } else { 0.0 });
            width / 2.0 * f64::from(stroke.miter_limit).max(std::f64::consts::SQRT_2)
        }
        _ => 0.0,
    };
    transform.transform_rect_bbox(bbox.abs().inflate(wide, wide)).inflate(8.0, 8.0)
}

/// DFV CHANGE: before one more shape is put into the scene, which keeps it until the page
/// is drawn: what it takes there, guessed.
pub(crate) fn one_more(pieces: usize) {
    hayro_syntax::dfv::check();
    hayro_syntax::dfv::keep(256 + 64 * pieces as u64);
}

impl Renderer<'_> {
    /// DFV CHANGE: the same of a shape whose height is known: each row of tiles, four
    /// pixels high, has its edges there, and a command when they are drawn.
    fn one_more_in(&self, pieces: usize, bbox: Rect) {
        let Range { start, end } = self.rows.clone().unwrap_or(0..self.ctx.height());
        let high = bbox.y1.min(end.into()) - bbox.y0.max(start.into());
        one_more(pieces + (high.max(0.0) / 2.0) as usize);
    }

    /// Whether a shape of so many pieces, all of it within `bbox`, needn't be given to vello, as
    /// it isn't in the rows that are drawn. (`before_vello` has to be told of it all the same: what
    /// is plain is found out as for the whole page.) Of two things vello, or this, has to know there
    /// too: that a page has a shape which is blended in another way, as all of it is then drawn and
    /// rounded otherwise; and the one or other that may be too much for any page (`path_in_bounds`),
    /// also in a mask or a tile. Such a shape is drawn like any other, but `unseen`: its mask, its
    /// tiles and its pixels aren't made, and vello keeps nothing of it.
    fn is_left_out(&mut self, bbox: Rect, pieces: usize, props: &DrawProps<'_>, draw_mode: &DrawMode) -> bool {
        self.unseen = self.misses_rows(bbox);
        let dashed = matches!(draw_mode, DrawMode::Stroke(stroke) | DrawMode::FillAndStroke(_, stroke) if !stroke.dash_array.is_empty());
        let bare = props.soft_mask.is_none() && matches!(props.blend_mode, BlendMode::Normal) && matches!(props.paint, Paint::Color(_));
        self.unseen && bare && pieces < path::FEW && !dashed
    }

    /// Nothing is kept outside of those rows.
    pub(crate) fn only(&mut self, rows: Option<Range<u16>>) {
        self.ctx.only_rows(rows.clone());
        if let Some(plain) = &mut self.plain {
            plain.rows = rows.clone();
        }
        self.rows = rows;
    }
}

impl<'a, 'r> Device<'a> for Renderer<'r> {
    fn draw_image(&mut self, image: hayro_interpret::Image<'a, '_>, props: ImageDrawProps<'a>) {
        Self::draw_pdf_image(self, image, props);
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        self.one_more_in(clip_path.path.elements().len(), clip_path.path.control_box()); // DFV CHANGE
        Self::push_clip_path(self, clip_path);
    }

    fn push_clip_rect(&mut self, rect: &Rect) {
        self.one_more_in(0, *rect); // DFV CHANGE
        Self::push_clip_rect(self, rect);
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        _: bool,
        _: bool,
    ) {
        one_more(0); // DFV CHANGE
        self.before_group(None); // DFV CHANGE
        self.groups += 1; // DFV CHANGE
        Self::push_transparency_group(self, opacity, mask, blend_mode);
    }

    fn pop_clip(&mut self) {
        Self::pop_clip(self);
    }

    fn pop_transparency_group(&mut self) {
        self.groups = self.groups.saturating_sub(1); // DFV CHANGE
        Self::pop_transparency_group(self);
    }

    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        // DFV CHANGE
        let bbox = path.control_box();
        let drawn = || drawn_box(bbox, props.transform, draw_mode);
        if self.rows.is_some() && self.misses_rows(drawn()) {
            hayro_syntax::dfv::check();
        } else {
            self.one_more_in(path.elements().len(), props.transform.transform_rect_bbox(bbox));
        }
        if matches!(draw_mode, DrawMode::Stroke(stroke) if self.plain_line(path, false, &props, stroke)) {
            return;
        }
        let drawn = drawn();
        self.before_vello(Some(drawn));
        if !self.is_left_out(drawn, path.elements().len(), &props, draw_mode) {
            Self::draw_path(self, path, props, draw_mode);
        }
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        // DFV CHANGE
        let drawn = || drawn_box(*rect, props.transform, draw_mode);
        if self.rows.is_some() && self.misses_rows(drawn()) {
            hayro_syntax::dfv::check();
        } else {
            self.one_more_in(0, props.transform.transform_rect_bbox(*rect));
        }
        let plain = match draw_mode {
            DrawMode::Fill(_) => self.plain_rect(rect, &props),
            DrawMode::Stroke(stroke) => self.plain_line(&rect.to_path(0.1), true, &props, stroke),
            _ => false,
        };
        if plain {
            return;
        }
        let drawn = drawn();
        self.before_vello(Some(drawn));
        if !self.is_left_out(drawn, 0, &props, draw_mode) {
            Self::draw_rect(self, rect, props, draw_mode);
        }
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        Self::draw_glyph_run(self, glyph_run, props, draw_mode);
    }
}

/// A cache shared across renders of pages from the same PDF.
// TODO: Allow clearing the cache.
#[derive(Default)]
pub struct RenderCache<'a> {
    pub(crate) interpreter_cache: InterpreterCache<'a>,
    pub(crate) outline_cache: Rc<RefCell<OutlineCache>>,
    pub(crate) glyph_cache: Rc<RefCell<GlyphCache>>,
    /// DFV CHANGE: `image::Sizes`.
    pub(crate) image_sizes: Rc<RefCell<image::Sizes>>,
}

impl<'a> RenderCache<'a> {
    /// DFV CHANGE: the part of it that a [`Context`] takes.
    pub fn interpreter_cache(&self) -> &InterpreterCache<'a> {
        &self.interpreter_cache
    }

    /// Create a new render cache.
    pub fn new() -> Self {
        Self {
            interpreter_cache: InterpreterCache::new(),
            outline_cache: Rc::new(RefCell::new(FxHashMap::default())),
            glyph_cache: Rc::new(RefCell::new(GlyphCache::default())),
            image_sizes: Rc::default(),
        }
    }
}

/// Settings for rendering a page.
#[derive(Clone, Copy)]
pub struct RenderSettings {
    /// Whether all images should forcibly be rendered with bilinear interpolation.
    pub force_image_interpolation: bool,
    /// Coverage threshold above which pixels are painted, or `None` for anti-aliasing.
    pub aliasing_threshold: Option<u8>,
    /// Whether text should be hinted.
    pub hinting: bool,
    /// Whether rasterized glyphs should be cached and reused.
    pub glyph_caching: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            force_image_interpolation: false,
            aliasing_threshold: None,
            hinting: true,
            glyph_caching: true,
        }
    }
}

/// Settings for the output pixmap.
#[derive(Clone, Copy)]
pub struct PixmapSettings {
    /// Horizontal scale factor.
    pub x_scale: f32,
    /// Vertical scale factor.
    pub y_scale: f32,
    /// Background color.
    pub bg_color: AlphaColor<Srgb>,
}

impl Default for PixmapSettings {
    fn default() -> Self {
        Self {
            x_scale: 1.0,
            y_scale: 1.0,
            bg_color: TRANSPARENT,
        }
    }
}

/// Render a page to a pixmap with the given settings.
pub fn render<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    pixmap_settings: &PixmapSettings,
) -> Pixmap {
    let (width, height) = page.render_dimensions();
    let mut ctx = RenderContext::new(
        (width * pixmap_settings.x_scale) as u16,
        (height * pixmap_settings.y_scale) as u16,
    );
    let transform = Affine::scale_non_uniform(
        pixmap_settings.x_scale as f64,
        pixmap_settings.y_scale as f64,
    ) * page.initial_transform(true).to_kurbo();
    render_into(
        page,
        cache,
        interpreter_settings,
        render_settings,
        &mut ctx,
        transform,
        None,
        None,
    );
    ctx.flush();

    let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pixmap,
        &mut vello_cpu::Resources::default(),
        vello_cpu::RasterizerSettings {
            target_init: vello_cpu::TargetInit::Clear(pixmap_settings.bg_color),
            ..Default::default()
        },
    );
    pixmap
}

/// Render a page into the given [`RenderContext`] with the given transform.
// DFV CHANGE: the page needn't live as long as the cache does; and what is plain on it isn't
// put into the context but given back, to be drawn on top of that (`Plain::draw`). With `rows`,
// which begin and end between two rows of tiles, vello has only what is seen in those, and they
// are the same as with all of it. (In coordinates that begin elsewhere it rounds otherwise.)
pub fn render_into<'a>(
    page: &Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    ctx: &mut RenderContext,
    transform: Affine,
    plain: Option<Plain>,
    rows: Option<Range<u16>>,
) -> Option<Plain> {
    let target = Rect::new(0.0, 0.0, ctx.width() as f64, ctx.height() as f64);
    let mut state = Context::new(
        transform,
        target,
        &cache.interpreter_cache,
        page.xref(),
        interpreter_settings.clone(),
    );
    ctx.take_current_state();
    ctx.reset_mask();
    ctx.reset_filter_effect();
    ctx.set_aliasing_threshold(render_settings.aliasing_threshold);

    let global = GlobalState::new(cache, render_settings);
    let mut device = Renderer::new(ctx, &global);
    device.plain = plain;
    device.only(rows);
    let crop_box = page.intersected_crop_box().to_kurbo();
    let [a, b, c, d, _, _] = transform.as_coeffs();
    let axis_aligned = (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0);
    let mapped_crop_box = transform
        .transform_rect_bbox(crop_box)
        .inflate(1.0 / 256.0, 1.0 / 256.0);
    let clip_crop_box = !axis_aligned || !mapped_crop_box.contains_rect(target);

    if clip_crop_box {
        // DFV CHANGE: a clip as any other.
        if axis_aligned {
            Renderer::push_clip_rect(&mut device, &transform.transform_rect_bbox(crop_box));
        } else {
            let path = transform * crop_box.to_path(0.1);
            Renderer::push_clip_path(&mut device, &ClipPath { path, fill: FillRule::NonZero });
        }
    }

    interpret_page(page, &mut state, &mut device);

    if clip_crop_box {
        Renderer::pop_clip(&mut device);
    }
    let mut plain = device.plain;
    plain.iter_mut().for_each(Plain::made);
    plain
}

#[doc(hidden)]
pub fn render_pdf(
    pdf: &Pdf,
    scale: f32,
    settings: InterpreterSettings,
    render_settings: &RenderSettings,
    range: Option<RangeInclusive<usize>>,
) -> Option<Vec<Pixmap>> {
    let cache = RenderCache::new();
    let rendered = pdf
        .pages()?
        .iter()
        .enumerate()
        .flat_map(|(idx, page)| {
            if range.clone().is_some_and(|range| !range.contains(&idx)) {
                return None;
            }

            let pixmap = render(
                page,
                &cache,
                &settings,
                render_settings,
                &PixmapSettings {
                    x_scale: scale,
                    y_scale: scale,
                    bg_color: WHITE,
                },
            );

            Some(pixmap)
        })
        .collect();

    Some(rendered)
}

pub(crate) fn derive_settings(settings: &vello_cpu::RenderSettings) -> vello_cpu::RenderSettings {
    vello_cpu::RenderSettings {
        num_threads: 0,
        ..*settings
    }
}

fn convert_fill_rule(fill_rule: FillRule) -> Fill {
    match fill_rule {
        FillRule::NonZero => Fill::NonZero,
        FillRule::EvenOdd => Fill::EvenOdd,
    }
}

fn convert_blend_mode(blend_mode: BlendMode) -> peniko::BlendMode {
    let mix = match blend_mode {
        BlendMode::Normal => Mix::Normal,
        BlendMode::Multiply => Mix::Multiply,
        BlendMode::Screen => Mix::Screen,
        BlendMode::Overlay => Mix::Overlay,
        BlendMode::Darken => Mix::Darken,
        BlendMode::Lighten => Mix::Lighten,
        BlendMode::ColorDodge => Mix::ColorDodge,
        BlendMode::ColorBurn => Mix::ColorBurn,
        BlendMode::HardLight => Mix::HardLight,
        BlendMode::SoftLight => Mix::SoftLight,
        BlendMode::Difference => Mix::Difference,
        BlendMode::Exclusion => Mix::Exclusion,
        BlendMode::Hue => Mix::Hue,
        BlendMode::Saturation => Mix::Saturation,
        BlendMode::Color => Mix::Color,
        BlendMode::Luminosity => Mix::Luminosity,
    };

    peniko::BlendMode::new(mix, Compose::SrcOver)
}
