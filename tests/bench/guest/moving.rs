//! A window with a picture that macOS's window server moves on, a step with each of the display's pictures.
use super::*;

#[link(name = "System")]
extern "C" { fn dlopen(path: *const c_char, mode: c_int) -> Id; }
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" { fn CGColorCreateGenericRGB(r: f64, g: f64, b: f64, a: f64) -> Id; fn CGDisplayCopyDisplayMode(display: u32) -> Id; fn CGDisplayModeGetRefreshRate(mode: Id) -> f64; }

pub fn run(time: f64) { unsafe {
    let class = |name: &std::ffi::CStr| { let c = objc_getClass(name.as_ptr()); assert!(!c.is_null(), "{name:?}"); c };
    for f in [c"/System/Library/Frameworks/AppKit.framework/AppKit", c"/System/Library/Frameworks/QuartzCore.framework/QuartzCore"] { assert!(!dlopen(f.as_ptr(), 1).is_null(), "{f:?}"); }
    objc_autoreleasePoolPush();
    println!("display mode: {} Hz", CGDisplayModeGetRefreshRate(CGDisplayCopyDisplayMode(CGMainDisplayID())));
    let app = send!(class(c"NSApplication"), "sharedApplication", Id);
    send!(app, "setActivationPolicy:", i8, 1 => isize);
    let place = Color { r: 100.0, g: 100.0, b: 1500.0, a: 700.0 };   // a rectangle is four numbers, too
    let window = send!(send!(class(c"NSWindow"), "alloc", Id), "initWithContentRect:styleMask:backing:defer:", Id, place => Color, 1 => usize, 2 => usize, 0 => i8);
    let view = send!(window, "contentView", Id);
    send!(view, "setWantsLayer:", (), 1 => i8);
    let layer = send!(class(c"CALayer"), "layer", Id);
    send!(layer, "setFrame:", (), Color { r: 0.0, g: 100.0, b: 300.0, a: 500.0 } => Color);
    send!(layer, "setBackgroundColor:", (), CGColorCreateGenericRGB(1.0, 0.0, 0.0, 1.0) => Id);
    let number = |n: f64| send!(class(c"NSNumber"), "numberWithDouble:", Id, n => f64);
    let move_ = send!(class(c"CABasicAnimation"), "animationWithKeyPath:", Id, string("position.x") => Id);
    send!(move_, "setFromValue:", (), number(150.0) => Id);
    send!(move_, "setToValue:", (), number(1350.0) => Id);
    send!(move_, "setDuration:", (), 1.0 => f64);
    send!(move_, "setAutoreverses:", (), 1 => i8);
    send!(move_, "setRepeatCount:", (), 1e9 => f32);
    send!(send!(view, "layer", Id), "addSublayer:", (), layer => Id);
    send!(layer, "addAnimation:forKey:", (), move_ => Id, string("x") => Id);
    send!(window, "setLevel:", (), 3 => isize);
    send!(window, "orderFrontRegardless", ());
    // Events aren't taken: nobody uses this window.
    let end = Instant::now() + Duration::from_secs_f64(time);
    while Instant::now() < end {
        send!(send!(class(c"NSRunLoop"), "currentRunLoop", Id), "runUntilDate:", (), send!(class(c"NSDate"), "dateWithTimeIntervalSinceNow:", Id, 0.1 => f64) => Id);
        std::thread::sleep(Duration::from_millis(50));
    }
} }
