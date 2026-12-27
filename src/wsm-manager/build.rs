// CMake builds the C++ bridge and the icon first and passes their paths (src/wsm-runtime/CMakeLists.txt).
fn main() {
    for name in ["WSM_BRIDGE_LIB", "WSM_RES"] {
        println!("cargo:rerun-if-env-changed={name}");
        let path = std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: build WSM Manager with CMake (target WsmManager)"));
        println!("cargo:rerun-if-changed={path}");
        println!("cargo:rustc-link-arg={path}");
    }
    for lib in ["advapi32", "iphlpapi", "ole32", "shell32", "user32", "ws2_32"] {
        println!("cargo:rustc-link-arg={lib}.lib");
    }
    // Version 6 of the common controls: themes, dark mode and custom-drawn buttons.
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
}
