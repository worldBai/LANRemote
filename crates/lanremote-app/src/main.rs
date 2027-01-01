#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod i18n;
mod keymap;
mod nv12_renderer;
mod state;
mod theme;
mod views;
mod widgets;

use anyhow::Result;
use clap::Parser;
use lanremote_core::auth::hash_password;
use lanremote_core::{
    AppConfig, AuthManager, ClientEvent, ClientOptions, HostEvent, LanRemoteClient, LanRemoteHost,
    TlsIdentity,
};
use lanremote_platform::create_default_backend;
use lanremote_protocol::{AuthCredentials, InputEvent, ResolutionMode, VideoCodec};
use state::LanRemoteApp;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Parser, Debug)]
#[command(
    name = "lanremote",
    about = "LANRemote - 低延迟跨平台局域网远程控制软件"
)]
struct Cli {
    /// 以无界面被控端模式运行（适合后台常驻或无人值守）
    #[arg(long)]
    host_only: bool,

    /// 自定义监听 UDP 端口（默认 29480）
    #[arg(long)]
    port: Option<u16>,

    /// 临时设置无人值守访问密码
    #[arg(long)]
    password: Option<String>,

    /// 有控制端连入时自动开启隐私熄屏
    #[arg(long)]
    auto_privacy: bool,

    /// 无界面端到端验证指定远端主机 (IP:PORT)
    #[arg(long)]
    verify_peer: Option<String>,

    /// 在 --verify-peer 模式下强制要求收到解码后的真实视频帧
    #[arg(long)]
    expect_video: bool,

    /// 自动渲染并导出全部 UI 状态截图到指定目录后退出
    #[arg(long)]
    capture_ui: Option<std::path::PathBuf>,

    /// 指定视频编码器 (h264 或 h265)
    #[arg(long)]
    codec: Option<String>,

    /// 启动后静默隐藏至系统托盘（当系统托盘可用时）
    #[arg(long)]
    minimized: bool,

    /// 安装并启用 Linux 用户级 systemd 后台被控服务 (~/.config/systemd/user/lanremote-host.service)
    #[cfg(target_os = "linux")]
    #[arg(long)]
    install_systemd_user: bool,

    /// 卸载并禁用 Linux 用户级 systemd 后台被控服务
    #[cfg(target_os = "linux")]
    #[arg(long)]
    uninstall_systemd_user: bool,
}

#[cfg(windows)]
fn attach_parent_console_if_cli() {
    // Double-clicking the GUI binary passes no arguments; attach only for CLI invocations.
    if std::env::args_os().len() <= 1 {
        return;
    }
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(windows)]
struct WinTimerPeriodGuard(bool);

#[cfg(windows)]
impl WinTimerPeriodGuard {
    fn acquire_1ms() -> Self {
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(u_period: u32) -> u32;
        }
        // Improve Tokio, Quinn, and winit wake precision from 15.6ms to 1ms on Windows.
        let ok = unsafe { timeBeginPeriod(1) == 0 };
        Self(ok)
    }
}

