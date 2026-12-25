//! Loads the FFmpeg libraries on first use, as in the engine, and puts them next to the program:
//! started with Windows, it does not get the PATH that `cargo run` prepares.

use std::path::{Path, PathBuf};
use std::{env, fs};

const LIBRARIES: [&str; 4] = ["avcodec-", "avformat-", "avutil-", "swresample-"];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // Not every computer has the Visual C++ redistributable.
    static_vcruntime::metabuild();
    // The name and the icon that Windows shows in the task manager and in the list of autostart.
    let icon = "../window/icons/icon.ico";
    println!("cargo::rerun-if-changed={icon}");
    let mut resource = tauri_winres::WindowsResource::new();
    resource
        .set_icon(icon)
        .set("ProductName", "LimeRecord")
        .set("FileDescription", "LimeRecord");
    resource
        .compile()
        .expect("cannot give the program its icon");

    println!("cargo::rerun-if-env-changed=FFMPEG_DIR");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for library in ["avcodec-63", "avformat-63", "avutil-61"] {
            println!("cargo::rustc-link-arg-bins=/DELAYLOAD:{library}.dll");
        }
        println!("cargo::rustc-link-arg-bins=delayimp.lib");
    }

    let bin = PathBuf::from(env::var_os("FFMPEG_DIR").expect("FFMPEG_DIR is not set")).join("bin");
    // OUT_DIR is <profile>/build/<package>/out.
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let profile = out.ancestors().nth(3).expect("OUT_DIR lies deep enough");
    for entry in fs::read_dir(&bin).expect("cannot list FFmpeg DLLs") {
        let path = entry.expect("cannot list FFmpeg DLLs").path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(".dll") && LIBRARIES.iter().any(|l| name.starts_with(l)) {
            place(&path, &profile.join(&*name));
        }
    }
}

/// A running program keeps its DLLs in use; the ones already there are then left alone.
fn place(source: &Path, destination: &Path) {
    let same = |a: &Path, b: &Path| {
        let size = |path: &Path| fs::metadata(path).ok().map(|m| m.len());
        size(a) == size(b)
    };
    if same(source, destination) {
        return;
    }
    let _ = fs::remove_file(destination);
    fs::hard_link(source, destination)
        .or_else(|_| fs::copy(source, destination).map(|_| ()))
        .expect("cannot place an FFmpeg DLL next to the program");
}
