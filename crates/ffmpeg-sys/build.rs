//! Links the FFmpeg DLLs from FFMPEG_DIR and makes them reachable from `cargo run` and `cargo test`
//! without touching PATH.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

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

    // When Cargo runs a program it adds the native search paths that lie inside the target
    // directory to PATH. FFMPEG_DIR lies outside, so the DLLs go into OUT_DIR.
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    for dll in runtime_dlls(&bin_dir).expect("cannot list FFmpeg DLLs") {
        let file_name = dll.file_name().expect("a DLL path has a file name");
        place(&dll, &out_dir.join(file_name)).expect("cannot place an FFmpeg DLL in OUT_DIR");
    }
    for library in LINKED {
        make_import_library(&lib_dir, library, &out_dir);
        println!("cargo::rustc-link-lib=dylib={library}");
    }
    println!("cargo::rustc-link-search=native={}", out_dir.display());
}

/// Makes `library`.lib from the list of exports that comes with FFmpeg. The import libraries that
/// come with it are GNU ones, for which the MSVC linker silently ignores /DELAYLOAD.
fn make_import_library(lib_dir: &Path, library: &str, out_dir: &Path) {
    let definition = fs::read_dir(lib_dir)
        .expect("cannot list FFmpeg import libraries")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .find(|path| {
            path.extension().is_some_and(|e| e == "def")
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&format!("{library}-")))
        })
        .unwrap_or_else(|| panic!("no .def file for {library} in {}", lib_dir.display()));
    let dll = definition.with_extension("dll");
    let status = find_msvc_tools::find("x86_64", "lib.exe")
        .expect("lib.exe from the MSVC build tools is missing")
        .args(["/nologo", "/machine:x64"])
        .arg(format!("/def:{}", definition.display()))
        .arg(format!(
            "/name:{}",
            dll.file_name().expect("it has a name").to_string_lossy()
        ))
        .arg(format!(
            "/out:{}",
            out_dir.join(format!("{library}.lib")).display()
        ))
        .stdout(Stdio::null())
        .status()
        .expect("cannot run lib.exe");
    assert!(status.success(), "lib.exe failed for {library}");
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
