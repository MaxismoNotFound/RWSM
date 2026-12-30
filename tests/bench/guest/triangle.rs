//! Draws triangles with colours that change from corner to corner, reads them back in every way a program can, and compares each pixel with the one that is worked out here.
use super::*;

const NONE: Id = std::ptr::null_mut();
const N: usize = 256;
const SHADERS: &str = "
#include <metal_stdlib>
using namespace metal;
struct V { float4 at [[position]]; float4 color; };
vertex V vs(uint v [[vertex_id]], constant float4* corners [[buffer(0)]], constant float4* colors [[buffer(1)]]) { V r; r.at = corners[v]; r.color = colors[v]; return r; }
fragment float4 fs(V in [[stage_in]]) { return in.color; }";
const COLORS: [[f32; 4]; 3] = [[1.0, 0.0, 0.2, 1.0], [0.0, 1.0, 0.4, 0.5], [0.3, 0.1, 1.0, 0.0]];

#[link(name = "IOSurface", kind = "framework")]
extern "C" { fn IOSurfaceCreate(properties: Id) -> Id; fn IOSurfaceLock(s: Id, options: u32, seed: Id) -> i32; fn IOSurfaceUnlock(s: Id, options: u32, seed: Id) -> i32; fn IOSurfaceGetBaseAddress(s: Id) -> Id; fn IOSurfaceGetBytesPerRow(s: Id) -> usize; }
#[repr(C)] #[derive(Clone, Copy)] struct Region { at: Size, size: Size }

/// How many pixels are wrong. The picture is BGRA, `line` bytes per line. Pixels on an edge may be either.
fn compare(what: &str, picture: &[u8], line: usize, corners: &[[f32; 4]; 3]) {
    let at = corners.map(|c| [(c[0] + 1.0) / 2.0 * N as f32, (1.0 - c[1]) / 2.0 * N as f32]);
    let edge = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let (mut wrong, mut inside, mut first) = (0, 0, String::new());
    for y in 0..N { for x in 0..N {
        let p = [x as f32 + 0.5, y as f32 + 0.5];
        let e = [edge(at[1], at[2], p), edge(at[2], at[0], p), edge(at[0], at[1], p)];
        if e.iter().any(|e| e.abs() < 0.01) { continue; }
        let is = e.iter().all(|&e| e > 0.0) || e.iter().all(|&e| e < 0.0);
        let sum = e[0] + e[1] + e[2];
        let want = [2, 1, 0, 3].map(|i| if is { (0..3).map(|k| COLORS[k][i] * e[k] / sum).sum::<f32>() * 255.0 } else { [51.0, 0.0, 0.0, 255.0][i] });
        let got = &picture[y * line + x * 4..][..4];
        inside += is as u32;
        if got.iter().zip(want).any(|(&g, w)| (g as f32 - w).abs() > 0.51 + if is { 0.1 } else { 0.0 }) { wrong += 1; if first.is_empty() { first = format!(", first at {x} {y}: {got:?} instead of {want:?}"); } }
    } }
    println!("{what}: {}", if wrong == 0 { format!("right, {inside} pixels in the triangle") } else { format!("{wrong} WRONG pixels{first}") });
}

