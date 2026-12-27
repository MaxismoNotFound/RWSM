//! Smooth shapes and pictures (GDI+) and text (GDI).
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{COLORREF, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::UI::Shell::SHCreateMemStream;

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF { r as u32 | (g as u32) << 8 | (b as u32) << 16 }

fn argb(c: COLORREF) -> u32 { 0xff00_0000 | (c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff }

/// `t` of 100 parts of `b` over `a`.
pub fn mix(a: COLORREF, b: COLORREF, t: u32) -> COLORREF {
    let ch = |s: u32| (((a >> s) & 0xff) * (100 - t) + ((b >> s) & 0xff) * t) / 100;
    ch(0) | ch(8) << 8 | ch(16) << 16
}

pub fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT { RECT { left: x, top: y, right: x + w, bottom: y + h } }
pub fn width(r: &RECT) -> i32 { r.right - r.left }
pub fn height(r: &RECT) -> i32 { r.bottom - r.top }
pub fn inset(r: &RECT, d: i32) -> RECT { RECT { left: r.left + d, top: r.top + d, right: r.right - d, bottom: r.bottom - d } }
/// A w x h box in the middle of `r`.
pub fn center(r: &RECT, w: i32, h: i32) -> RECT { rect(r.left + (width(r) - w) / 2, r.top + (height(r) - h) / 2, w, h) }

pub fn startup() {
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..unsafe { std::mem::zeroed() } };
    let mut token = 0;
    unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
}

pub fn fill(dc: HDC, r: &RECT, c: COLORREF) {
    unsafe {
        SetDCBrushColor(dc, c);
        FillRect(dc, r, GetStockObject(DC_BRUSH) as HBRUSH);
    }
}

pub fn text(dc: HDC, s: &str, r: &RECT, font: HFONT, color: COLORREF, flags: DRAW_TEXT_FORMAT) {
    if s.is_empty() { return; }   // DrawTextW reads the pointer even for no characters
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut r = *r;
    unsafe {
        let old = SelectObject(dc, font as _);
        SetBkMode(dc, TRANSPARENT as _);
        SetTextColor(dc, color);
        DrawTextW(dc, w.as_ptr(), w.len() as i32, &mut r, flags | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

/// Size of a text; `w` is the width it wraps at, or 0 for one line.
pub fn measure(s: &str, font: HFONT, w: i32) -> (i32, i32) {
    if s.is_empty() { return (0, 0); }
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut r = rect(0, 0, w, 0);
    unsafe {
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, font as _);
        DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, DT_CALCRECT | DT_NOPREFIX | if w > 0 { DT_WORDBREAK } else { DT_SINGLELINE });
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
    }
    (width(&r), height(&r))
}

pub struct Canvas(*mut GpGraphics);

impl Drop for Canvas {
    fn drop(&mut self) { unsafe { GdipDeleteGraphics(self.0) }; }
}

impl Canvas {
    pub fn new(dc: HDC) -> Canvas {
        let mut g = null_mut();
        unsafe { GdipCreateFromHDC(dc, &mut g) };
        Canvas::smooth(g)
    }

    fn smooth(g: *mut GpGraphics) -> Canvas {
        unsafe {
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        }
        Canvas(g)
    }

    fn path(r: &RECT, radius: i32) -> *mut GpPath {
        let (x, y, w, h) = (r.left as f32 + 0.5, r.top as f32 + 0.5, width(r) as f32 - 1.0, height(r) as f32 - 1.0);
        let d = (radius as f32 * 2.0).min(w).min(h).max(1.0);
        let mut p = null_mut();
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut p);
            GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(p);
        }
        p
    }

    fn with_brush(c: COLORREF, f: impl FnOnce(*mut GpBrush)) {
        let mut b = null_mut();
        unsafe {
            GdipCreateSolidFill(argb(c), &mut b);
            f(b as _);
            GdipDeleteBrush(b as _);
        }
    }

    fn with_pen(c: COLORREF, w: f32, f: impl FnOnce(*mut GpPen)) {
        let mut p = null_mut();
        unsafe {
            GdipCreatePen1(argb(c), w, UnitPixel, &mut p);
            GdipSetPenLineCap197819(p, LineCapRound, LineCapRound, DashCapRound);
            f(p);
            GdipDeletePen(p);
        }
    }

    pub fn round(&self, r: &RECT, radius: i32, c: COLORREF) {
        let p = Self::path(r, radius);
        Self::with_brush(c, |b| unsafe { GdipFillPath(self.0, b, p); });
        unsafe { GdipDeletePath(p) };
    }

    pub fn outline(&self, r: &RECT, radius: i32, c: COLORREF, w: f32, dashed: bool) {
        let p = Self::path(r, radius);
        Self::with_pen(c, w, |pen| unsafe {
            if dashed { GdipSetPenDashStyle(pen, DashStyleDash); }
            GdipDrawPath(self.0, pen, p);
        });
        unsafe { GdipDeletePath(p) };
    }

    /// Rounded box shaded from its top left to its bottom right.
    pub fn gradient(&self, r: &RECT, radius: i32, from: COLORREF, to: COLORREF) {
        let p = Self::path(r, radius);
        let a = PointF { X: r.left as f32 - 1.0, Y: r.top as f32 - 1.0 };
        let b = PointF { X: r.right as f32 + 1.0, Y: r.bottom as f32 + 1.0 };
        let mut brush = null_mut();
        unsafe {
            GdipCreateLineBrush(&a, &b, argb(from), argb(to), WrapModeTile, &mut brush);
            GdipFillPath(self.0, brush as _, p);
            GdipDeleteBrush(brush as _);
            GdipDeletePath(p);
        }
    }

    pub fn dot(&self, r: &RECT, c: COLORREF) {
        Self::with_brush(c, |b| unsafe { GdipFillEllipse(self.0, b, r.left as f32, r.top as f32, width(r) as f32, height(r) as f32); });
    }

    /// Part of a circle, clockwise from `start` degrees (0 is the top).
    pub fn arc(&self, r: &RECT, start: f32, sweep: f32, c: COLORREF, w: f32) {
        Self::with_pen(c, w, |p| unsafe {
            GdipDrawArc(self.0, p, r.left as f32 + w / 2.0, r.top as f32 + w / 2.0, width(r) as f32 - w, height(r) as f32 - w, start - 90.0, sweep);
        });
    }

    /// Lines and triangles of a drawing on a 64 x 64 grid laid over `r`.
    pub fn line64(&self, r: &RECT, from: (f32, f32), to: (f32, f32), c: COLORREF, w: f32) {
        let k = width(r) as f32 / 64.0;
        let at = |(x, y): (f32, f32)| (r.left as f32 + x * k, r.top as f32 + y * k);
        let (a, b) = (at(from), at(to));
        Self::with_pen(c, w * k, |p| unsafe { GdipDrawLine(self.0, p, a.0, a.1, b.0, b.1); });
    }

    pub fn triangle64(&self, r: &RECT, points: [(f32, f32); 3], c: COLORREF) {
        let k = width(r) as f32 / 64.0;
        let pts = points.map(|(x, y)| PointF { X: r.left as f32 + x * k, Y: r.top as f32 + y * k });
        Self::with_brush(c, |b| unsafe { GdipFillPolygon2(self.0, b, pts.as_ptr(), 3); });
    }

    pub fn picture(&self, p: &Picture, r: &RECT) {
        unsafe { GdipDrawImageRectI(self.0, p.0 as _, r.left, r.top, width(r), height(r)) };
    }
}

