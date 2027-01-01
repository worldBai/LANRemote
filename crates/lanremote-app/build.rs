use std::path::PathBuf;
use std::process::Command;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        // Library crate link-args do not propagate to binaries; weak-link here so macOS < 12.3 can launch.
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
        return;
    }
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon_path = manifest_dir.join("../../assets/icon.ico");
    println!("cargo:rerun-if-changed={}", icon_path.display());

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("lanremote.rc");
    let res_path = out_dir.join("lanremote.res");

    let icon_raw = icon_path
        .canonicalize()
        .unwrap_or(icon_path)
        .to_string_lossy()
        .into_owned();
    let icon_rc = icon_raw
        .strip_prefix(r"\\?\")
        .unwrap_or(&icon_raw)
        .replace('\\', "/");

    let ver_str = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.2.0".into());
    let ver_major: u16 = std::env::var("CARGO_PKG_VERSION_MAJOR")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let ver_minor: u16 = std::env::var("CARGO_PKG_VERSION_MINOR")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let ver_patch: u16 = std::env::var("CARGO_PKG_VERSION_PATCH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let ver_csv = format!("{ver_major},{ver_minor},{ver_patch},0");

    let rc_content = format!(
        r#"IDI_ICON1 ICON "{icon_rc}"

1 VERSIONINFO
FILEVERSION {ver_csv}
PRODUCTVERSION {ver_csv}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "LANRemote"
            VALUE "FileDescription", "LANRemote - Low-latency LAN Remote Desktop"
            VALUE "FileVersion", "{ver_str}"
            VALUE "InternalName", "lanremote.exe"
            VALUE "OriginalFilename", "lanremote.exe"
            VALUE "ProductName", "LANRemote"
            VALUE "ProductVersion", "{ver_str}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );
    std::fs::write(&rc_path, rc_content).expect("failed to write lanremote.rc");

    let rc_tool = if Command::new("llvm-rc").arg("/?").output().is_ok() {
        "llvm-rc"
    } else if Command::new("rc.exe").arg("/?").output().is_ok() {
        "rc.exe"
    } else {
        println!("cargo:warning=Neither llvm-rc nor rc.exe found; skipping Windows icon embedding");
        return;
    };

    let status = if rc_tool == "llvm-rc" {
        Command::new(rc_tool)
            .args([
                "-FO",
                res_path.to_str().unwrap(),
                "--",
                rc_path.to_str().unwrap(),
            ])
            .status()
    } else {
        Command::new(rc_tool)
            .args(["/nologo", "/fo", res_path.to_str().unwrap(), rc_path.to_str().unwrap()])
            .status()
    }
    .expect("failed to invoke resource compiler");

    assert!(status.success(), "{rc_tool} failed with status {status}");
    println!("cargo:rustc-link-arg-bin=lanremote={}", res_path.display());
}