#[cfg(windows)]
impl Drop for WinTimerPeriodGuard {
    fn drop(&mut self) {
        if self.0 {
            #[link(name = "winmm")]
            extern "system" {
                fn timeEndPeriod(u_period: u32) -> u32;
            }
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

#[cfg(windows)]
fn build_wgpu_configuration() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
    use eframe::wgpu;

    let mut setup = WgpuSetupCreateNew::default();
    setup.instance_descriptor.backends =
        wgpu::Backends::from_env().unwrap_or(wgpu::Backends::DX12 | wgpu::Backends::VULKAN);
    setup.power_preference = wgpu::PowerPreference::HighPerformance;
    setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
        let compatible = |a: &wgpu::Adapter| {
            surface
                .map(|s| a.is_surface_supported(s))
                .unwrap_or(true)
        };
        let score = |a: &wgpu::Adapter| -> i32 {
            let info = a.get_info();
            let backend_score = match info.backend {
                wgpu::Backend::Dx12 => 100,
                wgpu::Backend::Vulkan => 60,
                wgpu::Backend::Gl => 20,
                _ => 10,
            };
            let type_score = match info.device_type {
                wgpu::DeviceType::DiscreteGpu => 30,
                wgpu::DeviceType::IntegratedGpu => 20,
                wgpu::DeviceType::VirtualGpu => 10,
                wgpu::DeviceType::Other => 5,
                wgpu::DeviceType::Cpu => -100,
            };
            backend_score + type_score
        };
        adapters
            .iter()
            .filter(|a| compatible(a))
            .max_by_key(|a| score(a))
            .cloned()
            .ok_or_else(|| "no surface-compatible wgpu adapter found".to_string())
    }));

    WgpuConfiguration {
        // Mailbox + latency 1 avoids VSync blocking UI/input without spinning while idle (event-driven repaint).
        present_mode: wgpu::PresentMode::Mailbox,
        desired_maximum_frame_latency: Some(1),
        wgpu_setup: WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}

#[cfg(not(windows))]
fn build_wgpu_configuration() -> eframe::egui_wgpu::WgpuConfiguration {
    eframe::egui_wgpu::WgpuConfiguration {
        present_mode: eframe::wgpu::PresentMode::AutoNoVsync,
        desired_maximum_frame_latency: Some(1),
        ..Default::default()
    }
}

#[cfg(any(windows, test))]
fn should_enforce_single_instance(cli: &Cli) -> bool {
    // Systemd unit installation/uninstallation exits immediately without launching the GUI.
    #[cfg(target_os = "linux")]
    if cli.install_systemd_user || cli.uninstall_systemd_user {
        return false;
    }
    cli.verify_peer.is_none() && !cli.host_only && cli.capture_ui.is_none()
}

