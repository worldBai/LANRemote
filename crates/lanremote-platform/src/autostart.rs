use crate::traits::{AutoStartManager, PlatformError};
use parking_lot::Mutex;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use std::fs;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use std::path::Path;
use std::path::PathBuf;

/// Sign-extended Win32 `HKEY_CURRENT_USER` (`(HKEY)(ULONG_PTR)((LONG)0x80000001)`).
/// Must be `0xFFFF_FFFF_8000_0001` on 64-bit Windows rather than zero-extended `0x0000_0000_8000_0001`.
#[cfg(any(target_os = "windows", test))]
pub(crate) const WIN_HKEY_CURRENT_USER_BITS: usize = (0x8000_0001u32 as i32 as isize) as usize;

/// Mock autostart manager backed by an in-memory flag for unit and UI capture tests.
#[derive(Default)]
pub struct MockAutoStartManager {
    enabled: Mutex<bool>,
}

impl AutoStartManager for MockAutoStartManager {
    fn is_supported(&self) -> bool {
        true
    }

    fn is_enabled(&self) -> Result<bool, PlatformError> {
        Ok(*self.enabled.lock())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError> {
        *self.enabled.lock() = enabled;
        Ok(())
    }
}

/// Static zero-sized instance for desktop backends.
pub static OS_AUTOSTART: OsAutoStartManager = OsAutoStartManager;

/// Static fallback instance for platforms without login-item autostart (e.g., Android).
pub struct UnsupportedAutoStartManager;
pub static UNSUPPORTED_AUTOSTART: UnsupportedAutoStartManager = UnsupportedAutoStartManager;

impl AutoStartManager for UnsupportedAutoStartManager {
    fn is_supported(&self) -> bool {
        false
    }

    fn is_enabled(&self) -> Result<bool, PlatformError> {
        Ok(false)
    }

    fn set_enabled(&self, _enabled: bool) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported(
            "autostart is not supported on this platform".into(),
        ))
    }
}

/// Native OS login-item / autostart registration querying real OS state as single source of truth.
#[derive(Default)]
pub struct OsAutoStartManager;

impl AutoStartManager for OsAutoStartManager {
    fn is_supported(&self) -> bool {
        cfg!(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        ))
    }

    fn is_enabled(&self) -> Result<bool, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            return macos_is_enabled_in(&macos_launch_agents_dir()?);
        }
        #[cfg(target_os = "linux")]
        {
            return linux_is_enabled_in(&linux_autostart_dir()?);
        }
        #[cfg(target_os = "windows")]
        {
            return win_reg_autostart::is_enabled();
        }
        #[allow(unreachable_code)]
        Ok(false)
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError> {
        #[cfg(target_os = "macos")]
        {
            let exe = preferred_macos_executable()?;
            return macos_set_enabled_in(&macos_launch_agents_dir()?, &exe, enabled);
        }
        #[cfg(target_os = "linux")]
        {
            let exe = preferred_linux_executable()?;
            return linux_set_enabled_in(&linux_autostart_dir()?, &exe, enabled);
        }
        #[cfg(target_os = "windows")]
        {
            let exe = std::env::current_exe()
                .map_err(|e| PlatformError::Unsupported(format!("cannot resolve exe path: {e}")))?;
            return win_reg_autostart::set_enabled(&exe, enabled);
        }
        #[allow(unreachable_code)]
        {
            let _ = enabled;
            Err(PlatformError::Unsupported(
                "autostart is not supported on this platform".into(),
            ))
        }
    }
}

#[cfg(any(target_os = "macos", test))]
const MACOS_PLIST_NAME: &str = "com.lanremote.app.plist";
#[cfg(any(target_os = "linux", test))]
const LINUX_DESKTOP_NAME: &str = "lanremote.desktop";
#[cfg(target_os = "linux")]
const LINUX_SYSTEMD_UNIT_NAME: &str = "lanremote-host.service";

