#[cfg(any(
    feature = "drop-shadow",
    feature = "diffuse-lighting",
    feature = "flood",
    feature = "specular-lighting"
))]
use filtra_types::Color;
#[cfg(feature = "color-matrix")]
use filtra_types::ColorMatrix;
#[cfg(feature = "convolve-matrix")]
use filtra_types::ConvolveMatrix;
#[cfg(any(feature = "diffuse-lighting", feature = "specular-lighting"))]
use filtra_types::LightSource;
#[cfg(feature = "component-transfer")]
use filtra_types::TransferFunction;
#[cfg(feature = "turbulence")]
use filtra_types::TurbulenceType;
use filtra_types::{ColorInterpolation, Filter, Input, Node, Primitive, Rect};

#[cfg(feature = "convolve-matrix")]
use filtra_core::Convolution;
#[cfg(feature = "turbulence")]
use filtra_core::Turbulence;
use filtra_core::{ColorSpace, IntRect};
#[cfg(any(feature = "diffuse-lighting", feature = "specular-lighting"))]
use filtra_core::{Light, Lighting, Reflection};

use crate::Transform;
use crate::plan::{ImageId, Step, Steps};

/// Plans `filter` for a source image covering `bounds`.
pub(crate) fn plan<I>(filter: &Filter<I>, transform: Transform, bounds: IntRect) -> Steps {
    let mut planner = Planner::new(filter, transform, bounds);
    let output = planner.plan_output();

    Steps {
        steps: planner.steps,
        rects: planner.rects,
        output,
    }
}

struct Planner<'a, I> {
    nodes: &'a [Node<I>],
    transform: Transform,
    /// The filter region, clipped to the source.
    region: IntRect,
    subregions: Vec<Rect>,
    /// The outputs of the nodes, followed by `SourceGraphic` and `SourceAlpha`.
    outputs: Vec<Option<Output>>,
    steps: Vec<Step>,
    rects: Vec<IntRect>,
}

#[derive(Clone, Copy)]
struct Output {
    /// The result in `space`.
    image: ImageId,
    space: ColorSpace,
    /// The result in the other color space, if a step needs it.
    converted: Option<ImageId>,
    /// The subregion, not clipped to the filter region.
    #[cfg(feature = "tile")]
    subregion: IntRect,
}

impl<'a, I> Planner<'a, I> {
    fn new(filter: &'a Filter<I>, transform: Transform, bounds: IntRect) -> Self {
        let nodes = filter.nodes();
        Self {
            nodes,
            transform,
            region: transform.covered_pixels(filter.region).intersect(&bounds),
            subregions: filter.subregions(),
            outputs: vec![None; nodes.len() + 2],
            steps: Vec::new(),
            rects: Vec::new(),
        }
    }

    fn plan_output(&mut self) -> ImageId {
        let Some(last) = self.nodes.len().checked_sub(1) else {
            // A filter without primitives makes the element transparent.
            let dst = self.image(IntRect::default());
            self.steps.push(Step::Flood { dst, color: [0; 4] });

            return dst;
        };

        let mut needed = vec![false; self.nodes.len()];
        needed[last] = true;

        for index in (0..self.nodes.len()).rev() {
            if needed[index] {
                for input in &self.nodes[index].inputs {
                    if let Input::Result(input) = *input {
                        needed[input] = true;
                    }
                }
            }
        }

        for index in (0..self.nodes.len()).filter(|&index| needed[index]) {
            self.plan_node(index);
        }

        self.convert(last, ColorSpace::Srgb)
    }