fn main() -> Result<()> {
    #[cfg(windows)]
    attach_parent_console_if_cli();

    lanremote_core::init_crypto();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    #[cfg(target_os = "linux")]
    {
        if cli.install_systemd_user {
            let unit_path = lanremote_platform::install_linux_systemd_user_service(cli.port)?;
            println!("Installed systemd user service: {}", unit_path.display());
            return Ok(());
        }
        if cli.uninstall_systemd_user {
            lanremote_platform::uninstall_linux_systemd_user_service()?;
            println!("Uninstalled systemd user service (lanremote-host.service)");
            return Ok(());
        }
    }
    #[cfg(windows)]
    let _single_instance_guard = if should_enforce_single_instance(&cli) {
        match lanremote_platform::windows::acquire_gui_single_instance() {
            Some(guard) => Some(guard),
            None => {
                tracing::info!("LANRemote GUI is already running; activated existing window");
                return Ok(());
            }
        }
    } else {
        None
    };
    #[cfg(windows)]
    let _win_timer_guard = WinTimerPeriodGuard::acquire_1ms();
    let capture_ui = cli.capture_ui.clone();
    let mut config = if capture_ui.is_some() {
        // Never mutate or persist the user's real config.json during UI screenshot capture.
        AppConfig {
            listen_port: 0,
            dark_mode: Some(true),
            language: lanremote_core::AppLanguage::ZhHans,
            saved_peers: vec![
                lanremote_core::config::SavedPeer {
                    name: "linux-host".into(),
                    endpoint: "192.168.1.100:29480".into(),
                    os: "linux".into(),
                    fingerprint: Some("0123456789abcdef".into()),
                    saved_password_enc: Some("v1:demo".into()),
                    mac_addr: Some("02:42:ac:11:00:02".into()),
                },
                lanremote_core::config::SavedPeer {
                    name: "Workstation-Win".into(),
                    endpoint: "192.168.1.101:29480".into(),
                    os: "windows".into(),
                    fingerprint: Some("9f8e7d6c5b4a3210".into()),
                    saved_password_enc: None,
                    mac_addr: None,
                },
            ],
            ..Default::default()
        }
    } else {
        AppConfig::load_or_create().unwrap_or_default()
    };
    if let Some(p) = cli.port {
        config.listen_port = p;
    }
    if cli.verify_peer.is_none() && capture_ui.is_none() {
        if let Some(pwd) = &cli.password {
            if !pwd.is_empty() {
                config.unattended_password_hash =
                    Some(hash_password(pwd).map_err(|e| anyhow::anyhow!(e.to_string()))?);
                if cli.host_only {
                    let _ = config.save();
                }
            }
        }
    }
    if cli.auto_privacy {
        config.auto_privacy_on_connect = true;
    }
    if let Some(c) = &cli.codec {
        config.video_codec = match c.to_ascii_lowercase().as_str() {
            "h265" | "hevc" | "265" => VideoCodec::H265AnnexB,
            _ => VideoCodec::H264AnnexB,
        };
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let _rt_guard = rt.enter();

    let identity = TlsIdentity::load_or_create(&AppConfig::config_dir(), &config.device_name)
        .unwrap_or_else(|e| {
            tracing::warn!("failed to load/create persisted TLS identity, using ephemeral cert: {e:#}");
            TlsIdentity::generate_ephemeral(&config.device_name)
                .expect("failed to generate ephemeral TLS identity")
        });
    let platform = create_default_backend();

    if let Some(peer) = cli.verify_peer {
        let pwd = cli.password.clone().unwrap_or_default();
        return rt.block_on(run_verify_peer(
            config,
            platform,
            peer,
            pwd,
            cli.expect_video,
        ));
    }

    if cli.host_only {
        return rt.block_on(run_host_only(config, identity, platform));
    }

    let initial_title = i18n::strings(config.language).window_title;
    let wgpu_options = build_wgpu_configuration();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(initial_title)
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([840.0, 560.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    let native_options = eframe::NativeOptions {
        viewport,
        vsync: false,
        wgpu_options,
        ..Default::default()
    };

    let start_minimized = cli.minimized && capture_ui.is_none();
    let initial_theme = theme::ThemeMode::from_bool(config.dark_mode.unwrap_or(true));
    let rt_handle = rt.handle().clone();
    let run_res = eframe::run_native(
        "LANRemote",
        native_options,
        Box::new(move |cc| {
            theme::apply_theme(&cc.egui_ctx, initial_theme);
            load_system_cjk_fonts(&cc.egui_ctx);
            if let Some(rs) = &cc.wgpu_render_state {
                let info = rs.adapter.get_info();
                tracing::info!(
                    "wgpu renderer initialized: name={:?} backend={:?} device_type={:?} format={:?}",
                    info.name,
                    info.backend,
                    info.device_type,
                    rs.target_format
                );
                nv12_renderer::init_nv12_renderer(rs);
            }
            let wgpu_rs = cc.wgpu_render_state.clone();
            let mut app = match capture_ui {
                Some(dir) => LanRemoteApp::new_for_capture(
                    cc.egui_ctx.clone(),
                    rt_handle,
                    config,
                    identity,
                    platform,
                    dir,
                ),
                None => LanRemoteApp::new(
                    cc.egui_ctx.clone(),
                    rt_handle,
                    config,
                    identity,
                    platform,
                    start_minimized,
                ),
            };
            app.wgpu_render_state = wgpu_rs;
            Ok(Box::new(app))
        }),
    );

    if let Err(e) = run_res {
        anyhow::bail!("UI error: {e}");
    }
    Ok(())
}

async fn run_host_only(
    config: AppConfig,
    identity: TlsIdentity,
    platform: Arc<dyn lanremote_platform::PlatformBackend>,
) -> Result<()> {
    let auth = Arc::new(AuthManager::new(
        config.enable_pin_auth,
        config.unattended_password_hash.clone(),
        true,
    ));
    let pin = auth.current_pin();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<HostEvent>();

    let host = LanRemoteHost::start(
        config.clone(),
        identity,
        platform.clone(),
        auth,
        true,
        ev_tx,
    )
    .await?;

    let ips = lanremote_core::list_local_lan_ips();
    tracing::info!(
        "LANRemote 被控端已启动 | 设备={} | 端口={} | 本机IP={:?} | 指纹={} | 配对码={}",
        config.device_name,
        host.local_port(),
        ips,
        lanremote_core::tls::short_fingerprint(host.fingerprint()),
        pin
    );

    let ev_task = tokio::spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            match ev {
                HostEvent::ClientConnected { name, addr } => {
                    tracing::info!("控制端已连接: {name} ({addr})");
                }
                HostEvent::ClientDisconnected { reason } => {
                    tracing::info!("控制端已断开: {reason}");
                }
                HostEvent::PrivacyChanged(st) => {
                    tracing::info!("隐私熄屏状态变更: active={}, dimmed={}, curtain={}", st.active, st.brightness_dimmed, st.curtain_active);
                }
                HostEvent::ClipboardNotice(msg) => {
                    tracing::info!("剪切板: {msg}");
                }
                HostEvent::Error(err) => {
                    tracing::warn!("错误: {err}");
                }
                _ => {}
            }
        }
    });

    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => { res?; }
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        match (
            windows::ctrl_c(),
            windows::ctrl_break(),
            windows::ctrl_close(),
            windows::ctrl_logoff(),
            windows::ctrl_shutdown(),
        ) {
            (Ok(mut c), Ok(mut br), Ok(mut cl), Ok(mut lo), Ok(mut sd)) => {
                tokio::select! {
                    _ = c.recv() => {}
                    _ = br.recv() => {}
                    _ = cl.recv() => {}
                    _ = lo.recv() => {}
                    _ = sd.recv() => {}
                }
            }
            _ => {
                tokio::signal::ctrl_c().await?;
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        tokio::signal::ctrl_c().await?;
    }
    tracing::info!("收到退出信号，正在恢复屏幕亮度与分辨率...");
    host.stop();
    ev_task.abort();
    Ok(())
}

async fn run_verify_peer(
    config: AppConfig,
    platform: Arc<dyn lanremote_platform::PlatformBackend>,
    peer: String,
    password: String,
    expect_video: bool,
) -> Result<()> {
    let addr: SocketAddr = peer.parse()?;
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let local_gpus = platform.list_gpus(config.gpu_preference);
    tracing::info!(
        "正在连接远端主机 {addr} (本机后端={}, gpu_pref={:?}, local_gpus={:?})...",
        platform.os_name(),
        config.gpu_preference,
        local_gpus
            .iter()
            .map(|g| format!("{} [{}]{}", g.name, if g.is_integrated { "iGPU" } else { "dGPU" }, if g.selected_for_codec { "*" } else { "" }))
            .collect::<Vec<_>>()
    );

    let client = LanRemoteClient::connect(
        addr,
        None,
        config.device_id.clone(),
        config.device_name.clone(),
        AuthCredentials::Password {
            password,
            client_name: config.device_name.clone(),
        },
        ClientOptions {
            receive_dir: config.receive_dir.clone(),
            clipboard_auto_sync_mb: config.clipboard_auto_sync_mb,
            gpu_pref: config.gpu_preference,
            enable_audio: config.enable_audio,
            enable_gamepad: config.enable_gamepad,
            target_fps: config.default_fps,
            target_bitrate_kbps: config.default_bitrate_kbps,
            auto_bitrate: config.auto_bitrate,
            show_remote_cursor: config.remote_cursor_mode,
            video_codec: config.video_codec,
        },
        platform,
        ev_tx,
        None,
    )
    .await?;

    // 1. Wait for SessionReady & GamepadStatus
    let mut gp_supported = false;
    let mut gp_msg = String::new();
    let (host_os, encoder_name, displays_count) = tokio::time::timeout(
        Duration::from_secs(5),
        async {
            loop {
                match ev_rx.recv().await {
                    Some(ClientEvent::SessionReady {
                        host_info,
                        displays,
                        width,
                        height,
                        ..
                    }) => {
                        tracing::info!(
                            "VERIFY SessionReady: host={} os={} encoder={} displays={} active={}x{}",
                            host_info.device_name,
                            host_info.os,
                            host_info.encoder_name,
                            displays.len(),
                            width,
                            height
                        );
                        return Ok::<_, anyhow::Error>((
                            host_info.os,
                            host_info.encoder_name,
                            displays.len(),
                        ));
                    }
                    Some(ClientEvent::GamepadStatus { supported, message }) => {
                        gp_supported = supported;
                        gp_msg = message;
                    }
                    Some(ClientEvent::Disconnected(r)) => anyhow::bail!("disconnected early: {r}"),
                    None => anyhow::bail!("event channel closed"),
                    _ => {}
                }
            }
        },
    )
    .await??;

    // 2. Wait for real decoded video frames (and RTT ping)
    let got_video = tokio::time::timeout(Duration::from_secs(4), async {
        while client.latest_frame_seq() < 2 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .is_ok();

    let tel = client.telemetry();
    if let Some(frame) = client.take_latest_frame() {
        tracing::info!(
            "VERIFY Video: OK codec={} size={}x{} frames={} decode_ms={:.2} rtt_ms={:.2}",
            frame.codec.display_name(),
            frame.width,
            frame.height,
            tel.frames_received,
            tel.decode_ms,
            tel.rtt_ms
        );
    } else if expect_video {
        client.disconnect();
        anyhow::bail!(
            "expected decoded video frames from {addr} (encoder={encoder_name}), got 0 frames"
        );
    } else {
        tracing::warn!(
            "VERIFY Video: SKIP/NONE (host encoder={encoder_name}, os={host_os}, displays={displays_count}, rtt_ms={:.2})",
            tel.rtt_ms
        );
    }

    // 2.5. Native-resolution steady-state benchmark (before switching to 1280x720)
    if got_video {
        let nb_start = std::time::Instant::now();
        let nb_frames_0 = client.telemetry().frames_received;
        for step in 0..30 {
            let nx = 0.25 + (step as f32 / 30.0) * 0.5;
            let ny = 0.35 + ((step % 5) as f32) * 0.05;
            client.send_input(InputEvent::MouseMove {
                norm_x: nx,
                norm_y: ny,
            });
            tokio::time::sleep(Duration::from_millis(83)).await;
        }
        let nb_secs = nb_start.elapsed().as_secs_f32().max(0.001);
        let nb_tel = client.telemetry();
        let nb_fps = (nb_tel.frames_received.saturating_sub(nb_frames_0)) as f32 / nb_secs;
        tracing::info!(
            "VERIFY NativeBench: {}x{} frames={} fps={:.1} bitrate={}kbps rtt_ms={:.2} min_rtt_ms={:.2} decode_ms={:.2} avg_decode_ms={:.2} min_decode_ms={:.2} codec={}",
            nb_tel.width,
            nb_tel.height,
            nb_tel.frames_received.saturating_sub(nb_frames_0),
            nb_fps,
            nb_tel.bitrate_kbps,
            nb_tel.rtt_ms,
            nb_tel.min_rtt_ms,
            nb_tel.decode_ms,
            nb_tel.avg_decode_ms,
            nb_tel.min_decode_ms,
            nb_tel.codec_name
        );
    }

    // 3. Verify custom resolution switch (stream scaling only so desktop layout stays safe)
    client.set_resolution(ResolutionMode::Custom {
        width: 1280,
        height: 720,
        apply_host_mode: false,
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ev_rx.recv().await {
                Some(ClientEvent::ResolutionApplied { width, height, .. }) => {
                    tracing::info!("VERIFY ResolutionApplied: {}x{}", width, height);
                    if !(640..=1280).contains(&width) || !(480..=720).contains(&height) {
                        anyhow::bail!("unexpected applied resolution {width}x{height}");
                    }
                    break Ok::<_, anyhow::Error>(());
                }
                Some(ClientEvent::Disconnected(r)) => anyhow::bail!("disconnected: {r}"),
                None => anyhow::bail!("event channel closed"),
                _ => {}
            }
        }
    })
    .await??;

    // 4. Send absolute + relative FPS mouse input event
    client.send_input(InputEvent::MouseMove {
        norm_x: 0.5,
        norm_y: 0.5,
    });
    client.send_input(InputEvent::MouseMoveRelative { dx: 4.0, dy: -2.0 });
    tracing::info!("VERIFY Input: sent MouseMove(0.5, 0.5) & MouseMoveRelative(4.0, -2.0)");

    // 5. Real SHA-256 LAN file transfer
    let tmp_path = std::env::temp_dir().join(format!("lanremote_verify_{}.bin", std::process::id()));
    let sample = b"LANRemote cross-OS SHA-256 verification payload!".repeat(256);
    std::fs::write(&tmp_path, &sample)?;
    client.send_files(vec![tmp_path.clone()]);
    let xfer_res = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match ev_rx.recv().await {
                Some(ClientEvent::TransferProgress(p)) if p.finished => {
                    if let Some(err) = p.error {
                        anyhow::bail!("file transfer failed: {err}");
                    }
                    tracing::info!(
                        "VERIFY FileTransfer: OK bytes={} file={}",
                        p.bytes_done,
                        p.current_file
                    );
                    break Ok::<_, anyhow::Error>(());
                }
                Some(ClientEvent::GamepadStatus { supported, message }) => {
                    gp_supported = supported;
                    gp_msg = message;
                }
                Some(ClientEvent::Disconnected(r)) => anyhow::bail!("disconnected: {r}"),
                None => anyhow::bail!("event channel closed"),
                _ => {}
            }
        }
    })
    .await;
    let _ = std::fs::remove_file(&tmp_path);
    xfer_res??;

    // 6. Privacy blackout enable & disable
    client.set_privacy_blackout(true, false);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ev_rx.recv().await {
                Some(ClientEvent::PrivacyStateChanged {
                    enabled,
                    brightness_dimmed,
                    curtain_active,
                }) if enabled => {
                    tracing::info!(
                        "VERIFY PrivacyEnable: OK dimmed={} curtain={}",
                        brightness_dimmed,
                        curtain_active
                    );
                    break Ok::<_, anyhow::Error>(());
                }
                Some(ClientEvent::Disconnected(r)) => anyhow::bail!("disconnected: {r}"),
                None => anyhow::bail!("event channel closed"),
                _ => {}
            }
        }
    })
    .await??;

    tokio::time::sleep(Duration::from_millis(800)).await;
    client.set_privacy_blackout(false, false);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ev_rx.recv().await {
                Some(ClientEvent::PrivacyStateChanged { enabled, .. }) if !enabled => {
                    tracing::info!("VERIFY PrivacyDisable: OK");
                    break Ok::<_, anyhow::Error>(());
                }
                Some(ClientEvent::Disconnected(r)) => anyhow::bail!("disconnected: {r}"),
                None => anyhow::bail!("event channel closed"),
                _ => {}
            }
        }
    })
    .await??;

    // Collect ~1.5s of steady-state frames & datagram pings for accurate latency metrics.
    let bench_start = std::time::Instant::now();
    let bench_frames_0 = client.telemetry().frames_received;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let bench_secs = bench_start.elapsed().as_secs_f32().max(0.001);
    let final_tel = client.telemetry();
    let bench_fps = (final_tel.frames_received.saturating_sub(bench_frames_0)) as f32 / bench_secs;
    tracing::info!(
        "VERIFY COMPLETE: host_os={host_os} encoder={encoder_name} got_video={got_video} frames={} fps={:.1} rtt_ms={:.2} min_rtt_ms={:.2} decode_ms={:.2} avg_decode_ms={:.2} min_decode_ms={:.2} audio_pkts={} audio_kbps={} gamepad_supported={} gamepad_msg={}",
        final_tel.frames_received,
        bench_fps,
        final_tel.rtt_ms,
        final_tel.min_rtt_ms,
        final_tel.decode_ms,
        final_tel.avg_decode_ms,
        final_tel.min_decode_ms,
        final_tel.audio_packets_received,
        final_tel.audio_kbps,
        gp_supported,
        gp_msg
    );
    client.disconnect();
    Ok(())
}

