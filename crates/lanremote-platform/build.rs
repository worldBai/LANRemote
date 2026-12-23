fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if target_os == "macos" {
        println!("cargo:rerun-if-changed=src/macos/native/macos_bridge.h");
        println!("cargo:rerun-if-changed=src/macos/native/macos_bridge.m");

        cc::Build::new()
            .file("src/macos/native/macos_bridge.m")
            .include("src/macos/native")
            .flag("-fobjc-arc")
            .flag("-ObjC")
            .flag("-Wno-deprecated-declarations")
            .compile("lanremote_macos_bridge");

        let frameworks = [
            "ScreenCaptureKit",
            "VideoToolbox",
            "CoreMedia",
            "CoreVideo",
            "CoreGraphics",
            "ApplicationServices",
            "AppKit",
            "Foundation",
            "IOKit",
            "CoreFoundation",
            "Metal",
            "IOSurface",
            "AudioToolbox",
            "GameController",
        ];
        for fw in frameworks {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }

    if target_os == "linux" {
        println!("cargo:rerun-if-changed=src/linux/native/linux_bridge.h");
        println!("cargo:rerun-if-changed=src/linux/native/linux_bridge.c");

        let mut build = cc::Build::new();
        build
            .file("src/linux/native/linux_bridge.c")
            .include("src/linux/native")
            .flag("-O2")
            .flag("-Wno-deprecated-declarations");

        let pkg_out = std::process::Command::new("pkg-config")
            .args([
                "--cflags",
                "x11",
                "xext",
                "xrandr",
                "xfixes",
                "libavcodec",
                "libavutil",
                "libswscale",
            ])
            .output();

        if let Ok(out) = pkg_out {
            if out.status.success() {
                let flags = String::from_utf8_lossy(&out.stdout);
                for flag in flags.split_whitespace() {
                    build.flag(flag);
                }
            }
        }

        build.compile("lanremote_linux_bridge");

        for lib in [
            "X11", "Xext", "Xrandr", "Xfixes", "avcodec", "avutil", "swscale", "dl", "pthread",
        ] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}
