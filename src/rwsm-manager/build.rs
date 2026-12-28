// CMake builds the icon first and passes its path. Without it (cargo test on its own) the window has none.
fn main() {
    println!("cargo:rerun-if-env-changed=RWSM_RES");
    if let Ok(path) = std::env::var("RWSM_RES") {
        println!("cargo:rerun-if-changed={path}");
        println!("cargo:rustc-link-arg={path}");
    }
    // Version 6 of the common controls, for the message boxes shown when the window can't be.
    println!("cargo:rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    // Puts WinUI next to the program, so the user has nothing else to install. CMake copies it along.
    windows_reactor_setup::as_self_contained();
}
