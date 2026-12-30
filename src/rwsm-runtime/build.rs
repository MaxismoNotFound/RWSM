// CMake builds the icon first and passes its path. Without it (cargo test on its own) the programs have no icon.
fn main() {
    println!("cargo:rerun-if-env-changed=RWSM_RES");
    if let Ok(path) = std::env::var("RWSM_RES") {
        println!("cargo:rerun-if-changed={path}");
        println!("cargo:rustc-link-arg-bins={path}");
    }
    // Apple's SMC key isn't Git's to hold: a line in cache\apple-smc.key (or the file RWSM_SMC_KEY_FILE names). Without it
    // everything builds, but macOS can't start.
    println!("cargo:rerun-if-env-changed=RWSM_SMC_KEY_FILE");
    let file = std::env::var("RWSM_SMC_KEY_FILE").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../cache/apple-smc.key").into());
    println!("cargo:rerun-if-changed={file}");
    let key = std::fs::read_to_string(file).unwrap_or_default();
    println!("cargo:rustc-env=RWSM_SMC_KEY={}", key.trim());
    // Version 6 of the common controls: the launcher's progress dialog needs it.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
}
