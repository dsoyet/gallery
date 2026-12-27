use std::{env, path::PathBuf};
fn main() {
    let root = PathBuf::from(
        env::var_os("FFMPEG_DIR").unwrap_or_else(|| "target/ffmpeg-9.1-full_build-shared".into()),
    );
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-changed=src/frame.c");
    cc::Build::new()
        .file("src/frame.c")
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
