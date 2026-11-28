//! The glass panel (backdrop, tint, sheen, specular rim) and small compositor helpers.

use seelen_core::state::WegGlassMode;
use windows::{
    UI::{Color, Composition::*},
    Win32::{Foundation::HWND, UI::WindowsAndMessaging::*},
};
use windows_numerics::{Vector2, Vector3};

use super::windows_clear::{ClearGlass, ScreenRect};
use crate::error::{Result, ResultLogExt};

/// A glass panel ready to insert in a visual tree.
pub struct GlassPanel {
    /// Clipped to the panel shape: backdrop, tint, sheen, then [`Self::content`].
    pub body: ContainerVisual,
    /// Where the caller adds its own visuals (above the glass, under the rim).
    pub content: ContainerVisual,
    /// Specular rim; insert it above `body`.
    pub rim: ShapeVisual,
    /// Running screen capture when the clear glass is used; keep it alive with the panel.
    pub clear: Option<ClearGlass>,
}

#[derive(Debug, Clone, Copy)]
pub struct GlassSpec {
    pub size: Vector2,
    /// Offset of the panel inside its window.
    pub offset: Vector3,
    pub radius: f32,
    pub glass: WegGlassMode,
    pub scale: f32,
    /// Top-left of the panel on screen (physical px), for the clear glass capture.
    pub screen: (f32, f32),
    /// `false` to never start the screen capture now (e.g. the window is hidden): the clear
    /// glass falls back to acrylic until the panel is built again.
    pub allow_capture: bool,
}

/// Builds the glass of a window. `hwnd` is the window that shows it (excluded from the
/// capture when the clear glass is used).
pub fn glass_panel(c: &Compositor, hwnd: HWND, spec: &GlassSpec) -> Result<GlassPanel> {
    let GlassSpec {
        size,
        offset,
        radius,
        glass,
        scale,
        screen,
        allow_capture,
    } = *spec;

    let body = c.CreateContainerVisual()?;
    body.SetSize(size)?;
    body.SetOffset(offset)?;
    body.SetClip(&c.CreateGeometricClipWithGeometry(&rounded_rect(c, size, radius, 0.0)?)?)?;

    let backdrop = c.CreateSpriteVisual()?;
    backdrop.SetSize(size)?;
    let mut clear = None;
    let tint_alpha = match glass {
        WegGlassMode::Clear if allow_capture => {
            let rect = ScreenRect {
                x: screen.0,
                y: screen.1,
                w: size.X,
                h: size.Y,
            };
            match ClearGlass::start(c, hwnd, rect, scale) {
                Ok(started) => {
                    backdrop.SetBrush(&started.brush)?;
                    clear = Some(started);
                }
                Err(err) => {
                    log::error!("Native glass: clear glass failed, using acrylic: {err:?}");
                    set_capture_exclusion(hwnd, false);
                    backdrop.SetBrush(&c.CreateHostBackdropBrush()?)?;
                }
            }
            14
        }
        WegGlassMode::Clear => {
            set_capture_exclusion(hwnd, false);
            backdrop.SetBrush(&c.CreateHostBackdropBrush()?)?;
            14
        }
        WegGlassMode::Acrylic => {
            set_capture_exclusion(hwnd, false);
            backdrop.SetBrush(&c.CreateHostBackdropBrush()?)?;
            22
        }
    };
    body.Children()?.InsertAtTop(&backdrop)?;

    let tint = c.CreateSpriteVisual()?;
    tint.SetSize(size)?;
    tint.SetBrush(&c.CreateColorBrushWithColor(rgba(255, 255, 255, tint_alpha))?)?;
    body.Children()?.InsertAtTop(&tint)?;

    // Vertical sheen: bright top, faint middle, slight lift at the bottom.
    let sheen = c.CreateSpriteVisual()?;
    sheen.SetSize(size)?;
    sheen.SetBrush(&gradient(
        c,
        Vector2 { X: 0.0, Y: 0.0 },
        Vector2 { X: 0.0, Y: 1.0 },
        &[(0.0, 64), (0.45, 8), (1.0, 22)],
    )?)?;
    body.Children()?.InsertAtTop(&sheen)?;

    let content = c.CreateContainerVisual()?;
    content.SetSize(size)?;
    body.Children()?.InsertAtTop(&content)?;

    // Specular rim, brightest at the top-left.
    let stroke = (1.2 * scale).max(1.0);
    let rim_shape =
        c.CreateSpriteShapeWithGeometry(&rounded_rect(c, size, radius, stroke / 2.0)?)?;
    rim_shape.SetStrokeThickness(stroke)?;
    rim_shape.SetStrokeBrush(&gradient(
        c,
        Vector2 { X: 0.0, Y: 0.0 },
        Vector2 { X: 1.0, Y: 1.0 },
        &[(0.0, 190), (0.5, 36), (1.0, 120)],
    )?)?;
    let rim = c.CreateShapeVisual()?;
    rim.SetSize(size)?;
    rim.SetOffset(offset)?;
    rim.Shapes()?.Append(&rim_shape)?;

    Ok(GlassPanel {
        body,
        content,
        rim,
        clear,
    })
}

/// Clear glass captures the screen, so its window must not appear in its own capture.
pub fn set_capture_exclusion(hwnd: HWND, excluded: bool) {
    let affinity = if excluded {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) }.log_error();
}

pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}

/// Rounded rectangle of `size`, shrunk by `inset` on every side.
pub fn rounded_rect(
    c: &Compositor,
    size: Vector2,
    radius: f32,
    inset: f32,
) -> Result<CompositionRoundedRectangleGeometry> {
    let geometry = c.CreateRoundedRectangleGeometry()?;
    geometry.SetOffset(Vector2 { X: inset, Y: inset })?;
    geometry.SetSize(Vector2 {
        X: size.X - inset * 2.0,
        Y: size.Y - inset * 2.0,
    })?;
    let r = (radius - inset).max(0.0);
    geometry.SetCornerRadius(Vector2 { X: r, Y: r })?;
    Ok(geometry)
}

/// White linear gradient; `stops` are (offset, alpha).
pub fn gradient(
    c: &Compositor,
    start: Vector2,
    end: Vector2,
    stops: &[(f32, u8)],
) -> Result<CompositionLinearGradientBrush> {
    let brush = c.CreateLinearGradientBrush()?;
    brush.SetStartPoint(start)?;
    brush.SetEndPoint(end)?;
    let collection = brush.ColorStops()?;
    for &(offset, alpha) in stops {
        collection.Append(
            &c.CreateColorGradientStopWithOffsetAndColor(offset, rgba(255, 255, 255, alpha))?,
        )?;
    }
    Ok(brush)
}

/// Rounded-clipped solid sprite (placeholders, highlights, indicators).
pub fn rounded_sprite(
    c: &Compositor,
    size: Vector2,
    offset: Vector3,
    radius: f32,
    color: Color,
) -> Result<SpriteVisual> {
    let sprite = c.CreateSpriteVisual()?;
    sprite.SetSize(size)?;
    sprite.SetOffset(offset)?;
    sprite.SetBrush(&c.CreateColorBrushWithColor(color)?)?;
    sprite.SetClip(&c.CreateGeometricClipWithGeometry(&rounded_rect(c, size, radius, 0.0)?)?)?;
    Ok(sprite)
}