    fn plan_node(&mut self, index: usize) {
        let node = &self.nodes[index];
        let subregion = self.transform.covered_pixels(self.subregions[index]);
        let slots: Vec<usize> = node
            .inputs
            .iter()
            .map(|&input| self.plan_input(input))
            .collect();
        let first = slots.first().map(|&slot| self.outputs[slot].unwrap());

        let interpolation = match node.color_interpolation {
            ColorInterpolation::LinearRgb => ColorSpace::LinearRgb,
            ColorInterpolation::Srgb | ColorInterpolation::Auto => ColorSpace::Srgb,
        };
        // `feOffset`, `feTile` and `feDisplacementMap` move pixels without changing them, so their
        // result stays in the color space of their input (§10). Only the displacement map is read
        // in the primitive's color space (§9.11).
        let space = match (&node.primitive, first) {
            (Primitive::Image(_), _) => ColorSpace::Srgb,
            #[cfg(feature = "flood")]
            (Primitive::Flood(_), _) => ColorSpace::Srgb,
            #[cfg(feature = "offset")]
            (Primitive::Offset(_), Some(first)) => first.space,
            #[cfg(feature = "tile")]
            (Primitive::Tile(_), Some(first)) => first.space,
            #[cfg(feature = "displacement-map")]
            (Primitive::DisplacementMap(_), Some(first)) => first.space,
            _ => interpolation,
        };
        let map = match node.primitive {
            #[cfg(feature = "displacement-map")]
            Primitive::DisplacementMap(_) => Some(1),
            _ => None,
        };
        // Lighting only reads alpha (§9.10, §9.19), which no color space changes.
        let alpha_only = match node.primitive {
            #[cfg(feature = "diffuse-lighting")]
            Primitive::DiffuseLighting(_) => true,
            #[cfg(feature = "specular-lighting")]
            Primitive::SpecularLighting(_) => true,
            _ => false,
        };

        let inputs: Vec<ImageId> = (slots.iter().enumerate())
            .map(|(i, &slot)| {
                if alpha_only {
                    self.outputs[slot].unwrap().image
                } else {
                    let space = if Some(i) == map { interpolation } else { space };
                    self.convert(slot, space)
                }
            })
            .collect();
        let dst = self.image(subregion.intersect(&self.region));
        let step = match (&node.primitive, inputs.as_slice()) {
            #[cfg(feature = "flood")]
            (Primitive::Flood(flood), []) => Step::Flood {
                dst,
                color: premultiplied_rgba8(flood.color.with_opacity(flood.opacity)),
            },
            (Primitive::Image(_), []) => Step::Image { dst, node: index },
            #[cfg(feature = "offset")]
            (Primitive::Offset(offset), &[src]) => {
                let [dx, dy] = self.offset(offset.dx, offset.dy);
                Step::Offset { src, dst, dx, dy }
            }
            #[cfg(feature = "tile")]
            (Primitive::Tile(_), &[src]) => Step::Tile {
                src,
                cell: first.unwrap().subregion,
                dst,
            },
            #[cfg(feature = "merge")]
            (Primitive::Merge(_), srcs) => Step::Merge {
                srcs: srcs.to_vec(),
                dst,
            },
            #[cfg(feature = "composite")]
            (Primitive::Composite(composite), &[src, backdrop]) => Step::Composite {
                src,
                backdrop,
                operator: composite.operator,
                dst,
            },
            #[cfg(feature = "blend")]
            (Primitive::Blend(blend), &[src, backdrop]) => Step::Blend {
                src,
                backdrop,
                mode: blend.mode,
                composite: !blend.no_composite,
                dst,
            },
            #[cfg(feature = "morphology")]
            // A radius that isn't positive disables the primitive, which passes its input on
            // (§9.17). This includes a zero in only one of the two radii, which browsers instead
            // treat as a window of one pixel along that axis.
            (Primitive::Morphology(morphology), &[src])
                if !(morphology.radius_x > 0.0 && morphology.radius_y > 0.0) =>
            {
                Step::Offset {
                    src,
                    dst,
                    dx: 0,
                    dy: 0,
                }
            }
            #[cfg(feature = "morphology")]
            (Primitive::Morphology(morphology), &[src]) => Step::Morphology {
                src,
                dst,
                operator: morphology.operator,
                rx: (morphology.radius_x * self.transform.sx.abs()).round() as u32,
                ry: (morphology.radius_y * self.transform.sy.abs()).round() as u32,
            },
            #[cfg(feature = "turbulence")]
            // Negative values are unsupported (§9.21), and an unsupported value invalidates the
            // whole attribute ("Partial implementations"), which then takes its initial value.
            (Primitive::Turbulence(turbulence), []) => Step::Turbulence {
                dst,
                turbulence: Turbulence {
                    base_frequency: match [turbulence.base_frequency_x, turbulence.base_frequency_y]
                    {
                        [x, y] if x >= 0.0 && y >= 0.0 => {
                            [x / self.transform.sx, y / self.transform.sy]
                        }
                        _ => [0.0; 2],
                    },
                    octaves: u32::try_from(turbulence.num_octaves).unwrap_or(1),
                    seed: turbulence.seed as i64,
                    stitch_tile: turbulence.stitch_tiles.then_some(subregion),
                    fractal_noise: turbulence.kind == TurbulenceType::FractalNoise,
                    origin: [self.transform.tx, self.transform.ty],
                },
            },
            #[cfg(feature = "displacement-map")]
            (Primitive::DisplacementMap(displacement), &[src, map]) => Step::DisplacementMap {
                src,
                map,
                dst,
                scale: [
                    displacement.scale * self.transform.sx,
                    displacement.scale * self.transform.sy,
                ],
                channels: [displacement.x_channel, displacement.y_channel],
            },
            #[cfg(feature = "color-matrix")]
            (Primitive::ColorMatrix(color_matrix), &[src]) => Step::ColorMatrix {
                src,
                dst,
                matrix: matrix(color_matrix),
            },
            #[cfg(feature = "component-transfer")]
            (Primitive::ComponentTransfer(transfer), &[src]) => Step::ComponentTransfer {
                src,
                dst,
                functions: [
                    regions(&transfer.red),
                    regions(&transfer.green),
                    regions(&transfer.blue),
                    regions(&transfer.alpha),
                ],
            },
            #[cfg(feature = "gaussian-blur")]
            (Primitive::GaussianBlur(blur), &[src]) => Step::GaussianBlur {
                src,
                dst,
                std_dev: std_dev([blur.std_dev_x, blur.std_dev_y], self.transform),
            },
            #[cfg(feature = "diffuse-lighting")]
            // TODO: `kernelUnitLength`, which is deprecated (§9.10, §9.19).
            (Primitive::DiffuseLighting(diffuse), &[src]) => Step::Lighting {
                src,
                dst,
                lighting: Lighting {
                    reflection: Reflection::Diffuse {
                        constant: diffuse.diffuse_constant,
                    },
                    surface_scale: diffuse.surface_scale,
                    light: light(diffuse.light_source),
                    color: color_in(diffuse.lighting_color, space),
                    scale: [self.transform.sx, self.transform.sy],
                    origin: [self.transform.tx, self.transform.ty],
                },
            },
            #[cfg(feature = "specular-lighting")]
            (Primitive::SpecularLighting(specular), &[src]) => Step::Lighting {
                src,
                dst,
                lighting: Lighting {
                    reflection: Reflection::Specular {
                        constant: specular.specular_constant,
                        exponent: specular.specular_exponent,
                    },
                    surface_scale: specular.surface_scale,
                    light: light(specular.light_source),
                    color: color_in(specular.lighting_color, space),
                    scale: [self.transform.sx, self.transform.sy],
                    origin: [self.transform.tx, self.transform.ty],
                },
            },
            #[cfg(feature = "convolve-matrix")]
            (Primitive::ConvolveMatrix(convolution), &[src]) => {
                match convolve_matrix(convolution, self.transform) {
                    Some(convolution) => Step::ConvolveMatrix {
                        src,
                        dst,
                        convolution,
                    },
                    None => Step::Offset {
                        src,
                        dst,
                        dx: 0,
                        dy: 0,
                    },
                }
            }
            #[cfg(feature = "drop-shadow")]
            (Primitive::DropShadow(shadow), &[src]) => {
                let [dx, dy] = self.offset(shadow.dx, shadow.dy);
                let source_rect = offset_source(self.rects[dst.0], dx, dy).intersect(&self.region);
                let blurred = self.image(source_rect);
                let colored = self.image(source_rect);
                let shifted = self.image(self.rects[dst.0]);
                let color = shadow.color.with_opacity(shadow.opacity);
                let [r, g, b] = color_in(color, space);
                #[rustfmt::skip]
                let matrix = [
                    0.0, 0.0, 0.0, 0.0, r,
                    0.0, 0.0, 0.0, 0.0, g,
                    0.0, 0.0, 0.0, 0.0, b,
                    0.0, 0.0, 0.0, color.a, 0.0,
                ];

                self.steps.extend([
                    Step::GaussianBlur {
                        src,
                        dst: blurred,
                        std_dev: std_dev([shadow.std_dev_x, shadow.std_dev_y], self.transform),
                    },
                    Step::ColorMatrix {
                        src: blurred,
                        dst: colored,
                        matrix,
                    },
                    Step::Offset {
                        src: colored,
                        dst: shifted,
                        dx,
                        dy,
                    },
                ]);

                Step::Merge {
                    srcs: vec![shifted, src],
                    dst,
                }
            }
            // A node with the wrong number of inputs for its primitive, or with a primitive whose
            // feature is disabled, is transparent.
            _ => Step::Flood { dst, color: [0; 4] },
        };

        self.steps.push(step);
        self.outputs[index] = Some(Output {
            image: dst,
            space,
            converted: None,
            #[cfg(feature = "tile")]
            subregion,
        });
    }

