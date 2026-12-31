//! The part of the baseline that runs inside macOS. Built on Windows without Apple's SDK: see build.sh.
//!   macbench cpu | disk | gpu | triangle | device | classes | buffer | commands | shaders [version] | moving [seconds] | net <host:port>
use std::ffi::{c_char, c_int, c_void, CString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

extern "C" {
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn mmap(at: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
    fn munmap(at: *mut c_void, len: usize) -> c_int;
    fn getppid() -> c_int;
}
const F_NOCACHE: c_int = 48;
const F_FULLFSYNC: c_int = 51;

fn random(seed: &mut u64) -> u64 { *seed ^= *seed << 13; *seed ^= *seed >> 7; *seed ^= *seed << 17; *seed }

fn median(mut v: Vec<f64>) -> f64 { v.sort_by(f64::total_cmp); v[v.len() / 2] }

fn cpu() {
    fn spin(until: Instant) -> u64 {
        let (mut seed, mut n) = (1, 0);
        while Instant::now() < until { for _ in 0..100_000 { random(&mut seed); } n += 100_000; }
        std::hint::black_box(seed);
        n
    }
    let run = |threads: usize| {
        let end = Instant::now() + Duration::from_secs(3);
        let total: u64 = std::thread::scope(|s| (0..threads).map(|_| s.spawn(move || spin(end))).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).sum());
        total as f64 / 3e6
    };
    let cores = std::thread::available_parallelism().unwrap().get();
    println!("Integer steps, million/s: one core {:.0}, {cores} cores {:.0}", run(1), run(cores));

    let start = Instant::now();
    for _ in 0..1_000_000 { unsafe { getppid(); } }
    println!("System call, ns: {:.0}", start.elapsed().as_nanos() as f64 / 1e6);

    // Two threads wake each other: shows what sleeping and waking virtual CPUs costs.
    let ((mut r1, mut w1), (mut r2, mut w2)) = (std::io::pipe().unwrap(), std::io::pipe().unwrap());
    let other = std::thread::spawn(move || { let mut b = [0]; while r1.read_exact(&mut b).is_ok() { w2.write_all(&b).unwrap(); } });
    let trips: Vec<f64> = (0..20_000).map(|_| {
        let (start, mut b) = (Instant::now(), [1]);
        w1.write_all(&b).unwrap();
        r2.read_exact(&mut b).unwrap();
        start.elapsed().as_nanos() as f64 / 1e3
    }).collect();
    drop(w1);
    other.join().unwrap();
    println!("Two threads waking each other, us: {:.1}", median(trips));

    let late: Vec<f64> = (0..500).map(|_| { let s = Instant::now(); std::thread::sleep(Duration::from_millis(1)); s.elapsed().as_nanos() as f64 / 1e3 - 1e3 }).collect();
    println!("1 ms sleep ends late by, us: {:.0}", median(late));

    let (len, start) = (1usize << 30, Instant::now());
    unsafe {
        let at = mmap(std::ptr::null_mut(), len, 3, 0x1002, -1, 0).cast::<u8>();
        for page in (0..len).step_by(4096) { at.add(page).write_volatile(1); }
        munmap(at.cast(), len);
    }
    println!("Touching 1 GiB of new memory, ms: {:.0}", start.elapsed().as_secs_f64() * 1e3);

    let start = Instant::now();
    for _ in 0..200 { std::process::Command::new("/usr/bin/true").status().unwrap(); }
    println!("Starting a program, ms: {:.2}", start.elapsed().as_secs_f64() * 1e3 / 200.0);
}

fn disk() {
    const SIZE: u64 = 4 << 30;
    let path = "macbench.tmp";
    let file = File::options().read(true).write(true).create(true).truncate(true).open(path).unwrap();
    let full_sync = || assert!(unsafe { fcntl(file.as_raw_fd(), F_FULLFSYNC) } != -1);
    unsafe { fcntl(file.as_raw_fd(), F_NOCACHE, 1 as c_int); }
    let mut seed = 0x9e3779b97f4a7c15;
    let mut block: Vec<u8> = (0..1 << 17).flat_map(|_| random(&mut seed).to_le_bytes()).collect();
    let rate = |bytes: u64, t: Duration| bytes as f64 / 1e6 / t.as_secs_f64();

    for pass in ["Disk write, new file, MB/s", "Disk write, again, MB/s"] {
        let start = Instant::now();
        for i in 0..SIZE >> 20 { block[..8].copy_from_slice(&random(&mut seed).to_le_bytes()); file.write_all_at(&block, i << 20).unwrap(); }
        full_sync();
        println!("{pass}: {:.0}", rate(SIZE, start.elapsed()));
    }
    let start = Instant::now();
    for i in 0..SIZE >> 20 { file.read_exact_at(&mut block, i << 20).unwrap(); }
    println!("Disk read, MB/s: {:.0}", rate(SIZE, start.elapsed()));

    for threads in [1u64, 32] {
        let (done, end) = (AtomicU64::new(0), Instant::now() + Duration::from_secs(5));
        std::thread::scope(|s| for t in 0..threads {
            let (done, file) = (&done, &file);
            s.spawn(move || {
                let (mut seed, mut page) = (t + 77, [0; 4096]);
                while Instant::now() < end { file.read_exact_at(&mut page, random(&mut seed) % (SIZE / 4096) * 4096).unwrap(); done.fetch_add(1, Relaxed); }
            });
        });
        println!("Disk 4K random reads, {threads} at once, per s: {:.0}", done.load(Relaxed) as f64 / 5.0);
    }
    let start = Instant::now();
    for _ in 0..200 { file.write_all_at(&block[..4096], random(&mut seed) % (SIZE / 4096) * 4096).unwrap(); full_sync(); }
    println!("Disk 4K write and full sync, ms: {:.2}", start.elapsed().as_secs_f64() * 1e3 / 200.0);
    drop(file);
    std::fs::remove_file(path).unwrap();
}

fn net(host: &str) {
    let mut s = std::net::TcpStream::connect(host).unwrap();
    let mut buf = vec![7; 1 << 20];
    for _ in 0..1024 { s.write_all(&buf).unwrap(); }
    for _ in 0..1024 { s.read_exact(&mut buf).unwrap(); }
    s.write_all(&[1]).unwrap();
}

type Id = *mut c_void;
#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn object_getClass(object: Id) -> Id;
    fn class_getSuperclass(class: Id) -> Id;
    fn class_getName(class: Id) -> *const c_char;
    fn class_copyIvarList(class: Id, count: *mut u32) -> *const Id;
    fn ivar_getName(ivar: Id) -> *const c_char;
    fn ivar_getOffset(ivar: Id) -> isize;
    fn ivar_getTypeEncoding(ivar: Id) -> *const c_char;
    fn class_copyMethodList(class: Id, count: *mut u32) -> *const Id;
    fn method_getName(method: Id) -> Id;
    fn method_getTypeEncoding(method: Id) -> *const c_char;
    fn sel_getName(name: Id) -> *const c_char;
    fn objc_copyImageNames(count: *mut u32) -> *const *const c_char;
    fn objc_copyClassNamesForImage(image: *const c_char, count: *mut u32) -> *const *const c_char;
}
#[link(name = "Metal", kind = "framework")]
extern "C" { fn MTLCreateSystemDefaultDevice() -> Id; fn MTLCopyAllDevices() -> Id; }
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" { fn CGMainDisplayID() -> u32; }
#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[repr(C)] #[derive(Clone, Copy)] struct Size { w: usize, h: usize, d: usize }
#[repr(C)] #[derive(Clone, Copy)] struct Color { r: f64, g: f64, b: f64, a: f64 }

