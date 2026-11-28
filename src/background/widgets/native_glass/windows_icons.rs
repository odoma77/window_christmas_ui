//! Graphics device shared by the dock drawings, and app icons drawn into composition surfaces.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use windows::{
    Foundation::Size,
    Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat},
    UI::Composition::{CompositionGraphicsDevice, CompositionSurfaceBrush, Compositor},
    Win32::{
        Foundation::{HMODULE, POINT},
        Graphics::{
            Direct2D::{
                CLSID_D2D1Shadow,
                Common::{
                    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_PIXEL_FORMAT,
                },
                D2D1_BITMAP_OPTIONS, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
                D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER,
                D2D1_PROPERTY_TYPE_FLOAT, D2D1_PROPERTY_TYPE_VECTOR4, D2D1_ROUNDED_RECT,
                D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Device,
                ID2D1DeviceContext, ID2D1Factory1, ID2D1Image,
            },
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_WEIGHT_SEMI_LIGHT, DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING,
                DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
                DWriteCreateFactory, IDWriteFactory,
            },
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice},
        },
        System::WinRT::Composition::{ICompositionDrawingSurfaceInterop, ICompositorInterop},
    },
    core::{IUnknown, Interface, w},
};

use windows_numerics::Vector2;

use crate::error::{AppError, Result};

/// D3D11 + D2D devices bridged to the compositor, for surfaces we draw ourselves.
pub struct Graphics {
    pub dxgi: IDXGIDevice,
    pub device: CompositionGraphicsDevice,
    /// Factory of the D2D device, for geometries drawn on its surfaces.
    pub factory: ID2D1Factory1,
}

impl Graphics {
    pub fn new(compositor: &Compositor) -> Result<Self> {
        let mut d3d: Option<ID3D11Device> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?
        };
        let d3d = d3d.ok_or("no D3D11 device")?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        let factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let d2d: ID2D1Device = unsafe { factory.CreateDevice(&dxgi)? };
        let device = unsafe {
            compositor
                .cast::<ICompositorInterop>()?
                .CreateGraphicsDevice(&d2d.cast::<IUnknown>()?)?
        };
        Ok(Self {
            dxgi,
            device,
            factory,
        })
    }
}

/// Shadow look, in physical px: blur standard deviation, downward offset, opacity (0..1).
#[derive(Debug, Clone, Copy)]
pub struct ShadowStyle {
    pub blur: f32,
    pub drop: f32,
    pub opacity: f32,
}

/// Single-line white text with a soft shadow, centered in a `width` x `height` px surface and
/// cut with an ellipsis when too long.
#[derive(Debug, Clone, Copy)]
pub struct TextStyle {
    pub width: i32,
    pub height: i32,
    /// Font size in physical px.
    pub size: f32,
    pub bold: bool,
    pub scale: f32,
    /// Thin strokes (large clock digits).
    pub light: bool,
    /// Left-aligned instead of centered.
    pub align_left: bool,
    /// Opacity of the white text (secondary text is dimmer).
    pub alpha: f32,
    /// Draw color glyphs (emoji) in their own colors, without the shadow.
    pub color_font: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            size: 12.0,
            bold: false,
            scale: 1.0,
            light: false,
            align_left: false,
            alpha: 1.0,
            color_font: false,
        }
    }
}

type TextKey = (String, i32, i32, i32, u8, i32);

/// Icon brushes by (file, size in px) and text brushes by content and style; each is drawn
/// once and reused.
pub struct IconCache {
    graphics: Graphics,
    brushes: HashMap<(PathBuf, i32), CompositionSurfaceBrush>,
    texts: HashMap<TextKey, CompositionSurfaceBrush>,
    dwrite: Option<IDWriteFactory>,
}

impl IconCache {
    pub fn new(compositor: &Compositor) -> Result<Self> {
        Ok(Self {
            graphics: Graphics::new(compositor)?,
            brushes: HashMap::new(),
            texts: HashMap::new(),
            dwrite: None,
        })
    }

