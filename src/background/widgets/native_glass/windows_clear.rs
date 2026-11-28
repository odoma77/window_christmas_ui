//! Clear glass: the screen behind the dock is captured with Windows.Graphics.Capture and redrawn
//! with Direct2D (light blur + edge refraction through a displacement map). Ported from
//! `glass-dock-proto`; see its RESULTS.md for the measured cost.
//!
//! The dock window is excluded from capture. Frames whose dirty regions do not touch the capsule
//! are skipped, and so is the dirty region produced by our own redraw (exactly the capsule rect),
//! which would otherwise redraw forever.

use std::{cell::RefCell, rc::Rc};

use windows::{
    Foundation::{Size, TypedEventHandler},
    Graphics::{
        Capture::{
            Direct3D11CaptureFramePool, GraphicsCaptureDirtyRegionMode, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXAlphaMode, DirectXPixelFormat},
        RectInt32,
    },
    UI::Composition::{CompositionDrawingSurface, CompositionSurfaceBrush, Compositor},
    Win32::{
        Foundation::{HWND, POINT},
        Graphics::{
            Direct2D::{
                CLSID_D2D1DisplacementMap, CLSID_D2D1GaussianBlur, CLSID_D2D12DAffineTransform,
                Common::{
                    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
                    D2D1_COMPOSITE_MODE_SOURCE_COPY, D2D1_PIXEL_FORMAT,
                },
                D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_PROPERTY_TYPE, D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT,
                D2D1_PROPERTY_TYPE_MATRIX_3X2, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1Effect,
                ID2D1Image,
            },
            Direct3D11::ID3D11Texture2D,
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGISurface},
            Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromWindow},
        },
        System::WinRT::{
            Composition::ICompositionDrawingSurfaceInterop,
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::Interface,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::error::{Result, ResultLogExt};

/// Blur standard deviation and maximum edge refraction, in DIP.
const BLUR_DIP: f32 = 1.5;
const REFRACTION_DIP: f32 = 16.0;

/// Capsule rectangle in physical pixels of the captured monitor (primary, origin 0,0).
#[derive(Clone, Copy)]
pub struct ScreenRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub struct ClearGlass {
    pub brush: CompositionSurfaceBrush,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
}

impl Drop for ClearGlass {
    fn drop(&mut self) {
        self.session.Close().log_error();
        self.pool.Close().log_error();
    }
}

/// The pool is not free-threaded: FrameArrived is raised on the dock thread's dispatcher queue,
/// so the wrapped state never crosses threads.
struct SameThread<T>(T);
unsafe impl<T> Send for SameThread<T> {}
impl<T> SameThread<T> {
    // A method (not field access) so closures capture the whole wrapper.
    fn get(&self) -> &T {
        &self.0
    }
}

struct Renderer {
    surface: CompositionDrawingSurface,
    rect: ScreenRect,
    blur: f32,
    shift: f32,
    displacement: Option<ID2D1Bitmap1>,
}

impl ClearGlass {
    pub fn start(
        compositor: &Compositor,
        hwnd: HWND,
        rect: ScreenRect,
        scale: f32,
    ) -> Result<Self> {
        super::windows_paint::set_capture_exclusion(hwnd, true);

        let graphics = super::windows_icons::Graphics::new(compositor)?;
        let dxgi = graphics.dxgi.clone();
        let surface = graphics.device.CreateDrawingSurface(
            Size {
                Width: rect.w,
                Height: rect.h,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;

        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
        let item: GraphicsCaptureItem = unsafe {
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?
                .CreateForMonitor(monitor)?
        };
        let winrt_device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let pool = Direct3D11CaptureFramePool::Create(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            item.Size()?,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session
            .SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly)
            .log_error();

        let renderer = Rc::new(RefCell::new(Renderer {
            surface,
            rect,
            blur: BLUR_DIP * scale,
            shift: REFRACTION_DIP * scale,
            displacement: None,
        }));
        let first = Rc::new(RefCell::new(true));
        let state = SameThread((renderer, first));
        pool.FrameArrived(&TypedEventHandler::new(
            move |pool: windows_core::Ref<Direct3D11CaptureFramePool>, _| {
                let (renderer, first) = state.get();
                let Some(pool) = pool.as_ref() else {
                    return Ok(());
                };
                let frame = pool.TryGetNextFrame()?;
                let mut renderer = renderer.borrow_mut();
                let is_first = std::mem::replace(&mut *first.borrow_mut(), false);
                if !is_first && !touches(&frame.DirtyRegions(), renderer.rect) {
                    return Ok(());
                }
                let texture: ID3D11Texture2D = unsafe {
                    frame
                        .Surface()?
                        .cast::<IDirect3DDxgiInterfaceAccess>()?
                        .GetInterface()?
                };
                if let Err(err) = renderer.draw(&texture.cast::<IDXGISurface>()?) {
                    log::error!("Native dock: clear glass draw failed: {err:?}");
                }
                Ok(())
            },
        ))?;
        session.StartCapture()?;

        Ok(Self {
            brush,
            session,
            pool,
        })
    }
}

impl Renderer {
    fn draw(&mut self, screen: &IDXGISurface) -> Result<()> {
        let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
        let mut offset = POINT::default();
        let dc: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset)? };
        let result = self.draw_into(&dc, screen, offset);
        unsafe { interop.EndDraw()? };
        result
    }

    fn draw_into(
        &mut self,
        dc: &ID2D1DeviceContext,
        screen: &IDXGISurface,
        offset: POINT,
    ) -> Result<()> {
        unsafe {
            if self.displacement.is_none() {
                self.displacement = Some(create_displacement_map(dc, self.rect, self.shift)?);
            }
            let source = dc.CreateBitmapFromDxgiSurface(screen, None)?;

            // Move the capsule area of the screen to the origin.
            let translate = dc.CreateEffect(&CLSID_D2D12DAffineTransform)?;
            translate.SetInput(0, &source.cast::<ID2D1Image>()?, true);
            let matrix = Matrix3x2 {
                M11: 1.0,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: -self.rect.x,
                M32: -self.rect.y,
            };
            set(&translate, 2, D2D1_PROPERTY_TYPE_MATRIX_3X2, bytes(&matrix))?;

            let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            blur.SetInput(0, &translate.GetOutput()?, true);
            set(&blur, 0, D2D1_PROPERTY_TYPE_FLOAT, bytes(&self.blur))?;

            // Edge refraction: the displacement map pulls samples inward near the rim.
            let refract = dc.CreateEffect(&CLSID_D2D1DisplacementMap)?;
            refract.SetInput(0, &blur.GetOutput()?, true);
            let map = self.displacement.as_ref().ok_or("no displacement map")?;
            refract.SetInput(1, &map.cast::<ID2D1Image>()?, true);
            let scale = self.shift * 2.0;
            set(&refract, 0, D2D1_PROPERTY_TYPE_FLOAT, bytes(&scale))?;
            set(&refract, 1, D2D1_PROPERTY_TYPE_ENUM, bytes(&0u32))?; // X <- red
            set(&refract, 2, D2D1_PROPERTY_TYPE_ENUM, bytes(&1u32))?; // Y <- green

            dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            let target = Vector2 {
                X: offset.x as f32,
                Y: offset.y as f32,
            };
            let area = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: self.rect.w,
                bottom: self.rect.h,
            };
            dc.DrawImage(
                &refract.GetOutput()?,
                Some(&target),
                Some(&area),
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_COPY,
            );
        }
        Ok(())
    }
}

