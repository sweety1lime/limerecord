//! Prepares the pages and puts FFmpeg's programs next to this one.

use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    tauri_build::build();

    println!("cargo::rerun-if-env-changed=FFMPEG_DIR");
    let bin = PathBuf::from(env::var_os("FFMPEG_DIR").expect("FFMPEG_DIR is not set")).join("bin");
    // OUT_DIR is <profile>/build/<package>/out.
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let profile = out.ancestors().nth(3).expect("OUT_DIR lies deep enough");
    for entry in fs::read_dir(&bin).expect("cannot list FFmpeg") {
        let path = entry.expect("cannot list FFmpeg").path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(".dll") || name == "ffmpeg.exe" || name == "ffprobe.exe" {
            place(&path, &profile.join(&*name));
        }
    }
}

/// Files in use by a running program are left alone when they are the same.
fn place(source: &Path, destination: &Path) {
    let size = |path: &Path| fs::metadata(path).ok().map(|m| m.len());
    if size(source) == size(destination) {
        return;
    }
    let _ = fs::remove_file(destination);
    fs::hard_link(source, destination)
        .or_else(|_| fs::copy(source, destination).map(|_| ()))
        .expect("cannot place FFmpeg next to the program");
}
