use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "android" {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let ndk = PathBuf::from(env::var_os("ANDROID_NDK_HOME").unwrap());
    let glslc = ndk.join("shader-tools/windows-x86_64/glslc.exe");
    for name in ["vert", "frag"] {
        let path = format!("src/video.{name}");
        println!("cargo:rerun-if-changed={path}");
        assert!(
            Command::new(&glslc)
                .args(["-O", "-mfmt=c", &path, "-o"])
                .arg(out.join(format!("{name}.inc")))
                .status()
                .unwrap()
                .success()
        );
    }
    println!("cargo:rerun-if-changed=src/video.c");
    println!("cargo:rerun-if-changed=src/ycbcr.h");
    cc::Build::new()
        .include(out)
        .file("src/video.c")
        .flag("-std=c17")
        .flag("-Wno-missing-field-initializers")
        .compile("video");
    for lib in ["android", "vulkan", "log"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
