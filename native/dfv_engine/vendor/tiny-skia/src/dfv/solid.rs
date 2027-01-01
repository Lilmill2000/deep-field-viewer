// DFV CHANGE (new file): one colour over the canvas, the commonest paint, without the pipeline.
// The arithmetic is the low-precision pipeline's (`UniformColor`, `Scale1Float` or `Lerp1Float`,
// `SourceOver`, `Store`), which is all of the form `d * keep / 256 + add`.

use super::fill::Spans;
use crate::alpha_runs::AlphaRun;
use crate::blitter::Blitter;
use crate::color::AlphaU8;
use crate::geom::ScreenIntRect;
use crate::pixmap::SubPixmapMut;
use crate::{BlendMode, Color, ColorSpace, LengthU32, Paint, PremultipliedColorU8, Shader};

pub(crate) struct SolidBlitter<'a, 'b> {
    pixmap: &'a mut SubPixmapMut<'b>,
    color: [u16; 4],
    whole: PremultipliedColorU8,
    opaque: bool,
}

impl<'a, 'b> SolidBlitter<'a, 'b> {
    /// Whether a paint is one of these.
    pub fn takes(paint: &Paint) -> bool {
        matches!(paint.shader, Shader::SolidColor(_))
            && matches!(paint.blend_mode, BlendMode::SourceOver | BlendMode::Clear)
            && paint.colorspace == ColorSpace::Linear
            && !paint.force_hq_pipeline
    }

    pub fn new(paint: &Paint, pixmap: &'a mut SubPixmapMut<'b>) -> Self {
        let Shader::SolidColor(color) = paint.shader else {
            unreachable!()
        };
        // Nothing at all replaces what is there as an opaque colour does.
        let clear = paint.blend_mode == BlendMode::Clear;
        let color = if clear { Color::TRANSPARENT } else { color }.premultiply();
        let part = |v: f32| (v * 255.0 + 0.5) as u16;
        SolidBlitter {
            pixmap,
            color: [
                part(color.red()),
                part(color.green()),
                part(color.blue()),
                part(color.alpha()),
            ],
            whole: color.to_color_u8(),
            opaque: clear || paint.shader.is_opaque(),
        }
    }
}

impl Spans for SolidBlitter<'_, '_> {
    #[inline(always)]
    fn span(&mut self, x: u32, y: u32, len: u32, alpha: u8) {
        let start = self.pixmap.offset(x as usize, y as usize);
        let pixels = &mut self.pixmap.pixels_mut()[start..start + len as usize];
        let alpha = u16::from(alpha);
        if self.opaque {
            if alpha == 255 {
                pixels.fill(self.whole);
                return;
            }
            // d + (s - d) * alpha
            let add = self.color.map(|s| s * alpha + 255);
            mix(pixels, 255 - alpha, add, [0; 4]);
        } else {
            let mut color = self.color;
            if alpha != 255 {
                color = color.map(|s| (s * alpha + 255) >> 8);
            }
            mix(pixels, 255 - color[3], [255; 4], color);
        }
    }
}

/// `(d * keep + add) / 256 + plus`
#[inline(always)]
fn mix(pixels: &mut [PremultipliedColorU8], keep: u16, add: [u16; 4], plus: [u16; 4]) {
    if pixels.len() < 8 {
        for p in pixels {
            *p = mixed(*p, keep, add, plus);
        }
    } else {
        mix_many(pixels, keep, add, plus);
    }
}

#[inline(always)]
fn mixed(
    p: PremultipliedColorU8,
    keep: u16,
    add: [u16; 4],
    plus: [u16; 4],
) -> PremultipliedColorU8 {
    let d = [p.red(), p.green(), p.blue(), p.alpha()];
    let v = |i: usize| (((u16::from(d[i]) * keep + add[i]) >> 8) + plus[i]) as u8;
    PremultipliedColorU8::from_rgba_unchecked(v(0), v(1), v(2), v(3))
}

/// The function as it is and compiled for AVX2, which is taken where the processor has it.
macro_rules! widest {
    (fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $body:block) => {
        #[inline(never)]
        fn $name($($arg: $ty),*) {
            #[inline(always)]
            fn plain($($arg: $ty),*) $body

            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2")]
                fn wide($($arg: $ty),*) {
                    plain($($arg),*)
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    // Safety: the processor has AVX2.
                    #[allow(unsafe_code)]
                    return unsafe { wide($($arg),*) };
                }
            }
            plain($($arg),*)
        }
    };
}
pub(crate) use widest;

widest! {
    fn mix_many(pixels: &mut [PremultipliedColorU8], keep: u16, add: [u16; 4], plus: [u16; 4]) {
        let bytes: &mut [u8] = bytemuck::cast_slice_mut(pixels);
        let adds: [u16; 32] = core::array::from_fn(|i| add[i % 4]);
        let more: [u16; 32] = core::array::from_fn(|i| plus[i % 4]);
        let mut chunks = bytes.chunks_exact_mut(32);
        for chunk in &mut chunks {
            for i in 0..32 {
                chunk[i] = (((u16::from(chunk[i]) * keep + adds[i]) >> 8) + more[i]) as u8;
            }
        }
        for (i, d) in chunks.into_remainder().iter_mut().enumerate() {
            *d = (((u16::from(*d) * keep + adds[i]) >> 8) + more[i]) as u8;
        }
    }
}

/// For hairlines and rectangles.
impl Blitter for SolidBlitter<'_, '_> {
    fn blit_h(&mut self, x: u32, y: u32, width: LengthU32) {
        self.span(x, y, width.get(), 255);
    }

    fn blit_anti_h(&mut self, mut x: u32, y: u32, aa: &mut [AlphaU8], runs: &mut [AlphaRun]) {
        let mut at = 0;
        while let Some(run) = runs[at] {
            let len = u32::from(run.get());
            if aa[at] != 0 {
                self.span(x, y, len, aa[at]);
            }
            x += len;
            at += len as usize;
        }
    }

    fn blit_v(&mut self, x: u32, y: u32, height: LengthU32, alpha: AlphaU8) {
        for y in y..y + height.get() {
            self.span(x, y, 1, alpha);
        }
    }

    fn blit_anti_h2(&mut self, x: u32, y: u32, alpha0: AlphaU8, alpha1: AlphaU8) {
        self.span(x, y, 1, alpha0);
        if x + 1 < self.pixmap.size.width() {
            self.span(x + 1, y, 1, alpha1);
        }
    }

    fn blit_anti_v2(&mut self, x: u32, y: u32, alpha0: AlphaU8, alpha1: AlphaU8) {
        self.span(x, y, 1, alpha0);
        self.span(x, y + 1, 1, alpha1);
    }

    fn blit_rect(&mut self, rect: &ScreenIntRect) {
        for y in rect.y()..rect.bottom() {
            self.span(rect.x(), y, rect.width(), 255);
        }
    }
}
