//! One small Metal case for each kind of call, with numbers that are easy to find again. The engine logs what each one sends (RWSM_GPU_DUMP).
//! A case starts with a copy of 4 bytes from 0x10000 + 4 * its number, so that its commands can be told apart in the log.
use super::*;

#[repr(C)] #[derive(Clone, Copy)] struct Range { at: usize, len: usize }
#[repr(C)] #[derive(Clone, Copy)] struct Region { at: Size, size: Size }
#[repr(C)] #[derive(Clone, Copy)] struct Swizzle { r: u8, g: u8, b: u8, a: u8 }
#[repr(C)] #[derive(Clone, Copy)] struct Viewport { x: f64, y: f64, w: f64, h: f64, near: f64, far: f64 }
#[repr(C)] #[derive(Clone, Copy)] struct Scissor { x: usize, y: usize, w: usize, h: usize }

#[link(name = "IOSurface", kind = "framework")]
extern "C" { fn IOSurfaceCreate(properties: Id) -> Id; fn IOSurfaceLock(s: Id, options: u32, seed: Id) -> i32; fn IOSurfaceUnlock(s: Id, options: u32, seed: Id) -> i32; fn IOSurfaceGetBaseAddress(s: Id) -> Id; }
extern "C" { fn CFRelease(o: Id); }

const NONE: Id = std::ptr::null_mut();
const SHADERS: &str = "
#include <metal_stdlib>
using namespace metal;
struct V { float4 at [[position]]; float2 uv; };
struct In1 { float4 a [[attribute(0)]]; };
struct In { float4 a [[attribute(0)]]; float2 b [[attribute(1)]]; };
vertex V vs(uint v [[vertex_id]], constant float4* data [[buffer(0)]]) { V r; r.at = data[v & 3]; r.uv = r.at.xy; return r; }
vertex V vin(In i [[stage_in]]) { V r; r.at = i.a; r.uv = i.b; return r; }
[[patch(triangle, 3)]] vertex V curved(patch_control_point<In1> p [[stage_in]], float3 at [[position_in_patch]]) { V r; r.at = p[0].a * at.x + p[1].a * at.y + p[2].a * at.z; r.uv = at.xy; return r; }
fragment float4 fs(V in [[stage_in]], texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]]) { return t.sample(s, in.uv); }
kernel void work(device float4* data [[buffer(0)]], constant float4* more [[buffer(1)]], texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]], threadgroup float4* room [[threadgroup(0)]], uint i [[thread_position_in_grid]]) {
    room[0] = more[0]; data[i] = room[0] + t.sample(s, float2(0), level(0));
}
constant int number [[function_constant(5)]];
kernel void special(device int* data [[buffer(0)]], uint i [[thread_position_in_grid]]) { data[i] = number; }";

unsafe fn make(class: &std::ffi::CStr) -> Id { send!(send!(objc_getClass(class.as_ptr()), "alloc", Id), "init", Id) }
unsafe fn at(list: Id, n: usize) -> Id { send!(list, "objectAtIndexedSubscript:", Id, n => usize) }
fn size(w: usize, h: usize, d: usize) -> Size { Size { w, h, d } }

/// Runs the cases from this one on. Without a number: all, each run going on after the case that ended the last one.
pub fn run(first: Option<usize>) {
    use std::io::BufRead;
    let Some(first) = first else {
        let (mut next, me) = (0, std::env::current_exe().unwrap());
        loop {
            let mut child = std::process::Command::new(&me).args(["commands", &next.to_string()]).stdout(std::process::Stdio::piped()).spawn().unwrap();
            for line in std::io::BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
                if let Some(n) = line.strip_prefix("case ").and_then(|l| l.split(' ').next()?.parse::<usize>().ok()) { next = n + 1; }
                println!("{line}");
            }
            let end = child.wait().unwrap();
            if end.success() { return; }
            println!("  ENDED the program: {end}");
        }
    };
    unsafe { cases(first) }
}