#[cfg(any(target_os = "macos", test))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn render_macos_launch_agent_plist(exe: &Path) -> Result<String, PlatformError> {
    let raw = exe.to_string_lossy();
    if raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err(PlatformError::Unsupported(
            "executable path contains control characters".into(),
        ));
    }
    let exe_escaped = xml_escape(&raw);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.lanremote.app</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe_escaped}</string>
    <string>--minimized</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
  <key>ProcessType</key>
  <string>Interactive</string>
</dict>
</plist>
"#
    ))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_is_enabled_in(agents_dir: &Path) -> Result<bool, PlatformError> {
    let plist_path = agents_dir.join(MACOS_PLIST_NAME);
    if !plist_path.is_file() {
        return Ok(false);
    }
    let content = fs::read_to_string(&plist_path).unwrap_or_default();
    let Some((_before, after)) = content.split_once("<key>RunAtLoad</key>") else {
        return Ok(false);
    };
    let val_slice = after.split_once("<key>").map_or(after, |(v, _)| v);
    let true_pos = val_slice.find("<true/>");
    let false_pos = val_slice.find("<false/>");
    Ok(match (true_pos, false_pos) {
        (Some(t), Some(f)) => t < f,
        (Some(_), None) => true,
        _ => false,
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_set_enabled_in(
    agents_dir: &Path,
    exe: &Path,
    enabled: bool,
) -> Result<(), PlatformError> {
    let plist_path = agents_dir.join(MACOS_PLIST_NAME);
    if !enabled {
        if plist_path.exists() {
            fs::remove_file(&plist_path).map_err(|e| {
                PlatformError::Unsupported(format!("failed to remove LaunchAgent plist: {e}"))
            })?;
        }
        return Ok(());
    }
    fs::create_dir_all(agents_dir).map_err(|e| {
        PlatformError::Unsupported(format!("failed to create LaunchAgents directory: {e}"))
    })?;
    let body = render_macos_launch_agent_plist(exe)?;
    fs::write(&plist_path, body).map_err(|e| {
        PlatformError::Unsupported(format!("failed to write LaunchAgent plist: {e}"))
    })?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_launch_agents_dir() -> Result<PathBuf, PlatformError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| PlatformError::Unsupported("HOME is not set".into()))?;
    Ok(home.join("Library").join("LaunchAgents"))
}

#[cfg(target_os = "macos")]
fn preferred_macos_executable() -> Result<PathBuf, PlatformError> {
    // Prefer the signed /Applications bundle binary so TCC permissions stay bound across logins.
    let bundle_bin = PathBuf::from("/Applications/LANRemote.app/Contents/MacOS/lanremote");
    if bundle_bin.is_file() {
        return Ok(bundle_bin);
    }
    std::env::current_exe()
        .map_err(|e| PlatformError::Unsupported(format!("cannot resolve current executable: {e}")))
}

/// Escape an argument for a double-quoted Freedesktop `.desktop` `Exec=` entry.
/// Desktop Entry Spec runs `string` unescaping first, then `Exec` quote unescaping, and expands `%` field codes.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn escape_freedesktop_exec_arg(exe: &Path) -> Result<String, PlatformError> {
    let raw = exe.to_string_lossy();
    if raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err(PlatformError::Unsupported(
            "executable path contains control characters".into(),
        ));
    }
    let mut out = String::with_capacity(raw.len() + 8);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            // Inside `string` + double-quoted `Exec`, each literal `\` needs 4 backslashes (`\\\\`),
            // while `"`, `$`, `` ` `` need 2 backslashes (`\\\"`, `\\$`, ``\\` ``) after string pass.
            '\\' => out.push_str("\\\\\\\\"),
            '"' => out.push_str("\\\\\""),
            '$' => out.push_str("\\\\$"),
            '`' => out.push_str("\\\\`"),
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

/// Escape an argument for a double-quoted `systemd.service` `ExecStart=` directive (`systemd.syntax(7)`).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn escape_systemd_exec_arg(exe: &Path) -> Result<String, PlatformError> {
    let raw = exe.to_string_lossy();
    if raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err(PlatformError::Unsupported(
            "executable path contains control characters".into(),
        ));
    }
    let mut out = String::with_capacity(raw.len() + 8);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn render_linux_autostart_desktop(exe: &Path) -> Result<String, PlatformError> {
    let quoted_exe = escape_freedesktop_exec_arg(exe)?;
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=LANRemote\n\
         Comment=Low-latency LAN remote desktop\n\
         Exec={quoted_exe} --minimized\n\
         Icon=lanremote\n\
         Terminal=false\n\
         Categories=Network;RemoteAccess;Utility;\n\
         StartupWMClass=LANRemote\n\
         X-GNOME-Autostart-enabled=true\n"
    ))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn render_linux_systemd_user_unit(
    exe: &Path,
    port: Option<u16>,
) -> Result<String, PlatformError> {
    let quoted_exe = escape_systemd_exec_arg(exe)?;
    let port_arg = port.map(|p| format!(" --port {p}")).unwrap_or_default();
    Ok(format!(
        "[Unit]\n\
         Description=LANRemote Headless Host Service\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={quoted_exe} --host-only{port_arg}\n\
         Restart=on-failure\n\
         RestartSec=3\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    ))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_is_enabled_in(autostart_dir: &Path) -> Result<bool, PlatformError> {
    let desktop_path = autostart_dir.join(LINUX_DESKTOP_NAME);
    if !desktop_path.is_file() {
        return Ok(false);
    }
    let content = fs::read_to_string(&desktop_path).unwrap_or_default();
    let disabled = content.lines().any(|line| {
        let t = line.trim();
        t.eq_ignore_ascii_case("Hidden=true")
            || t.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
    });
    Ok(!disabled)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_set_enabled_in(
    autostart_dir: &Path,
    exe: &Path,
    enabled: bool,
) -> Result<(), PlatformError> {
    let desktop_path = autostart_dir.join(LINUX_DESKTOP_NAME);
    if !enabled {
        if desktop_path.exists() {
            fs::remove_file(&desktop_path).map_err(|e| {
                PlatformError::Unsupported(format!("failed to remove autostart .desktop: {e}"))
            })?;
        }
        return Ok(());
    }
    fs::create_dir_all(autostart_dir).map_err(|e| {
        PlatformError::Unsupported(format!("failed to create autostart directory: {e}"))
    })?;
    let body = render_linux_autostart_desktop(exe)?;
    fs::write(&desktop_path, body).map_err(|e| {
        PlatformError::Unsupported(format!("failed to write autostart .desktop: {e}"))
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_config_root() -> Result<PathBuf, PlatformError> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(xdg));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| PlatformError::Unsupported("HOME is not set".into()))?;
    Ok(home.join(".config"))
}

#[cfg(target_os = "linux")]
fn linux_autostart_dir() -> Result<PathBuf, PlatformError> {
    Ok(linux_config_root()?.join("autostart"))
}

#[cfg(target_os = "linux")]
fn preferred_linux_executable() -> Result<PathBuf, PlatformError> {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let installed = home.join(".local").join("bin").join("lanremote");
        if installed.is_file() {
            return Ok(installed);
        }
    }
    std::env::current_exe()
        .map_err(|e| PlatformError::Unsupported(format!("cannot resolve current executable: {e}")))
}

#[cfg(target_os = "linux")]
fn run_systemctl_user(args: &[&str]) -> Result<(), PlatformError> {
    let out = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| PlatformError::Unsupported(format!("failed to invoke systemctl: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(PlatformError::Unsupported(format!(
            "systemctl --user {} failed ({}): {}",
            args.join(" "),
            out.status,
            if stderr.is_empty() {
                "no stderr output"
            } else {
                &stderr
            }
        )));
    }
    Ok(())
}