/// send!(object, "selector:", result type, argument: its type, ...)
macro_rules! send {
    ($to:expr, $sel:literal, $ret:ty $(, $arg:expr => $ty:ty)*) => {{
        let call: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $ret = std::mem::transmute(objc_msgSend as *const ());
        call($to, sel_registerName(concat!($sel, "\0").as_ptr().cast()) $(, $arg)*)
    }};
}

mod commands;
mod moving;
mod shaders;
mod triangle;

unsafe fn string(s: &str) -> Id { send!(objc_getClass(c"NSString".as_ptr()), "stringWithUTF8String:", Id, CString::new(s).unwrap().as_ptr() => *const c_char) }

unsafe fn checked(what: &str, object: Id, error: Id) -> Id {
    if !object.is_null() { return object; }
    let text = if error.is_null() { "no error given".into() } else {
        std::ffi::CStr::from_ptr(send!(send!(error, "localizedDescription", Id), "UTF8String", *const c_char)).to_string_lossy().into_owned()
    };
    panic!("{what}: {text}");
}

const SHADERS: &str = "
#include <metal_stdlib>
using namespace metal;
kernel void work(device float4* data [[buffer(0)]], uint i [[thread_position_in_grid]]) {
    float4 v = data[i];
    for (int n = 0; n < 256; n++) v = fma(v, float4(0.999f), float4(0.001f, 0.002f, 0.003f, 0.004f));
    data[i] = v;
}
struct V { float4 at [[position]]; float2 uv; float4 color; };
vertex V vs(uint v [[vertex_id]], uint i [[instance_id]]) {
    float2 c = float2(v & 1, v >> 1), o = float2(i % 100, i / 100) / 50.0f - 1.0f;
    V r; r.at = float4(o + c * 0.1f, float(i) / 10000.0f, 1); r.uv = c; r.color = float4(fract(i * 0.37f), fract(i * 0.71f), 0.5f, 0.5f); return r;
}
fragment float4 fs(V in [[stage_in]], texture2d<float> t [[texture(0)]]) {
    constexpr sampler s(filter::linear); return in.color * t.sample(s, in.uv);
}";