unsafe fn cases(first: usize) {
    let gpu = send!(MTLCopyAllDevices(), "objectAtIndex:", Id, 0 => usize);
    let queue = send!(gpu, "newCommandQueue", Id);
    let mut error: Id = NONE;
    let library = send!(gpu, "newLibraryWithSource:options:error:", Id, string(SHADERS) => Id, NONE => Id, &mut error => *mut Id);
    let library = checked("shaders", library, error);
    let function = |name: &str| checked(name, send!(library, "newFunctionWithName:", Id, string(name) => Id), NONE);
    let buffer = |bytes: usize, options: usize| checked("buffer", send!(gpu, "newBufferWithLength:options:", Id, bytes => usize, options => usize), NONE);
    // A texture: kind (2: 2D), format, size, then what the caller changes.
    let describe = |kind: usize, format: usize, w: usize, h: usize, change: &dyn Fn(Id)| {
        let d = make(c"MTLTextureDescriptor");
        send!(d, "setTextureType:", (), kind => usize);
        send!(d, "setPixelFormat:", (), format => usize);
        send!(d, "setWidth:", (), w => usize);
        if h > 0 { send!(d, "setHeight:", (), h => usize); }
        send!(d, "setUsage:", (), 5 => usize);   // read, target
        send!(d, "setStorageMode:", (), 2 => usize);   // private
        change(d);
        d
    };
    let texture = |kind: usize, format: usize, w: usize, h: usize, change: &dyn Fn(Id)| checked("texture", send!(gpu, "newTextureWithDescriptor:", Id, describe(kind, format, w, h, change) => Id), NONE);
    let sampler = |change: &dyn Fn(Id)| { let d = make(c"MTLSamplerDescriptor"); change(d); checked("sampler", send!(gpu, "newSamplerStateWithDescriptor:", Id, d => Id), NONE) };
    let depth_state = |change: &dyn Fn(Id)| { let d = make(c"MTLDepthStencilDescriptor"); change(d); checked("depth state", send!(gpu, "newDepthStencilStateWithDescriptor:", Id, d => Id), NONE) };
    let render_state = |change: &dyn Fn(Id)| {
        let (d, mut error) = (make(c"MTLRenderPipelineDescriptor"), NONE);
        send!(d, "setVertexFunction:", (), function("vs") => Id);
        send!(d, "setFragmentFunction:", (), function("fs") => Id);
        send!(at(send!(d, "colorAttachments", Id), 0), "setPixelFormat:", (), 80 => usize);
        change(d);
        let made = send!(gpu, "newRenderPipelineStateWithDescriptor:error:", Id, d => Id, &mut error => *mut Id);
        checked("render pipeline", made, error)
    };
    let compute_state = |f: Id| { let mut error = NONE; let made = send!(gpu, "newComputePipelineStateWithFunction:error:", Id, f => Id, &mut error => *mut Id); checked("compute pipeline", made, error) };

    let (marks, shared, private) = (buffer(0x12000, 0), buffer(0x9000, 0), buffer(0x9000, 32));
    let (target, picture) = (texture(2, 80, 640, 480, &|_| ()), texture(2, 80, 256, 128, &|_| ()));
    let (plain, state, compute) = (sampler(&|_| ()), render_state(&|_| ()), compute_state(function("work")));
    let (fence, event) = (send!(gpu, "newFence", Id), send!(gpu, "newEvent", Id));

    let number = std::cell::Cell::new(0);
    let case = |name: &str, body: &dyn Fn(Id)| {
        let n = number.replace(number.get() + 1);
        if n < first { return; }
        println!("case {n} {name}");
        let pool = objc_autoreleasePoolPush();
        let commands = send!(queue, "commandBuffer", Id);
        let e = send!(commands, "blitCommandEncoder", Id);
        send!(e, "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:", (), marks => Id, 0x10000 + n * 4 => usize, marks => Id, 0 => usize, 4 => usize);
        send!(e, "endEncoding", ());
        body(commands);
        send!(commands, "commit", ());
        send!(commands, "waitUntilCompleted", ());
        let error = send!(commands, "error", Id);
        if !error.is_null() { println!("  error: {}", std::ffi::CStr::from_ptr(send!(send!(error, "localizedDescription", Id), "UTF8String", *const c_char)).to_string_lossy()); }
        objc_autoreleasePoolPop(pool);
    };
    let pass = |change: &dyn Fn(Id, Id)| {
        let pass = send!(objc_getClass(c"MTLRenderPassDescriptor".as_ptr()), "renderPassDescriptor", Id);
        let a = at(send!(pass, "colorAttachments", Id), 0);
        send!(a, "setTexture:", (), target => Id);
        send!(a, "setLoadAction:", (), 2 => usize);   // clear
        send!(a, "setStoreAction:", (), 1 => usize);   // store
        change(pass, a);
        pass
    };
    let pass_case = |name: &str, change: &dyn Fn(Id, Id)| case(name, &|c| { let e = send!(c, "renderCommandEncoderWithDescriptor:", Id, pass(change) => Id); send!(e, "endEncoding", ()); });
    let draw = |e: Id| send!(e, "drawPrimitives:vertexStart:vertexCount:", (), 3 => usize, 0 => usize, 3 => usize);
    // The call between the pipeline and a draw: what a call changes may only be sent with the draw.
    let render = |name: &str, body: &dyn Fn(Id)| case(name, &|c| {
        let e = send!(c, "renderCommandEncoderWithDescriptor:", Id, pass(&|_, _| ()) => Id);
        send!(e, "setRenderPipelineState:", (), state => Id);
        body(e);
        draw(e);
        send!(e, "endEncoding", ());
    });
    let computing = |name: &str, body: &dyn Fn(Id)| case(name, &|c| {
        let e = send!(c, "computeCommandEncoder", Id);
        send!(e, "setComputePipelineState:", (), compute => Id);
        body(e);
        send!(e, "dispatchThreadgroups:threadsPerThreadgroup:", (), size(1, 1, 1) => Size, size(1, 1, 1) => Size);
        send!(e, "endEncoding", ());
    });
    let blit = |name: &str, body: &dyn Fn(Id)| case(name, &|c| { let e = send!(c, "blitCommandEncoder", Id); body(e); send!(e, "endEncoding", ()); });
    // A texture, shown to the shader, so that its object is made.
    let shown = |name: &str, make: &dyn Fn() -> Id| render(name, &|e| send!(e, "setFragmentTexture:atIndex:", (), make() => Id, 0 => usize));

    case("nothing", &|_| ());

    // Render passes.
    pass_case("pass", &|_, _| ());
    pass_case("pass: clear 0.125 0.25 0.5 0.75", &|_, a| send!(a, "setClearColor:", (), Color { r: 0.125, g: 0.25, b: 0.5, a: 0.75 } => Color));
    pass_case("pass: load", &|_, a| send!(a, "setLoadAction:", (), 1 => usize));
    pass_case("pass: don't care, don't store", &|_, a| { send!(a, "setLoadAction:", (), 0 => usize); send!(a, "setStoreAction:", (), 0 => usize); });
    let layers = texture(3, 80, 640, 480, &|d| { send!(d, "setArrayLength:", (), 6 => usize); send!(d, "setMipmapLevelCount:", (), 4 => usize); });
    pass_case("pass: level 2, slice 3", &|_, a| { send!(a, "setTexture:", (), layers => Id); send!(a, "setLevel:", (), 2 => usize); send!(a, "setSlice:", (), 3 => usize); });
    pass_case("pass: size 0x123 0x145", &|p, _| { send!(p, "setRenderTargetWidth:", (), 0x123 => usize); send!(p, "setRenderTargetHeight:", (), 0x145 => usize); });
    pass_case("pass: 5 layers", &|p, a| { send!(a, "setTexture:", (), layers => Id); send!(p, "setRenderTargetArrayLength:", (), 5 => usize); });
    let volume = texture(7, 80, 64, 32, &|d| send!(d, "setDepth:", (), 16 => usize));
    pass_case("pass: depth plane 7", &|_, a| { send!(a, "setTexture:", (), volume => Id); send!(a, "setDepthPlane:", (), 7 => usize); });
    pass_case("pass: second target is number 2, clear 0.375", &|p, _| { let b = at(send!(p, "colorAttachments", Id), 2); send!(b, "setTexture:", (), texture(2, 115, 640, 480, &|_| ()) => Id); send!(b, "setLoadAction:", (), 2 => usize); send!(b, "setStoreAction:", (), 1 => usize); send!(b, "setClearColor:", (), Color { r: 0.375, g: 0.0, b: 0.0, a: 0.0 } => Color); });
    let many = texture(4, 80, 640, 480, &|d| send!(d, "setSampleCount:", (), 4 => usize));
    pass_case("pass: 4 samples, resolve", &|_, a| { send!(a, "setTexture:", (), many => Id); send!(a, "setResolveTexture:", (), target => Id); send!(a, "setStoreAction:", (), 2 => usize); });
    pass_case("pass: 4 samples, store and resolve to level 1, slice 2", &|_, a| { send!(a, "setTexture:", (), many => Id); send!(a, "setResolveTexture:", (), layers => Id); send!(a, "setResolveLevel:", (), 0 => usize); send!(a, "setResolveSlice:", (), 2 => usize); send!(a, "setStoreAction:", (), 3 => usize); });
    let depth = texture(2, 260, 640, 480, &|_| ());   // Depth32Float_Stencil8
    pass_case("pass: depth clear 0.625, stencil clear 0x5a", &|p, _| {
        let (d, s) = (send!(p, "depthAttachment", Id), send!(p, "stencilAttachment", Id));
        send!(d, "setTexture:", (), depth => Id); send!(d, "setLoadAction:", (), 2 => usize); send!(d, "setStoreAction:", (), 1 => usize); send!(d, "setClearDepth:", (), 0.625 => f64);
        send!(s, "setTexture:", (), depth => Id); send!(s, "setLoadAction:", (), 2 => usize); send!(s, "setStoreAction:", (), 1 => usize); send!(s, "setClearStencil:", (), 0x5a => u32);
    });
    pass_case("pass: visibility buffer", &|p, _| send!(p, "setVisibilityResultBuffer:", (), private => Id));

    // Draws.
    render("draw: only the usual one", &|_| ());
    render("draw: start 0x11, 0x22 corners", &|e| send!(e, "drawPrimitives:vertexStart:vertexCount:", (), 3 => usize, 0x11 => usize, 0x22 => usize));
    for kind in [0usize, 1, 2, 4] { render(&format!("draw: kind {kind}"), &|e| send!(e, "drawPrimitives:vertexStart:vertexCount:", (), kind => usize, 0x11 => usize, 0x22 => usize)); }
    render("draw: 0x33 instances", &|e| send!(e, "drawPrimitives:vertexStart:vertexCount:instanceCount:", (), 3 => usize, 0x11 => usize, 0x22 => usize, 0x33 => usize));
    render("draw: 0x33 instances from 0x44", &|e| send!(e, "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:", (), 3 => usize, 0x11 => usize, 0x22 => usize, 0x33 => usize, 0x44 => usize));
    render("draw: 0x24 indices of 16 bits at 0x120", &|e| send!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:", (), 3 => usize, 0x24 => usize, 0 => usize, shared => Id, 0x120 => usize));
    render("draw: 0x24 indices of 32 bits at 0x120, 0x33 instances", &|e| send!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:", (), 3 => usize, 0x24 => usize, 1 => usize, shared => Id, 0x120 => usize, 0x33 => usize));
    render("draw: the same, first corner -0x55, first instance 0x44", &|e| send!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:", (), 3 => usize, 0x24 => usize, 1 => usize, shared => Id, 0x120 => usize, 0x33 => usize, -0x55 => isize, 0x44 => usize));
    render("draw: indirect at 0x230", &|e| send!(e, "drawPrimitives:indirectBuffer:indirectBufferOffset:", (), 3 => usize, shared => Id, 0x230 => usize));
    render("draw: 32 bit indices at 0x120, indirect at 0x230", &|e| send!(e, "drawIndexedPrimitives:indexType:indexBuffer:indexBufferOffset:indirectBuffer:indirectBufferOffset:", (), 3 => usize, 1 => usize, shared => Id, 0x120 => usize, private => Id, 0x230 => usize));

    // What a pass is told.
    for stage in ["Vertex", "Fragment"] {
        let say = |what: &str| format!("{}{what}", stage.to_lowercase());
        macro_rules! stage { ($e:expr, $vertex:literal, $fragment:literal $(, $arg:expr => $ty:ty)*) => { if stage == "Vertex" { send!($e, $vertex, () $(, $arg => $ty)*) } else { send!($e, $fragment, () $(, $arg => $ty)*) } } }
        render(&say(" buffer 5 at 0x340"), &|e| stage!(e, "setVertexBuffer:offset:atIndex:", "setFragmentBuffer:offset:atIndex:", private => Id, 0x340 => usize, 5 => usize));
        render(&say(" buffer 5 at 0x340, then 0x560"), &|e| {
            stage!(e, "setVertexBuffer:offset:atIndex:", "setFragmentBuffer:offset:atIndex:", private => Id, 0x340 => usize, 5 => usize);
            draw(e);
            stage!(e, "setVertexBufferOffset:atIndex:", "setFragmentBufferOffset:atIndex:", 0x560 => usize, 5 => usize);
        });
        let (buffers, offsets) = ([shared, private, shared], [0x100usize, 0x200, 0x300]);
        render(&say(" buffers 6 to 8"), &|e| stage!(e, "setVertexBuffers:offsets:withRange:", "setFragmentBuffers:offsets:withRange:", buffers.as_ptr() => *const Id, offsets.as_ptr() => *const usize, Range { at: 6, len: 3 } => Range));
        let bytes: Vec<u32> = (0..10).map(|i| 0x5257_0000 + i).collect();
        render(&say(" bytes 5"), &|e| stage!(e, "setVertexBytes:length:atIndex:", "setFragmentBytes:length:atIndex:", bytes.as_ptr() => *const u32, 40 => usize, 5 => usize));
        render(&say(" no buffer 5"), &|e| { stage!(e, "setVertexBuffer:offset:atIndex:", "setFragmentBuffer:offset:atIndex:", private => Id, 0 => usize, 5 => usize); draw(e); stage!(e, "setVertexBuffer:offset:atIndex:", "setFragmentBuffer:offset:atIndex:", NONE => Id, 0 => usize, 5 => usize); });
        render(&say(" texture 5"), &|e| stage!(e, "setVertexTexture:atIndex:", "setFragmentTexture:atIndex:", picture => Id, 5 => usize));
        render(&say(" textures 6 to 8"), &|e| stage!(e, "setVertexTextures:withRange:", "setFragmentTextures:withRange:", [picture, layers, picture].as_ptr() => *const Id, Range { at: 6, len: 3 } => Range));
        render(&say(" sampler 5"), &|e| stage!(e, "setVertexSamplerState:atIndex:", "setFragmentSamplerState:atIndex:", plain => Id, 5 => usize));
        render(&say(" sampler 5, levels 1.5 to 2.5"), &|e| stage!(e, "setVertexSamplerState:lodMinClamp:lodMaxClamp:atIndex:", "setFragmentSamplerState:lodMinClamp:lodMaxClamp:atIndex:", plain => Id, 1.5 => f32, 2.5 => f32, 5 => usize));
    }
    render("blend colour 0.125 0.25 0.5 0.75", &|e| send!(e, "setBlendColorRed:green:blue:alpha:", (), 0.125 => f32, 0.25 => f32, 0.5 => f32, 0.75 => f32));
    render("cull mode 2", &|e| send!(e, "setCullMode:", (), 2 => usize));
    render("winding 1", &|e| send!(e, "setFrontFacingWinding:", (), 1 => usize));
    render("fill mode 1", &|e| send!(e, "setTriangleFillMode:", (), 1 => usize));
    render("depth clip mode 1", &|e| send!(e, "setDepthClipMode:", (), 1 => usize));
    render("depth bias 1.5 2.5 3.5", &|e| send!(e, "setDepthBias:slopeScale:clamp:", (), 1.5 => f32, 2.5 => f32, 3.5 => f32));
    render("depth state", &|e| send!(e, "setDepthStencilState:", (), depth_state(&|_| ()) => Id));
    render("stencil value 0x5a", &|e| send!(e, "setStencilReferenceValue:", (), 0x5a => u32));
    render("stencil values 0x5a, 0x6b", &|e| send!(e, "setStencilFrontReferenceValue:backReferenceValue:", (), 0x5a => u32, 0x6b => u32));
    let view = |x: f64| Viewport { x, y: 2.5, w: 3.5, h: 4.5, near: 0.25, far: 0.75 };
    render("viewport", &|e| send!(e, "setViewport:", (), view(1.5) => Viewport));
    render("2 viewports", &|e| send!(e, "setViewports:count:", (), [view(1.5), view(5.5)].as_ptr() => *const Viewport, 2 => usize));
    let cut = |x: usize| Scissor { x, y: 0x22, w: 0x33, h: 0x44 };
    render("scissor", &|e| send!(e, "setScissorRect:", (), cut(0x11) => Scissor));
    render("2 scissors", &|e| send!(e, "setScissorRects:count:", (), [cut(0x11), cut(0x55)].as_ptr() => *const Scissor, 2 => usize));
    render("line width 2.5", &|e| send!(e, "setLineWidth:", (), 2.5 => f32));
    case("visibility mode 2 at 0x128", &|c| {
        let e = send!(c, "renderCommandEncoderWithDescriptor:", Id, pass(&|p, _| send!(p, "setVisibilityResultBuffer:", (), private => Id)) => Id);
        send!(e, "setRenderPipelineState:", (), state => Id);
        send!(e, "setVisibilityResultMode:offset:", (), 2 => usize, 0x128 => usize);
        draw(e);
        send!(e, "endEncoding", ());
    });
    case("store actions decided later", &|c| {
        let e = send!(c, "renderCommandEncoderWithDescriptor:", Id, pass(&|p, a| {
            send!(a, "setStoreAction:", (), 4 => usize);
            for d in [send!(p, "depthAttachment", Id), send!(p, "stencilAttachment", Id)] { send!(d, "setTexture:", (), depth => Id); send!(d, "setStoreAction:", (), 4 => usize); }
        }) => Id);
        send!(e, "setColorStoreAction:atIndex:", (), 1 => usize, 0 => usize);
        send!(e, "setDepthStoreAction:", (), 1 => usize);
        send!(e, "setStencilStoreAction:", (), 0 => usize);
        send!(e, "endEncoding", ());
    });
    render("texture barrier", &|e| send!(e, "textureBarrier", ()));
    render("barrier for textures, after 2, before 1", &|e| send!(e, "memoryBarrierWithScope:afterStages:beforeStages:", (), 2 => usize, 2 => usize, 1 => usize));
    render("barrier for 2 objects, after 1, before 2", &|e| send!(e, "memoryBarrierWithResources:count:afterStages:beforeStages:", (), [private, picture].as_ptr() => *const Id, 2 => usize, 1 => usize, 2 => usize));
    render("fence, after stage 2", &|e| send!(e, "updateFence:afterStages:", (), fence => Id, 2 => usize));
    render("wait for fence, before stage 1", &|e| send!(e, "waitForFence:beforeStages:", (), fence => Id, 1 => usize));
    render("use object, read and write", &|e| send!(e, "useResource:usage:", (), private => Id, 3 => usize));
    render("use 2 objects, read, stage 2", &|e| send!(e, "useResources:count:usage:stages:", (), [private, picture].as_ptr() => *const Id, 2 => usize, 1 => usize, 2 => usize));
    render("signpost and group", &|e| { send!(e, "insertDebugSignpost:", (), string("signpost") => Id); send!(e, "pushDebugGroup:", (), string("group") => Id); send!(e, "popDebugGroup", ()); });
    case("parallel render passes", &|c| {
        let p = send!(c, "parallelRenderCommandEncoderWithDescriptor:", Id, pass(&|_, _| ()) => Id);
        let both = [0, 1].map(|_| send!(p, "renderCommandEncoder", Id));
        for e in both { send!(e, "setRenderPipelineState:", (), state => Id); draw(e); send!(e, "endEncoding", ()); }
        send!(p, "endEncoding", ());
    });

    // Compute.
    computing("compute", &|_| ());
    computing("compute: 0x11 0x12 0x13 groups of 8 4 2", &|e| send!(e, "dispatchThreadgroups:threadsPerThreadgroup:", (), size(0x11, 0x12, 0x13) => Size, size(8, 4, 2) => Size));
    computing("compute: 0x51 0x52 0x53 threads in groups of 8 4 2", &|e| send!(e, "dispatchThreads:threadsPerThreadgroup:", (), size(0x51, 0x52, 0x53) => Size, size(8, 4, 2) => Size));
    computing("compute: indirect at 0x230, groups of 8 4 2", &|e| send!(e, "dispatchThreadgroupsWithIndirectBuffer:indirectBufferOffset:threadsPerThreadgroup:", (), shared => Id, 0x230 => usize, size(8, 4, 2) => Size));
    computing("compute: buffer 5 at 0x340, then 0x560", &|e| { send!(e, "setBuffer:offset:atIndex:", (), private => Id, 0x340 => usize, 5 => usize); send!(e, "setBufferOffset:atIndex:", (), 0x560 => usize, 5 => usize); });
    computing("compute: buffers 6 to 8", &|e| send!(e, "setBuffers:offsets:withRange:", (), [shared, private, shared].as_ptr() => *const Id, [0x100usize, 0x200, 0x300].as_ptr() => *const usize, Range { at: 6, len: 3 } => Range));
    computing("compute: bytes 5", &|e| send!(e, "setBytes:length:atIndex:", (), [0x5257_0000u32, 0x5257_0001, 0x5257_0002, 0x5257_0003].as_ptr() => *const u32, 16 => usize, 5 => usize));
    computing("compute: texture 5", &|e| send!(e, "setTexture:atIndex:", (), picture => Id, 5 => usize));
    computing("compute: sampler 5", &|e| send!(e, "setSamplerState:atIndex:", (), plain => Id, 5 => usize));
    computing("compute: sampler 5, levels 1.5 to 2.5", &|e| send!(e, "setSamplerState:lodMinClamp:lodMaxClamp:atIndex:", (), plain => Id, 1.5 => f32, 2.5 => f32, 5 => usize));
    computing("compute: group memory 0 of 0x450", &|e| send!(e, "setThreadgroupMemoryLength:atIndex:", (), 0x450 => usize, 0 => usize));
    computing("compute: stage in region", &|e| send!(e, "setStageInRegion:", (), Region { at: size(0x11, 0x12, 0x13), size: size(0x21, 0x22, 0x23) } => Region));
    computing("compute: barrier for buffers", &|e| send!(e, "memoryBarrierWithScope:", (), 1 => usize));
    computing("compute: barrier for 2 objects", &|e| send!(e, "memoryBarrierWithResources:count:", (), [private, picture].as_ptr() => *const Id, 2 => usize));
    computing("compute: fence", &|e| send!(e, "updateFence:", (), fence => Id));
    computing("compute: wait for fence", &|e| send!(e, "waitForFence:", (), fence => Id));
    computing("compute: use object, write", &|e| send!(e, "useResource:usage:", (), private => Id, 2 => usize));
    case("compute: two at once", &|c| {
        let e = send!(c, "computeCommandEncoderWithDispatchType:", Id, 1 => usize);
        send!(e, "setComputePipelineState:", (), compute => Id);
        for _ in 0..2 { send!(e, "dispatchThreadgroups:threadsPerThreadgroup:", (), size(1, 1, 1) => Size, size(1, 1, 1) => Size); }
        send!(e, "endEncoding", ());
    });
    case("compute: with a constant, 0x1234567", &|c| {
        let (values, mut error) = (make(c"MTLFunctionConstantValues"), NONE);
        send!(values, "setConstantValue:type:atIndex:", (), &0x1234567i32 => *const i32, 29 => usize, 5 => usize);   // int
        let f = send!(library, "newFunctionWithName:constantValues:error:", Id, string("special") => Id, values => Id, &mut error => *mut Id);
        let e = send!(c, "computeCommandEncoder", Id);
        send!(e, "setComputePipelineState:", (), compute_state(checked("special", f, error)) => Id);
        send!(e, "setBuffer:offset:atIndex:", (), private => Id, 0 => usize, 0 => usize);
        send!(e, "dispatchThreadgroups:threadsPerThreadgroup:", (), size(1, 1, 1) => Size, size(1, 1, 1) => Size);
        send!(e, "endEncoding", ());
    });

    // Copies.
    blit("copy: buffer to buffer", &|e| send!(e, "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:", (), shared => Id, 0x120 => usize, private => Id, 0x340 => usize, 0x560 => usize));
    let origin = size(0x10, 0x20, 0);
    blit("copy: buffer at 0x100, 0x200 a line, 0x4000 a picture, 0x40 x 0x20, to slice 3, level 1, at 0x10 0x20", &|e| send!(e, "copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:", (), shared => Id, 0x100 => usize, 0x200 => usize, 0x4000 => usize, size(0x40, 0x20, 1) => Size, layers => Id, 3 => usize, 1 => usize, origin => Size));
    blit("copy: the same to a depth picture, only depth", &|e| send!(e, "copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:options:", (), shared => Id, 0x100 => usize, 0x200 => usize, 0x4000 => usize, size(0x40, 0x20, 1) => Size, depth => Id, 0 => usize, 0 => usize, origin => Size, 1 => usize));
    blit("copy: slice 3, level 1, at 0x10 0x20, 0x40 x 0x20, to buffer at 0x100", &|e| send!(e, "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:", (), layers => Id, 3 => usize, 1 => usize, origin => Size, size(0x40, 0x20, 1) => Size, shared => Id, 0x100 => usize, 0x200 => usize, 0x4000 => usize));
    blit("copy: slice 3, level 1, at 0x10 0x20, 0x40 x 0x20, to slice 0, level 0, at 5 6", &|e| send!(e, "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:", (), layers => Id, 3 => usize, 1 => usize, origin => Size, size(0x40, 0x20, 1) => Size, picture => Id, 0 => usize, 0 => usize, size(5, 6, 0) => Size));
    blit("copy: a whole texture", &|e| send!(e, "copyFromTexture:toTexture:", (), target => Id, texture(2, 80, 640, 480, &|_| ()) => Id));
    blit("copy: slice 1, level 2, to slice 3, level 2, 2 slices, 1 level", &|e| send!(e, "copyFromTexture:sourceSlice:sourceLevel:toTexture:destinationSlice:destinationLevel:sliceCount:levelCount:", (), layers => Id, 1 => usize, 2 => usize, layers => Id, 3 => usize, 2 => usize, 2 => usize, 1 => usize));
    blit("fill: 0x450 at 0x230 with 0x5a", &|e| send!(e, "fillBuffer:range:value:", (), private => Id, Range { at: 0x230, len: 0x450 } => Range, 0x5a => u8));
    blit("fill: 0x450 at 0x230 with 0x12345678", &|e| send!(e, "fillBuffer:range:pattern4:", (), private => Id, Range { at: 0x230, len: 0x450 } => Range, 0x12345678 => u32));
    blit("fill: texture with a colour", &|e| send!(e, "fillTexture:level:slice:region:color:", (), layers => Id, 1 => usize, 3 => usize, Region { at: origin, size: size(0x40, 0x20, 1) } => Region, Color { r: 0.125, g: 0.25, b: 0.5, a: 0.75 } => Color));
    blit("mipmaps", &|e| send!(e, "generateMipmapsForTexture:", (), layers => Id));
    let managed = texture(2, 80, 64, 32, &|d| send!(d, "setStorageMode:", (), 1 => usize));
    blit("synchronize a buffer", &|e| send!(e, "synchronizeResource:", (), buffer(0x3000, 16) => Id));
    blit("synchronize a texture", &|e| send!(e, "synchronizeResource:", (), managed => Id));
    blit("synchronize slice 3, level 1", &|e| send!(e, "synchronizeTexture:slice:level:", (), texture(3, 80, 64, 32, &|d| { send!(d, "setStorageMode:", (), 1 => usize); send!(d, "setArrayLength:", (), 6 => usize); send!(d, "setMipmapLevelCount:", (), 4 => usize); }) => Id, 3 => usize, 1 => usize));
    blit("ready for the processor", &|e| send!(e, "optimizeContentsForCPUAccess:", (), picture => Id));
    blit("ready for the processor, slice 3, level 1", &|e| send!(e, "optimizeContentsForCPUAccess:slice:level:", (), layers => Id, 3 => usize, 1 => usize));
    blit("ready for the GPU", &|e| send!(e, "optimizeContentsForGPUAccess:", (), picture => Id));
    blit("ready for the GPU, slice 3, level 1", &|e| send!(e, "optimizeContentsForGPUAccess:slice:level:", (), layers => Id, 3 => usize, 1 => usize));
    blit("copy: fence", &|e| send!(e, "updateFence:", (), fence => Id));
    blit("copy: wait for fence", &|e| send!(e, "waitForFence:", (), fence => Id));

    // Between command buffers.
    case("signal an event with 0x77", &|c| send!(c, "encodeSignalEvent:value:", (), event => Id, 0x77 => u64));
    case("wait for an event at 0x77", &|c| send!(c, "encodeWaitForEvent:value:", (), event => Id, 0x77 => u64));
    let both = send!(gpu, "newSharedEvent", Id);
    case("signal a shared event with 0x88", &|c| send!(c, "encodeSignalEvent:value:", (), both => Id, 0x88 => u64));
    case("wait for a shared event at 0x88", &|c| send!(c, "encodeWaitForEvent:value:", (), both => Id, 0x88 => u64));

    // Objects.
    for kind in 0usize..=8 {
        shown(&format!("texture of kind {kind}"), &|| texture(kind, 80, 64, if kind < 2 { 0 } else if kind == 5 || kind == 6 { 64 } else { 32 }, &|d| {
            if [1, 3, 6, 8].contains(&kind) { send!(d, "setArrayLength:", (), 5 => usize); }
            if [4, 8].contains(&kind) { send!(d, "setSampleCount:", (), 4 => usize); }
            if kind == 7 { send!(d, "setDepth:", (), 16 => usize); }
        }));
    }
    for format in [1usize, 10, 13, 25, 30, 55, 65, 70, 71, 81, 90, 94, 103, 115, 125, 130, 252, 253, 260] { shown(&format!("texture of format {format}"), &|| texture(2, format, 64, 32, &|_| ())); }
    for usage in [1usize, 2, 3, 4, 7, 16, 23] { shown(&format!("texture for usage {usage}"), &|| texture(2, 80, 64, 32, &|d| send!(d, "setUsage:", (), usage => usize))); }
    for storage in [0usize, 1] { shown(&format!("texture in storage {storage}"), &|| texture(2, 80, 64, 32, &|d| send!(d, "setStorageMode:", (), storage => usize))); }
    shown("texture with levels", &|| texture(2, 80, 64, 32, &|d| send!(d, "setMipmapLevelCount:", (), 4 => usize)));
    shown("texture with swapped colours", &|| texture(2, 80, 64, 32, &|d| send!(d, "setSwizzle:", (), Swizzle { r: 5, g: 4, b: 3, a: 1 } => Swizzle)));
    shown("texture with bytes from the program", &|| { let t = texture(2, 80, 64, 32, &|d| send!(d, "setStorageMode:", (), 1 => usize)); let b: Vec<u32> = (0..2048).map(|i| 0x5257_0000 + i).collect(); send!(t, "replaceRegion:mipmapLevel:withBytes:bytesPerRow:", (), Region { at: size(0, 0, 0), size: size(64, 32, 1) } => Region, 0 => usize, b.as_ptr() => *const u32, 256 => usize); t });
    shown("view with another format", &|| send!(texture(2, 80, 64, 32, &|d| send!(d, "setUsage:", (), 21 => usize)), "newTextureViewWithPixelFormat:", Id, 81 => usize));
    shown("view of levels 1 and 2, slices 2 to 4", &|| send!(layers, "newTextureViewWithPixelFormat:textureType:levels:slices:", Id, 80 => usize, 3 => usize, Range { at: 1, len: 2 } => Range, Range { at: 2, len: 3 } => Range));
    shown("view with swapped colours", &|| send!(layers, "newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:", Id, 80 => usize, 2 => usize, Range { at: 0, len: 1 } => Range, Range { at: 3, len: 1 } => Range, Swizzle { r: 5, g: 4, b: 3, a: 1 } => Swizzle));
    shown("texture on a buffer at 0x400, 0x200 a line", &|| send!(shared, "newTextureWithDescriptor:offset:bytesPerRow:", Id, describe(2, 80, 64, 32, &|d| send!(d, "setStorageMode:", (), 0 => usize)) => Id, 0x400 => usize, 0x200 => usize));
    let heap = || { let d = make(c"MTLHeapDescriptor"); send!(d, "setSize:", (), 0x100000 => usize); send!(d, "setStorageMode:", (), 2 => usize); checked("heap", send!(gpu, "newHeapWithDescriptor:", Id, d => Id), NONE) };
    shown("texture in a heap", &|| checked("texture", send!(heap(), "newTextureWithDescriptor:", Id, describe(2, 80, 64, 32, &|_| ()) => Id), NONE));
    render("buffers in a heap", &|e| { let h = heap(); for i in 0..2 { send!(e, "setVertexBuffer:offset:atIndex:", (), checked("buffer", send!(h, "newBufferWithLength:options:", Id, 0x3000 => usize, 32 => usize), NONE) => Id, 0 => usize, i => usize); } send!(e, "useHeap:", (), h => Id); });

    let sampled = |name: &str, change: &dyn Fn(Id)| render(name, &|e| send!(e, "setFragmentSamplerState:atIndex:", (), sampler(change) => Id, 0 => usize));
    sampled("sampler: plain", &|_| ());
    sampled("sampler: smaller 1", &|d| send!(d, "setMinFilter:", (), 1 => usize));
    sampled("sampler: larger 1", &|d| send!(d, "setMagFilter:", (), 1 => usize));
    sampled("sampler: levels 2", &|d| send!(d, "setMipFilter:", (), 2 => usize));
    sampled("sampler: at the edges 2 3 1", &|d| { send!(d, "setSAddressMode:", (), 2 => usize); send!(d, "setTAddressMode:", (), 3 => usize); send!(d, "setRAddressMode:", (), 1 => usize); });
    sampled("sampler: border, colour 2", &|d| { send!(d, "setSAddressMode:", (), 5 => usize); send!(d, "setBorderColor:", (), 2 => usize); });
    sampled("sampler: anisotropy 8", &|d| send!(d, "setMaxAnisotropy:", (), 8 => usize));
    sampled("sampler: pixels instead of 0 to 1", &|d| { send!(d, "setNormalizedCoordinates:", (), 0 => i8); send!(d, "setSAddressMode:", (), 0 => usize); });
    sampled("sampler: levels 1.5 to 2.5", &|d| { send!(d, "setLodMinClamp:", (), 1.5 => f32); send!(d, "setLodMaxClamp:", (), 2.5 => f32); });
    sampled("sampler: compare 3", &|d| send!(d, "setCompareFunction:", (), 3 => usize));

    let tested = |name: &str, change: &dyn Fn(Id)| render(name, &|e| send!(e, "setDepthStencilState:", (), depth_state(change) => Id));
    tested("depth: compare 3, write", &|d| { send!(d, "setDepthCompareFunction:", (), 3 => usize); send!(d, "setDepthWriteEnabled:", (), 1 => i8); });
    for (name, front) in [("depth: stencil in front", true), ("depth: stencil at the back", false)] { tested(name, &|d| {
        let s = make(c"MTLStencilDescriptor");
        send!(s, "setStencilCompareFunction:", (), 4 => usize); send!(s, "setStencilFailureOperation:", (), 1 => usize); send!(s, "setDepthFailureOperation:", (), 2 => usize); send!(s, "setDepthStencilPassOperation:", (), 5 => usize);
        send!(s, "setReadMask:", (), 0x5a => u32); send!(s, "setWriteMask:", (), 0x6b => u32);
        if front { send!(d, "setFrontFaceStencil:", (), s => Id) } else { send!(d, "setBackFaceStencil:", (), s => Id) }
    }); }

    let piped = |name: &str, change: &dyn Fn(Id, Id)| render(name, &|e| { let s = render_state(&|d| change(d, at(send!(d, "colorAttachments", Id), 0))); send!(e, "setRenderPipelineState:", (), s => Id); });
    piped("pipeline: plain", &|_, _| ());
    piped("pipeline: blend 4 5 1, alpha 1 5 2", &|_, a| { send!(a, "setBlendingEnabled:", (), 1 => i8); send!(a, "setSourceRGBBlendFactor:", (), 4 => usize); send!(a, "setDestinationRGBBlendFactor:", (), 5 => usize); send!(a, "setRgbBlendOperation:", (), 1 => usize); send!(a, "setSourceAlphaBlendFactor:", (), 1 => usize); send!(a, "setDestinationAlphaBlendFactor:", (), 5 => usize); send!(a, "setAlphaBlendOperation:", (), 2 => usize); });
    piped("pipeline: write mask 5", &|_, a| send!(a, "setWriteMask:", (), 5 => usize));
    piped("pipeline: second target is number 2", &|d, _| send!(at(send!(d, "colorAttachments", Id), 2), "setPixelFormat:", (), 115 => usize));
    piped("pipeline: depth and stencil 260", &|d, _| { send!(d, "setDepthAttachmentPixelFormat:", (), 260 => usize); send!(d, "setStencilAttachmentPixelFormat:", (), 260 => usize); });
    piped("pipeline: 4 samples", &|d, _| send!(d, "setRasterSampleCount:", (), 4 => usize));
    piped("pipeline: alpha to coverage", &|d, _| send!(d, "setAlphaToCoverageEnabled:", (), 1 => i8));
    piped("pipeline: alpha to one", &|d, _| send!(d, "setAlphaToOneEnabled:", (), 1 => i8));
    piped("pipeline: no fragments", &|d, _| { send!(d, "setFragmentFunction:", (), NONE => Id); send!(d, "setRasterizationEnabled:", (), 0 => i8); });
    piped("pipeline: triangles", &|d, _| send!(d, "setInputPrimitiveTopology:", (), 3 => usize));
    piped("pipeline: corners from buffers", &|d, _| {
        let v = send!(objc_getClass(c"MTLVertexDescriptor".as_ptr()), "vertexDescriptor", Id);
        for (i, format, offset, buffer) in [(0usize, 31usize, 0x10usize, 7usize), (1, 29, 0x24, 8)] { let a = at(send!(v, "attributes", Id), i); send!(a, "setFormat:", (), format => usize); send!(a, "setOffset:", (), offset => usize); send!(a, "setBufferIndex:", (), buffer => usize); }
        for (i, stride, step, rate) in [(7usize, 0x40usize, 1usize, 1usize), (8, 0x50, 2, 3)] { let l = at(send!(v, "layouts", Id), i); send!(l, "setStride:", (), stride => usize); send!(l, "setStepFunction:", (), step => usize); send!(l, "setStepRate:", (), rate => usize); }
        send!(d, "setVertexDescriptor:", (), v => Id);
        send!(d, "setVertexFunction:", (), function("vin") => Id);
    });

    // Numbers that don't fit into 16 bits, each alone.
    let big = 0x12340usize;
    for (start, count, instances, base) in [(big, 3usize, 1usize, 0usize), (3, big, 1, 0), (3, 6, big, 0), (big, 6, 2, 0), (3, 6, 2, big), (big, 6, 2, 4)] {
        render(&format!("large draw: start {start:#x}, {count:#x} corners, {instances:#x} instances from {base:#x}"), &|e| send!(e, "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:", (), 3 => usize, start => usize, count => usize, instances => usize, base => usize));
    }
    let large = buffer(0x100000, 0);
    for (count, offset, instances, first, base) in [(6usize, big, 1usize, 0isize, 0usize), (big, 0x120, 1, 0, 0), (6, big, 2, 0, 0), (6, 0x120, big, 0, 0), (6, big, 2, 5, 4), (6, 0x120, 2, 0x12345, 4), (6, 0x120, 2, 5, big)] {
        render(&format!("large draw: {count:#x} indices at {offset:#x}, {instances:#x} instances from {base:#x}, first corner {first:#x}"), &|e| send!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:", (), 3 => usize, count => usize, 0 => usize, large => Id, offset => usize, instances => usize, first => isize, base => usize));
    }
    render("large draw: no instances named", &|e| { send!(e, "drawPrimitives:vertexStart:vertexCount:", (), 3 => usize, big => usize, 6 => usize); send!(e, "drawPrimitives:vertexStart:vertexCount:", (), 4 => usize, 5 => usize, big => usize); });
    render("large draw: 2 instances, no first one named", &|e| send!(e, "drawPrimitives:vertexStart:vertexCount:instanceCount:", (), 3 => usize, big => usize, 6 => usize, 2 => usize));
    render("large draw: 32 bit indices at 0x12340", &|e| {
        send!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:", (), 3 => usize, 6 => usize, 1 => usize, large => Id, big => usize);
        send!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:", (), 3 => usize, 6 => usize, 1 => usize, large => Id, big => usize, 2 => usize);
        send!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:", (), 3 => usize, 6 => usize, 1 => usize, large => Id, big => usize, 2 => usize, -5 => isize, 4 => usize);
    });
    case("large: 12000 draws in a pass", &|c| {
        let e = send!(c, "renderCommandEncoderWithDescriptor:", Id, pass(&|_, _| ()) => Id);
        send!(e, "setRenderPipelineState:", (), state => Id);
        for i in 0..12000usize { send!(e, "drawPrimitives:vertexStart:vertexCount:", (), 3 => usize, i => usize, 3 => usize); }
        send!(e, "endEncoding", ());
    });
    case("large: 12000 fills", &|c| {
        let e = send!(c, "blitCommandEncoder", Id);
        for i in 0..12000usize { send!(e, "fillBuffer:range:value:", (), private => Id, Range { at: i, len: 4 } => Range, 1 => u8); }
        send!(e, "endEncoding", ());
    });

    // Passes that the first round left open.
    pass_case("pass: resolve to level 1, slice 2", &|_, a| { send!(a, "setTexture:", (), texture(4, 80, 320, 240, &|d| send!(d, "setSampleCount:", (), 4 => usize)) => Id); send!(a, "setResolveTexture:", (), layers => Id); send!(a, "setResolveLevel:", (), 1 => usize); send!(a, "setResolveSlice:", (), 2 => usize); send!(a, "setStoreAction:", (), 2 => usize); });
    pass_case("pass: resolve to depth plane 7", &|_, a| { send!(a, "setTexture:", (), texture(4, 80, 64, 32, &|d| send!(d, "setSampleCount:", (), 4 => usize)) => Id); send!(a, "setResolveTexture:", (), volume => Id); send!(a, "setResolveDepthPlane:", (), 7 => usize); send!(a, "setStoreAction:", (), 2 => usize); });
    pass_case("pass: depth resolve filter 2, stencil from depth sample", &|p, _| { let d = send!(p, "depthAttachment", Id); send!(d, "setTexture:", (), texture(4, 252, 640, 480, &|d| send!(d, "setSampleCount:", (), 4 => usize)) => Id); send!(d, "setResolveTexture:", (), texture(2, 252, 640, 480, &|_| ()) => Id); send!(d, "setStoreAction:", (), 2 => usize); send!(d, "setDepthResolveFilter:", (), 2 => usize); });
    pass_case("pass: store options 1", &|_, a| send!(a, "setStoreActionOptions:", (), 1 => usize));

    // Compute.
    computing("compute: stage in region, indirect at 0x230", &|e| send!(e, "setStageInRegionWithIndirectBuffer:indirectBufferOffset:", (), shared => Id, 0x230 => usize));
    computing("compute: writes, then reads the same", &|e| { send!(e, "setBuffer:offset:atIndex:", (), private => Id, 0 => usize, 0 => usize); for _ in 0..2 { send!(e, "dispatchThreadgroups:threadsPerThreadgroup:", (), size(2, 1, 1) => Size, size(1, 1, 1) => Size); } });
    computing("compute: with a loop in its arguments", &|e| send!(e, "setThreadgroupMemoryLength:atIndex:", (), 0x450 => usize, 3 => usize));
    println!("compute pipeline: threads {:#x}, width {:#x}, group memory {:#x}, for indirect commands {}", send!(compute, "maxTotalThreadsPerThreadgroup", usize), send!(compute, "threadExecutionWidth", usize), send!(compute, "staticThreadgroupMemoryLength", usize), send!(compute, "supportIndirectCommandBuffers", i8));

    // What the program changes itself.
    let managed_buffer = buffer(0x3000, 16);
    blit("managed buffer, used", &|e| send!(e, "fillBuffer:range:value:", (), managed_buffer => Id, Range { at: 0, len: 4 } => Range, 1 => u8));
    blit("managed buffer, changed", &|e| { send!(managed_buffer, "contents", *mut u32).write(7); send!(managed_buffer, "didModifyRange:", (), Range { at: 0x120, len: 0x1234 } => Range); send!(e, "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:", (), managed_buffer => Id, 0 => usize, private => Id, 0 => usize, 8 => usize); });
    let changed = |t: Id| { let b = vec![7u32; 2048]; send!(t, "replaceRegion:mipmapLevel:withBytes:bytesPerRow:", (), Region { at: size(8, 4, 0), size: size(16, 8, 1) } => Region, 0 => usize, b.as_ptr() => *const u32, 256 => usize); };
    render("managed texture, used", &|e| send!(e, "setFragmentTexture:atIndex:", (), managed => Id, 0 => usize));
    render("managed texture, changed", &|e| { changed(managed); send!(e, "setFragmentTexture:atIndex:", (), managed => Id, 0 => usize); });
    render("managed texture, used again", &|e| send!(e, "setFragmentTexture:atIndex:", (), managed => Id, 0 => usize));

    // Memory that macOS may take away and gives back.
    let spare = buffer(0x3000, 32);
    let fill = |e: Id| send!(e, "fillBuffer:range:value:", (), spare => Id, Range { at: 0, len: 4 } => Range, 1 => u8);
    blit("spare buffer, used", &fill);
    case("spare buffer, emptied", &|_| println!("  was {}", send!(spare, "setPurgeableState:", usize, 4 => usize)));
    case("spare buffer, kept again", &|_| println!("  was {}", send!(spare, "setPurgeableState:", usize, 2 => usize)));
    blit("spare buffer, used again", &fill);

    // Shared pictures.
    let surface = |w: usize, h: usize, format: u32, bytes: usize| {
        let d = make(c"NSMutableDictionary");
        for (key, value) in [("IOSurfaceWidth", w), ("IOSurfaceHeight", h), ("IOSurfaceBytesPerElement", bytes), ("IOSurfacePixelFormat", format as usize)] { send!(d, "setObject:forKey:", (), send!(objc_getClass(c"NSNumber".as_ptr()), "numberWithUnsignedInteger:", Id, value => usize) => Id, string(key) => Id); }
        checked("shared picture", IOSurfaceCreate(d), NONE)
    };
    let on = |s: Id, change: &dyn Fn(Id)| checked("texture", send!(gpu, "newTextureWithDescriptor:iosurface:plane:", Id, describe(2, 80, 0x130, 0xa0, &|d| { send!(d, "setStorageMode:", (), 1 => usize); change(d); }) => Id, s => Id, 0 => usize), NONE);
    let s = surface(0x130, 0xa0, u32::from_be_bytes(*b"BGRA"), 4);
    let t = on(s, &|_| ());
    render("shared picture", &|e| send!(e, "setFragmentTexture:atIndex:", (), t => Id, 0 => usize));
    pass_case("pass: into a shared picture", &|_, a| send!(a, "setTexture:", (), t => Id));
    case("shared picture, locked to read", &|_| { IOSurfaceLock(s, 1, NONE); IOSurfaceUnlock(s, 1, NONE); });
    case("shared picture, locked to write", &|_| { IOSurfaceLock(s, 0, NONE); IOSurfaceGetBaseAddress(s).cast::<u32>().write(7); IOSurfaceUnlock(s, 0, NONE); });
    render("shared picture, after that", &|e| send!(e, "setFragmentTexture:atIndex:", (), t => Id, 0 => usize));
    render("shared picture, view", &|e| send!(e, "setFragmentTexture:atIndex:", (), send!(on(s, &|d| send!(d, "setUsage:", (), 21 => usize)), "newTextureViewWithPixelFormat:", Id, 81 => usize) => Id, 0 => usize));
    case("shared picture let go", &|_| { send!(t, "release", ()); CFRelease(s); });

    // Texture flags and options.
    for (name, options) in [("write combined", 1usize), ("private, untracked", 0x120), ("tracked", 0x200)] { shown(&format!("texture with options {options:#x}: {name}"), &|| texture(2, 80, 64, 32, &|d| send!(d, "setResourceOptions:", (), options => usize))); }
    shown("texture not optimized for the GPU", &|| texture(2, 80, 64, 32, &|d| send!(d, "setAllowGPUOptimizedContents:", (), 0 => i8)));
    shown("texture only for the screen", &|| texture(2, 80, 64, 32, &|d| send!(d, "setFramebufferOnly:", (), 1 => i8)));
    sampled("sampler: levels averaged", &|d| send!(d, "setLodAverage:", (), 1 => i8));
    sampled("sampler: for argument buffers", &|d| send!(d, "setSupportArgumentBuffers:", (), 1 => i8));
    piped("pipeline: blend for one, indirect", &|d, _| send!(d, "setSupportIndirectCommandBuffers:", (), 1 => i8));
    piped("pipeline: buffers don't change", &|d, _| { send!(at(send!(d, "vertexBuffers", Id), 0), "setMutability:", (), 2 => usize); send!(at(send!(d, "fragmentBuffers", Id), 3), "setMutability:", (), 2 => usize); });
    piped("pipeline: with a name", &|d, _| send!(d, "setLabel:", (), string("the name") => Id));

    // Objects that end. Each is used first, or it may never have reached the engine.
    let ends = |name: &str, make: &dyn Fn() -> Id, on: &dyn Fn(Id, Id)| {
        let object = std::cell::Cell::new(NONE);
        render(&format!("{name}, used"), &|e| { object.set(make()); on(e, object.get()); });
        case(&format!("{name}, ended"), &|_| if !object.get().is_null() { send!(object.get(), "release", ()) });
    };
    ends("buffer", &|| buffer(0x3000, 32), &|e, o| send!(e, "setVertexBuffer:offset:atIndex:", (), o => Id, 0 => usize, 3 => usize));
    ends("texture", &|| texture(2, 80, 64, 32, &|_| ()), &|e, o| send!(e, "setVertexTexture:atIndex:", (), o => Id, 3 => usize));
    ends("view", &|| send!(layers, "newTextureViewWithPixelFormat:textureType:levels:slices:", Id, 81 => usize, 3 => usize, Range { at: 1, len: 2 } => Range, Range { at: 2, len: 3 } => Range), &|e, o| send!(e, "setVertexTexture:atIndex:", (), o => Id, 3 => usize));
    ends("sampler", &|| sampler(&|d| send!(d, "setMinFilter:", (), 1 => usize)), &|e, o| send!(e, "setVertexSamplerState:atIndex:", (), o => Id, 3 => usize));
    ends("depth state", &|| depth_state(&|d| send!(d, "setDepthCompareFunction:", (), 5 => usize)), &|e, o| send!(e, "setDepthStencilState:", (), o => Id));
    ends("render pipeline", &|| render_state(&|d| send!(at(send!(d, "colorAttachments", Id), 0), "setWriteMask:", (), 3 => usize)), &|e, o| send!(e, "setRenderPipelineState:", (), o => Id));
    ends("fence", &|| send!(gpu, "newFence", Id), &|e, o| send!(e, "updateFence:afterStages:", (), o => Id, 1 => usize));
    case("shader of its own, ended", &|_| {
        let l = send!(gpu, "newLibraryWithSource:options:error:", Id, string(&SHADERS.replace("more[0]", "more[1]")) => Id, NONE => Id, &mut NONE.clone() => *mut Id);
        let f = send!(l, "newFunctionWithName:", Id, string("work") => Id);
        for o in [compute_state(f), f, l] { send!(o, "release", ()); }
    });
    case("compute pipeline, ended", &|_| send!(compute, "release", ()));

    // macOS takes the memory of what isn't used for some seconds.
    let (idle, idle_picture) = (buffer(0x5000, 32), texture(2, 80, 64, 32, &|_| ()));
    let use_both = |e: Id| { send!(e, "setFragmentBuffer:offset:atIndex:", (), idle => Id, 0 => usize, 5 => usize); send!(e, "setFragmentTexture:atIndex:", (), idle_picture => Id, 0 => usize); };
    render("idle buffer and texture, used", &use_both);
    case("idle for 14 s", &|_| std::thread::sleep(Duration::from_secs(14)));
    render("idle buffer and texture, used again", &use_both);

    // Curved surfaces and commands from a buffer: they may not work here, so they come last.
    render("patches", &|e| {
        let v = send!(objc_getClass(c"MTLVertexDescriptor".as_ptr()), "vertexDescriptor", Id);
        let (a, l) = (at(send!(v, "attributes", Id), 0), at(send!(v, "layouts", Id), 9));
        send!(a, "setFormat:", (), 31 => usize); send!(a, "setBufferIndex:", (), 9 => usize); send!(l, "setStride:", (), 16 => usize); send!(l, "setStepFunction:", (), 4 => usize);
        let s = render_state(&|d| { send!(d, "setVertexDescriptor:", (), v => Id); send!(d, "setVertexFunction:", (), function("curved") => Id); send!(d, "setMaxTessellationFactor:", (), 8 => usize); send!(d, "setTessellationPartitionMode:", (), 2 => usize); });
        send!(e, "setRenderPipelineState:", (), s => Id);
        send!(e, "setVertexBuffer:offset:atIndex:", (), shared => Id, 0 => usize, 9 => usize);
        send!(e, "setTessellationFactorBuffer:offset:instanceStride:", (), shared => Id, 0x340 => usize, 0x20 => usize);
        send!(e, "setTessellationFactorScale:", (), 2.5 => f32);
        send!(e, "drawPatches:patchStart:patchCount:patchIndexBuffer:patchIndexBufferOffset:instanceCount:baseInstance:", (), 3 => usize, 0x11 => usize, 0x22 => usize, NONE => Id, 0 => usize, 0x33 => usize, 0x44 => usize);
        send!(e, "drawPatches:patchStart:patchCount:patchIndexBuffer:patchIndexBufferOffset:instanceCount:baseInstance:", (), 3 => usize, 0x11 => usize, 0x22 => usize, shared => Id, 0x120 => usize, 0x33 => usize, 0x44 => usize);
        send!(e, "drawIndexedPatches:patchStart:patchCount:patchIndexBuffer:patchIndexBufferOffset:controlPointIndexBuffer:controlPointIndexBufferOffset:instanceCount:baseInstance:", (), 3 => usize, 0x11 => usize, 0x22 => usize, NONE => Id, 0 => usize, private => Id, 0x560 => usize, 0x33 => usize, 0x44 => usize);
        send!(e, "drawPatches:patchStart:patchCount:patchIndexBuffer:patchIndexBufferOffset:instanceCount:baseInstance:", (), 3 => usize, big => usize, 0x22 => usize, NONE => Id, 0 => usize, 0x33 => usize, 0x44 => usize);
        send!(e, "drawIndexedPatches:patchStart:patchCount:patchIndexBuffer:patchIndexBufferOffset:controlPointIndexBuffer:controlPointIndexBufferOffset:instanceCount:baseInstance:", (), 3 => usize, big => usize, 0x22 => usize, NONE => Id, 0 => usize, private => Id, 0x560 => usize, 0x33 => usize, 0x44 => usize);
        send!(e, "drawIndexedPatches:patchIndexBuffer:patchIndexBufferOffset:controlPointIndexBuffer:controlPointIndexBufferOffset:indirectBuffer:indirectBufferOffset:", (), 3 => usize, NONE => Id, 0 => usize, shared => Id, 0x560 => usize, private => Id, 0x230 => usize);
        send!(e, "drawPatches:patchIndexBuffer:patchIndexBufferOffset:indirectBuffer:indirectBufferOffset:", (), 3 => usize, NONE => Id, 0 => usize, private => Id, 0x230 => usize);
    });
    case("commands from a buffer", &|_| {
        let d = make(c"MTLIndirectCommandBufferDescriptor");
        send!(d, "setCommandTypes:", (), 1 => usize);
        println!("  indirect command buffer: {:?}", send!(gpu, "newIndirectCommandBufferWithDescriptor:maxCommandCount:options:", Id, d => Id, 16 => usize, 0 => usize));
    });
    println!("all cases done");
}