    pub fn text(
        &mut self,
        compositor: &Compositor,
        text: &str,
        style: TextStyle,
    ) -> Result<CompositionSurfaceBrush> {
        let flags = style.bold as u8
            | (style.light as u8) << 1
            | (style.align_left as u8) << 2
            | (style.color_font as u8) << 3;
        let key = (
            text.to_owned(),
            style.width,
            style.height,
            (style.size * 10.0) as i32,
            flags,
            (style.alpha * 100.0) as i32,
        );
        if let Some(brush) = self.texts.get(&key) {
            return Ok(brush.clone());
        }
        let brush = self.draw_text(compositor, text, style)?;
        self.texts.insert(key, brush.clone());
        Ok(brush)
    }

    /// Forgets the drawn texts (a clock draws new ones every minute).
    pub fn clear_texts(&mut self) {
        self.texts.clear();
    }

    fn draw_text(
        &mut self,
        compositor: &Compositor,
        text: &str,
        style: TextStyle,
    ) -> Result<CompositionSurfaceBrush> {
        if self.dwrite.is_none() {
            self.dwrite = Some(unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? });
        }
        let factory = self.dwrite.as_ref().ok_or("no DirectWrite factory")?;
        let format = unsafe {
            let format = factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                if style.bold {
                    DWRITE_FONT_WEIGHT_SEMI_BOLD
                } else if style.light {
                    DWRITE_FONT_WEIGHT_SEMI_LIGHT
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size,
                w!("en-us"),
            )?;
            format.SetTextAlignment(if style.align_left {
                DWRITE_TEXT_ALIGNMENT_LEADING
            } else {
                DWRITE_TEXT_ALIGNMENT_CENTER
            })?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let ellipsis = factory.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                },
                &ellipsis,
            )?;
            format
        };

        let surface = self.graphics.device.CreateDrawingSurface(
            Size {
                Width: style.width as f32,
                Height: style.height as f32,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            let result = (|| -> Result<()> {
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));
                // transparent surface: grayscale antialiasing (ClearType needs an opaque one)
                dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let utf16: Vec<u16> = text.encode_utf16().collect();
                let (ox, oy) = (offset.x as f32, offset.y as f32);
                let rect = |dy: f32| D2D_RECT_F {
                    left: ox,
                    top: oy + dy,
                    right: ox + style.width as f32,
                    bottom: oy + style.height as f32 + dy,
                };
                let shadow = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.45,
                    },
                    None,
                )?;
                let white = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: style.alpha,
                    },
                    None,
                )?;
                // a color glyph ignores the brush: its shadow would be a second colored copy
                if !style.color_font {
                    dc.DrawText(
                        &utf16,
                        &format,
                        &rect(style.scale.max(1.0)),
                        &shadow,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
                dc.DrawText(
                    &utf16,
                    &format,
                    &rect(0.0),
                    &white,
                    if style.color_font {
                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
                    } else {
                        D2D1_DRAW_TEXT_OPTIONS_NONE
                    },
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                Ok(())
            })();
            interop.EndDraw()?;
            result?;
        }
        Ok(compositor.CreateSurfaceBrushWithSurface(&surface)?)
    }

    pub fn brush(
        &mut self,
        compositor: &Compositor,
        file: &Path,
        size: i32,
    ) -> Result<CompositionSurfaceBrush> {
        let key = (file.to_path_buf(), size);
        if let Some(brush) = self.brushes.get(&key) {
            return Ok(brush.clone());
        }
        let brush = self.draw_icon(compositor, file, size)?;
        self.brushes.insert(key, brush.clone());
        Ok(brush)
    }

    /// Soft shadow of a capsule for a surface of `surface` px, with the capsule itself cut out:
    /// the glass samples what is behind the dock, so a shadow under it would darken the glass.
    pub fn draw_shadow(
        &self,
        compositor: &Compositor,
        surface: (f32, f32),
        capsule: D2D_RECT_F,
        radius: f32,
        style: ShadowStyle,
    ) -> Result<CompositionSurfaceBrush> {
        let ShadowStyle {
            blur,
            drop,
            opacity,
        } = style;
        let drawing = self.graphics.device.CreateDrawingSurface(
            Size {
                Width: surface.0,
                Height: surface.1,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = drawing.cast()?;
        let mut offset = POINT::default();
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            let result = (|| -> Result<()> {
                let (ox, oy) = (offset.x as f32, offset.y as f32);
                let transparent = D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                };
                let black = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    },
                    None,
                )?;
                let rounded = |dx: f32, dy: f32| D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: capsule.left + dx,
                        top: capsule.top + dy,
                        right: capsule.right + dx,
                        bottom: capsule.bottom + dy,
                    },
                    radiusX: radius,
                    radiusY: radius,
                };

                // the capsule shape, drawn offscreen as the shadow source
                let mut props = bitmap_props(D2D1_BITMAP_OPTIONS_TARGET);
                props.dpiX = 96.0;
                let shape = dc.CreateBitmap(
                    D2D_SIZE_U {
                        width: surface.0 as u32,
                        height: surface.1 as u32,
                    },
                    None,
                    0,
                    &props,
                )?;
                let target = dc.GetTarget()?;
                dc.SetTarget(&shape.cast::<ID2D1Image>()?);
                dc.Clear(Some(&transparent));
                dc.FillRoundedRectangle(&rounded(0.0, drop), &black);
                dc.SetTarget(&target);

                let shadow = dc.CreateEffect(&CLSID_D2D1Shadow)?;
                shadow.SetInput(0, &shape.cast::<ID2D1Image>()?, true);
                shadow.SetValue(0, D2D1_PROPERTY_TYPE_FLOAT, bytes(&blur))?;
                let color: [f32; 4] = [0.0, 0.0, 0.0, opacity];
                shadow.SetValue(1, D2D1_PROPERTY_TYPE_VECTOR4, bytes(&color))?;

                dc.Clear(Some(&transparent));
                dc.DrawImage(
                    &shadow.GetOutput()?,
                    Some(&Vector2 { X: ox, Y: oy }),
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );

                // cut out the capsule
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                let clear = dc.CreateSolidColorBrush(&transparent, None)?;
                dc.FillRoundedRectangle(&rounded(ox, oy), &clear);
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
                Ok(())
            })();
            interop.EndDraw()?;
            result?;
        }
        Ok(compositor.CreateSurfaceBrushWithSurface(&drawing)?)
    }

    fn draw_icon(
        &self,
        compositor: &Compositor,
        file: &Path,
        size: i32,
    ) -> Result<CompositionSurfaceBrush> {
        let image = image::open(file)
            .map_err(|e| AppError::from(format!("can't decode icon {file:?}: {e}").as_str()))?
            .to_rgba8();
        let (w, h) = image.dimensions();
        // BGRA, premultiplied alpha
        let mut pixels = image.into_raw();
        for px in pixels.chunks_exact_mut(4) {
            let a = px[3] as u16;
            let (r, g, b) = (px[0] as u16, px[1] as u16, px[2] as u16);
            px[0] = (b * a / 255) as u8;
            px[1] = (g * a / 255) as u8;
            px[2] = (r * a / 255) as u8;
        }

        let surface = self.graphics.device.CreateDrawingSurface(
            Size {
                Width: size as f32,
                Height: size as f32,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut offset = POINT::default();
        unsafe {
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            let props = bitmap_props(D2D1_BITMAP_OPTIONS_NONE);
            let drawn = dc
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: w,
                        height: h,
                    },
                    Some(pixels.as_ptr() as _),
                    w * 4,
                    &props,
                )
                .map(|bitmap| {
                    dc.Clear(Some(&D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    }));
                    // keep the aspect ratio, centered
                    let fit = size as f32 / w.max(h) as f32;
                    let (dw, dh) = (w as f32 * fit, h as f32 * fit);
                    let left = offset.x as f32 + (size as f32 - dw) / 2.0;
                    let top = offset.y as f32 + (size as f32 - dh) / 2.0;
                    dc.DrawBitmap(
                        &bitmap,
                        Some(&D2D_RECT_F {
                            left,
                            top,
                            right: left + dw,
                            bottom: top + dh,
                        }),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    );
                });
            interop.EndDraw()?;
            drawn?;
        }
        Ok(compositor.CreateSurfaceBrushWithSurface(&surface)?)
    }
}

fn bitmap_props(options: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        colorContext: std::mem::ManuallyDrop::new(None),
    }
}

fn bytes<T>(value: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts(value as *const T as *const u8, size_of::<T>()) }
}
