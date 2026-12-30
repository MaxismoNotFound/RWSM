//! Translates metallibs (what `RWSM_GPU_DUMP` stores) and writes a .spv for each function: cargo run -p rwsm-gpu --example translate -- <folder for the results> <files>...
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut good, mut bad) = (0, 0);
    for path in &args[1..] {
        let file = std::fs::read(path).unwrap();
        let name = std::path::Path::new(path).file_stem().unwrap().to_string_lossy().into_owned();
        let functions = match rwsm_gpu::library::functions(&file) { Ok(f) => f, Err(e) => { println!("{name}: {e}"); bad += 1; continue } };
        // Without the vertex shader: every name in the file, so that a fragment shader finds its inputs.
        for f in functions {
            let mut names: Vec<String> = Vec::new();
            for start in 0..f.bitcode.len() {
                if [&b"generated("[..], b"user("].iter().any(|n| f.bitcode[start..].starts_with(n)) {
                    let mut depth = 0;
                    let end = f.bitcode[start..].iter().position(|&c| { depth += (c == b'(') as i32 - (c == b')') as i32; c == b')' && depth == 0 }).unwrap_or(0);
                    let n = String::from_utf8_lossy(&f.bitcode[start..=start + end]).into_owned();
                    if !names.contains(&n) { names.push(n); }
                }
            }
            match rwsm_gpu::translate_function(&f, &names) {
                Ok(s) => { good += 1; let safe: String = f.name.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(80).collect(); std::fs::write(format!("{}/{name}-{safe}.spv", args[0]), s.code.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).unwrap(); }
                Err(e) => { bad += 1; println!("{name}: {e}"); }
            }
        }
    }
    println!("{good} translated, {bad} not");
}