    fn plan_input(&mut self, input: Input) -> usize {
        let slot = match input {
            Input::Result(index) => return index,
            Input::SourceGraphic => self.nodes.len(),
            Input::SourceAlpha => self.nodes.len() + 1,
        };

        if self.outputs[slot].is_none() {
            let dst = self.image(self.region);

            if input == Input::SourceAlpha {
                let source = self.plan_input(Input::SourceGraphic);
                let src = self.outputs[source].unwrap().image;
                self.steps.push(Step::Alpha { src, dst });
            }

            self.outputs[slot] = Some(Output {
                image: dst,
                space: ColorSpace::Srgb,
                converted: None,
                #[cfg(feature = "tile")]
                subregion: self.region,
            });
        }

        slot
    }

    fn convert(&mut self, slot: usize, space: ColorSpace) -> ImageId {
        let output = self.outputs[slot].unwrap();

        if output.space == space {
            return output.image;
        }

        if let Some(converted) = output.converted {
            return converted;
        }

        let dst = self.image(self.rects[output.image.0]);
        self.steps.push(Step::Convert {
            src: output.image,
            dst,
            from: output.space,
            to: space,
        });
        self.outputs[slot].as_mut().unwrap().converted = Some(dst);

        dst
    }

    #[cfg(feature = "offset")]
    fn offset(&self, dx: f32, dy: f32) -> [i64; 2] {
        [
            (dx * self.transform.sx).round() as i64,
            (dy * self.transform.sy).round() as i64,
        ]
    }