pub(crate) const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

fn load_app_icon() -> Option<egui::IconData> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(APP_ICON_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let (chunks, _) = raw.as_chunks::<3>();
            let mut out = Vec::with_capacity(chunks.len() * 4);
            for chunk in chunks {
                out.extend_from_slice(chunk);
                out.push(255);
            }
            out
        }
        _ => return None,
    };
    Some(egui::IconData {
        rgba,
        width: info.width,
        height: info.height,
    })
}

fn load_system_cjk_fonts(ctx: &egui::Context) {
    // `(path, scale, y_offset_factor)` tunes CJK ideographs onto the same optical midline
    // as bundled Ubuntu-Light glyphs and prevents oversized lineGap metrics from shifting text up.
    let candidates: &[(&str, f32, f32)] = &[
        ("/System/Library/Fonts/STHeiti Medium.ttc", 0.92, -0.03),
        ("/System/Library/Fonts/STHeiti Light.ttc", 0.92, -0.03),
        ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0.90, -0.02),
        ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0.92, -0.02),
        ("C:\\Windows\\Fonts\\msyh.ttc", 0.94, 0.00),
        ("C:\\Windows\\Fonts\\simhei.ttf", 0.92, -0.02),
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Medium.ttc", 0.92, 0.00),
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0.92, 0.00),
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 0.92, 0.00),
        ("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf", 0.94, 0.00),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0.94, 0.00),
    ];

    for &(path, scale, y_offset_factor) in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            let mut font_data = egui::FontData::from_owned(bytes);
            font_data.tweak = egui::FontTweak {
                scale,
                y_offset_factor,
                ..Default::default()
            };
            fonts
                .font_data
                .insert("system_cjk".to_owned(), Arc::new(font_data));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("system_cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("system_cjk".to_owned());
            ctx.set_fonts(fonts);
            tracing::info!("已加载系统中文字体: {path} (scale={scale}, y_offset_factor={y_offset_factor})");
            return;
        }
    }
    tracing::warn!("未找到系统中文字体，中文界面可能显示方块");
}