fn gpu() { unsafe {
    let main_pool = objc_autoreleasePoolPush();
    CGMainDisplayID();   // a command line program has no default GPU without the window system
    let device = checked("no Metal device", MTLCreateSystemDefaultDevice(), std::ptr::null_mut());
    println!("Metal device: {}", std::ffi::CStr::from_ptr(send!(send!(device, "name", Id), "UTF8String", *const c_char)).to_string_lossy());
    let queue = send!(device, "newCommandQueue", Id);
    let mut error: Id = std::ptr::null_mut();
    let start = Instant::now();
    // A new text each time, or macOS's shader cache answers.
    let source = format!("{SHADERS}\n// {:?}", std::time::SystemTime::now());
    let options = send!(send!(objc_getClass(c"MTLCompileOptions".as_ptr()), "alloc", Id), "init", Id);
    if let Some(v) = std::env::args().nth(2) { let (a, b) = v.split_once('.').unwrap(); send!(options, "setLanguageVersion:", (), a.parse::<usize>().unwrap() << 16 | b.parse::<usize>().unwrap() => usize); }
    let library = send!(device, "newLibraryWithSource:options:error:", Id, string(&source) => Id, options => Id, &mut error => *mut Id);
    let library = checked("shaders", library, error);
    let function = |name: &str| checked(name, send!(library, "newFunctionWithName:", Id, string(name) => Id), std::ptr::null_mut());
    let compute = send!(device, "newComputePipelineStateWithFunction:error:", Id, function("work") => Id, &mut error => *mut Id);
    let compute = checked("compute pipeline", compute, error);
    let d = send!(send!(objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr()), "alloc", Id), "init", Id);
    send!(d, "setVertexFunction:", (), function("vs") => Id);
    send!(d, "setFragmentFunction:", (), function("fs") => Id);
    let color = send!(send!(d, "colorAttachments", Id), "objectAtIndexedSubscript:", Id, 0 => usize);
    send!(color, "setPixelFormat:", (), 80 => usize);   // BGRA8
    send!(color, "setBlendingEnabled:", (), 1 => i8);
    send!(color, "setSourceRGBBlendFactor:", (), 4 => usize);   // source alpha
    send!(color, "setDestinationRGBBlendFactor:", (), 5 => usize);   // one minus it
    let render = send!(device, "newRenderPipelineStateWithDescriptor:error:", Id, d => Id, &mut error => *mut Id);
    let render = checked("render pipeline", render, error);
    println!("Shaders and pipelines from source, ms: {:.0}", start.elapsed().as_secs_f64() * 1e3);

    let texture = |w: usize, h: usize, usage: usize| {
        let d = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()), "texture2DDescriptorWithPixelFormat:width:height:mipmapped:", Id, 80 => usize, w => usize, h => usize, 0 => i8);
        send!(d, "setUsage:", (), usage => usize);
        send!(d, "setStorageMode:", (), 2 => usize);   // private
        checked("texture", send!(device, "newTextureWithDescriptor:", Id, d => Id), std::ptr::null_mut())
    };
    let (target, small) = (texture(1920, 1080, 5), texture(256, 256, 5));
    let buffer = |bytes: usize, options: usize| checked("buffer", send!(device, "newBufferWithLength:options:", Id, bytes => usize, options => usize), std::ptr::null_mut());

    // Runs one kind of command buffer, one after the other, for 3 s: how many per second.
    let run = |encode: &dyn Fn(Id)| {
        let (start, mut n, mut times) = (Instant::now(), 0, vec![]);
        while start.elapsed() < Duration::from_secs(3) {
            let pool = objc_autoreleasePoolPush();
            let one = Instant::now();
            let commands = send!(queue, "commandBuffer", Id);
            encode(commands);
            send!(commands, "commit", ());
            send!(commands, "waitUntilCompleted", ());
            assert_eq!(send!(commands, "status", usize), 4, "a command buffer failed");
            times.push(one.elapsed().as_secs_f64() * 1e6);
            objc_autoreleasePoolPop(pool);
            n += 1;
        }
        (n as f64 / start.elapsed().as_secs_f64(), median(times))
    };
    let fill = |commands: Id, buffer: Id| {
        let e = send!(commands, "blitCommandEncoder", Id);
        #[repr(C)] struct Range { at: usize, len: usize }
        send!(e, "fillBuffer:range:value:", (), buffer => Id, Range { at: 0, len: 4096 } => Range, 1 => u8);
        send!(e, "endEncoding", ());
    };
    let tiny = buffer(4096, 0);
    println!("GPU round trip, us: {:.0}", run(&|c| fill(c, tiny)).1);

    const ITEMS: usize = 1 << 20;
    let data = buffer(ITEMS * 16, 32);   // private
    let (per_s, _) = run(&|c| {
        let e = send!(c, "computeCommandEncoder", Id);
        send!(e, "setComputePipelineState:", (), compute => Id);
        send!(e, "setBuffer:offset:atIndex:", (), data => Id, 0 => usize, 0 => usize);
        send!(e, "dispatchThreads:threadsPerThreadgroup:", (), Size { w: ITEMS, h: 1, d: 1 } => Size, Size { w: 64, h: 1, d: 1 } => Size);
        send!(e, "endEncoding", ());
    });
    println!("GPU compute, GFLOPS: {:.0}", per_s * (ITEMS * 256 * 8) as f64 / 1e9);

    let (from, to) = (buffer(256 << 20, 0), buffer(256 << 20, 32));
    let (per_s, _) = run(&|c| {
        let e = send!(c, "blitCommandEncoder", Id);
        send!(e, "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:", (), from => Id, 0 => usize, to => Id, 0 => usize, 256 << 20 => usize);
        send!(e, "endEncoding", ());
    });
    println!("GPU upload, GB/s: {:.1}", per_s * (256 << 20) as f64 / 1e9);

    // 10,000 blended, textured squares in 1 draw, and in 2,000 draws.
    for draws in [1, 2000] {
        let (per_s, _) = run(&|c| {
            let pass = send!(objc_getClass(c"MTLRenderPassDescriptor".as_ptr()), "renderPassDescriptor", Id);
            let a = send!(send!(pass, "colorAttachments", Id), "objectAtIndexedSubscript:", Id, 0 => usize);
            send!(a, "setTexture:", (), target => Id);
            send!(a, "setLoadAction:", (), 2 => usize);   // clear
            send!(a, "setStoreAction:", (), 1 => usize);
            send!(a, "setClearColor:", (), Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 } => Color);
            let e = send!(c, "renderCommandEncoderWithDescriptor:", Id, pass => Id);
            send!(e, "setRenderPipelineState:", (), render => Id);
            send!(e, "setFragmentTexture:atIndex:", (), small => Id, 0 => usize);
            let each = 10_000 / draws;
            for i in 0..draws {
                send!(e, "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:", (), 4 => usize, 0 => usize, 4 => usize, each => usize, i * each => usize);
            }
            send!(e, "endEncoding", ());
        });
        println!("GPU 1080p frames with 10,000 squares in {draws} draws, per s: {per_s:.0}");
    }
    objc_autoreleasePoolPop(main_pool);
} }