    fn image(&mut self, rect: IntRect) -> ImageId {
        self.rects.push(rect);

        ImageId(self.rects.len() - 1)
    }
}

impl Transform {
    fn covered_pixels(self, rect: Rect) -> IntRect {
        let Self { sx, sy, tx, ty } = self;

        if !(rect.width > 0.0 && rect.height > 0.0 && sx.abs() > 0.0 && sy.abs() > 0.0) {
            return IntRect::default();
        }

        let [x0, x1] = [rect.x, rect.x + rect.width].map(|x| x * sx + tx);
        let [y0, y1] = [rect.y, rect.y + rect.height].map(|y| y * sy + ty);

        IntRect::new(
            x0.min(x1).floor() as i32,
            y0.min(y1).floor() as i32,
            x0.max(x1).ceil() as i32,
            y0.max(y1).ceil() as i32,
        )
    }
}

#[cfg(feature = "color-matrix")]
fn matrix(color_matrix: &ColorMatrix) -> [f32; 20] {
    match *color_matrix {
        ColorMatrix::Matrix(matrix) => matrix,
        #[rustfmt::skip]
        ColorMatrix::Saturate(s) => [
            0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0, 0.0,
            0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0, 0.0,
            0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ],
        #[rustfmt::skip]
        ColorMatrix::HueRotate(degrees) => {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let a = |constant: f32, cos_factor: f32, sin_factor: f32| {
                constant + cos * cos_factor + sin * sin_factor
            };

            [
                a(0.213, 0.787, -0.213), a(0.715, -0.715, -0.715), a(0.072, -0.072, 0.928), 0.0, 0.0,
                a(0.213, -0.213, 0.143), a(0.715, 0.285, 0.140), a(0.072, -0.072, -0.283), 0.0, 0.0,
                a(0.213, -0.213, -0.787), a(0.715, -0.715, 0.715), a(0.072, 0.928, 0.072), 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0, 0.0,
            ]
        }
        #[rustfmt::skip]
        ColorMatrix::LuminanceToAlpha => [
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.2126, 0.7152, 0.0722, 0.0, 0.0,
        ],
    }
}

