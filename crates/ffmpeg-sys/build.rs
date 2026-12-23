//! Links the FFmpeg import libraries from FFMPEG_DIR and makes the DLLs they load reachable from
//! `cargo run` and `cargo test` without touching PATH.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const LINKED: [&str; 3] = ["avcodec", "avformat", "avutil"];
/// The linked libraries plus what they import themselves (avcodec loads swresample).
const RUNTIME_DLL_PREFIXES: [&str; 4] = ["avcodec-", "avformat-", "avutil-", "swresample-"];

fn main() {
    println!("cargo::rerun-if-env-changed=FFMPEG_DIR");
    let ffmpeg_dir = PathBuf::from(
        env::var_os("FFMPEG_DIR")
            .expect("FFMPEG_DIR is not set; run scripts/fetch-ffmpeg.ps1 from the repository root"),
    );
    let lib_dir = ffmpeg_dir.join("lib");
    let bin_dir = ffmpeg_dir.join("bin");
    println!("cargo::rerun-if-changed={}", lib_dir.display());
    println!("cargo::rerun-if-changed={}", bin_dir.display());

    println!("cargo::rustc-link-search=native={}", lib_dir.display());
    for library in LINKED {
        println!("cargo::rustc-link-lib=dylib={library}");
    }

    // When Cargo runs a program it adds the native search paths that lie inside the target
    // directory to PATH. FFMPEG_DIR lies outside, so the DLLs go into OUT_DIR.
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    for dll in runtime_dlls(&bin_dir).expect("cannot list FFmpeg DLLs") {
        let file_name = dll.file_name().expect("a DLL path has a file name");
        place(&dll, &out_dir.join(file_name)).expect("cannot place an FFmpeg DLL in OUT_DIR");
    }
    println!("cargo::rustc-link-search=native={}", out_dir.display());
}

fn runtime_dlls(bin_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dlls = Vec::new();
    for entry in fs::read_dir(bin_dir)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.ends_with(".dll") && RUNTIME_DLL_PREFIXES.iter().any(|p| name.starts_with(p)) {
            dlls.push(path);
        }
    }
    Ok(dlls)
}

/// A hard link costs nothing on the same volume; a copy covers a target directory on another one.
fn place(source: &Path, destination: &Path) -> io::Result<()> {
    match fs::remove_file(destination) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::hard_link(source, destination).or_else(|_| fs::copy(source, destination).map(|_| ()))
}
