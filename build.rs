use std::{env, path::PathBuf};
fn main() {
    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "android" {
        if env::var_os("CARGO_FEATURE_ANDROID").is_some() {
            android();
        }
        return;
    }
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = env::var_os("FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("target/ffmpeg-9.1-full_build-shared"));
    assert!(
        root.is_absolute()
            && root.join("include/libavcodec/avcodec.h").is_file()
            && root.join("lib/avformat.lib").is_file(),
        "Set FFMPEG_DIR to the absolute FFmpeg 9.1 shared SDK directory or run task deps"
    );
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-changed=src/metadata.h");
    println!("cargo:rerun-if-changed=src/metadata.c");
    let mut media = cc::Build::new();
    if env::var_os("CARGO_FEATURE_THUMBNAILS").is_some() {
        println!("cargo:rerun-if-changed=src/frame.c");
        media.file("src/frame.c");
    }
    media
        .file("src/metadata.c")
        .include(root.join("include"))
        .flag("/std:c11")
        .compile("frame");
    println!(
        "cargo:rustc-link-search=native={}",
        root.join("lib").display()
    );
    println!("cargo:rerun-if-changed=src/play.cpp");
    println!("cargo:rerun-if-changed=src/video.hlsl");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for stage in ["vs", "ps"] {
        let status = std::process::Command::new("fxc.exe")
            .args([
                "/nologo",
                "/O3",
                "/E",
                stage,
                "/T",
                &format!("{stage}_5_0"),
                "/Vn",
                &format!("video_{stage}"),
                "/Fh",
            ])
            .arg(out.join(format!("{stage}.h")))
            .arg("src/video.hlsl")
            .status()
            .expect("Windows SDK fxc.exe required");
        assert!(status.success());
    }
    cc::Build::new()
        .include(out)
        .cpp(true)
        .file("src/play.cpp")
        .include(root.join("include"))
        .flag("/std:c++17")
        .flag("/EHsc")
        .compile("play");
    for lib in [
        "d3d12",
        "winmm",
        "swresample",
        "avformat",
        "avcodec",
        "avutil",
        "swscale",
    ] {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }
}

fn android() {
    println!("cargo:rerun-if-env-changed=ANDROID_NDK_HOME");
    let ndk = PathBuf::from(env::var_os("ANDROID_NDK_HOME").expect("Android NDK required"));
    let host = match env::consts::OS {
        "windows" => "windows-x86_64",
        "macos" => "darwin-x86_64",
        _ => "linux-x86_64",
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let glslc = ndk.join("shader-tools").join(host).join("glslc");
    println!("cargo:rerun-if-changed=src/xr_params.glsl");
    println!("cargo:rerun-if-changed=src/xr_color.glsl");
    for stage in ["vert", "frag"] {
        let file = format!("src/xr.{stage}");
        println!("cargo:rerun-if-changed={file}");
        assert!(
            std::process::Command::new(&glslc)
                .args(["-O", "-mfmt=c", &file, "-o"])
                .arg(out.join(format!("{stage}.inc")))
                .status()
                .expect("NDK glslc required")
                .success()
        );
    }
    let bin = ndk.join("toolchains/llvm/prebuilt").join(host).join("bin");
    println!("cargo:rerun-if-changed=src/xr.c");
    println!("cargo:rerun-if-changed=src/xr_audio.c");
    println!("cargo:rerun-if-changed=src/xr_input.c");
    println!("cargo:rerun-if-changed=src/xr_input.h");
    println!("cargo:rerun-if-changed=android/src/ycbcr.h");
    cc::Build::new()
        .compiler(bin.join("clang"))
        .define(
            "XR_STARTUP_TEST",
            if env::var_os("CARGO_FEATURE_XR_STARTUP_TEST").is_some() {
                "1"
            } else {
                "0"
            },
        )
        .archiver(bin.join("llvm-ar"))
        .flag("--target=aarch64-linux-android29")
        .flag("-std=c17")
        .flag("-Wno-missing-field-initializers")
        .include(out)
        .include("android/src")
        .file("src/xr.c")
        .file("src/xr_audio.c")
        .file("src/xr_input.c")
        .compile("xr_video");
    for lib in ["mediandk", "aaudio", "android", "vulkan", "log"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
