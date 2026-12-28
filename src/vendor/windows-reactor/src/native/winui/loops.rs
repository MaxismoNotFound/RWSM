//! Added by RWSM: animations that run by themselves on the compositor, at the screen's rate and with
//! easing, without the program rebuilding anything. A wiggle and a hop, both on XAML's own properties.
//!
//! Only the methods used are declared; the slots before them are counted as padding. Ids and layouts
//! are from Microsoft.UI.winmd and Microsoft.UI.Xaml.winmd of Windows App SDK 2.6.4.
// The method names are the ones in the Windows metadata.
#![allow(non_snake_case)]
use super::*;
use core::ffi::c_void;
use windows_core::{HSTRING, IInspectable_Vtbl, IUnknown, Interface, HRESULT};

#[repr(C)]
#[derive(Clone, Copy)]
struct Vector2 { x: f32, y: f32 }

windows_core::imp::define_winrt_interface!(ICompositionTargetStatics, ICompositionTargetStatics_Vtbl, 0x12a4be6f_6db1_5165_b622_d57ab782745b);
#[repr(C)]
pub struct ICompositionTargetStatics_Vtbl {
    pub base__: IInspectable_Vtbl,
    before: [usize; 6],
    GetCompositorForCurrentThread: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

windows_core::imp::define_winrt_interface!(ICompositor, ICompositor_Vtbl, 0x95213c13_c4cb_57de_b267_d21ab901ae38);
#[repr(C)]
pub struct ICompositor_Vtbl {
    pub base__: IInspectable_Vtbl,
    before_easing: [usize; 4],
    CreateCubicBezierEasingFunction: unsafe extern "system" fn(*mut c_void, Vector2, Vector2, *mut *mut c_void) -> HRESULT,
    before_scalar: [usize; 9],
    CreateScalarKeyFrameAnimation: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    before_vector3: [usize; 5],
    CreateVector3KeyFrameAnimation: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

windows_core::imp::define_winrt_interface!(ICompositionEasingFunction, ICompositionEasingFunction_Vtbl, 0x8e1ecd0d_57d8_5bc9_9bcd_e43d0dd733c4);
#[repr(C)]
pub struct ICompositionEasingFunction_Vtbl {
    pub base__: IInspectable_Vtbl,
}

windows_core::imp::define_winrt_interface!(IKeyFrameAnimation, IKeyFrameAnimation_Vtbl, 0x5a8f57f0_f059_5b47_b308_c4c80fc71248);
#[repr(C)]
pub struct IKeyFrameAnimation_Vtbl {
    pub base__: IInspectable_Vtbl,
    before_duration: [usize; 3],
    SetDuration: unsafe extern "system" fn(*mut c_void, i64) -> HRESULT,
    before_iteration: [usize; 1],
    SetIterationBehavior: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
}

windows_core::imp::define_winrt_interface!(IScalarKeyFrameAnimation, IScalarKeyFrameAnimation_Vtbl, 0x5a5f8abe_d129_5b25_8aff_8180fd9bfb22);
#[repr(C)]
pub struct IScalarKeyFrameAnimation_Vtbl {
    pub base__: IInspectable_Vtbl,
    before: [usize; 1],
    InsertKeyFrame: unsafe extern "system" fn(*mut c_void, f32, f32, *mut c_void) -> HRESULT,
}

windows_core::imp::define_winrt_interface!(IVector3KeyFrameAnimation, IVector3KeyFrameAnimation_Vtbl, 0xd7da980e_2dde_5dd1_a40c_d6868dd2449e);
#[repr(C)]
pub struct IVector3KeyFrameAnimation_Vtbl {
    pub base__: IInspectable_Vtbl,
    before: [usize; 1],
    InsertKeyFrame: unsafe extern "system" fn(*mut c_void, f32, native::Vector3, *mut c_void) -> HRESULT,
}

windows_core::imp::define_winrt_interface!(ICompositionAnimation2, ICompositionAnimation2_Vtbl, 0x0926eb58_8965_5c74_bdac_852ebb5e8542);
#[repr(C)]
pub struct ICompositionAnimation2_Vtbl {
    pub base__: IInspectable_Vtbl,
    before: [usize; 2],
    SetTarget: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

windows_core::imp::define_winrt_interface!(ICompositionAnimationBase, ICompositionAnimationBase_Vtbl, 0xa77c0e5a_f059_4e85_bcef_c068694cec78);
#[repr(C)]
pub struct ICompositionAnimationBase_Vtbl {
    pub base__: IInspectable_Vtbl,
}

// IUIElement again, for its slot 221.
windows_core::imp::define_winrt_interface!(IUIElementAnimation, IUIElementAnimation_Vtbl, 0xc3c01020_320c_5cf6_9d24_d396bbfa4d8b);
#[repr(C)]
pub struct IUIElementAnimation_Vtbl {
    pub base__: IInspectable_Vtbl,
    before: [usize; 221],
    StartAnimation: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

type Result<T> = windows_core::Result<T>;

unsafe fn object(call: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<IUnknown> {
    let mut result = core::ptr::null_mut();
    unsafe {
        call(&mut result).ok()?;
        windows_core::imp::from_abi(result)
    }
}

fn compositor() -> Result<ICompositor> {
    static SHARED: windows_core::imp::FactoryCache<native::CompositionTarget, ICompositionTargetStatics> = windows_core::imp::FactoryCache::new();
    SHARED.call(|s| unsafe { object(|r| (Interface::vtable(s).GetCompositorForCurrentThread)(s.as_raw(), r)) }?.cast())
}

/// A cubic Bezier curve, as CSS writes it.
fn ease(c: &ICompositor, x1: f32, y1: f32, x2: f32, y2: f32) -> Result<ICompositionEasingFunction> {
    unsafe { object(|r| (Interface::vtable(c).CreateCubicBezierEasingFunction)(c.as_raw(), Vector2 { x: x1, y: y1 }, Vector2 { x: x2, y: y2 }, r)) }?.cast()
}

fn start(element: &native::UIElement, animation: &IUnknown, target: &str, duration: Duration, forever: bool) -> Result<()> {
    let timing: IKeyFrameAnimation = animation.cast()?;
    let named: ICompositionAnimation2 = animation.cast()?;
    let base: ICompositionAnimationBase = animation.cast()?;
    let element: IUIElementAnimation = element.cast()?;
    let target = HSTRING::from(target);
    unsafe {
        (Interface::vtable(&timing).SetDuration)(timing.as_raw(), (duration.as_nanos() / 100) as i64).ok()?;
        if forever {
            (Interface::vtable(&timing).SetIterationBehavior)(timing.as_raw(), 1).ok()?;
        }
        (Interface::vtable(&named).SetTarget)(named.as_raw(), core::mem::transmute_copy(&target)).ok()?;
        (Interface::vtable(&element).StartAnimation)(element.as_raw(), base.as_raw()).ok()
    }
}

/// Swings by `degrees` either way, `degrees`' sign saying which way first; 0 comes to rest. `seed`
/// (0..1) makes each element's swing a little longer or shorter, so a shelf of them never moves as one.
pub(super) fn wiggle(element: &native::UIElement, degrees: f64, seed: f64) -> Result<()> {
    let c = compositor()?;
    let animation = unsafe { object(|r| (Interface::vtable(&c).CreateScalarKeyFrameAnimation)(c.as_raw(), r)) }?;
    let frames: IScalarKeyFrameAnimation = animation.cast()?;
    let sine = ease(&c, 0.37, 0.0, 0.63, 1.0)?;
    let insert = |at: f32, value: f64| unsafe { (Interface::vtable(&frames).InsertKeyFrame)(frames.as_raw(), at, value as f32, sine.as_raw()).ok() };
    if degrees == 0.0 {
        insert(1.0, 0.0)?;
        return start(element, &animation, "Rotation", Duration::from_millis(160), false);
    }
    insert(0.0, -degrees)?;
    insert(0.5, degrees)?;
    insert(1.0, -degrees)?;
    start(element, &animation, "Rotation", Duration::from_millis(270 + (seed * 60.0) as u64), true)
}

/// Hops up by `height` and falls back, over and over; 0 comes to rest.
pub(super) fn hop(element: &native::UIElement, height: f64) -> Result<()> {
    let c = compositor()?;
    let animation = unsafe { object(|r| (Interface::vtable(&c).CreateVector3KeyFrameAnimation)(c.as_raw(), r)) }?;
    let frames: IVector3KeyFrameAnimation = animation.cast()?;
    // Fast off the ground, slow at the top; then the same backwards.
    let (up, down) = (ease(&c, 0.33, 0.66, 0.66, 1.0)?, ease(&c, 0.33, 0.0, 0.66, 0.33)?);
    let insert = |at: f32, y: f64, easing: &ICompositionEasingFunction| unsafe {
        let value = native::Vector3 { x: 0.0, y: y as f32, z: 0.0 };
        (Interface::vtable(&frames).InsertKeyFrame)(frames.as_raw(), at, value, easing.as_raw()).ok()
    };
    if height == 0.0 {
        insert(1.0, 0.0, &down)?;
        return start(element, &animation, "Translation", Duration::from_millis(180), false);
    }
    insert(0.0, 0.0, &up)?;
    insert(0.45, -height, &up)?;
    insert(0.9, 0.0, &down)?;
    insert(1.0, 0.0, &down)?;   // a moment on the ground
    start(element, &animation, "Translation", Duration::from_millis(640), true)
}