/// Everything an object tells about itself: its variables with their bytes, and what its getters say.
unsafe fn describe(object: Id) {
    let text = |s: *const c_char| if s.is_null() { String::new() } else { std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned() };
    let mut class = object_getClass(object);
    while !class.is_null() && text(class_getName(class)) != "NSObject" {
        println!("class {}", text(class_getName(class)));
        let mut n = 0;
        let ivars = class_copyIvarList(class, &mut n);
        for i in 0..n as usize {
            let (v, at) = (*ivars.add(i), ivar_getOffset(*ivars.add(i)));
            // What lies between this variable and the next one is its bytes.
            let end = (0..n as usize).map(|j| ivar_getOffset(*ivars.add(j))).filter(|&o| o > at).min().unwrap_or(at + 8).min(at + 2048);
            let bytes: String = (at..end).step_by(4).map(|o| format!(" {:x}", object.cast::<u8>().offset(o).cast::<u32>().read_unaligned())).collect();
            println!("  variable {} at {at:#x} {} ={bytes}", text(ivar_getName(v)), text(ivar_getTypeEncoding(v)));
        }
        let methods = class_copyMethodList(class, &mut n);
        for i in 0..n as usize {
            let (name, kind) = (method_getName(*methods.add(i)), text(method_getTypeEncoding(*methods.add(i))));
            let shown = text(sel_getName(name));
            let acts = ["new", "copy", "init", "dealloc", "release", "retain", "autorelease", "start", "stop", "flush", "reset", "kill", "unload", "wait", "purge", "supportsPlacementSparse", "shouldSync", "_", "."];
            if !kind.contains("16@0:8") || acts.iter().any(|a| shown.starts_with(a)) { continue; }
            let get: unsafe extern "C" fn(Id, Id) -> u64 = std::mem::transmute(objc_msgSend as *const ());
            match kind.as_bytes()[0] {
                b'B' | b'c' | b'C' => println!("  {shown} = {}", get(object, name) as u8),
                b'i' | b'I' | b's' | b'S' => println!("  {shown} = {:#x}", get(object, name) as u32),
                b'q' | b'Q' | b'l' | b'L' => println!("  {shown} = {:#x}", get(object, name)),
                b'f' => { let get: unsafe extern "C" fn(Id, Id) -> f32 = std::mem::transmute(objc_msgSend as *const ()); println!("  {shown} = {}", get(object, name)) }
                _ => println!("  {shown}: {kind}"),
            }
        }
        class = class_getSuperclass(class);
    }
}

