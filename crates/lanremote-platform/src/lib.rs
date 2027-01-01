pub mod autostart;
pub mod codec_fallback;
pub mod mock;
pub mod traits;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(any(target_os = "windows", test))]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;

pub use autostart::{
    install_linux_systemd_user_service, uninstall_linux_systemd_user_service, MockAutoStartManager,
    OsAutoStartManager,
};
pub use codec_fallback::{RgbaLz4Decoder, RgbaLz4Encoder};
pub use mock::{MockPlatformBackend, MockSharedState};
pub use traits::*;

use std::sync::Arc;

/// Create the best available native platform backend for the current OS.
pub fn create_default_backend() -> Arc<dyn PlatformBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacosPlatformBackend::new())
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsPlatformBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::LinuxPlatformBackend::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Arc::new(MockPlatformBackend::new(1280, 720))
    }
}
