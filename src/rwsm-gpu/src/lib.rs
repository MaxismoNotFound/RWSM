//! The PC's side of the Mac's GPU: `render` does the Mac's drawing work with Vulkan, `translate` turns Apple's compiled Metal into SPIR-V. What is known about Apple's formats is in docs/rust-vm-engine-gpu.md.
//! Everything that is read here comes from macOS and can be wrong or malicious: whatever doesn't fit is an error, with the reason as text for the log.
pub mod bits;
pub mod cache;
mod copy;
mod draw;
pub mod formats;
pub mod library;
pub mod module;
pub mod pipeline;
pub mod render;
pub mod screen;
pub mod state;
pub mod times;
pub mod vulkan;
pub mod work;
mod air;
mod flat;
mod memory;
mod spirv;
mod translate;
mod tree;

pub use translate::{Binding, Dim, Numbers, Shader, Stage, Texture, TABLE};

pub type Result<T> = std::result::Result<T, String>;

/// Stops with an error for the log.
macro_rules! fail { ($($t:tt)*) => { return Err(format!($($t)*)) } }
pub(crate) use fail;

/// Translates the only function of a `metallib`, as macOS sends them. `varyings`: what the vertex shader of the same pipeline hands on (its `Shader::varyings`), empty for the other kinds.
pub fn translate(metallib: &[u8], varyings: &[String]) -> Result<Shader> {
    let functions = library::functions(metallib)?;
    let [f] = &functions[..] else { fail!("{} functions instead of one", functions.len()) };
    translate_function(f, varyings)
}
pub fn translate_function(f: &library::Function, varyings: &[String]) -> Result<Shader> {
    std::thread::scope(|s| {
        // Shaders with deep nesting need a deep stack. A mistake in here must not take the VM down with it.
        let work = std::thread::Builder::new().stack_size(256 << 20).spawn_scoped(s, || translate::translate(module::Module::read(f.bitcode)?, varyings)).map_err(|e| e.to_string())?;
        work.join().unwrap_or_else(|_| Err("the translation broke off".into())).map_err(|e| format!("{}: {e}", f.name))
    })
}