/// What Metal says about each GPU.
fn device() { unsafe {
    let text = |s: *const c_char| if s.is_null() { String::new() } else { std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned() };
    let all = MTLCopyAllDevices();
    let count = send!(all, "count", usize);
    println!("devices: {count}");
    for n in 0..count {
        let gpu = send!(all, "objectAtIndex:", Id, n => usize);
        println!("device {n}: {}", text(send!(send!(gpu, "name", Id), "UTF8String", *const c_char)));
        for (name, value) in [("Apple", 1001..1011), ("Mac", 2001..2003), ("Common", 3001..3004), ("Metal", 5001..5005)] {
            println!("families {name}: {:?}", value.map(|f: isize| send!(gpu, "supportsFamily:", i8, f => isize)).collect::<Vec<_>>());
        }
        println!("sample counts 1 to 8: {:?}", (1..9).map(|c: usize| send!(gpu, "supportsTextureSampleCount:", i8, c => usize)).collect::<Vec<_>>());
        println!("threads per group: {:?}", { let s = send_size(gpu); (s.w, s.h, s.d) });
        describe(gpu);
    }
} }

/// The classes of the GPU's Metal driver and the names of their methods: what can lead to a command. With a name, those of another library (loaded with DYLD_INSERT_LIBRARIES).
fn classes() { unsafe {
    let text = |s: *const c_char| std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned();
    println!("devices: {}", send!(MTLCopyAllDevices(), "count", usize));   // loads the driver
    let mut n = 0;
    let images = objc_copyImageNames(&mut n);
    for image in (0..n as usize).map(|i| *images.add(i)).filter(|&i| text(i).contains(&std::env::args().nth(2).unwrap_or("Paravirt".into()))) {
        println!("image {}", text(image));
        let names = objc_copyClassNamesForImage(image, &mut n);
        for name in (0..n as usize).map(|i| *names.add(i)) {
            let class = objc_getClass(name);
            println!("class {} : {}", text(name), text(class_getName(class_getSuperclass(class))));
            let mut count = 0;
            let methods = class_copyMethodList(class, &mut count);
            for m in 0..count as usize { println!("  {} {}", text(sel_getName(method_getName(*methods.add(m)))), text(method_getTypeEncoding(*methods.add(m)))); }
        }
    }
} }