#[cfg(feature = "gaussian-blur")]
// TODO: `edgeMode` other than `none`.
fn std_dev([x, y]: [f32; 2], transform: Transform) -> [f32; 2] {
    // A negative value disables the blur like zero does (§9.14), which browsers apply per axis.
    [
        x.max(0.0) * transform.sx.abs(),
        y.max(0.0) * transform.sy.abs(),
    ]
}

#[cfg(feature = "drop-shadow")]
fn offset_source(rect: IntRect, dx: i64, dy: i64) -> IntRect {
    let back = |edge: i32, delta: i64| {
        i64::from(edge)
            .saturating_sub(delta)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    };

    IntRect::new(
        back(rect.x0, dx),
        back(rect.y0, dy),
        back(rect.x1, dx),
        back(rect.y1, dy),
    )
}

#[cfg(any(feature = "diffuse-lighting", feature = "specular-lighting"))]
fn light(source: LightSource) -> Light {
    match source {
        LightSource::Distant(light) => {
            let (azimuth, elevation) = (light.azimuth.to_radians(), light.elevation.to_radians());

            Light::Distant {
                direction: [
                    azimuth.cos() * elevation.cos(),
                    azimuth.sin() * elevation.cos(),
                    elevation.sin(),
                ],
            }
        }
        LightSource::Point(light) => Light::Point {
            position: [light.x, light.y, light.z],
        },
        LightSource::Spot(light) => {
            let axis = [
                light.points_at_x - light.x,
                light.points_at_y - light.y,
                light.points_at_z - light.z,
            ];
            let length = axis.iter().map(|v| v * v).sum::<f32>().sqrt();

            Light::Spot {
                position: [light.x, light.y, light.z],
                // A light pointing at itself has no direction and lights nothing.
                direction: if length == 0.0 {
                    [0.0; 3]
                } else {
                    axis.map(|v| v / length)
                },
                exponent: light.specular_exponent,
                cone: light
                    .limiting_cone_angle
                    .map(|angle| angle.to_radians().cos()),
            }
        }
    }
}

#[cfg(any(
    feature = "drop-shadow",
    feature = "diffuse-lighting",
    feature = "specular-lighting"
))]
fn color_in(color: Color, space: ColorSpace) -> [f32; 3] {
    [color.r, color.g, color.b].map(|c| match space {
        ColorSpace::Srgb => c.clamp(0.0, 1.0),
        ColorSpace::LinearRgb => srgb_to_linear(c.clamp(0.0, 1.0)),
    })
}

#[cfg(feature = "flood")]
fn premultiplied_rgba8(color: Color) -> [u8; 4] {
    let alpha = color.a.clamp(0.0, 1.0);
    let to_u8 = |value: f32| (value * 255.0 + 0.5) as u8;

    [
        to_u8(color.r.clamp(0.0, 1.0) * alpha),
        to_u8(color.g.clamp(0.0, 1.0) * alpha),
        to_u8(color.b.clamp(0.0, 1.0) * alpha),
        to_u8(alpha),
    ]
}

