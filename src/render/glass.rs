//! Light on a rounded glass surface. The compositor moves the reflection and
//! uses the clip's geometry for the bevel, including during shape changes.

use windows::Foundation::{IReference, TimeSpan};
use windows::Foundation::Numerics::Vector2;
use windows::UI::Color;
use windows::UI::Composition::{
    CompositionLinearGradientBrush, CompositionRadialGradientBrush,
    CompositionRoundedRectangleGeometry, Compositor, ContainerVisual,
};
use windows::core::{HSTRING, Result};

fn white(a: u8) -> Color { Color { R: 246, G: 251, B: 255, A: a } }
fn shade(a: u8) -> Color { Color { R: 5, G: 10, B: 19, A: a } }
fn point(x: f32, y: f32) -> Vector2 { Vector2 { x, y } }

fn gradient(c: &Compositor, stops: &[(f32, Color)]) -> Result<CompositionLinearGradientBrush> {
    let brush = c.CreateLinearGradientBrush()?;
    brush.SetStartPoint(point(0.18, 0.0))?;
    brush.SetEndPoint(point(0.82, 1.0))?;
    let colors = brush.ColorStops()?;
    for &(at, color) in stops {
        colors.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, color)?)?;
    }
    Ok(brush)
}

pub struct Glass {
    layer: ContainerVisual,
    light: CompositionRadialGradientBrush,
    glints: Vec<CompositionRadialGradientBrush>,
    last: Vector2,
    enabled: bool,
    motion: bool,
}

fn focus(cursor: Option<(f32, f32)>) -> Vector2 {
    match cursor {
        None => point(0.21, 0.02),
        Some((x, y)) => point(0.08 + 0.84 * x.clamp(0.0, 1.0), -0.08 + 0.84 * y.clamp(0.0, 1.0)),
    }
}

impl Glass {
    pub fn attach(c: &Compositor, parent: &ContainerVisual, geometry: Option<&CompositionRoundedRectangleGeometry>) -> Result<Self> {
        let full = point(1.0, 1.0);
        let layer = c.CreateContainerVisual()?;
        layer.SetRelativeSizeAdjustment(full)?;
        layer.SetIsVisible(false)?;
        let children = layer.Children()?;
        let body = c.CreateSpriteVisual()?;
        body.SetRelativeSizeAdjustment(full)?;
        body.SetBrush(&gradient(c, &[
            (0.0, white(22)), (0.16, white(4)), (0.41, shade(8)),
            (0.72, shade(19)), (0.94, shade(5)), (1.0, white(15)),
        ])?)?;
        children.InsertAtTop(&body)?;

        let light = c.CreateRadialGradientBrush()?;
        light.SetEllipseCenter(focus(None))?;
        light.SetEllipseRadius(point(0.39, 0.76))?;
        let colors = light.ColorStops()?;
        for (at, alpha) in [(0.0, 31), (0.38, 16), (0.76, 4), (1.0, 0)] {
            colors.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, white(alpha))?)?;
        }
        let reflection = c.CreateSpriteVisual()?;
        reflection.SetRelativeSizeAdjustment(full)?;
        reflection.SetBrush(&light)?;
        children.InsertAtTop(&reflection)?;

        let mut glints = Vec::new();
        if let Some(geo) = geometry {
            let rim = c.CreateShapeVisual()?;
            rim.SetRelativeSizeAdjustment(full)?;
            // The parent clips away the outer half of each concentric stroke.
            let edge = gradient(c, &[
                (0.0, white(155)), (0.24, white(60)), (0.52, white(15)),
                (0.78, white(39)), (1.0, white(112)),
            ])?;
            let inner = gradient(c, &[(0.0, white(9)), (0.5, shade(10)), (1.0, shade(22))])?;
            let lip = gradient(c, &[(0.0, shade(28)), (0.5, white(6)), (1.0, white(29))])?;
            for (width, brush) in [(12.0, &inner), (5.0, &lip), (2.1, &edge)] {
                let stroke = c.CreateSpriteShapeWithGeometry(geo)?;
                stroke.SetStrokeThickness(width)?;
                stroke.SetStrokeBrush(brush)?;
                rim.Shapes()?.Append(&stroke)?;
            }
            // Opposing highlights pick out the curved boundary. The lower one
            // catches a cooler, broader reflection as the light moves away.
            for (index, start) in reflections(focus(None)).into_iter().enumerate() {
                let glint = c.CreateRadialGradientBrush()?;
                glint.SetEllipseCenter(start)?;
                glint.SetEllipseRadius(point(0.34, 0.56))?;
                let stops = glint.ColorStops()?;
                for (at, alpha) in [(0.0, 181), (0.34, 89), (0.68, 24), (1.0, 0)] {
                    let color = if index == 0 { white(alpha) } else {
                        Color { R: 176, G: 219, B: 255, A: alpha / 2 }
                    };
                    stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, color)?)?;
                }
                let stroke = c.CreateSpriteShapeWithGeometry(geo)?;
                stroke.SetStrokeThickness(if index == 0 { 2.8 } else { 4.5 })?;
                stroke.SetStrokeBrush(&glint)?;
                rim.Shapes()?.Append(&stroke)?;
                glints.push(glint);
            }
            children.InsertAtTop(&rim)?;
        }
        parent.Children()?.InsertAtTop(&layer)?;
        Ok(Self { layer, light, glints, last: focus(None), enabled: false, motion: true })
    }

    /// Only the reflected light changes. The backdrop and text stay intact.
    pub(super) fn set_intensity(&self, intensity: f32) -> Result<()> {
        self.layer.SetOpacity(intensity)
    }

    pub fn enable(&mut self, enabled: bool) -> Result<()> {
        if enabled != self.enabled {
            self.layer.SetIsVisible(enabled)?;
            self.enabled = enabled;
        }
        Ok(())
    }

    pub fn follow(&mut self, c: &Compositor, cursor: Option<(f32, f32)>, pace: f32) -> Result<()> {
        if !self.enabled || !self.motion { return Ok(()); }
        let to = focus(cursor);
        if (to.x - self.last.x).abs() + (to.y - self.last.y).abs() < 0.025 { return Ok(()); }
        let move_light = |brush: &CompositionRadialGradientBrush, target: Vector2, period: f32| -> Result<()> {
            let spring = c.CreateSpringVector2Animation()?;
            spring.SetFinalValue(&IReference::from(target))?;
            spring.SetDampingRatio(0.78)?;
            spring.SetPeriod(TimeSpan { duration: (period * pace * 10_000.0) as i64 })?;
            brush.StartAnimation(&HSTRING::from("EllipseCenter"), &spring)
        };
        if let Err(e) = move_light(&self.light, to, 185.0) {
            self.motion = false;
            return Err(e);
        }
        for (glint, target) in self.glints.iter().zip(reflections(to)) {
            move_light(glint, target, 128.0)?;
        }
        self.last = to;
        Ok(())
    }
}

fn reflections(light: Vector2) -> [Vector2; 2] {
    let lift = light.y * 0.18;
    [point(light.x, lift), point(1.0 - light.x, 1.0 - lift)]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn light_stays_near_the_surface_outside_the_hot_zone() {
        assert_eq!(focus(Some((-2.0, 4.0))), focus(Some((0.0, 1.0))));
        assert_ne!(focus(None), focus(Some((0.9, 0.5))));
    }
}