// Three numbers come back through memory on x86, which takes another entry point.
#[link(name = "objc")]
extern "C" { fn objc_msgSend_stret(out: *mut Size, to: Id, name: Id); }
unsafe fn send_size(to: Id) -> Size { let mut s = Size { w: 0, h: 0, d: 0 }; objc_msgSend_stret(&mut s, to, sel_registerName(c"maxThreadsPerThreadgroup".as_ptr())); s }

/// Buffers with a known pattern, used once by the GPU: the engine has to find them in this program's memory. The number is how many others are made before.
fn buffer(others: usize) { unsafe {
    let gpu = send!(MTLCopyAllDevices(), "objectAtIndex:", Id, 0 => usize);
    let new = |bytes: usize, options: usize| checked("buffer", send!(gpu, "newBufferWithLength:options:", Id, bytes => usize, options => usize), std::ptr::null_mut());
    for i in 0..others { new(16 + i, 0); }
    let (from, to) = (new(0x12340, 0), new(0x23450, 32));   // shared and private
    let words = send!(from, "contents", *mut u32);
    for i in 0..0x12340 / 4 { words.add(i).write(0x5257_0000 + i as u32); }
    let commands = send!(send!(gpu, "newCommandQueue", Id), "commandBuffer", Id);
    let e = send!(commands, "blitCommandEncoder", Id);
    send!(e, "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:", (), from => Id, 0x120 => usize, to => Id, 0x340 => usize, 0x5670 => usize);
    send!(e, "endEncoding", ());
    send!(commands, "commit", ());
    send!(commands, "waitUntilCompleted", ());
    let sum = (0..0x12340 / 4).fold(0, |sum: u32, i| sum.wrapping_add(words.add(i).read()));
    println!("buffers: status {}, the first at {:#x} with sum {sum:#x}, the second at {:#x}", send!(commands, "status", usize), send!(from, "gpuAddress", u64), send!(to, "gpuAddress", u64));
} }

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|a| a.as_str()) {
        Some("cpu") => cpu(),
        Some("disk") => disk(),
        Some("gpu") => gpu(),
        Some("triangle") => triangle::run(),
        Some("device") => device(),
        Some("classes") => classes(),
        Some("buffer") => buffer(args.get(2).map_or(0, |n| n.parse().unwrap())),
        Some("commands") => commands::run(args.get(2).map(|n| n.parse().unwrap())),
        Some("shaders") => shaders::run(args.get(2).cloned()),
        Some("moving") => moving::run(args.get(2).map_or(20.0, |n| n.parse().unwrap())),
        Some("net") => net(&args[2]),
        _ => panic!("macbench cpu | disk | gpu | triangle | device | classes | buffer | commands | shaders | moving [seconds] | net <host:port>"),
    }
}