#[cfg(any(
    feature = "drop-shadow",
    feature = "diffuse-lighting",
    feature = "specular-lighting"
))]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(feature = "convolve-matrix")]
// TODO: `kernelUnitLength`, which is deprecated (§9.9).
fn convolve_matrix(convolution: &ConvolveMatrix, transform: Transform) -> Option<Convolution> {
    // An unsupported value invalidates its attribute ("Partial implementations"), which then
    // takes its initial value.
    let size = match [convolution.order_x, convolution.order_y] {
        [0, _] | [_, 0] => [3, 3],
        size => size,
    };
    let flipped = [transform.sx < 0.0, transform.sy < 0.0];
    let target = [
        (convolution.target_x, size[0], flipped[0]),
        (convolution.target_y, size[1], flipped[1]),
    ]
    .map(|(target, len, flipped)| {
        let target = match target.and_then(|target| u32::try_from(target).ok()) {
            Some(target) if target < len => target,
            _ => len / 2,
        };

        if flipped { len - 1 - target } else { target }
    });

    // A kernel matrix with the wrong number of entries makes the primitive a pass-through (§9.9).
    let len = u64::from(size[0]).checked_mul(u64::from(size[1]));

    if Some(convolution.kernel.len() as u64) != len {
        return None;
    }

    // `f64` keeps the sum of large weights finite.
    let sum: f64 = convolution
        .kernel
        .iter()
        .map(|&weight| f64::from(weight))
        .sum();
    let divisor = match convolution.divisor {
        Some(divisor) if divisor != 0.0 && divisor.is_finite() => f64::from(divisor),
        _ if sum == 0.0 => 1.0,
        _ => sum,
    };
    // The kernel is rotated by 180° relative to the pixels it covers (§9.9), which a flip of the
    // pixels undoes along its axis.
    let index = |i: usize, len: usize, flipped: bool| if flipped { i } else { len - 1 - i };
    let [width, height] = size.map(|len| len as usize);
    let weights = (0..height).flat_map(|row| {
        let row = index(row, height, flipped[1]);

        (0..width).map(move |column| {
            let column = index(column, width, flipped[0]);

            (f64::from(convolution.kernel[row * width + column]) / divisor) as f32
        })
    });

    Some(Convolution {
        size,
        weights: weights.collect(),
        target,
        bias: convolution.bias,
        edge_mode: convolution.edge_mode,
        preserve_alpha: convolution.preserve_alpha,
    })
}

#[cfg(feature = "component-transfer")]
fn regions(function: &TransferFunction) -> Vec<[f32; 2]> {
    match function {
        TransferFunction::Identity => vec![[0.0, 1.0]],
        TransferFunction::Table(values) | TransferFunction::Discrete(values)
            if values.is_empty() =>
        {
            vec![[0.0, 1.0]]
        }
        TransferFunction::Table(values) if values.len() == 1 => vec![[values[0], values[0]]],
        TransferFunction::Table(values) => {
            values.windows(2).map(|pair| [pair[0], pair[1]]).collect()
        }
        TransferFunction::Discrete(values) => values.iter().map(|&value| [value, value]).collect(),
        TransferFunction::Linear { slope, intercept } => vec![[*intercept, slope + intercept]],
        TransferFunction::Gamma {
            amplitude,
            exponent,
            offset,
        } => {
            let gamma = |i: u8| amplitude * (f32::from(i) / 255.0).powf(*exponent) + offset;

            (0..255).map(|i| [gamma(i), gamma(i + 1)]).collect()
        }
    }
}

#[cfg(all(test, feature = "all"))]
mod tests {
    use filtra_types::{Composite, Flood, Merge, Offset, Tile};

    use super::*;

    const BOUNDS: IntRect = IntRect::new(0, 0, 100, 100);
    const IDENTITY: Transform = Transform::new(1.0, 1.0, 0.0, 0.0);

    #[test]
    fn connects_inputs() {
        let mut filter = filter();
        let shifted = filter.push(srgb(offset(), [Input::SourceGraphic]));
        let flooded = filter.push(srgb(flood(), []));
        let composited = filter.push(srgb(
            Primitive::Composite(Composite::default()),
            [shifted, flooded],
        ));
        filter.push(srgb(
            Primitive::Merge(Merge),
            [Input::SourceAlpha, Input::SourceAlpha, composited],
        ));

        let plan = plan(&filter, IDENTITY, BOUNDS);
        let source_alpha = single(&plan, |step| matches!(step, Step::Alpha { .. }));
        let flooded = single(&plan, |step| matches!(step, Step::Flood { .. }));

        let Step::Offset {
            src, dst: shifted, ..
        } = *single(&plan, |step| matches!(step, Step::Offset { .. }))
        else {
            unreachable!()
        };
        assert!(source_alpha.reads().eq([src]));

        let Step::Composite {
            src,
            backdrop,
            dst: composited,
            ..
        } = *single(&plan, |step| matches!(step, Step::Composite { .. }))
        else {
            unreachable!()
        };
        assert_eq!((src, backdrop), (shifted, flooded.writes()));

        let Step::Merge { srcs, dst } = single(&plan, |step| matches!(step, Step::Merge { .. }))
        else {
            unreachable!()
        };
        let alpha = source_alpha.writes();
        assert_eq!(*srcs, [alpha, alpha, composited]);
        assert_eq!(plan.output, *dst);
    }

