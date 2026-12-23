//! Loads the FFmpeg libraries when they are first used rather than at the start of the program.
//! The processes that capture sound never use them, and without them start five times faster and
//! take a fraction of the memory.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for library in ["avcodec-63", "avformat-63", "avutil-61"] {
            println!("cargo::rustc-link-arg=/DELAYLOAD:{library}.dll");
        }
        println!("cargo::rustc-link-arg=delayimp.lib");
    }
}
