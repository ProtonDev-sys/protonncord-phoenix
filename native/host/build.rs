//! Has the libraries that only some of ProtonnCord's features use loaded
//! when one first uses them. Phoenix loads none of these itself, and
//! everything the host is linked to is loaded before Phoenix's window.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for library in ["comdlg32", "d2d1", "gdiplus", "msacm32", "setupapi", "winusb"] {
        println!("cargo:rustc-cdylib-link-arg=/DELAYLOAD:{library}.dll");
    }
    println!("cargo:rustc-cdylib-link-arg=delayimp.lib");
}