fn set(effect: &ID2D1Effect, index: u32, kind: D2D1_PROPERTY_TYPE, data: &[u8]) -> Result<()> {
    unsafe { effect.SetValue(index, kind, data)? };
    Ok(())
}

fn bytes<T>(value: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts(value as *const T as *const u8, size_of::<T>()) }
}

fn touches(
    regions: &windows_core::Result<windows_collections::IVectorView<RectInt32>>,
    rect: ScreenRect,
) -> bool {
    // Without dirty-region support, redraw every frame.
    let Ok(regions) = regions else {
        return true;
    };
    let pad = 8.0;
    // Our own redraw is reported as a dirty region exactly the size of the capsule even though
    // the window is excluded from capture; reacting to it would redraw forever.
    let is_own_echo = |r: &RectInt32| {
        (r.X as f32 - rect.x).abs() <= 1.0
            && (r.Y as f32 - rect.y).abs() <= 1.0
            && (r.Width as f32 - rect.w).abs() <= 1.0
            && (r.Height as f32 - rect.h).abs() <= 1.0
    };
    regions.into_iter().filter(|r| !is_own_echo(r)).any(|r| {
        (r.X as f32) < rect.x + rect.w + pad
            && ((r.X + r.Width) as f32) > rect.x - pad
            && (r.Y as f32) < rect.y + rect.h + pad
            && ((r.Y + r.Height) as f32) > rect.y - pad
    })
}

/// Displacement map for a capsule (stadium) shape. Red/green encode the sampling offset
/// (0.5 = none). Inside a band near the rim, samples are pulled toward the center along the
/// edge normal, strongest at the rim: a convex-lens look.
fn create_displacement_map(
    dc: &ID2D1DeviceContext,
    rect: ScreenRect,
    shift: f32,
) -> Result<ID2D1Bitmap1> {
    let (w, h) = (rect.w as usize, rect.h as usize);
    let radius = rect.h / 2.0;
    let band = radius * 0.55;
    let mut pixels = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let cx = px.clamp(radius, rect.w - radius);
            let (vx, vy) = (px - cx, py - radius);
            let len = (vx * vx + vy * vy).sqrt();
            let depth = radius - len; // distance from the rim, inward
            let (mut dx, mut dy) = (0.0, 0.0);
            if len > 0.0 && depth < band {
                let t = (1.0 - depth.max(0.0) / band).powi(2);
                dx = -vx / len * shift * t;
                dy = -vy / len * shift * t;
            }
            let i = (y * w + x) * 4;
            pixels[i] = 0; // blue
            pixels[i + 1] = encode(dy, shift); // green -> Y
            pixels[i + 2] = encode(dx, shift); // red -> X
            pixels[i + 3] = 255;
        }
    }
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    let bitmap = unsafe {
        dc.CreateBitmap(
            D2D_SIZE_U {
                width: w as u32,
                height: h as u32,
            },
            Some(pixels.as_ptr() as _),
            (w * 4) as u32,
            &props,
        )?
    };
    Ok(bitmap)
}

/// offset in [-shift, shift] -> channel value, matching a displacement scale of 2 * shift.
fn encode(offset: f32, shift: f32) -> u8 {
    ((0.5 + offset / (2.0 * shift)) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8
}