#[cfg(test)]
mod tests {
    use super::{should_enforce_single_instance, Cli};
    use clap::Parser;

    #[test]
    fn single_instance_policy_applies_only_to_gui_mode() {
        let gui = Cli::parse_from(["lanremote"]);
        assert!(should_enforce_single_instance(&gui));

        let host_only = Cli::parse_from(["lanremote", "--host-only", "--port", "29495"]);
        assert!(!should_enforce_single_instance(&host_only));

        let verify = Cli::parse_from(["lanremote", "--verify-peer", "127.0.0.1:29480"]);
        assert!(!should_enforce_single_instance(&verify));

        let capture = Cli::parse_from(["lanremote", "--capture-ui", "/tmp/ui"]);
        assert!(!should_enforce_single_instance(&capture));

        let minimized = Cli::parse_from(["lanremote", "--minimized"]);
        assert!(should_enforce_single_instance(&minimized));

        #[cfg(target_os = "linux")]
        {
            let install_systemd = Cli::parse_from(["lanremote", "--install-systemd-user"]);
            assert!(!should_enforce_single_instance(&install_systemd));

            let uninstall_systemd = Cli::parse_from(["lanremote", "--uninstall-systemd-user"]);
            assert!(!should_enforce_single_instance(&uninstall_systemd));
        }

        #[cfg(not(target_os = "linux"))]
        {
            assert!(Cli::try_parse_from(["lanremote", "--install-systemd-user"]).is_err());
            assert!(Cli::try_parse_from(["lanremote", "--uninstall-systemd-user"]).is_err());
        }
    }
}
