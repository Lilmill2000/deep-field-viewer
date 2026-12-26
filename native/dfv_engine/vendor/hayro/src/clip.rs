use crate::plain::Clip;
use crate::{Renderer, convert_fill_rule};
use hayro_interpret::{ClipPath, FillRule};
use kurbo::{Affine, BezPath, Rect};

impl Renderer<'_> {
    pub(super) fn push_clip_path_inner(&mut self, clip_path: &BezPath, fill: FillRule) {
        let old_transform = *self.ctx.transform();

        self.ctx.set_fill_rule(convert_fill_rule(fill));
        self.ctx.set_transform(Affine::IDENTITY);
        self.path_in_bounds(clip_path, false); // DFV CHANGE
        self.ctx.push_clip_path(clip_path);

        self.ctx.set_transform(old_transform);
    }

    pub(super) fn push_clip_path(&mut self, clip_path: &ClipPath) {
        self.push_clip_path_inner(&clip_path.path, clip_path.fill);
        // DFV CHANGE
        self.clips.push(match hayro_interpret::path_as_rect(&clip_path.path) {
            Some(rect) => Clip::Soft(rect),
            None => Clip::Path(clip_path.path.clone(), clip_path.fill, self.tiles(&clip_path.path, Affine::IDENTITY, false) as i64),
        });
    }

    pub(super) fn push_clip_rect(&mut self, rect: &Rect) {
        self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
        self.ctx.set_transform(Affine::IDENTITY);
        self.ctx.push_clip_rect(rect);
        self.clips.push(Clip::Rect(*rect)); // DFV CHANGE
    }

    pub(super) fn pop_clip(&mut self) {
        self.clips.pop(); // DFV CHANGE
        self.ctx.pop_clip();
    }
}
