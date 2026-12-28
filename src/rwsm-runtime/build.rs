// CMake builds the icon first and passes its path. Without it (cargo test on its own) the programs have no icon.
fn main() {
    println!("cargo:rerun-if-env-changed=RWSM_RES");
    if let Ok(path) = std::env::var("RWSM_RES") {
        println!("cargo:rerun-if-changed={path}");
        println!("cargo:rustc-link-arg-bins={path}");
    }
    // Version 6 of the common controls: the launcher's progress dialog needs it.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
}
