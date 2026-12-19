//! Strokes as they are queued: the path as it came and what to draw it with.
//! The outline is only made where it is drawn.

use super::path::{flat, UPath};
use crate::geom::{Matrix, Rect};
use tiny_skia::{LineCap, LineJoin, Stroke, StrokeDash};

pub struct Pen {
    /// To the space it is stroked in: that of the device, if lines are as
    /// wide there in all directions.
    pub to: Matrix,
    /// From there to the device.
    pub on: Matrix,
    /// Put upright lines on pixels.
    pub snap: bool,
    pub width: f32,
    pub miter: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub dash: Option<StrokeDash>,
    /// Pixels to a unit of the space it is stroked in.
    pub scale: f32,
    /// What can be seen, in the space it is stroked in.
    pub seen: Rect,
}

impl Pen {
    /// What to fill, in the space it is stroked in.
    pub fn outline(&self, path: &UPath) -> Option<UPath> {
        let mut line = path.to_device(&self.to, &self.seen)?;
        if self.snap {
            let mut u = UPath::from_skia(&line);
            u.snap_to_pixels();
            if let Some(q) = u.segment_quad(self.width as f64, self.cap == LineCap::Square).filter(|_| self.dash.is_none() && self.cap != LineCap::Round) {
                return Some(q);
            }
            line = u.to_device(&Matrix::IDENTITY, &self.seen)?;
        }
        if let Some(d) = &self.dash {
            line = line.dash(d, self.scale)?;
        }
        if self.width * self.scale <= 4.0 && self.scale == 1.0 {
            line = flat(&line).unwrap_or(line);
        }
        let pen = Stroke { width: self.width, miter_limit: self.miter, line_cap: self.cap, line_join: self.join, dash: None };
        line.stroke(&pen, self.scale).map(|o| UPath::from_skia(&o))
    }
}