/// Install and enable `~/.config/systemd/user/lanremote-host.service` for headless Linux hosts.
pub fn install_linux_systemd_user_service(port: Option<u16>) -> Result<PathBuf, PlatformError> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = port;
        Err(PlatformError::Unsupported(
            "systemd user service is only supported on Linux".into(),
        ))
    }
    #[cfg(target_os = "linux")]
    {
        let unit_dir = linux_config_root()?.join("systemd").join("user");
        fs::create_dir_all(&unit_dir).map_err(|e| {
            PlatformError::Unsupported(format!("failed to create systemd user dir: {e}"))
        })?;
        let exe = preferred_linux_executable()?;
        let unit_path = unit_dir.join(LINUX_SYSTEMD_UNIT_NAME);
        let body = render_linux_systemd_user_unit(&exe, port)?;
        fs::write(&unit_path, body).map_err(|e| {
            PlatformError::Unsupported(format!("failed to write systemd user unit: {e}"))
        })?;
        run_systemctl_user(&["daemon-reload"])?;
        run_systemctl_user(&["enable", "--now", LINUX_SYSTEMD_UNIT_NAME])?;
        Ok(unit_path)
    }
}

/// Disable and remove `~/.config/systemd/user/lanremote-host.service`.
pub fn uninstall_linux_systemd_user_service() -> Result<(), PlatformError> {
    #[cfg(not(target_os = "linux"))]
    {
        Err(PlatformError::Unsupported(
            "systemd user service is only supported on Linux".into(),
        ))
    }
    #[cfg(target_os = "linux")]
    {
        let unit_path = linux_config_root()?
            .join("systemd")
            .join("user")
            .join(LINUX_SYSTEMD_UNIT_NAME);
        if unit_path.exists() {
            let _ = run_systemctl_user(&["disable", "--now", LINUX_SYSTEMD_UNIT_NAME]);
            fs::remove_file(&unit_path).map_err(|e| {
                PlatformError::Unsupported(format!("failed to remove systemd user unit: {e}"))
            })?;
            run_systemctl_user(&["daemon-reload"])?;
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod win_reg_autostart {
    use super::WIN_HKEY_CURRENT_USER_BITS;
    use crate::traits::PlatformError;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;

    type Hkey = *mut c_void;
    const HKEY_CURRENT_USER: Hkey = WIN_HKEY_CURRENT_USER_BITS as Hkey;
    const KEY_READ: u32 = 0x20019;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_OPTION_NON_VOLATILE: u32 = 0;
    const REG_SZ: u32 = 1;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_FILE_NOT_FOUND: i32 = 2;

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE_NAME: &str = "LANRemote";

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: Hkey,
            sub_key: *const u16,
            options: u32,
            sam_desired: u32,
            result: *mut Hkey,
        ) -> i32;
        fn RegCreateKeyExW(
            hkey: Hkey,
            sub_key: *const u16,
            reserved: u32,
            class: *mut u16,
            options: u32,
            sam_desired: u32,
            security_attributes: *mut c_void,
            result: *mut Hkey,
            disposition: *mut u32,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: Hkey,
            value_name: *const u16,
            reserved: *mut u32,
            reg_type: *mut u32,
            data: *mut u8,
            cb_data: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: Hkey,
            value_name: *const u16,
            reserved: u32,
            reg_type: u32,
            data: *const u8,
            cb_data: u32,
        ) -> i32;
        fn RegDeleteValueW(hkey: Hkey, value_name: *const u16) -> i32;
        fn RegCloseKey(hkey: Hkey) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn is_enabled() -> Result<bool, PlatformError> {
        unsafe {
            let mut key: Hkey = null_mut();
            let subkey = to_wide(RUN_SUBKEY);
            let rc = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key);
            if rc != ERROR_SUCCESS {
                return Ok(false);
            }
            let val_name = to_wide(VALUE_NAME);
            let mut reg_type = 0u32;
            let mut byte_len = 0u32;
            let q = RegQueryValueExW(
                key,
                val_name.as_ptr(),
                null_mut(),
                &mut reg_type,
                null_mut(),
                &mut byte_len,
            );
            RegCloseKey(key);
            Ok(q == ERROR_SUCCESS && reg_type == REG_SZ && byte_len > 2)
        }
    }

    pub fn set_enabled(exe: &Path, enabled: bool) -> Result<(), PlatformError> {
        unsafe {
            let mut key: Hkey = null_mut();
            let subkey = to_wide(RUN_SUBKEY);
            let val_name = to_wide(VALUE_NAME);
            if enabled {
                let rc = RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    null_mut(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    null_mut(),
                    &mut key,
                    null_mut(),
                );
                if rc != ERROR_SUCCESS {
                    return Err(PlatformError::Unsupported(format!(
                        "RegCreateKeyExW failed with error {rc}"
                    )));
                }
                let mut cmd: Vec<u16> = Vec::new();
                cmd.push(b'"' as u16);
                cmd.extend(exe.as_os_str().encode_wide());
                cmd.extend("\" --minimized".encode_utf16());
                cmd.push(0);
                let status = RegSetValueExW(
                    key,
                    val_name.as_ptr(),
                    0,
                    REG_SZ,
                    cmd.as_ptr().cast(),
                    (cmd.len() * 2) as u32,
                );
                RegCloseKey(key);
                if status != ERROR_SUCCESS {
                    return Err(PlatformError::Unsupported(format!(
                        "RegSetValueExW failed with error {status}"
                    )));
                }
            } else {
                let rc =
                    RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut key);
                if rc == ERROR_FILE_NOT_FOUND {
                    return Ok(());
                }
                if rc != ERROR_SUCCESS {
                    return Err(PlatformError::Unsupported(format!(
                        "RegOpenKeyExW failed with error {rc}"
                    )));
                }
                let del = RegDeleteValueW(key, val_name.as_ptr());
                RegCloseKey(key);
                if del != ERROR_SUCCESS && del != ERROR_FILE_NOT_FOUND {
                    return Err(PlatformError::Unsupported(format!(
                        "RegDeleteValueW failed with error {del}"
                    )));
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_hkey_current_user_sign_extends_on_64_bit() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(WIN_HKEY_CURRENT_USER_BITS, 0xFFFF_FFFF_8000_0001);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(WIN_HKEY_CURRENT_USER_BITS, 0x8000_0001);
    }

    #[test]
    fn macos_launch_agent_toggle_xml_escaping_and_key_specific_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("/Applications/LANRemote & Co.app/Contents/MacOS/lanremote");
        assert!(!macos_is_enabled_in(dir.path()).unwrap());

        macos_set_enabled_in(dir.path(), exe, true).unwrap();
        assert!(macos_is_enabled_in(dir.path()).unwrap());
        let plist_path = dir.path().join(MACOS_PLIST_NAME);
        let raw = fs::read_to_string(&plist_path).unwrap();
        assert!(raw.contains("LANRemote &amp; Co.app"));
        assert!(raw.contains("<string>--minimized</string>"));

        // If RunAtLoad is false while another later key is true, must report disabled.
        let edited = raw
            .replace("<key>RunAtLoad</key>\n  <true/>", "<key>RunAtLoad</key>\n  <false/>")
            .replace("<key>KeepAlive</key>\n  <false/>", "<key>KeepAlive</key>\n  <true/>");
        fs::write(&plist_path, edited).unwrap();
        assert!(!macos_is_enabled_in(dir.path()).unwrap());

        macos_set_enabled_in(dir.path(), exe, false).unwrap();
        assert!(!macos_is_enabled_in(dir.path()).unwrap());
    }

    #[test]
    fn linux_desktop_and_systemd_escaping_follow_specs() {
        let dir = tempfile::tempdir().unwrap();
        let special = Path::new("/home/user/100% $App `bin`/lanremote");
        linux_set_enabled_in(dir.path(), special, true).unwrap();
        assert!(linux_is_enabled_in(dir.path()).unwrap());
        let desktop = fs::read_to_string(dir.path().join(LINUX_DESKTOP_NAME)).unwrap();
        assert!(desktop.contains("100%% \\\\$App \\\\`bin\\\\`/lanremote\" --minimized"));

        let unit = render_linux_systemd_user_unit(special, Some(29480)).unwrap();
        assert!(!unit.contains("network-online.target"));
        assert!(unit.contains("100%% $$App `bin`/lanremote\" --host-only --port 29480"));
    }

    #[test]
    fn mock_autostart_toggles_cleanly() {
        let m = MockAutoStartManager::default();
        assert!(!m.is_enabled().unwrap());
        m.set_enabled(true).unwrap();
        assert!(m.is_enabled().unwrap());
    }
}