pub fn run() { unsafe {
    let gpu = send!(MTLCopyAllDevices(), "objectAtIndex:", Id, 0 => usize);
    println!("Metal device: {}", std::ffi::CStr::from_ptr(send!(send!(gpu, "name", Id), "UTF8String", *const c_char)).to_string_lossy());
    let queue = send!(gpu, "newCommandQueue", Id);
    let mut error: Id = NONE;
    let library = checked("shaders", send!(gpu, "newLibraryWithSource:options:error:", Id, string(SHADERS) => Id, NONE => Id, &mut error => *mut Id), error);
    let d = send!(send!(objc_getClass(c"MTLRenderPipelineDescriptor".as_ptr()), "alloc", Id), "init", Id);
    for (set, name) in [(c"setVertexFunction:", "vs"), (c"setFragmentFunction:", "fs")] { let f = checked(name, send!(library, "newFunctionWithName:", Id, string(name) => Id), NONE); let call: unsafe extern "C" fn(Id, Id, Id) = std::mem::transmute(objc_msgSend as *const ()); call(d, sel_registerName(set.as_ptr()), f); }
    send!(send!(send!(d, "colorAttachments", Id), "objectAtIndexedSubscript:", Id, 0 => usize), "setPixelFormat:", (), 80 => usize);
    let pipeline = checked("pipeline", send!(gpu, "newRenderPipelineStateWithDescriptor:error:", Id, d => Id, &mut error => *mut Id), error);
    let describe = |mode: usize| { let d = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()), "texture2DDescriptorWithPixelFormat:width:height:mipmapped:", Id, 80 => usize, N => usize, N => usize, 0 => i8); send!(d, "setUsage:", (), 5 => usize); send!(d, "setStorageMode:", (), mode => usize); d };
    let surface = {
        let d = send!(send!(objc_getClass(c"NSMutableDictionary".as_ptr()), "alloc", Id), "init", Id);
        for (key, value) in [("IOSurfaceWidth", N), ("IOSurfaceHeight", N), ("IOSurfaceBytesPerElement", 4), ("IOSurfacePixelFormat", u32::from_be_bytes(*b"BGRA") as usize)] { send!(d, "setObject:forKey:", (), send!(objc_getClass(c"NSNumber".as_ptr()), "numberWithUnsignedInteger:", Id, value => usize) => Id, string(key) => Id); }
        checked("shared picture", IOSurfaceCreate(d), NONE)
    };
    let private = checked("texture", send!(gpu, "newTextureWithDescriptor:", Id, describe(2) => Id), NONE);
    let managed = checked("texture", send!(gpu, "newTextureWithDescriptor:", Id, describe(1) => Id), NONE);
    let shared = checked("texture", send!(gpu, "newTextureWithDescriptor:iosurface:plane:", Id, describe(1) => Id, surface => Id, 0 => usize), NONE);
    let buffer = |bytes: usize| checked("buffer", send!(gpu, "newBufferWithLength:options:", Id, bytes => usize, 0 => usize), NONE);
    let (points, out) = (buffer(48), buffer(N * N * 4));
    // The same buffer each time: macOS isn't told that its content changes.
    for (turn, corners) in [[[-0.8f32, 0.9, 0.5, 1.0], [0.9, 0.2, 0.5, 1.0], [-0.4, -0.7, 0.5, 1.0]], [[0.7, 0.8, 0.0, 1.0], [-0.9, 0.1, 0.0, 1.0], [0.3, -0.95, 0.0, 1.0]]].iter().enumerate() {
        send!(points, "contents", *mut [[f32; 4]; 3]).write_volatile(*corners);
        for (name, target) in [("private", private), ("managed", managed), ("shared picture", shared)] {
            let c = send!(queue, "commandBuffer", Id);
            let pass = send!(objc_getClass(c"MTLRenderPassDescriptor".as_ptr()), "renderPassDescriptor", Id);
            let a = send!(send!(pass, "colorAttachments", Id), "objectAtIndexedSubscript:", Id, 0 => usize);
            send!(a, "setTexture:", (), target => Id); send!(a, "setLoadAction:", (), 2 => usize); send!(a, "setStoreAction:", (), 1 => usize);
            send!(a, "setClearColor:", (), Color { r: 0.2, g: 0.0, b: 0.0, a: 1.0 } => Color);
            let e = send!(c, "renderCommandEncoderWithDescriptor:", Id, pass => Id);
            send!(e, "setRenderPipelineState:", (), pipeline => Id);
            send!(e, "setVertexBuffer:offset:atIndex:", (), points => Id, 0 => usize, 0 => usize);
            send!(e, "setVertexBytes:length:atIndex:", (), COLORS.as_ptr() => *const [f32; 4], 48 => usize, 1 => usize);
            send!(e, "drawPrimitives:vertexStart:vertexCount:", (), 3 => usize, 0 => usize, 3 => usize);
            send!(e, "endEncoding", ());
            let e = send!(c, "blitCommandEncoder", Id);
            send!(e, "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:", (), target => Id, 0 => usize, 0 => usize, Size { w: 0, h: 0, d: 0 } => Size, Size { w: N, h: N, d: 1 } => Size, out => Id, 0 => usize, N * 4 => usize, N * N * 4 => usize);
            if name == "managed" { send!(e, "synchronizeResource:", (), target => Id); }
            send!(e, "endEncoding", ());
            send!(c, "commit", ());
            send!(c, "waitUntilCompleted", ());
            let status = send!(c, "status", usize);
            if status != 4 { println!("{name}: the work FAILED, status {status}"); }
            compare(&format!("triangle {turn}, {name}, copied to a buffer"), std::slice::from_raw_parts(send!(out, "contents", *const u8), N * N * 4), N * 4, corners);
            if name == "managed" {
                let mut picture = vec![0u8; N * N * 4];
                send!(target, "getBytes:bytesPerRow:fromRegion:mipmapLevel:", (), picture.as_mut_ptr() => *mut u8, N * 4 => usize, Region { at: Size { w: 0, h: 0, d: 0 }, size: Size { w: N, h: N, d: 1 } } => Region, 0 => usize);
                compare(&format!("triangle {turn}, managed, read directly"), &picture, N * 4, corners);
            }
            if name == "shared picture" {
                IOSurfaceLock(surface, 1, NONE);
                let line = IOSurfaceGetBytesPerRow(surface);
                compare(&format!("triangle {turn}, shared picture, locked, {line} bytes per line"), std::slice::from_raw_parts(IOSurfaceGetBaseAddress(surface).cast::<u8>(), line * N), line, corners);
                IOSurfaceUnlock(surface, 1, NONE);
            }
        }
    }
    // Textures of other kinds: filled by the processor, copied back by the GPU, for each level and slice.
    for (name, kind, format, bytes, block, size, layers, levels) in [("levels", 2, 80, 4, 1, [70, 33, 1], 1, 7), ("array", 3, 80, 4, 1, [64, 32, 1], 3, 3), ("cube", 5, 80, 4, 1, [64, 64, 1], 1, 7), ("cubes", 6, 80, 4, 1, [32, 32, 1], 2, 2), ("depth", 7, 80, 4, 1, [32, 16, 8], 1, 3), ("one byte", 2, 10, 1, 1, [37, 21, 1], 1, 1), ("BC1", 2, 130, 8, 4, [64, 32, 1], 1, 7), ("BC7", 3, 152, 16, 4, [64, 64, 1], 2, 3)] {
        let d = send!(send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()), "alloc", Id), "init", Id);
        for (set, value) in [(c"setTextureType:", kind), (c"setPixelFormat:", format), (c"setWidth:", size[0]), (c"setHeight:", size[1]), (c"setDepth:", size[2]), (c"setArrayLength:", layers), (c"setMipmapLevelCount:", levels), (c"setStorageMode:", 1), (c"setUsage:", 1)] { let call: unsafe extern "C" fn(Id, Id, usize) = std::mem::transmute(objc_msgSend as *const c_void); call(d, sel_registerName(set.as_ptr()), value); }
        let t = checked(name, send!(gpu, "newTextureWithDescriptor:", Id, d => Id), NONE);
        let slices = layers * if kind == 5 || kind == 6 { 6 } else { 1 };
        let mut wrong = vec![];
        for slice in 0..slices { for level in 0..levels {
            let [w, h, d] = size.map(|s| (s >> level).max(1));
            let (line, rows) = (w.div_ceil(block) * bytes, h.div_ceil(block));
            let data: Vec<u8> = (0..line * rows * d).map(|i| (i * 7 + i / 251 + slice * 37 + level * 91 + 1) as u8).collect();
            let (none, all) = (Size { w: 0, h: 0, d: 0 }, Size { w, h, d });
            send!(t, "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:", (), Region { at: none, size: all } => Region, level => usize, slice => usize, data.as_ptr() => *const u8, line => usize, line * rows => usize);
            wrong.push((slice, level, line, rows, none, all, data));
        } }
        wrong.retain(|(slice, level, line, rows, none, all, data)| {
            std::ptr::write_bytes(send!(out, "contents", *mut u8), 0, data.len());
            let c = send!(queue, "commandBuffer", Id);
            let e = send!(c, "blitCommandEncoder", Id);
            send!(e, "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:", (), t => Id, *slice => usize, *level => usize, *none => Size, *all => Size, out => Id, 0 => usize, *line => usize, line * rows => usize);
            send!(e, "endEncoding", ());
            send!(c, "commit", ());
            send!(c, "waitUntilCompleted", ());
            std::slice::from_raw_parts(send!(out, "contents", *const u8), data.len()) != &data[..]
        });
        println!("texture, {name}: {}", if wrong.is_empty() { format!("right, {slices} slices of {levels} levels") } else { format!("WRONG in slice, level: {:?}", wrong.iter().map(|w| (w.0, w.1)).collect::<Vec<_>>()) });
    }
} }
