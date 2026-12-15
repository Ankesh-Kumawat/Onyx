//! One level indicator for the edge, music, mixer and quick controls.
//! The visible track is narrower than the pointer target.
use super::painter::Painter;
use crate::config::Rgba;
use crate::layout::RectF;

#[derive(Clone, Copy)]
pub enum Axis { Horizontal, Vertical }

fn geometry(area: RectF, axis: Axis, level: f32) -> (RectF, RectF) {
    let fraction = level.clamp(0.0, 1.0);
    match axis {
        Axis::Vertical => {
            let track = RectF { x: area.x + (area.w - 10.0) * 0.5, w: 10.0, ..area };
            let h = track.h * fraction;
            (track, RectF { y: track.y + track.h - h, h, ..track })
        }
        Axis::Horizontal => {
            let track = RectF { y: area.y + (area.h - 6.0) * 0.5, h: 6.0, ..area };
            (track, RectF { w: track.w * fraction, ..track })
        }
    }
}

pub fn draw(p: &mut Painter, area: RectF, axis: Axis, level: f32, ink: Rgba) {
    let (track, fill) = geometry(area, axis, level);
    let radius = track.w.min(track.h) * 0.5;
    p.round_rect(track, radius, Rgba(ink.0, ink.1, ink.2, 51));
    if fill.w > 0.0 && fill.h > 0.0 {
        if fill.w.min(fill.h) < radius * 2.0 {
            p.push_clip(fill);
            p.round_rect(track, radius, ink);
            p.pop_clip();
        } else {
            p.round_rect(fill, radius, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_fraction_fills_up_or_right_within_the_hit_box() {
        let area = RectF { x: 10.0, y: 20.0, w: 40.0, h: 100.0 };
        let (v, fill) = geometry(area, Axis::Vertical, 0.25);
        assert_eq!((v.x, v.w, fill.y, fill.h), (25.0, 10.0, 95.0, 25.0));
        let (h, fill) = geometry(area, Axis::Horizontal, 0.25);
        assert_eq!((h.y, h.h, fill.x, fill.w), (67.0, 6.0, 10.0, 10.0));
        assert_eq!(geometry(area, Axis::Vertical, -0.5).1.h, 0.0);
        assert_eq!(geometry(area, Axis::Horizontal, 1.5).1.w, area.w);
    }
}
