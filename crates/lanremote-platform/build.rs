fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if target_os == "macos" {
        let native_dir = "src/macos/native";
        let headers = ["macos_bridge.h", "macos_internal.h"];
        let sources = [
            "macos_display_perm.m",
            "macos_privacy_hotkey.m",
            "macos_codec.m",
            "macos_capture.m",
            "macos_audio.m",
            "macos_input_shell.m",
        ];
        for h in headers {
            println!("cargo:rerun-if-changed={native_dir}/{h}");
        }
        for s in sources {
            println!("cargo:rerun-if-changed={native_dir}/{s}");
        }

        let mut build = cc::Build::new();
        build
            .include(native_dir)
            .flag("-fobjc-arc")
            .flag("-ObjC")
            .flag("-Wno-deprecated-declarations");
        for s in sources {
            build.file(format!("{native_dir}/{s}"));
        }
        build.compile("lanremote_macos_bridge");

        // Weak-link ScreenCaptureKit so `@available(macOS 12.3, *)` guards stay effective on older OS versions.
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
        let frameworks = [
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
            "Carbon",
        ];
        for fw in frameworks {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }

    if target_os == "linux" {
        let native_dir = "src/linux/native";
        let headers = ["linux_bridge.h", "linux_internal.h"];
        let sources = [
            "linux_common_gpu.c",
            "linux_display.c",
            "linux_compositor.c",
            "linux_privacy.c",
            "linux_codec.c",
            "linux_capture.c",
            "linux_audio.c",
            "linux_input_shell.c",
        ];
        for h in headers {
            println!("cargo:rerun-if-changed={native_dir}/{h}");
        }
        for s in sources {
            println!("cargo:rerun-if-changed={native_dir}/{s}");
        }

        let mut build = cc::Build::new();
        build
            .include(native_dir)
            .flag("-O2")
            .flag("-Wno-deprecated-declarations");
        for s in sources {
            build.file(format!("{native_dir}/{s}"));
        }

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

    if target_os == "windows" {
        let native_dir = "src/windows/native";
        let headers = ["windows_bridge.h", "win_internal.h"];
        let sources = [
            "win_display_gpu.cpp",
            "win_input_gamepad.cpp",
            "win_audio.cpp",
            "win_video.cpp",
        ];
        for h in headers {
            println!("cargo:rerun-if-changed={native_dir}/{h}");
        }
        for s in sources {
            println!("cargo:rerun-if-changed={native_dir}/{s}");
        }

        let mut build = cc::Build::new();
        build
            .cpp(true)
            .include(native_dir)
            .define("UNICODE", None)
            .define("_UNICODE", None)
            .define("NOMINMAX", None)
            .define("WIN32_LEAN_AND_MEAN", None)
            .define("_WIN32_WINNT", Some("0x0A00"))
            .flag_if_supported("/std:c++17")
            .flag_if_supported("/EHs-c-")
            .flag_if_supported("/GR-")
            .flag_if_supported("/O2")
            .flag_if_supported("-Wno-deprecated-declarations");
        for s in sources {
            build.file(format!("{native_dir}/{s}"));
        }
        build.compile("lanremote_windows_bridge");

        for lib in [
            "d3d11",
            "dxgi",
            "mfplat",
            "mf",
            "mfuuid",
            "wmcodecdspuuid",
            "strmiids",
            "ole32",
            "uuid",
            "user32",
            "gdi32",
            "shell32",
            "dxva2",
            "avrt",
            "setupapi",
            "advapi32",
            "wbemuuid",
            "oleaut32",
            "winmm",
        ] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}