pub struct Picture(*mut GpBitmap);

impl Drop for Picture {
    fn drop(&mut self) { unsafe { GdipDisposeImage(self.0 as _) }; }
}

impl Picture {
    /// A PNG scaled to `size` pixels, or None when it isn't a picture.
    pub fn decode(png: &[u8], size: i32) -> Option<Picture> {
        const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;
        unsafe {
            let stream = SHCreateMemStream(png.as_ptr(), png.len() as u32);
            if stream.is_null() { return None; }
            let mut source: *mut GpBitmap = null_mut();
            let status = GdipCreateBitmapFromStream(stream, &mut source);
            let mut scaled: *mut GpBitmap = null_mut();
            if status == 0 && !source.is_null() {
                GdipCreateBitmapFromScan0(size, size, 0, PIXEL_FORMAT_32BPP_PARGB, null(), &mut scaled);
                let mut g = null_mut();
                if !scaled.is_null() && GdipGetImageGraphicsContext(scaled as _, &mut g) == 0 {
                    Canvas::smooth(g).picture(&*std::mem::ManuallyDrop::new(Picture(source)), &rect(0, 0, size, size));
                }
                GdipDisposeImage(source as _);
            }
            // IStream::Release, the third entry of every COM object's table.
            let table = *(stream as *mut *const [usize; 3]);
            let release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 = std::mem::transmute((*table)[2]);
            release(stream);
            (!scaled.is_null()).then_some(Picture(scaled))
        }
    }
}
