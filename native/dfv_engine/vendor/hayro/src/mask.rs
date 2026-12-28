use crate::{GlobalState, Renderer, convert_blend_mode, derive_settings};
use hayro_interpret::hayro_syntax::dfv;
use hayro_interpret::{BlendMode, CacheKey, MaskType, SoftMask};
use kurbo::Rect;
use std::ops::Range;
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, PremulRgba8, Srgb};
use vello_cpu::{Mask, Pixmap, RasterizerSettings, RenderSettings};

impl Renderer<'_> {
    pub(super) fn apply_soft_mask(&mut self, mask: Option<&SoftMask<'_>>) {
        let settings = *self.ctx.render_settings();
        let (global, rows) = (self.global, self.rows.clone());
        let mask = mask.map(|m| {
            let width = self.ctx.width();
            let height = self.ctx.height();

            self.soft_mask_cache
                .entry(m.cache_key())
                .or_insert_with(|| draw_soft_mask(m, settings, width, height, rows, global))
                .clone()
        });

        if let Some(mask) = mask {
            self.ctx.set_mask(mask);
        } else {
            self.ctx.reset_mask();
        }
    }

    pub(super) fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'_>>,
        blend_mode: BlendMode,
    ) {
        let settings = *self.ctx.render_settings();
        let (global, rows) = (self.global, self.rows.clone());
        self.ctx.push_layer(
            None,
            Some(convert_blend_mode(blend_mode)),
            Some(opacity),
            // TODO: Deduplicate
            mask.map(|m| {
                let width = self.ctx.width();
                let height = self.ctx.height();

                self.soft_mask_cache
                    .entry(m.cache_key())
                    .or_insert_with(|| draw_soft_mask(&m, settings, width, height, rows, global))
                    .clone()
            }),
            None,
        );
    }

    pub(super) fn pop_transparency_group(&mut self) {
        self.ctx.pop_layer();
    }
}

/// DFV CHANGE: as in `Mask::new_luminance`.
fn luminance(p: PremulRgba8) -> u8 {
    let [r, g, b] = [p.r, p.g, p.b].map(|v| f32::from(v) / 255.);
    ((r * 0.2126 + g * 0.7152 + b * 0.0722) * 255.0 + 0.5) as u8
}

fn draw_soft_mask(
    mask: &SoftMask<'_>,
    settings: RenderSettings,
    width: u16,
    height: u16,
    rows: Option<Range<u16>>,
    global: &GlobalState,
) -> Mask {
    /// The pixels of it that are drawn at once.
    const PART: u32 = 1 << 22;
    // DFV CHANGE: it is kept until the page is drawn, and four times a part of it while that is
    // made. Only the rows that are drawn are, and the others are nothing.
    // It is made at once if there is the memory for that, which is faster, else in parts.
    let size = u64::from(width) * u64::from(height);
    let Range { start, end } = rows.clone().unwrap_or(0..height);
    let map = if mask.transfer_function().is_some() { size } else { 0 };
    let all = end - start;
    let takes = |high: u16| 5 * u64::from(width) * u64::from(high) + if high < height { size } else { 0 } + map;
    dfv::keep(size);
    let part = (PART / u32::from(width).max(1)).next_multiple_of(64).min(all.into()) as u16;
    let high = if part < all && dfv::has_room(takes(all)) { all } else { part };
    dfv::room(takes(high));
    let mut ctx = vello_cpu::RenderContext::new_with(width, height, derive_settings(&settings));
    ctx.set_aliasing_threshold(global.aliasing_threshold);
    let mut renderer = Renderer::new(&mut ctx, global);
    renderer.only(rows.clone());

    let bg_color = mask.background_color().to_rgba();
    let apply_bg = bg_color.to_rgba8() != BLACK.to_rgba8().to_u8_array();

    if apply_bg {
        renderer
            .ctx
            .set_paint(AlphaColor::<Srgb>::new(bg_color.components()));
        renderer
            .ctx
            .fill_rect(&Rect::new(0.0, 0.0, width as f64, height as f64));
        renderer.ctx.push_layer(None, None, None, None, None);
    }

    mask.interpret(&mut renderer);

    if apply_bg {
        renderer.ctx.pop_layer();
    }

    // DFV CHANGE: in parts, not all of it with four numbers a pixel at once.
    renderer.ctx.flush();
    let mut resources = vello_cpu::Resources::default();
    let mut part = |top: u16, high: u16| {
        let mut pix = Pixmap::new(width, high);
        let settings = RasterizerSettings {
            offset: (0, -i32::from(top)),
            ..RasterizerSettings::default()
        };
        renderer.ctx.render_with(&mut pix, &mut resources, settings);
        pix
    };
    let mut rendered_mask = if high == height {
        let pix = part(0, height);
        match mask.mask_type() {
            MaskType::Luminosity => Mask::new_luminance(&pix),
            MaskType::Alpha => Mask::new_alpha(&pix),
        }
    } else {
        let mut data = vec![0; size as usize];
        for top in (start..end).step_by(usize::from(high).max(1)) {
            let pix = part(top, (end - top).min(high));
            let values = data[usize::from(top) * usize::from(width)..].iter_mut().zip(pix.data());
            match mask.mask_type() {
                MaskType::Luminosity => values.for_each(|(v, p)| *v = luminance(*p)),
                MaskType::Alpha => values.for_each(|(v, p)| *v = p.a),
            }
        }
        Mask::from_parts(data, width, height)
    };

    if let Some(transfer_function) = mask.transfer_function() {
        // TODO: Allow deconstructing a mask in Vello CPU.
        let mut map = Vec::with_capacity(
            usize::from(rendered_mask.width()) * usize::from(rendered_mask.height()),
        );

        for y in 0..rendered_mask.height() {
            for x in 0..rendered_mask.width() {
                map.push(rendered_mask.sample(x, y));
            }
        }

        transfer_function.apply_to(&mut map);
        rendered_mask = Mask::from_parts(map, rendered_mask.width(), rendered_mask.height());
    }

    rendered_mask
}
