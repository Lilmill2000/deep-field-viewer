use crate::Renderer;
use hayro_interpret::Paint;
use hayro_interpret::hayro_syntax::dfv::{bytes, keep};
use hayro_interpret::encode::{EncodedShadingType, texture_dimensions};
use hayro_interpret::gradient::SvgGradientKind;
use hayro_interpret::pattern::Pattern;
use hayro_interpret::util::x_y_advances;
use kurbo::{Affine, BezPath, Rect};
use std::ops::Range;
use std::sync::Arc;
use vello_cpu::color::palette::css::TRANSPARENT;
use vello_cpu::color::{AlphaColor, DynamicColor, Srgb};
use vello_cpu::peniko::{ColorStop, Gradient, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, PaintType, PixelMetadata, Pixmap, peniko};

impl Renderer<'_> {
    #[must_use]
    pub(super) fn set_paint(
        &mut self,
        paint: &Paint<'_>,
        path_bbox: &dyn Fn() -> Rect, // DFV CHANGE: not `impl`, one of it in the program, not six.
        is_stroke: bool,
    ) -> Option<BezPath> {
        let mut paint_transform = Affine::IDENTITY;
        let mut clip_path = None;

        let paint: PaintType = match paint.clone() {
            Paint::Color(c) => {
                let c = c.to_rgba().to_rgba8();
                AlphaColor::from_rgba8(c[0], c[1], c[2], c[3]).into()
            }
            Paint::Pattern(p) => {
                let path_transform = *self.ctx.transform();
                let bbox = {
                    let mut bbox = path_transform.transform_rect_bbox(path_bbox());

                    if is_stroke {
                        let (a1, a2) = x_y_advances(&path_transform);
                        let factor = a1.length().max(a2.length()) * self.ctx.stroke().width;
                        bbox = bbox.inflate(factor, factor);
                    }

                    bbox.intersect(Rect::new(
                        0.0,
                        0.0,
                        self.ctx.width() as f64,
                        self.ctx.height() as f64,
                    ))
                };

                match *p {
                    Pattern::Shading(s) => {
                        const NATIVE_GRADIENT_TOLERANCE: f32 = 0.01;

                        clip_path = s.shading.clip_path.clone();
                        let encoded = s.encode();

                        if let EncodedShadingType::RadialAxial(gradient) = &encoded.shading_type
                            && let Some(native) =
                                gradient.as_svg_gradient(&encoded, NATIVE_GRADIENT_TOLERANCE)
                        {
                            paint_transform = path_transform.inverse() * native.transform;

                            let stops = native
                                .stops
                                .iter()
                                .map(|stop| ColorStop {
                                    offset: stop.offset,
                                    color: DynamicColor::from_alpha_color(AlphaColor::<Srgb>::new(
                                        stop.color,
                                    )),
                                })
                                .collect::<Vec<_>>();

                            let gradient = match native.kind {
                                SvgGradientKind::Linear { start, end } => {
                                    Gradient::new_linear(start, end)
                                }
                                SvgGradientKind::Radial {
                                    start_center,
                                    start_radius,
                                    end_center,
                                    end_radius,
                                } => Gradient::new_two_point_radial(
                                    start_center,
                                    start_radius,
                                    end_center,
                                    end_radius,
                                ),
                            }
                            .with_extend(peniko::Extend::Pad)
                            .with_stops(stops.as_slice());

                            PaintType::Gradient(gradient)
                        } else {
                            let bbox = bbox.expand();
                            let (width, _) = texture_dimensions(bbox, 1.0);
                            // DFV CHANGE: of its pixels only those are kept that are in the rows that are
                            // drawn, none if it isn't (`Renderer::unseen`).
                            let rows = if self.unseen {
                                0..0
                            } else {
                                self.rows_of(bbox, &path_transform)
                            };
                            let (mut image, mut n) = (Vec::new(), 0);
                            let mut may_have_transparency = false;
                            if self.unseen {
                                image.push(TRANSPARENT.premultiply().to_rgba8());
                            } else {
                                let wide = width as usize;
                                keep(bytes(width, rows.end - rows.start, 4));
                                image.reserve_exact(wide * (rows.end - rows.start) as usize);
                                let these = rows.start as usize * wide..rows.end as usize * wide;
                                encoded.sample_texture(bbox, 1.0, |sample| {
                                    let pixel =
                                        AlphaColor::<Srgb>::new(sample).premultiply().to_rgba8();
                                    may_have_transparency |= pixel.a != 255;
                                    if these.contains(&n) {
                                        image.push(pixel);
                                    }
                                    n += 1;
                                });
                            }
                            let (width, height) = if self.unseen { (1, 1) } else { (width, rows.end - rows.start) };
                            paint_transform = path_transform.inverse()
                                * Affine::translate((bbox.x0, bbox.y0 + f64::from(rows.start)));

                            let pixmap = Pixmap::from_parts(
                                bytemuck::cast_vec(image),
                                width as u16,
                                height as u16,
                                PixelMetadata {
                                    may_have_transparency,
                                    ..Default::default()
                                },
                            );

                            let image = Image {
                                image: ImageSource::Pixmap(Arc::new(pixmap)),
                                sampler: ImageSampler {
                                    x_extend: peniko::Extend::Pad,
                                    y_extend: peniko::Extend::Pad,
                                    quality: ImageQuality::Medium,
                                    alpha: 1.0,
                                },
                            };

                            PaintType::Image(image)
                        }
                    }
                    Pattern::Tiling(t) => {
                        let (image, transform) = self.tiling_paint(&t, bbox);
                        paint_transform = path_transform.inverse() * transform;

                        PaintType::Image(image)
                    }
                }
            }
        };

        self.ctx.set_paint_transform(paint_transform);
        self.ctx.set_paint(paint);

        clip_path
    }

    /// DFV CHANGE: which rows of a picture as large as `bbox`, whole pixels of the page, are in those
    /// that are drawn. All of them if vello might lay the picture on the page otherwise without the
    /// others: with a transform that undoes `on` well enough it takes each pixel as it is, from
    /// the nearest or, a trillionth of a pixel beside it, from two with the weights 255 and 0.
    fn rows_of(&self, bbox: Rect, on: &Affine) -> Range<u32> {
        let high = bbox.height().max(1.0);
        let all = 0..high as u32;
        let Some(rows) = &self.rows else { return all };
        let from = (f64::from(rows.start) - bbox.y0).clamp(0.0, high - 1.0);
        let to = (f64::from(rows.end) - bbox.y0).clamp(from + 1.0, high);
        let as_it_is = |y: f64| {
            let [a, b, c, d, e, f] = (*on * (on.inverse() * Affine::translate((bbox.x0, y)))).as_coeffs();
            [a - 1.0, b, c, d - 1.0, e - bbox.x0, f - y].iter().all(|v| v.abs() < 1e-9)
        };
        if as_it_is(bbox.y0) && as_it_is(bbox.y0 + from) { from as u32..to as u32 } else { all }
    }
}
