//! Regenerates `crates/ffmpeg-sys/src/bindings.rs`.
//!
//! Needs FFMPEG_DIR with the FFmpeg headers in `include/` and LIBCLANG_PATH pointing at a
//! directory with libclang.dll; README.md shows how to get both.

use std::env;
use std::path::PathBuf;

fn main() {
    let ffmpeg_dir = PathBuf::from(env::var_os("FFMPEG_DIR").expect("FFMPEG_DIR is not set"));
    let sys_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../crates/ffmpeg-sys");

    let bindings = bindgen::Builder::default()
        .header(sys_dir.join("wrapper.h").to_string_lossy().into_owned())
        .clang_arg(format!("-I{}", ffmpeg_dir.join("include").display()))
        .allowlist_function("av_.*|avcodec_.*|avformat_.*|avio_.*")
        .allowlist_type("AV.*")
        .allowlist_var("AV_.*|AVERROR_.*|AVIO_.*|AVFMT_.*|FF_.*|LIBAV.*")
        // Direct3D 11 interfaces only appear behind pointers, and ffmpeg-sys declares them itself.
        // Blocklisting alone still lets bindgen walk their vtables into the rest of d3d11.h;
        // marking them opaque stops that walk.
        .blocklist_type("ID3D11.*")
        .opaque_type("ID3D11.*")
        // FFmpeg adds enum values in minor releases, and a Rust enum holding an unknown value is
        // undefined behaviour, so enums become newtypes over their integer.
        .default_enum_style(bindgen::EnumVariation::NewType {
            is_bitfield: false,
            is_global: false,
        })
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        // Edition 2024 output (`unsafe extern` blocks) needs a 1.85+ target; bindgen defaults lower.
        .rust_target(bindgen::RustTarget::stable(85, 0).expect("1.85 is a valid Rust target"))
        .rust_edition(bindgen::RustEdition::Edition2024)
        .generate()
        .expect("bindgen failed");

    let out = sys_dir.join("src/bindings.rs");
    bindings
        .write_to_file(&out)
        .expect("cannot write bindings.rs");
    println!("wrote {}", out.display());
}