    #[test]
    fn skips_unused_nodes_and_inputs() {
        let mut filter = filter();
        filter.push(srgb(flood(), []));
        filter.push(srgb(offset(), [Input::SourceGraphic]));

        let plan = plan(&filter, IDENTITY, BOUNDS);
        assert!(
            !plan
                .steps
                .iter()
                .any(|step| matches!(step, Step::Flood { .. } | Step::Alpha { .. }))
        );
    }

    #[test]
    fn converts_each_value_once_between_spaces() {
        let mut filter = filter();
        let mut node = Node::new(
            Primitive::Merge(Merge),
            [Input::SourceGraphic, Input::SourceGraphic],
        );
        node.color_interpolation = ColorInterpolation::LinearRgb;
        let merged = filter.push(node);
        filter.push(srgb(
            Primitive::Merge(Merge),
            [merged, Input::SourceGraphic],
        ));

        // `SourceGraphic` is converted once for both reads and read as it is in sRGB, and the
        // sRGB result needs no final conversion.
        let plan = plan(&filter, IDENTITY, BOUNDS);
        let conversions: Vec<(ColorSpace, ColorSpace)> = (plan.steps.iter())
            .filter_map(|step| match *step {
                Step::Convert { from, to, .. } => Some((from, to)),
                _ => None,
            })
            .collect();

        assert_eq!(
            conversions,
            [
                (ColorSpace::Srgb, ColorSpace::LinearRgb),
                (ColorSpace::LinearRgb, ColorSpace::Srgb),
            ]
        );
    }

    #[test]
    fn offset_tile_and_flood_keep_their_space() {
        let inputs = [
            vec![Input::SourceGraphic],
            vec![Input::SourceGraphic],
            vec![],
        ];
        let primitives = [offset(), Primitive::Tile(Tile), flood()];

        for (primitive, inputs) in primitives.into_iter().zip(inputs) {
            let mut filter = filter();
            filter.push(Node::new(primitive, inputs));

            let plan = plan(&filter, IDENTITY, BOUNDS);
            assert!(
                !plan
                    .steps
                    .iter()
                    .any(|step| matches!(step, Step::Convert { .. }))
            );
        }
    }

    #[test]
    fn transparent_results_are_empty() {
        let mut empty_region = Filter::new(Rect::new(0.0, 0.0, 0.0, 100.0));
        empty_region.push(srgb(offset(), [Input::SourceGraphic]));

        let mut chain = filter();
        chain.push(srgb(offset(), [Input::SourceGraphic]));

        for (filter, transform) in [
            (&filter(), IDENTITY),
            (&empty_region, IDENTITY),
            (&chain, Transform::new(0.0, 1.0, 0.0, 0.0)),
        ] {
            let plan = plan(filter, transform, BOUNDS);
            assert!(plan.rects[plan.output.0].is_empty());
        }
    }

    fn filter() -> Filter<()> {
        Filter::new(Rect::new(0.0, 0.0, 100.0, 100.0))
    }

    fn flood() -> Primitive<()> {
        Primitive::Flood(Flood::default())
    }

    fn offset() -> Primitive<()> {
        Primitive::Offset(Offset { dx: 1.0, dy: 1.0 })
    }

    fn srgb(primitive: Primitive<()>, inputs: impl IntoIterator<Item = Input>) -> Node<()> {
        let mut node = Node::new(primitive, inputs);
        node.color_interpolation = ColorInterpolation::Srgb;

        node
    }

    fn single(plan: &Steps, kind: impl Fn(&Step) -> bool) -> &Step {
        let mut steps = plan.steps.iter().filter(|step| kind(step));
        let step = steps.next().unwrap();

        assert!(steps.next().is_none());

        step
    }
}
