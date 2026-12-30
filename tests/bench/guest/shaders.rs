//! Makes a pipeline from every shader of rwsm-gpu's tests and uses the GPU once, so that the engine gets to see what macOS makes of them (RWSM_GPU_DUMP stores them).
use super::*;

const SOURCE: &str = include_str!("../../../src/rwsm-gpu/tests/shaders.metal");

pub fn run(version: Option<String>) { unsafe {
    let gpu = send!(MTLCopyAllDevices(), "objectAtIndex:", Id, 0 => usize);
    let mut error: Id = std::ptr::null_mut();
    let make = |class: &std::ffi::CStr| send!(send!(objc_getClass(class.as_ptr()), "alloc", Id), "init", Id);
    let options = make(c"MTLCompileOptions");
    if let Some((a, b)) = version.as_deref().and_then(|v| v.split_once('.')) { send!(options, "setLanguageVersion:", (), a.parse::<usize>().unwrap() << 16 | b.parse::<usize>().unwrap() => usize); }
    let library = send!(gpu, "newLibraryWithSource:options:error:", Id, string(SOURCE) => Id, options => Id, &mut error => *mut Id);
    let library = checked("shaders", library, error);
    let constants = make(c"MTLFunctionConstantValues");
    send!(constants, "setConstantValue:type:atIndex:", (), &7i32 as *const i32 => *const i32, 29 => usize, 5 => usize);   // int
    send!(constants, "setConstantValue:type:atIndex:", (), &0u8 as *const u8 => *const u8, 53 => usize, 6 => usize);   // bool
    let text = |s: Id| std::ffi::CStr::from_ptr(send!(s, "UTF8String", *const c_char)).to_string_lossy().into_owned();
    let mut function = |name: &str| {
        let f = send!(library, "newFunctionWithName:constantValues:error:", Id, string(name) => Id, constants => Id, &mut error => *mut Id);
        if f.is_null() { println!("{name}: {}", text(send!(error, "localizedDescription", Id))); }
        f
    };
    let result = |name: &str, made: Id, error: Id| println!("{name}: {}", if made.is_null() { text(send!(error, "localizedDescription", Id)) } else { "made".into() });
    let render = |name: &str, vertex: Id, fragment: Id, formats: &[usize], attributes: &[(usize, usize, usize)]| {
        let (d, v, mut error) = (make(c"MTLRenderPipelineDescriptor"), make(c"MTLVertexDescriptor"), std::ptr::null_mut());
        let at = |list: Id, n: usize| send!(list, "objectAtIndexedSubscript:", Id, n => usize);
        send!(d, "setVertexFunction:", (), vertex => Id);
        send!(d, "setFragmentFunction:", (), fragment => Id);
        if name.starts_with("dots") { send!(d, "setInputPrimitiveTopology:", (), 1 => usize); }
        for (n, &f) in formats.iter().enumerate() { send!(at(send!(d, "colorAttachments", Id), n), "setPixelFormat:", (), f => usize); }
        send!(d, "setDepthAttachmentPixelFormat:", (), 252 => usize);
        for &(n, format, offset) in attributes { let a = at(send!(v, "attributes", Id), n); send!(a, "setFormat:", (), format => usize); send!(a, "setOffset:", (), offset => usize); }
        if !attributes.is_empty() { send!(at(send!(v, "layouts", Id), 0), "setStride:", (), 40 => usize); send!(d, "setVertexDescriptor:", (), v => Id); }
        result(name, send!(gpu, "newRenderPipelineStateWithDescriptor:error:", Id, d => Id, &mut error => *mut Id), error);
    };
    let names = send!(library, "functionNames", Id);
    for n in 0..send!(names, "count", usize) {
        let name = text(send!(names, "objectAtIndex:", Id, n => usize));
        if ["vs", "fs", "placed", "split", "only_depth", "samples", "dots"].contains(&&*name) { continue; }
        let (f, mut error) = (function(&name), std::ptr::null_mut());
        if !f.is_null() { result(&name, send!(gpu, "newComputePipelineStateWithFunction:error:", Id, f => Id, &mut error => *mut Id), error); }
    }
    let (vs, fs, placed, split, only) = (function("vs"), function("fs"), function("placed"), function("split"), function("only_depth"));
    let attributes = [(0, 31, 0), (1, 37, 16), (3, 29, 32)];   // float4, uint3 (the shader's fourth number is left out), float2
    render("vs, fs", vs, fs, &[80], &[]);
    render("placed, split", placed, split, &[125, 123], &attributes);
    render("placed, only_depth", placed, only, &[], &attributes);
    render("dots, samples", function("dots"), function("samples"), &[80], &[]);
    buffer(0);   // The engine looks at a program's objects when work comes.
    std::process::exit(0);
} }
