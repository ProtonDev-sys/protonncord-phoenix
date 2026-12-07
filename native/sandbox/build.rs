fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Each active plugin runs in its own `protoncord-plugin.exe` process.
        // Reserve a compact 256 KiB main stack (16 KiB initial commit) instead
        // of the 1 MiB MSVC default.
        println!("cargo:rustc-link-arg-bin=protoncord-plugin=/STACK:262144,16384");
    }
}
