# LANRemote 技术架构文档

- **适用版本**：`0.2.0`
- **协议版本**：`PROTOCOL_VERSION = 1`（默认监听 `UDP 29480`，ALPN `lanremote/1`）
- **覆盖平台**：macOS (`12.3+`) / Windows (`10/11 x64`) / Linux (`X11`) / Android (`12–17`, API `31–37`, `arm64-v8a`)

---

## 目录

1. [架构总览与设计目标](#1-架构总览与设计目标)
2. [网络通信与线协议设计 (`lanremote-protocol`)](#2-网络通信与线协议设计-lanremote-protocol)
3. [核心引擎与传输层 (`lanremote-core`)](#3-核心引擎与传输层-lanremote-core)
4. [端到端音视频与输入数据平面](#4-端到端音视频与输入数据平面)
5. [跨平台抽象层与桌面端原生后端 (`lanremote-platform`)](#5-跨平台抽象层与桌面端原生后端-lanremote-platform)
6. [桌面端 GUI、零拷贝 GPU 渲染与交互架构 (`lanremote-app`)](#6-桌面端-gui零拷贝-gpu-渲染与交互架构-lanremote-app)
7. [Android 端 Rust JNI 桥接与 Jetpack Compose 架构 (`lanremote-android` & `android/`)](#7-android-端-rust-jni-桥接与-jetpack-compose-架构-lanremote-android--android)
8. [异常恢复、内存与并发安全不变量](#8-异常恢复内存与并发安全不变量)
9. [测试体系、质量门禁与构建打包架构](#9-测试体系质量门禁与构建打包架构)

---

## 1. 架构总览与设计目标

LANRemote 是一套基于 **Rust 核心 + 原生平台桥接** 构建的低延迟跨平台局域网远程控制与桌面串流系统。macOS、Windows、Linux (X11) 与 Android 15–17 四端均支持同时作为控制端（Client）与被控端（Host）互联互通。

### 1.1 核心架构原则

1. **零拷贝管线优先**：采集 → 硬件编码 → 网络传输 → 硬件解码 → 渲染全链路尽量避免 CPU 像素拷贝与色域转换（macOS `IOSurface` → Metal、Linux `GLX TFP` → `CUDA` → `NVENC`、Windows `DXGI` → `D3D11VideoProcessor` → `Media Foundation`、Android `VirtualDisplay` → `MediaCodec` / `SurfaceView`）。
2. **传输分层防队头阻塞**：控制信令、离散输入、视频 GOP 与文件传输分别承载在独立优先级 QUIC 流上；高频鼠标移动、RTT 探测、音频采样与手柄状态走不可靠 QUIC Datagram。
3. **核心逻辑与平台桥接解耦**：网络协议、安全认证、状态机与会话生命周期沉淀于纯 Rust crate，平台差异通过 `lanremote-platform` 的 Trait 集合抽象隔离。
4. **默认安全**：强制 QUIC + TLS 1.3（`rustls` + `ring`）、自签名持久化证书与 SHA-256 指纹固定（TOFU）、6 位动态 PIN 审批与 Argon2id 无人值守密码双认证、本地密码保险箱 `vault.key`（Encrypt-then-MAC）、严格的文件路径穿越与符号链接防护。
5. **异常与断连 100% 状态恢复**：通过 RAII `SessionCleanupGuard`、`WeakUnboundedSender` 弱引用隔离与 OS 信号捕获，确保正常断开、异常中断或进程退出时自动还原显示模式、物理屏亮度、CRTC Gamma、隐私黑幕、输入拦截钩子、虚拟手柄与按住的键鼠状态。

### 1.2 整体分层架构图

```mermaid
flowchart TB
    subgraph UI["表现层 / 应用层"]
        APP["lanremote-app (eframe / egui / wgpu / CLI)"]
        ANDROID_UI["Android Kotlin + Jetpack Compose (MainActivity / AppViewModel / Screens)"]
    end

    subgraph BRIDGE["Android JNI 桥接层"]
        JNI["lanremote-android (liblanremote_android.so / NativeBridge)"]
    end

    subgraph CORE["核心引擎与传输层"]
        CORE_CRATE["lanremote-core (QUIC / TLS 1.3 / mDNS / Auth / Vault / Host / Client / Clipboard / FileTransfer)"]
    end

    subgraph PROTO["线协议层"]
        PROTO_CRATE["lanremote-protocol (StreamKind / Datagram / Postcard / VideoFrameHeader / Audio IMA-ADPCM)"]
    end

    subgraph PLAT["跨平台抽象层"]
        PLAT_TRAITS["lanremote-platform (13 Platform Traits / RgbaLz4 / MockPlatformBackend)"]
    end

    subgraph NATIVE["原生平台后端"]
        MAC["macOS Bridge (macos_bridge.m: ScreenCaptureKit / VideoToolbox / Metal / CGEvent / AudioToolbox)"]
        WIN["Windows Bridge (win_*.cpp: DXGI / D3D11 / Media Foundation / WASAPI / SendInput / ViGEmBus)"]
        LIN["Linux X11 Bridge (linux_bridge.c: GLX-CUDA-NVENC / XShm / VAAPI-QSV / PulseAudio / XTest-uinput)"]
        AND["Android Services (ScreenCaptureService / AccessibilityService / HardwareVideoDecoder / AudioTrack)"]
    end

    APP --> CORE_CRATE
    APP --> PLAT_TRAITS
    APP --> PROTO_CRATE
    ANDROID_UI --> JNI
    JNI --> CORE_CRATE
    JNI --> PLAT_TRAITS
    JNI --> AND
    CORE_CRATE --> PROTO_CRATE
    CORE_CRATE --> PLAT_TRAITS
    PLAT_TRAITS --> MAC
    PLAT_TRAITS --> WIN
    PLAT_TRAITS --> LIN
```

### 1.3 Workspace 目录与职责矩阵

| 目录 / Crate | 类型 | 核心职责 | 关键依赖 |
| --- | --- | --- | --- |
| `crates/lanremote-protocol` | lib | 线协议消息、流类型 ID、Datagram 二进制布局、Postcard 长度前缀成帧、视频帧头、无状态 IMA-ADPCM 音频编解码 | `serde`, `postcard`, `thiserror` |
| `crates/lanremote-platform` | lib | 跨平台 Trait 定义、`RgbaLz4` 纯 Rust 软编兜底、`MockPlatformBackend`，以及 macOS / Windows / Linux 原生 FFI 桥接 | `lanremote-protocol`, `lz4_flex`, `parking_lot`, `sha2`, `cc` |
| `crates/lanremote-core` | lib | `quinn` QUIC + `rustls` TLS 1.3、mDNS 发现、PIN/Argon2id 认证与限流、`vault.key` 保险箱、ABR 动态码率、自动重连退避、Wake-on-LAN、剪切板同步、分块文件传输、`LanRemoteHost` / `LanRemoteClient` | `tokio 1.43`, `quinn 0.11`, `rustls 0.23`, `rcgen 0.13`, `mdns-sd 0.13`, `argon2 0.5`, `sha2 0.10`, `walkdir 2.5` |
| `crates/lanremote-app` | bin (`lanremote`) | 桌面端 GPU UI（`eframe` / `egui` / `wgpu`）、`nv12_renderer` 零拷贝着色器、系统托盘、三态 HUD、多语言/深浅主题、CLI 模式（`--host-only` / `--verify-peer` / `--capture-ui`） | `lanremote-*`, `eframe 0.31`, `egui 0.31`, `clap 4.5`, `rfd 0.15`, `metal 0.31` (macOS) |
| `crates/lanremote-android` | `cdylib` + `rlib` | Android JNI 桥接库（`liblanremote_android.so`）、`AndroidPlatformBackend`、`CoreState` 单例与 4 线程 Tokio Runtime | `lanremote-*`, `jni 0.21`, `android_logger 0.14` |
| `android/` | Gradle 工程 | Android 12–17（API 31–37）Kotlin + Jetpack Compose 客户端/被控端（启用 R8 压缩与悬浮粘滞快捷键栏），含 `build-rust.sh` 16 KB 页对齐构建脚本 | Compose BOM `2025.09.00`, AGP `8.13.2`, Kotlin `2.2.21` |
| `scripts/` | Shell / NSIS | `install_macos.sh`（签名与 TCC 处理）、`install_linux.sh`（`.desktop` 与图标）、`build_windows_installer.sh` & `lanremote.nsi`（NSIS 安装包与便携版） | `codesign`, `cargo-xwin`, `makensis`, `zip` |
| `docs/` | 文档 | `ARCHITECTURE.md`（本文件）、`qa/tri-platform-qualification-test-cases.md`（59 条合格性测试用例规范）、`tasks/lessons.md` | — |

---

## 2. 网络通信与线协议设计 (`lanremote-protocol`)

### 2.1 全局常量与分辨率规范化 (`src/lib.rs`)

- `PROTOCOL_VERSION: u16 = 1`
- `DEFAULT_PORT: u16 = 29480`
- `MDNS_SERVICE_TYPE: &str = "_lanremote._udp.local."`
- `sanitize_dimension(val, min_val, max_val)`：钳制到 `[min_val, max_val]` 并向下取偶数（`clamped & !1`），下限兜底为 `min_val & !1`。
- `sanitize_resolution(w, h)`：钳制为 `[320..=3840] × [240..=2160]` 范围内的偶数分辨率（适配 YUV420/NV12 色度子采样硬件要求）。

### 2.2 QUIC 多路复用流规划 (`StreamKind`, `src/messages.rs`)

每条 QUIC 流的首字节标识 `StreamKind`（`#[repr(u8)]`）：

| `StreamKind` | ID | 类型与方向 | QUIC 优先级 | 承载内容与设计原因 |
| --- | --- | --- | --- | --- |
| `Control` | `1` | Bidi（首条流） | `50`（双端） | 认证握手、分辨率/切屏/帧率/码率/编解码协商、隐私状态、剪切板通知、心跳兜底 |
| `VideoGop` | `2` | Uni（Host → Client） | `10`（Host） | **每个 IDR 关键帧开启一条新单向流**并关闭旧流，消除旧 GOP 丢包导致的队头阻塞而不破坏 P 帧依赖 |
| `FileTransfer` | `3` | Bidi（双向按需） | `-10`（发送端） | 文件/嵌套目录 256 KiB 分块传输与逐文件 SHA-256 校验，低优先级避免抢占视频/输入带宽 |
| `Input` | `4` | Uni（Client → Host） | `100`（Client） | 独立高优先级离散输入流（按键、鼠标点击、滚轮），避免被大体积剪切板图片或控制消息阻塞 |

### 2.3 Postcard 长度前缀成帧 (`src/framing.rs`)

- **帧格式**：`[len: u32 BE][postcard payload (len bytes)]`（`write_frame` / `read_frame` / `read_frame_with_limit`）。
- **大小上限**：
  - `MAX_CONTROL_FRAME_BYTES = 16 * 1024 * 1024`（16 MiB）
  - 认证前强制限制：`PRE_AUTH_FRAME_LIMIT = 4096` 字节（由 `host.rs` / `client.rs` 注入 `read_frame_with_limit`）
- **防 OOM 读取策略**：初始缓冲仅分配 `Vec::with_capacity(len.min(64 * 1024))`，随后通过 `reader.take(len as u64).read_to_end(&mut buf)` 按需增长，防止恶意超大 `len` 触发瞬时内存耗尽。
- **错误类型 `ProtocolError`**：`Io`、`Codec(postcard::Error)`、`FrameTooLarge { len, max }`、`InvalidStreamKind(u8)`、`InvalidVideoCodec(u8)`、`UnexpectedEof`。

### 2.4 不可靠 QUIC Datagram 二进制布局 (`src/messages.rs`, `src/audio.rs`)

所有多字节包头字段均为**大端序（BE）**，音频 PCM / ADPCM 采样载荷为**小端序（LE）**：

| 常量 | Tag | 总长度 | 精确字节布局 | 方向与说明 |
| --- | --- | --- | --- | --- |
| `DGRAM_TAG_PING` | `0x01` | `9 B` | `[0x01][ts_us: u64 BE]` | Client → Host，每 200 ms 单调时钟 RTT 探测 |
| `DGRAM_TAG_PONG` | `0x02` | `9 B` | `[0x02][ts_us: u64 BE]` | Host → Client，原样回显时间戳 |
| `DGRAM_TAG_MOUSE_MOVE` | `0x03` | `9 B` | `[0x03][norm_x: f32 BE][norm_y: f32 BE]` | Client → Host，旧版无序号绝对鼠标移动（兼容保留） |
| `AUDIO_DGRAM_TAG` | `0x04` | `8 + body` | `[0x04][codec: u8][seq: u32 BE][frames: u16 BE][body...]` | Host → Client，5 ms 立体声音频包（`AUDIO_DGRAM_HEADER_LEN = 8`） |
| `MOUSE_REL_DGRAM_TAG` | `0x05` | `9 B` | `[0x05][dx: f32 BE][dy: f32 BE]` | Client → Host，FPS 锁定模式相对鼠标增量 |
| `GAMEPAD_DGRAM_TAG` | `0x06` | `14 B` | `[0x06][index: u8][buttons: u16 BE][lt: u8][rt: u8][lx: i16 BE][ly: i16 BE][rx: i16 BE][ry: i16 BE]` | Client → Host，Xbox 360 语义手柄快照（`GAMEPAD_DGRAM_LEN = 14`） |
| `MOUSE_MOVE_SEQ_DGRAM_TAG` | `0x07` | `13 B` | `[0x07][seq: u32 BE][norm_x: f32 BE][norm_y: f32 BE]` | Client → Host，带序号绝对鼠标移动；Host 通过 `(seq.wrapping_sub(prev) as i32) > 0` 丢弃乱序旧包 |

**手柄按键位掩码 (`gamepad_buttons`)**：

- `A = 1<<0`、`B = 1<<1`、`X = 1<<2`、`Y = 1<<3`
- `LB = 1<<4`、`RB = 1<<5`、`BACK = 1<<6`、`START = 1<<7`、`GUIDE = 1<<8`
- `L3 = 1<<9`、`R3 = 1<<10`
- `DPAD_UP = 1<<11`、`DPAD_DOWN = 1<<12`、`DPAD_LEFT = 1<<13`、`DPAD_RIGHT = 1<<14`

### 2.5 视频帧头与编码类型 (`src/video.rs`)

- **大小上限**：`MAX_VIDEO_PAYLOAD_BYTES = 32 * 1024 * 1024`（32 MiB），读取初始分配上限 `len.min(256 * 1024)`。
- **`VideoCodec` (`#[repr(u8)]`)**：
  - `H264AnnexB = 1`（`#[default]`，显示名 `"HW H.264"`）
  - `RgbaLz4 = 2`（显示名 `"RGBA+LZ4"`，纯 Rust 兜底）
  - `H265AnnexB = 3`（显示名 `"HW H.265"`）
- **`VideoFrameHeader`（固定 `WIRE_SIZE = 26` 字节 BE，紧跟 `payload_len` 字节原始负载）**：

| 字节偏移 | 字段 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0..8` | `seq` | `u64 BE` | 视频帧单调递增序号 |
| `8..16` | `pts_us` | `u64 BE` | 采集呈现时间戳（微秒） |
| `16..18` | `width` | `u16 BE` | 实际编码宽度 |
| `18..20` | `height` | `u16 BE` | 实际编码高度 |
| `20` | `codec` | `u8` | `VideoCodec` 枚举值 |
| `21` | `flags` | `u8` | `bit 0 = is_keyframe` |
| `22..26` | `payload_len` | `u32 BE` | 后续原始 Annex-B / LZ4 负载字节数 |

### 2.6 音频编码与无状态 IMA-ADPCM (`src/audio.rs`)

- **固定采样格式**：`AUDIO_SAMPLE_RATE = 48_000` Hz，`AUDIO_CHANNELS = 2`（立体声），`AUDIO_FRAME_SAMPLES = 240` 帧/包（即 **5 ms/包**）。
- **`AudioCodec` (`#[repr(u8)]`)**：`Pcm16 = 0`、`ImaAdpcm = 1`。
- **`pack_audio_datagram(seq, pcm_i16, max_datagram_bytes)` 自适应打包**：
  - 若 `8 + frames * 4 <= max_datagram_bytes`（240 帧共 **968 B**），优先发送无损交错 `i16 LE` **PCM16**。
  - 若受限于 MTU（如路径 MTU 收缩），自动回退为**无状态每包独立立体声 IMA-ADPCM**：
    - 8 字节包内预测器状态头：`[pred_l: i16 LE][idx_l: u8][0: u8][pred_r: i16 LE][idx_r: u8][0: u8]`（原样保存第 0 帧）。
    - 后续 `fit_frames - 1` 字节：每字节编码 1 个立体声帧（低 4 位 = L，高 4 位 = R），上限 `fit_frames = frames.min(1 + (max_datagram_bytes - 16))`。
    - 240 帧总包长仅 `8 + 8 + 239 = 255 B`（压缩比 ~3.8:1），且任意单包丢失**不会**引起后续包解码状态发散。

### 2.7 核心信令与数据结构清单

- **认证 (`src/auth.rs`)**：
  - `AuthCapability`：`PinApproval`、`UnattendedPassword`
  - `AuthCredentials`：`Pin { code, client_name }`、`Password { password, client_name }`
  - `AuthFailureReason`：`InvalidPin`、`InvalidPassword`、`UserRejected`、`RateLimited { retry_after_secs }`、`MethodDisabled`、`ProtocolMismatch`、`InternalError(String)`
- **控制信令 `ControlMessage`（22 个变体）**：
  - *握手与会话*：`AuthHello`、`AuthChallenge { nonce: [u8; 16], capabilities, host_name }`、`AuthSubmit`、`AuthResult`、`SessionReady { host_info, displays, active_display_id, privacy_active, active_width, active_height }`、`Goodbye { reason }`
  - *心跳*：`Ping { ts_us }`、`Pong { ts_us }`
  - *显示与编码协商*：`SetResolution(ResolutionRequest)`、`ResolutionApplied { width, height, host_mode_changed }`、`SelectDisplay { display_id }`、`RequestKeyFrame`、`SetBitrate { bitrate_kbps }`、`SetFps { fps }`、`SetCodec { codec }`、`SetShowCursor { show }`、`SetAudioEnabled { enabled }`
  - *隐私*：`SetPrivacyBlackout { enabled, block_local_input }`、`PrivacyStateChanged { enabled, brightness_dimmed, curtain_active }`
  - *兜底输入/剪切板/外设*：`Input(InputEvent)`、`Clipboard(ClipboardMessage)`、`GamepadStatus { supported, active_controllers, message }`
- **分辨率模式 `ResolutionMode`（保持线格式向后兼容）**：
  - index `0`：`#[deprecated] Adaptive { width, height, apply_host_mode }` — **严禁删除或移位**，以维持 `postcard` 判别式 wire 兼容性。
  - index `1`：`Native`
  - index `2`：`Custom { width, height, apply_host_mode }`
- **输入事件 `InputEvent`**：`MouseMove`、`MouseButton`（`Left/Right/Middle/Back/Forward`）、`MouseWheel`、`Key(KeyEvent { logical_key, vk_code, pressed, modifiers })`、`MouseMoveRelative`、`MouseButtonRelative`。
- **剪切板与文件 (`src/clipboard.rs`)**：`ClipboardMessage`（`Text` / `ImagePng` / `FileOffer` / `FilePullRequest` / `TransferCancelled`）、`FileEntryMeta`、`FileStreamHeader`、`FileStreamFooter { sha256: [u8; 32] }`、`FileStreamAck { ok, error }`。

---

## 3. 核心引擎与传输层 (`lanremote-core`)

### 3.1 QUIC 低延迟传输调优 (`src/tls.rs::low_latency_transport`)

服务端与客户端共享同一套 `quinn::TransportConfig` 基线调优：

| 参数 | 配置值 | 工程原因 |
| --- | --- | --- |
| `max_idle_timeout` | `15 s` | 快速检测断网/休眠对端并触发状态恢复 |
| `keep_alive_interval` | `2 s` | 维持 NAT 映射与空闲连接活跃 |
| `initial_rtt` | `4 ms` | 贴合局域网真实基线（取代 Quinn 默认 333 ms） |
| `enable_segmentation_offload` | `false` | 禁用 UDP GSO，避免 Linux 首帧大 IDR 触发 `sendmsg EIO` 突发丢包 |
| `AckFrequencyConfig` | `ack_eliciting_threshold = 0`, `max_ack_delay = 1 ms` | 消除 Quinn 默认 25 ms 延迟 ACK 尾延迟 |
| 拥塞控制 | `CubicConfig` (`initial_window = 512 KiB`) | 局域网高带宽下首帧 IDR 免慢启动分轮发送 |
| Datagram 缓冲 | 收 `256 KiB` / 发 `64 KiB` | 吸收音频与高频鼠标包微突发 |
| 流并发上限 | `64` bidi / `256` uni | 支撑并发文件传输与高频 GOP 切换流 |
| 流控窗口 | 单流 `4 MiB` / 连接收 `32 MiB` / 发 `32 MiB` | 确保 4K@60+ 高码率突发不卡发送窗口 |

### 3.2 TLS 1.3、自签名证书与 TOFU 指纹固定 (`src/tls.rs`, `src/lib.rs`)

- **加密后端**：`rustls::crypto::ring::default_provider()`（通过 `init_crypto()` 全局初始化及 `ring_provider()` 显式注入）。
- **ALPN / SNI**：ALPN 固定为 `b"lanremote/1"`；客户端以 SNI `"lanremote.local"` 建连，QUIC 强制 TLS 1.3。
- **持久化证书 (`TlsIdentity`)**：
  - 使用 `rcgen::generate_simple_self_signed` 生成，SAN 包含 `["localhost", "lanremote.local"]`，若 `device_name` 是合法 ASCII DNS 标签（`<= 63` 字节）则一并加入。
  - 持久化路径：`<config_dir>/cert.der` 与 `<config_dir>/key.der`，采用 `write_atomic_0600`（父目录 `0700`、临时文件 `create_new` + `0600` + `sync_all` + `rename`）。启动加载时会执行 `build_server_config()` 提前验证公私钥完整性与匹配性。
- **SHA-256 指纹校验 (`FingerprintVerifier`)**：
  - `normalize_expected_fingerprint` 会去空白、转小写并丢弃空串及字面 `"null"`。
  - `verify_server_cert` 记录观察到的 64 位小写 hex SHA-256 指纹（`observed_fingerprint`，支持首次连接 **TOFU** 自动钉扎，连接后通过 `peer_fingerprint()` 获取）。
  - 已钉扎场景要求预期指纹为 `16..=64` 位 ASCII hex（兼容旧版 mDNS 16 字符前缀），支持精确匹配或前缀匹配；同时仍完整校验 TLS 握手签名算法。

### 3.3 双模式认证、限流与连接握手时序 (`src/auth.rs`, `src/host.rs`)

```mermaid
sequenceDiagram
    participant C as LanRemoteClient
    participant H as LanRemoteHost
    participant A as AuthManager
    participant U as Host UI / User

    C->>H: QUIC + TLS 1.3 Handshake (ALPN "lanremote/1", timeout 8s)
    Note over C,H: Client 验证 SHA-256 指纹或记录 TOFU 指纹
    Note over H: Pre-auth Semaphore(16), PRE_AUTH_TIMEOUT=10s, PRE_AUTH_FRAME_LIMIT=4096B
    C->>H: Bidi Stream 0x01 (Control, prio 50) + AuthHello
    H->>C: AuthChallenge (16B nonce + capabilities + host_name)
    C->>H: AuthSubmit (PIN 或 Password)
    H->>A: reserve_attempt(ip) (5 failures / 30s)
    alt PIN 模式 (auto_approve_pin=false)
        A->>A: constant_time_eq(pin)
        H->>U: HostEvent::ApprovalRequested (60s oneshot timeout)
        U-->>H: Approved / Rejected
    else 无人值守密码模式
        A->>A: spawn_blocking Argon2id verify (m=19456KiB, t=2, p=1)
    end
    H->>C: AuthResult { ok: true }
    Note over H: 释放 pre_auth permit，抢占旧会话 (3s wait session_lock)
    H->>C: SessionReady (host_info, displays, active_w/h, privacy)
    H->>C: GamepadStatus (supported / message)
    C->>H: 同步初始参数 (AudioEnabled, Fps, Bitrate, ShowCursor, Codec)
    H->>C: 打开 Uni Stream 0x02 (VideoGop, prio 10) 推送首帧 IDR
    C->>H: 打开 Uni Stream 0x04 (Input, prio 100)
```

- **6 位动态 PIN**：`OsRng.gen_range(0..1_000_000)` 格式化为 6 位数字，使用自定义 `constant_time_eq` 比较；`AuthManager` 内**无自动过期时间**，支持手动 `refresh_pin()`；非自动批准模式下 Host 审批等待上限为 **60 s**（Client 侧 `AuthResult` 超时为 **70 s**）。
- **Argon2id 无人值守密码**：`argon2::Argon2::default()`（Argon2id v0x13，`m = 19456 KiB`、`t = 2`、`p = 1`），`OsRng` 随机盐值生成 PHC 字符串；校验通过 `tokio::task::spawn_blocking` 卸载，避免阻塞异步反应器。密码认证成功跳过人工审批弹窗。
- **按 IP 限流与预认证防 DoS**：
  - `MAX_FAILED_ATTEMPTS = 5`，`RATE_LIMIT_WINDOW = 30 s`（表超 256 项时自动清理过期条目）。
  - `reserve_attempt(ip)` 在**执行校验前**原子递增失败计数并刷新时间戳，防止并发爆破竞态；认证成功 `clear_failures(ip)`，`MethodDisabled` 则 `undo_reserved_failure(ip)`。
  - Host 维护 `Semaphore(MAX_PRE_AUTH_CONNECTIONS = 16)`，超额直接 `incoming.refuse()`；认证前每步受 `PRE_AUTH_TIMEOUT = 10 s` 与 `PRE_AUTH_FRAME_LIMIT = 4096 B` 保护。

### 3.4 配置持久化与本地密码保险箱 (`src/config.rs`)

- **路径解析**：优先检查 `CONFIG_DIR_OVERRIDE: OnceLock<PathBuf>`（Android 通过 `set_config_dir` 注入 `filesDir`）；否则使用 `directories::ProjectDirs::from("com", "lanremote", "LANRemote").config_dir()`（回退 `.lanremote`）。同目录保存 `config.json`、`vault.key`、`cert.der`、`key.der`。
- **原子私密写入 (`write_atomic_private`)**：父目录 `0700` → 临时文件 `<name>.tmp.<uuid>`（`create_new(true)` + `0600`）→ `write_all` + `sync_all` → `rename` → 再次确保 `0600`。
- **`vault.key` 加密方案（32 字节 `OsRng` 主密钥）**：
  - **v2（当前默认，Encrypt-then-MAC）**：`"v2:<hex_nonce>:<hex_ct>:<hex_tag>"`
    - 密钥分离：`enc_key = HMAC-SHA256(master, "lanremote-vault-enc-v2")`，`mac_key = HMAC-SHA256(master, "lanremote-vault-mac-v2")`。
    - 16 字节随机 nonce + SHA-256 计数器流密码 `SHA256(enc_key || b"enc" || nonce || block_idx_u64_le) XOR plaintext`。
    - 标签：`HMAC-SHA256(mac_key, nonce || ciphertext)`，恒定时间比对。
  - **v1（历史只读兼容）**：使用原始 `master` 密钥加密与 `SHA256(master || b"mac" || nonce || ct)` 校验。
- **`SavedPeer` 匹配规则**：`peer_matches` 优先匹配 TLS 指纹（支持 16–64 位前缀匹配，且 upsert 时自动将 16 位前缀升级为 64 位完整指纹），仅在一侧无指纹时回退到不区分大小写的 `endpoint` 匹配。

### 3.5 mDNS 局域网自动发现 (`src/discovery.rs`)

- 服务类型：`_lanremote._udp.local.`，基于 `mdns_sd::ServiceDaemon`。
- **广播 (`advertise`)**：
  - 实例名 `<prefix>-<short_id>`（点替换为 `-`，`short_id` 为 `self_id` 前 8 个合法字符，UTF-8 字节长度严格截断 `<= 63`）。
  - 主机标签 `lanremote-<short_id>.local.`，启用 `.enable_addr_auto()`。
  - **TXT 记录字段**：`id`、`name`、`os`、`ver` (`"1"`)、`fp`（完整小写 hex SHA-256）、`auth`（`"pin,pwd"` / `"pin"` / `"pwd"` / `"none"`）、`res`（`"<W>x<H>"`）。
- **浏览 (`LanDiscovery::new`)**：独立线程 `"lanremote-mdns-browse"` 过滤自身 `id`；IP 选择优先级为「非回环非链路本地 IPv4 > 非回环非链路本地 IPv6 > 任意地址」；内存表上限 256 项（淘汰最旧 `last_seen`），经 `broadcast(32)` 广播排序快照；`Drop` 自动注销并关闭守护线程。

### 3.6 `LanRemoteHost` 会话并发拓扑 (`src/host.rs`)

认证通过后执行**单会话抢占**：若存在旧会话，通知其 `exit_tx`（`"已被新的控制端连接接管"`），最多轮询等待 `3 s`（步长 `50 ms`）获取 `session_lock: Arc<tokio::sync::Mutex<()>>`。

每个活跃会话包含 9 个协同单元：

1. **`writer_task`**：消费 `ctrl_out_rx` 写入 `ctrl_send`（优先级 `50`），丢弃超限帧而不中断会话。
2. **`video_sender_loop`**：从 `mpsc::channel(8)` 消费编码包。队列满时触发 `kf_req_tx`（**250 ms 防抖**）；内部 `VecDeque` 上限 `MAX_PENDING_VIDEO_FRAMES = 8`——若新关键帧入队则直接抛弃其前所有陈旧帧；若满且无关键帧则清空队列、关闭当前流并请求新 IDR。仅允许以关键帧开启新 `VideoGop` 单向流（优先级 `10`）。
3. **音频采集回调 (`AudioCapture`)**：在原生音频线程内按 `conn.max_datagram_size()`（回退 `1150` B）调用 `pack_audio_datagram` 直发 `conn.send_datagram`。
4. **`uni_input_task`**：接收 Client 的 `StreamKind::Input (4)` 单向流（5 s 首字节超时），逐帧读取 `InputEvent` 交由 `SessionInputTracker::inject_tracked` 注入。
5. **`dgram_task`**：分发 `0x01` Ping→`0x02` Pong、`0x07` 带序绝对鼠标、`0x03` 绝对鼠标、`0x05` 相对鼠标、`0x06` 手柄快照（转发 `virtual_gamepad().update`）。
6. **`clip_task`**：每 **250 ms** 在 `spawn_blocking` 中调用 `ClipboardSyncState::poll_local`。
7. **`xfer_fwd`**：将文件传输进度转发为 `HostEvent::TransferProgress`。
8. **`ft_task`**：接收 `StreamKind::FileTransfer (3)` 双向流（`Semaphore(8)` 限制并发），接收完成的文件根目录写入系统剪切板。
9. **`ctrl_reader_task`**：解耦读取 `ControlMessage` 送入 `ctrl_in_tx`，确保主 `tokio::select!` 满足 cancel-safety。

**运行期控制协商**：
- `SetResolution`：`Native` 恢复原始显示模式；`Custom`/`Adaptive` 先 `sanitize_resolution`，按需调用 `displays().set_mode`，若物理模式实际尺寸与目标误差 `<= ±4 px` 则直接使用，否则执行不放大的等比适配（`fit_aspect_preserving(..., allow_upscale = false)`）后 `cap.reconfigure` 并回传 `ResolutionApplied`。
- `SelectDisplay`：校验显示器 ID 后更新 `active_display_id` 与 `dgram_display_id`（`AtomicU64`），重新配置采集管线。
- `SetBitrate`（钳制 `500..=100_000` kbps）、`SetFps`（钳制 `15..=240`）、`SetCodec`（热切换）、`RequestKeyFrame`、`SetShowCursor`、`SetAudioEnabled`、`SetPrivacyBlackout`（刷新 `excluded_window_ids()` 并 reconfigure）。

### 3.7 `LanRemoteClient` 并发拓扑与独立解码线程 (`src/client.rs`)

- **握手超时**：QUIC 建连 `8 s`、`AuthHello`/`Challenge`/`Submit` `10 s`、`AuthResult` `70 s`。
- **异步任务与独立解码线程**：
  1. `ctrl_out` 写入任务（`ctrl_send`，优先级 `50`）。
  2. `input_out` 写入任务（`StreamKind::Input`，优先级 `100`；失败回退 `ControlMessage::Input`）。
  3. `xfer_fwd` 进度转发任务。
  4. Ping 探测任务（**200 ms** 间隔，使用 `session_start.elapsed()` 单调时钟）。
  5. Datagram 接收任务（处理 `0x02` Pong 更新 `rtt_ms`/`min_rtt_ms`；处理 `0x04` Audio 并基于 wrapping `u32` 序号去重后推送至 `AudioPlayer`）。
  6. 手柄轮询任务（开启时 **120 Hz / 8 ms** 轮询 `gamepad_reader().poll(0)`，状态变化即发，无变化每 **250 ms** 保活；拔出时发归零快照）。
  7. 剪切板监听任务（**250 ms** `spawn_blocking`）。
  8. **视频接收与独立 OS 解码线程 (`"lanremote-video-dec"`)**：
     - 接收端为每个 `VideoGop` 流派生任务；每次新 GOP 到达即递增 `latest_gop` 并经 `watch::channel` 广播，旧 GOP 任务在 `tokio::select!` 中立即中止（因 `read_video_frame` 非 cancel-safe 故直接 `break` 退出）。
     - 通过 `std::sync::mpsc::sync_channel::<DecodeJob>(16)` 将解包任务送入独立 OS 线程，避免视频硬解阻塞 Tokio I/O 线程处理音频和鼠标包。
     - 解码队列上限 `MAX_PENDING_DEC_FRAMES = 16`：自动丢弃 `job.gop < latest_gop` 的过期帧与最新关键帧前的旧帧；若满且无关键帧，清空并置 `waiting_for_kf = true`，触发 250 ms 防抖的 `RequestKeyFrame`。
     - **编码器热切换**：比对 `decoder_slot` 当前 `VideoCodec` 与 `job.hdr.codec`，不一致时自动重建 `platform.create_decoder`。
     - 更新 `latest_frame`、递增 `frame_seq`、计算 EMA 解码耗时（`0.8 * old + 0.2 * cur`）并调用 `on_frame_wake` 回调精准唤醒 UI 重绘。
  9. 入站文件传输接收任务（强制校验 `ReceiveLimits` 白名单与容量上限）。
  10. 控制流读取任务（更新会话事件，断连后置 `connected = false` 并发送 `ClientEvent::Disconnected`）。
- **输入路由 (`send_input`)**：`MouseMove` → `0x07` 带序 Datagram（失败回退控制流）；`MouseMoveRelative` → `0x05` Datagram；点击、滚轮、按键等离散事件 → `StreamKind::Input`（优先级 `100`）。

### 3.8 双向剪切板同步与安全文件传输 (`src/clipboard_sync.rs`, `src/file_transfer.rs`)

- **剪切板回环抑制 (`ClipboardSyncState`)**：
  - 结合三道防线：`origin_id != self_id`、`change_count` 变化检测、域分离 SHA-256 `content_hash()` 去重。
  - 远端应用时，**写入 OS 剪切板前**先记录 `last_applied_hash`，**写入后**立即同步更新 `last_change_count`。
  - 文本/PNG 内联上限：`MAX_CLIPBOARD_CONTROL_BYTES = MAX_CONTROL_FRAME_BYTES - 4096`（16 MiB − 4 KiB）。
  - 待拉取 `FileOffer` 队列上限 `16`（FIFO）。客户端若 `total_bytes <= clipboard_auto_sync_mb * 1 MiB`（默认 50 MiB）则自动加入 `approved_transfers`（上限 `64`）并发起 `FilePullRequest`；超阈值则发出 `ClientEvent::LargeFileOffer` 等待用户确认。
- **文件与目录传输 (`file_transfer.rs`)**：
  - 分块大小 `CHUNK_SIZE = 256 KiB`；默认上限 `10_000` 个条目、`4 GiB`（Client 侧取 `max(clipboard_auto_sync_mb MiB, 4 GiB)`）；Host 并发接收上限 `Semaphore(8)`。
  - 发送端通过 `WalkDir::new(root).follow_links(false)` 跳过符号链接，逐条目发送 `FileStreamHeader` → 256 KiB 数据块 → `FileStreamFooter { sha256 }` → 等待 `FileStreamAck`。
  - **接收端纵深安全校验**：
    1. `validate_transfer_id`（`1..=64` 位 `[A-Za-z0-9-_]`，拒绝 Windows 保留设备名）。
    2. `limits.allowed_transfer_ids` 白名单消费校验及 `effective_max_bytes` 钳制（`checked_add` 防止整数溢出）。
    3. `sanitize_segments`：反斜杠转正斜杠，拒绝 `..`、`\0`、`:`、控制字符、首尾空格/尾部 `.`、Windows 保留名（`CON/PRN/AUX/NUL/COM1..9/LPT1..9`）及非 `Component::Normal` 段。
    4. 拒绝符号链接暂存目录与符号链接祖先路径（`reject_symlink_ancestors`），在 `spawn_blocking` 中 `canonicalize` 并验证 `canon.starts_with(&canonical_stage_dir)`。
    5. 写入临时文件 `.lanremote.part.<uuid>`（由 RAII `PartFileGuard` 保护，出错/取消自动删盘），流式校验 SHA-256 通过后原子 `fs::rename` 落盘并 disarm 守卫。

---

## 4. 端到端音视频与输入数据平面

```mermaid
flowchart LR
    subgraph HOST["被控端 (Host)"]
        CAP["屏幕采集 (SCK / DXGI / GLX-XShm / MediaProjection)"]
        ENC["硬件编码 (VideoToolbox / MF MFT / NVENC-VAAPI-QSV / MediaCodec)"]
        ACAP["音频采集 (48kHz Stereo, 5ms/10ms)"]
        INJ["输入/手柄注入 (CGEvent / SendInput+ViGEm / XTest+uinput / A11y)"]
    end

    subgraph NET["QUIC + TLS 1.3 (UDP 29480)"]
        GOP["Uni Stream 0x02 VideoGop (prio 10)"]
        ADG["Datagram 0x04 Audio (PCM16 / IMA-ADPCM)"]
        IST["Uni Stream 0x04 Input (prio 100)"]
        MDG["Datagram 0x05/0x07 Mouse & 0x06 Gamepad"]
    end

    subgraph CLIENT["控制端 (Client)"]
        DEC["OS 解码线程 + 硬解 (VT / MF / NVDEC-VAAPI / MediaCodec)"]
        REN["零拷贝渲染 (Metal NV12 / wgpu CpuNv12 / SurfaceView)"]
        APLY["低延迟播放 (AudioQueue / WASAPI / Pulse / AudioTrack)"]
        UIN["输入采集 (raw_input_hook / Trackpad / XInput / GamepadMapper)"]
    end

    CAP -->|"零拷贝表面 / 环形缓冲"| ENC
    ENC -->|"VecDeque(8) 优先保最新 IDR"| GOP
    GOP -->|"watch 抢占旧 GOP"| DEC
    DEC -->|"on_frame_wake"| REN

    ACAP -->|"自适应打包 968B/255B"| ADG
    ADG -->|"wrapping u32 去重"| APLY

    UIN -->|"点击 / 滚轮 / 按键"| IST
    UIN -->|"鼠标移动 / 手柄快照"| MDG
    IST --> INJ
    MDG --> INJ
```

### 各链路延迟控制与背压策略汇总

| 链路 | 缓冲 / 队列深度 | 丢弃 / 背压策略 | 防止的问题 |
| --- | --- | --- | --- |
| Host 视频发送 | `mpsc(8)` + `VecDeque(8)` | 满队时保留最新关键帧或清队请求 IDR（250 ms 防抖） | 弱网/突发下帧堆积导致数秒延迟 |
| QUIC 视频传输 | 每 GOP 独立单向流 | 新 GOP 到达即 `watch` 通知关闭旧 GOP 流 | 丢包重传造成的队头阻塞 |
| Client 视频解码 | `sync_channel(16)` | 丢弃 `gop < latest_gop` 与最新关键帧前旧帧 | 瞬时解码慢导致的画面滞后 |
| 鼠标移动 | 无队列 Datagram (`0x07` / `0x05`) | `(seq.wrapping_sub(prev) as i32) > 0` 丢弃旧包 | 乱序抖动导致光标回跳 |
| 音频播放缓冲 | 环形缓冲（macOS/Linux `2048` 帧，Win `48000` 样本） | 延迟上限截断丢弃最老采样（全桌面端统一 `30 ms`） | 时钟漂移/抖动造成的音频延迟累积 |

---

## 5. 跨平台抽象层与桌面端原生后端 (`lanremote-platform`)

全模块约 26,110 行代码（19 个文件），通过 `build.rs` 调用 `cc` 编译各端原生桥接。工厂函数 `create_default_backend() -> Arc<dyn PlatformBackend>` 按目标系统实例化后端，无原生实现时回退至 `MockPlatformBackend`。

### 5.1 统一 Trait 抽象与核心类型 (`traits.rs`, `codec_fallback.rs`, `mock.rs`)

| Trait | 核心职责 |
| --- | --- |
| `PlatformBackend` | 顶层工厂与能力入口：子模块访问、GPU 枚举、启动采集/解码/音频、隐私模式/热键/NVENC 配置、系统托盘创建 |
| `CapturePipeline` | 统一封装**采集 + 硬编**（避免跨 Rust 边界复制裸像素）：`reconfigure`、`request_keyframe`、`set_show_cursor`、`set_codec`、`stop` |
| `VideoDecoder` | Annex-B / LZ4 帧解码输出 `DecodedFrame` |
| `AudioCapture` / `AudioPlayer` | 48 kHz 立体声 `i16` 交错 PCM 回调采集与音量/静音播放控制 |
| `InputInjector` | 键鼠事件注入与 `release_all()` 复位 |
| `DisplayManager` | 显示器枚举、模式列表、切换、单屏/全量恢复 |
| `PrivacyController` | 启用/禁用隐私黑幕与本地输入锁定、返回需从采集排除的窗口 ID (`excluded_window_ids`) |
| `ClipboardMonitor` | `change_count` 监控、文本/PNG/文件列表读写 |
| `PermissionChecker` | 录屏与辅助功能权限检测及引导打开系统设置 |
| `GamepadReader` / `VirtualGamepad` | Client 端物理手柄读取（4 槽）与 Host 端虚拟 Xbox 360 手柄注入 |
| `SystemTray` | 托盘标签动态更新与主窗口激活 |
| `AutoStartManager` | 以 OS 真实注册项为单一数据源管理开机自启（macOS LaunchAgent / Windows `HKCU\...\Run` / Linux XDG Autostart 与 `systemd --user`） |

- **`FramePixelData` 四种载荷形态**：
  - `CpuRgba(Vec<u8>)`：通用 RGBA 兜底（如 `RgbaLz4`）。
  - `CpuNv12(Arc<CpuNv12Frame>)`：Linux / Windows 硬件与软件 NV12 输出，支持 `wgpu` 直接分平面上传 GPU 做 YUV→RGB。
  - `MacosNv12(MacosNv12Surface)`（仅 macOS）：RAII 持有 `CFRetain` 后的 `IOSurface`-backed `CVPixelBufferRef`，`is_zero_copy() == true`。
  - `AndroidSurface`（仅 Android）：零拷贝直出 `SurfaceView` 的信令占位，`is_zero_copy() == true`。
- **配置与辅助类型**：
  - `GpuPreference`：`PreferIntegrated (0)`、`PreferDiscrete (1)`、`Auto (2)`、`SoftwareOnly (3)`。
  - `NvencPreset`：`UltraLowLatency (0 / P1)`、`Performance (1 / P2)`、`Balanced (2 / P4)`、`Quality (3 / P6)`。
  - `DisconnectHotkey`：跨平台修饰键限制在 `Ctrl`/`Shift`/`Alt` 位掩码（`HOTKEY_MOD_CTRL=1, SHIFT=2, ALT=4`），默认 `Ctrl+Shift+Alt+Escape`；配合 `DisconnectHotkeyGuard` RAII 释放。
  - `PrivacyDisplayMode`：`Hint (0)`（暗幕 + 状态卡片 + 快捷键提示 + 退出按钮）与 `FullBlack (1)`（纯黑最低背光无 UI）。
- **`RgbaLz4` 兜底编解码 (`codec_fallback.rs`)**：`[u32 LE 未压缩长度][LZ4 块]`，每帧独立关键帧，解码严格校验 `width * height * 4 <= 256 MiB` 及声明长度一致性。
- **`MockPlatformBackend` (`mock.rs`)**：提供确定性渐变视频与 440 Hz 正弦波音频，记录全部调用状态供 E2E 断言；**刻意保持 `emergency_exit_cb` 强引用直至 `disable()`**，用于回归测试捕捉通道泄漏死锁。

### 5.2 macOS 原生后端 (`src/macos/mod.rs`, `macos_*.m`)

- **构建与链接**：`-fobjc-arc -ObjC`，对 `ScreenCaptureKit` 采用**弱链接**（`-Wl,-weak_framework,ScreenCaptureKit`），保证二进制可在 macOS `< 12.3` 启动并安全执行 `@available` 检查；链接 `VideoToolbox`/`CoreMedia`/`CoreVideo`/`CoreGraphics`/`ApplicationServices`/`AppKit`/`IOKit`/`Metal`/`IOSurface`/`AudioToolbox`/`GameController`。
- **采集与硬编 (`ScreenCaptureKit` + `VideoToolbox`)**：
  - 串行 GCD 队列 `"com.lanremote.capture"` 直接输出 NV12 `CVPixelBufferRef`（`queueDepth = 3`），零拷贝送入 `VTCompressionSession`。
  - 传入 `excluded_window_ids` 时，`fetch_shareable_content_with_excluded()` 最多重试 **8 次 × 25 ms**（等待 WindowServer 注册新建黑幕窗口）。
  - 编码器：`H.264 High` / `HEVC Main`（HEVC 失败自动回退 H.264），启用 `RealTime`、`AllowFrameReordering = false`、`MaxFrameDelayCount = 0`、`PrioritizeEncodingSpeedOverQuality`，支持通过 `MTLCopyAllDevices()` + `isLowPower` 指定 `RequiredEncoderGPURegistryID`。
- **硬解与 Metal 零拷贝**：
  - 解析 Annex-B 提取 H.264 SPS/PPS（7/8）或 HEVC VPS/SPS/PPS（32/33/34），剔除 AUD/SEI，打包 4B BE AVCC/HVCC 同步解码。
  - 请求 `kCVPixelBufferIOSurfacePropertiesKey` + `kCVPixelBufferMetalCompatibilityKey: @YES`；`lr_metal_create_nv12_textures` 从 `IOSurface` 直接绑定 `MTLPixelFormatR8Unorm`（Y）与 `MTLPixelFormatRG8Unorm`（UV），UMA 用 `Shared`、独显用 `Managed`。CPU 回退路径含整数 BT.709 NV12→RGBA 及 ARM64 NEON `vqtbl1q_u8` BGRA→RGBA。
- **音频**：macOS 13+ 使用独立 2×2 1 FPS `SCStream`（`capturesAudio = YES`, `excludesCurrentProcessAudio = YES`）采集 48 kHz 立体声 5 ms（240 帧）分片；播放使用 `AudioToolbox` `AudioQueueNewOutput`（4×240 缓冲 + 2048 帧环形缓冲，**30 ms 延迟上限**）。
- **输入注入与魔数隔离**：每条 `CGEvent` 注入均写入 `kCGEventSourceUserData = LR_REMOTE_EVENT_TAG (0x4C414E52454D4F54)`；维护拖拽状态、500 ms/6 px 三击计数与 Carbon/ADB 虚拟键码映射。
- **隐私黑幕、热键与安全性**：
  - 亮度：动态加载私有 `DisplayServices.framework`，回退 `IOKit` `IODisplaySetFloatParameter`（`Hint` 最高 40%，`FullBlack` 降至 0%）。
  - 黑幕 `NSWindow`：强制 `[win setReleasedWhenClosed:NO]`（防 ARC 双重释放崩溃）、`NSWindowSharingNone`、`NSScreenSaverWindowLevel`、`ignoresMouseEvents = YES`。若 `CGEventTap` 锁定成功则在拦截回调内做退出按钮命中测试，否则使用独立的 `NSScreenSaverWindowLevel + 1` 按钮窗口并排除采集。
  - 独立 `pthread` 运行 `CFRunLoop` 承载 `CGEventTap`（自动恢复 `kCGEventTapDisabledByTimeout`）；全局断开热键使用 `kCGEventTapOptionListenOnly` 并由 `DISCONNECT_HOTKEY_LIFECYCLE` 代数防止旧守卫误关新热键。
  - **销毁排水安全**：`lr_capture_stop` / `lr_audio_capture_stop` 在释放编码器与 Rust 回调 Box 前，强制在串行队列上执行 `dispatch_sync` 排空在途回调。
- **外设 / 剪切板 / 托盘 / TCC**：`GCController` 读取（Y 轴反转对齐 evdev）；`NSPasteboard`（文件 URL → PNG/TIFF→PNG `<= 12 MiB` → UTF-8 `<= 8 MiB`）；`NSStatusBar` + 运行时 swizzle `applicationShouldHandleReopen:hasVisibleWindows:` 支持 Dock 点击恢复窗口；`CGPreflightScreenCaptureAccess` 与 `AXIsProcessTrusted` 权限检测。

### 5.3 Windows 原生后端 (`src/windows/mod.rs`, `win_*.cpp`)

- **构建**：C++17（`/std:c++17 /EHs-c- /GR- /O2`），链接 18 个系统库（`d3d11`, `dxgi`, `mfplat`, `mf`, `mfuuid`, `wmcodecdspuuid`, `strmiids`, `ole32`, `uuid`, `user32`, `gdi32`, `shell32`, `dxva2`, `avrt`, `setupapi`, `advapi32`, `wbemuuid`, `oleaut32`）；初始化 Per-Monitor V2 DPI 感知。
- **采集与硬编 (`win_video.cpp`)**：
  - 引用计数管理 `MFStartup`/`MFShutdown`。主路径使用 `DXGI` Desktop Duplication (`IDXGIOutput1::DuplicateOutput`) + `D3D11VideoProcessor` GPU 缩放/色彩转换至 **4 槽 `DXGI_FORMAT_NV12` 环形纹理**（防止异步 MFT 覆盖在编帧）；D3D 兼容时直接包装 `MFCreateDXGISurfaceBuffer`。
  - **DXGI 光标合成 (`WinDxgiCursorState`)**：实时读取 `PointerPosition` / `GetFramePointerShape`，支持 `MONOCHROME` / `COLOR` / `MASKED_COLOR` 三种光标格式并按裁剪子矩形合成为独立 `bgra_composited` 纹理（不污染静态 `bgra_copy`）。
  - 自动兜底：DXGI 不可用或桌面静止首帧时回退 GDI `BitBlt(SRCCOPY | CAPTUREBLT)` + `DrawIconEx`，并每 2 s 重试 DXGI / 每 1 s 重试编码器（检测 `GetDeviceRemovedReason`）；若无可用 Media Foundation 编码器，自动回退纯 Rust `RgbaLz4` 软编。
  - MFT 评分排序（`score_mft_candidate`）：按 `GpuPreference` 对 NVIDIA(`0x10DE`) / AMD(`0x1002`) / Intel(`0x8086`) / 软件 MFT 打分；支持异步 MFT 事件泵（`MF_TRANSFORM_ASYNC_UNLOCK`）与 `ICodecAPI` 低延迟调优（`AVLowLatencyMode`、`DefaultBPictureCount = 0`、优先 `PeakConstrainedVBR`（1.5× 峰值上限 `≤150 Mbps`，失败回退 `CBR`）、`GOP = fps * 2`、`AVEncCommonQualityVsSpeed` 映射 `NvencPreset` `0/30/65/95` 及 P1 关闭 H.264 CABAC）。
- **硬解 (`WindowsVideoDecoder`)**：首帧延迟创建以绑定解码线程 COM 上下文；支持 3 路径 NV12 回读（`IMFDXGIBuffer` → staging 纹理 `Map`、`IMF2DBuffer::Lock2D`、线性 `IMFMediaBuffer::Lock`），输出 `FramePixelData::CpuNv12`（与 Linux 相同，经 `wgpu` NV12 着色器渲染；暂不做未在真机多卡验证的 D3D11→DX12 跨 API 共享句柄零拷贝）。
- **音频 (`win_audio.cpp`, WASAPI)**：48 kHz 立体声、`5 ms`（240 帧）分片（PCM16 无损适配 QUIC MTU）、首选 `10 ms` 共享缓冲（失败重激活回退 `20 ms` / 轮询）、MMCSS `"Pro Audio"` 线程优先级；采集支持 `AUDCLNT_STREAMFLAGS_LOOPBACK`，遇 `AUDCLNT_E_DEVICE_INVALIDATED` 自动重连；播放环形缓冲上限 **`30 ms`**（`2880` 样本 / `1440` 立体声帧）。
- **键鼠与手柄 (`win_input_gamepad.cpp`)**：
  - `SendInput` 注入均携带 `dwExtraInfo = LR_WIN_INPUT_EXTRA_MAGIC (0x4C52494E50555431)`；支持虚拟桌面多屏绝对坐标映射 `[0, 65535]`、相对鼠标亚像素余数累积及按住键鼠追踪释放。
  - 客户端动态加载 `xinput1_4` → `xinput1_3` → `xinput9_1_0`；被控端直接通过 `SetupDiGetClassDevsW` + overlapped `DeviceIoControl` 驱动 **`ViGEmBus`** 模拟最多 4 个 Xbox 360 虚拟手柄（取消安全 `CancelIoEx`）。
- **显示 / GPU / 隐私 / 安全 / 剪切板 / 托盘**：
  - `EnumDisplayMonitors` + `ChangeDisplaySettingsExW`（切换前先 `CDS_TEST` 校验模式，避免不支持的非 EDID 模式闪屏；暂不内置 UMDF/内核态虚拟显示驱动 IDD），保存并还原原始 `DEVMODEW`；`CreateDXGIFactory1` 枚举 GPU（过滤软件渲染器，报告 `luid`）。
  - 隐私黑幕（`LANRemotePrivacyCurtain`）与独立退出按钮窗口均调用 `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE = 0x11)`；`WH_KEYBOARD_LL` / `WH_MOUSE_LL` 放行魔数标记事件并锁定本地输入；外接屏 `DDC/CI` + 笔记本内屏 `WMI` (`WmiMonitorBrightnessMethods`) 调光，并在 `FullBlack` 模式下尝试硬件 Gamma Ramp 归零（`SetDeviceGammaRamp`），退出/断连统一恢复；`RegisterHotKey` 全局断开热键。
  - 配置与密钥目录/文件（`config.json`、`vault.key`、`cert.der`、`key.der`）通过 `advapi32` SDDL 设置受保护的所有者专属 ACL（仅 `SYSTEM` 与当前用户 SID 完全控制）。
  - CLI 参数启动时自动 `AttachConsole(ATTACH_PARENT_PROCESS)` 输出日志（双击 GUI 启动不弹出控制台），`--host-only` 监听 `ctrl_c`/`ctrl_break`/`ctrl_close`/`ctrl_logoff`/`ctrl_shutdown` 优雅恢复状态。
  - Win32 剪切板（`CF_HDROP` → `"PNG"` → `CF_DIB` → `CF_UNICODETEXT`，上限 64 MiB）；`Shell_NotifyIconW` 托盘（退出时唤醒隐藏窗口发送 `WM_CLOSE`）。

### 5.4 Linux X11 原生后端 (`src/linux/mod.rs`, `linux_*.c`)

- **构建与 `dlopen` 策略**：硬链接 `X11`/`Xext`/`Xrandr`/`Xfixes`/`avcodec`/`avutil`/`swscale`/`dl`/`pthread`；其余桌面与加速库（`libXtst`, `libpulse`, `libpulse-simple`, `libGL`, `libcuda`, `libXcomposite`, `libXrender`, `libcairo`, `libpangocairo`, `libgtk-3`, `libayatana-appindicator3`）全部运行时 **`dlopen`** 按需加载，避免强绑定特定桌面发行版。启动时扫描桌面进程 `/proc/<pid>/environ` 自动补齐 `DISPLAY`/`XAUTHORITY`/`DBUS_SESSION_BUS_ADDRESS`/`XDG_RUNTIME_DIR`，扫描 `/dev/dri/renderD128..143` sysfs 识别核显与独显。
- **双层采集与编码管线**：
  1. **4K 零拷贝快路径 (`LRZeroCopyCtx`)**：`X11 Pixmap` → `GLX_EXT_texture_from_pixmap` → RGBA8 FBO（着色叠加 `XFixes` 光标）→ `cuGraphicsGLRegisterImage` / `cuMemcpy2D` → `AV_PIX_FMT_CUDA (RGB0)` → `h264_nvenc` / `hevc_nvenc`。全程零 CPU 拷贝，支撑 4K 110–120+ FPS。
  2. **MIT-SHM 双缓冲异步编码回退路径**：双槽 System V `XShmGetImage`（立即 `IPC_RMID` 防崩溃泄漏）与独立 `encode_thread_fn` 重叠执行；原生分辨率下 NVENC 直接封装 `AV_PIX_FMT_BGR0` 免 `sws_scale`，否则缩放转换为 NV12/YUV420P。
- **编解码优选顺序与 NVENC 预设**：
  - `PreferIntegrated` / `Auto`：iGPU `VAAPI` (`low_power=1`) → Intel `QSV` → dGPU `NVENC` → dGPU `VAAPI` → CPU `libx264/265`。
  - `PreferDiscrete`：dGPU `NVENC` → dGPU `VAAPI` → iGPU `VAAPI` → iGPU `QSV` → CPU `libx264/265`。
  - NVENC `P1/P2/P4/P6` 预设（共同启用 `zerolatency=1`, `delay=0`, `forced-idr=1`, `repeat-headers=1`, `rc=vbr`, `no-scenecut=1`, `surfaces=4`；HEVC 关闭 `temporal-aq` 兼容 Pascal）。
  - 解码器优先 `VAAPI` / `CUDA NVDEC`（通过 `cuMemAllocHost` + `cuMemcpy2D` 页锁定内存高速回读 NV12）→ CPU 多切片低延迟软解。
- **音频 / 输入 / 手柄 / 显示**：
  - 采集采用**异步 `libpulse.so.0`**（`pa_threaded_mainloop` 录制 `@DEFAULT_MONITOR@`，停止绝不阻塞），播放采用 `libpulse-simple.so.0`（2048 帧缓冲 + **30 ms 延迟上限**）。
  - 输入通过 `libXtst` 注入（若点击落在隐私退出按钮上，先临时清空 `XFixes` 输入区域并记录 `g_last_remote_click_us` 防止误触发自身退出）；手柄支持 `/dev/input/js0..3` 读取及 `/dev/uinput` 虚拟 Xbox 360 手柄（`0x045e:0x028e`）。
  - 显示切换整合 `XRandR` 与 `nvidia-settings CurrentMetaMode`（支持非 EDID 自定义 `ViewPortIn`/`ViewPortOut`，异常退出后支持自愈恢复）。
- **双模式隐私黑幕与 4-Pass 排除合成**：
  - `Hint` 模式：GNOME D-Bus 调暗背光（最高 40%）+ `override_redirect` Cairo/Pango 黑幕（`_NET_WM_BYPASS_COMPOSITOR = 2` 防闪烁）+ `XFixes` **仅让 196×46 退出按钮响应点击**（不抓取全局键鼠）。采集排除黑幕通过 **4-Pass `XComposite` + `XRender`** 完成：① 壁纸/桌面窗口 → ② 普通应用窗口（排除黑幕 ID）→ ③ GNOME 顶栏/Dock 缓存条带 → ④ 全屏/弹出菜单。
  - `FullBlack` 模式：直接通过 `XRRSetCrtcGamma` 将硬件 Gamma 归零并启动 **250 ms Watchdog 线程**防合成器重置（采集零损耗且物理屏全黑）；Gamma 失败才回退全黑穿透窗口。
- **热键 / 剪切板 / 托盘**：`XGrabKey` 覆盖全部 NumLock/CapsLock 掩码组合；后台 X11 Selection 线程（`XFixesSetSelectionOwnerNotifyMask`，250 ms 超时，拒绝 `INCR`）；GTK3 线程优先 `libayatana-appindicator3`（写入 `0600` 图标至 `$XDG_RUNTIME_DIR`），仅在系统存在 `_NET_SYSTEM_TRAY_S<n>` 宿主时回退 `GtkStatusIcon`。

---

## 6. 桌面端 GUI、零拷贝 GPU 渲染与交互架构 (`lanremote-app`)

### 6.1 启动流程、CLI 模式与构建脚本 (`main.rs`, `build.rs`)

- **`build.rs`**：macOS 向二进制追加 `-Wl,-weak_framework,ScreenCaptureKit`（library link-arg 不向 bin 传递）；Windows 调用 `llvm-rc` / `rc.exe` 嵌入 `assets/icon.ico` 与 `VERSIONINFO` (`0.1.0`)，并在 release 构建启用 `#![windows_subsystem = "windows"]`。
- **CLI 模式分发**：
  - **GUI 模式（默认）**：`PresentMode::AutoNoVsync`、`desired_maximum_frame_latency = Some(1)`、`vsync = false`，初始窗口 `1180×760`（最小 `840×560`）。初始化顺序：`apply_theme` → `load_system_cjk_fonts` → `init_nv12_renderer` → `LanRemoteApp::new`。
  - **`--host-only`**：无界面常驻被控端（PIN 自动批准，支持 `--password`/`--port`/`--auto-privacy`/`--codec`），监听 `SIGINT` / `SIGTERM` 后优雅调用 `host.stop()`。
  - **`--verify-peer <IP:PORT>`**：6 阶段无界面端到端验证探针（连接认证 → 等待视频帧/`--expect-video` → 1280×720 分辨率协商 → 绝对/相对鼠标注入 → 临时文件 SHA-256 传输 → 隐私黑幕开关 + 1.5 s 稳态指标采集）。
  - **`--capture-ui <DIR>`**：隔离演示模式（不读写用户真实 `config.json`、禁用托盘），内嵌 `MockPlatformBackend` 回环会话，自动截取 8 张核心界面状态 PNG。

### 6.2 自定义 `wgpu` NV12→RGB 零拷贝渲染管线 (`nv12_renderer.rs`)

- **管线设计**：无顶点缓冲全屏三角形（`draw(0..3, 0..1)`）；绑定组为 `y_tex (R8Unorm)`、`uv_tex (Rg8Unorm)` 与线性 `ClampToEdge` 采样器。
- **色彩转换与清晰度增强 (`sample_nv12_enhanced`)**：采用 BT.709 视频范围矩阵 + 4:2:0 色度左共位偏移补偿；缩小时自动启用 **4-tap 旋转网格超采样（RGSS）** 防文字锯齿，常规/放大比例启用 **5-tap 轻量对比度自适应锐化（AMD CAS）** 提升代码文本清晰度。`init_nv12_renderer` 自动检测 `target_format.is_srgb()`：sRGB 表面选用 `fs_main_srgb` 入口并执行精确分段 `srgb_to_linear()` 反伽马（防止硬件线性→sRGB 双重变亮泛白），非 sRGB 表面选用 `fs_main`。
- **三条渲染路径**：
  1. **`MacosNv12`（零拷贝 GPU 直通）**：按 `surface.as_ptr()` 去重；通过 `device.as_hal::<wgpu::hal::api::Metal>` 获取裸 `MTLDevice`，调用 `create_metal_nv12_textures` 生成 `IOSurface` 纹理并经 `texture_from_raw` / `create_texture_from_hal` 导入 `wgpu`，缓存 `_surface_keepalive` 防止 GPU 采样期间释放 `CVPixelBuffer`。
  2. **`CpuNv12`（直传 GPU 平面）**：按 `seq` 去重，复用持久 `R8Unorm`/`Rg8Unorm` 纹理（仅分辨率变化时重建），直接以原生 `bytes_per_row` 调用 `queue.write_texture` 上传两平面，免 CPU 重排与转色。
  3. **`CpuRgba`（通用兜底）**：更新复用 `egui::TextureHandle` 绘制。
- **等比适配**：在黑色背景 `CentralPanel` 内计算等比缩放矩形 `image_rect`，同时供渲染回调与鼠标归一化使用。

### 6.3 异步-UI 线程桥接、状态机与系统托盘 (`state.rs`, `views/*`)

- **事件通道**：Tokio 工作线程通过无界/广播通道向 UI 线程推送 Host 事件（经 `Weak<dyn SystemTray>` 转发，避免 Tokio 持有托盘强引用）、Client 事件（附带单调 `session_id` 过滤已取消旧会话事件）、连接结果及 mDNS 列表。
- **重绘节流**：视频帧到达通过 `on_frame_wake` 触发 `request_repaint()`；活跃会话兜底 `500 ms`、首页 `400 ms`，**最小化到托盘 (`hidden_to_tray`) 时完全停止主动重绘**；权限状态仅在 `HomeTab::Host` 下每 3 s 检测一次。
- **关闭按钮拦截 (`decide_close_action`)**：托盘 Quit → `AllowExit`；存在远程会话 → `DisconnectSession`（断开返回首页）；存在系统托盘 → `HideToTray`（Linux Wayland 下额外执行 `Minimized(true)`）；否则直接退出。
- **界面结构**：
  - `views/home.rs`：232 px 固定侧栏（设备 / 本机被控 / 设置 + 迷你状态与 PIN 卡 + 三语与深浅主题切换）；支持一键直连、已保存设备（含已钉扎+记住密码免弹窗秒连）、mDNS 发现、5 张设置卡片与审批弹窗。
  - `views/session.rs`：三态 HUD（`Floating` 固定宽度 `"999 FPS · 999 ms"` 胶囊防抖动、`Docked` 42 px 顶栏、`Collapsed` 折叠药丸）与 `316 px` 更多菜单（被控端/控制端/720P/1080P/1440P/4K/自定义分辨率、切屏、音量、编码器热切换、远端光标、本地输入锁、手柄状态）。
  - `views/clipboard_files.rs`：320 px 右侧抽屉（`rfd::AsyncFileDialog` 选文件、大文件接收确认、并发传输进度列表）。
  - `widgets.rs` / `theme.rs` / `i18n.rs`：27 个纯 `egui::Painter` 矢量图标、动画开关/分段控件、深浅色彩令牌及 `ZH_HANS`/`EN`/`ZH_HANT` 零分配静态文案表。

### 6.4 低延迟输入管线 (`state.rs::raw_input_hook`, `keymap.rs`)

- **布局前抢先输入 (`raw_input_hook`)**：在 `egui` 布局/绘制之前消费 `RawInput::events`，直接发送 `MouseMoveRelative`（FPS 锁定模式）或经 `1e-4` 阈值去重的归一化 `MouseMove`（绝对模式），降低至少一帧 UI 排队延迟。
- **鼠标模式**：支持 `Ctrl/Cmd+Alt+G` 切换 FPS 锁定相对模式、绝对拖拽追踪（`pointer_dragging` 保证拖出画面边界仍能正常释放）及 `remote_cursor_mode` 隐藏本地光标。
- **跨平台键码映射 (`keymap.rs`)**：`normalize_egui_key` 将 Shift 符号键还原为物理主键；`egui_key_to_vk` 在 macOS 输出 Carbon `kVK_*`、在 Windows/Linux 输出 Win32 `VK_*`；将 `egui-winit` 截获的 `Copy`/`Cut`/`Paste` 事件重新合成为 `C`/`X`/`V` 按键事件。
- **防卡键与拖拽上传**：`sess.pressed_keys: BTreeMap<String, u16>` 在失焦、弹窗、打开菜单或控件抢焦点时自动补发 `key-up`；任意位置拖入文件直接调用 `client.send_files` 并展开抽屉。

---

## 7. Android 端 Rust JNI 桥接与 Jetpack Compose 架构 (`lanremote-android` & `android/`)

### 7.1 Rust JNI 桥接层 (`crates/lanremote-android/src/backend.rs`, `jni_api.rs`)

- **产物形态**：`crate-type = ["cdylib", "rlib"]`（`cdylib` 产出 `liblanremote_android.so`，`rlib` 保留宿主机单测能力）。
- **JNI 回调安全机制 (`with_bridge`)**：`JNI_TARGET` 保存 `JavaVM` 与 Kotlin 单例 `NativeBridge` 的 `GlobalRef`；Rust 工作线程调用 Kotlin 前通过 `attach_current_thread_as_daemon()` 附着，并包裹在 `env.with_local_frame(16, ...)` 内杜绝局部引用泄漏，出错时主动 `exception_clear()` 防止原生线程崩溃。
- **单例 `CoreState` 与并发防竞态**：
  - `nativeInit` 仅初始化一次 `android_logger`、`init_crypto()`、`AppConfig`、`TlsIdentity`、`AuthManager` 与 **4 线程 Tokio Runtime** (`"lanremote-rt"`)。
  - 客户端连接通过 `connect_gen: AtomicU64 (SeqCst)` 取消/淘汰过期连接尝试；`ClientEvent::Disconnected` 通过 `Arc::ptr_eq` 确认只清理当前活跃会话，防止旧会话断开误杀新会话。
  - **JSON 边界防御**：`normalize_fingerprint` 明确过滤空字符串与大小写不敏感的字面 `"null"`，防止 `org.json.JSONObject.optString` 将 JSON `null` 转为 `"null"` 引发 TLS 指纹校验失败。
- **契约规模 (`NativeBridge.kt`)**：包含 **18 个** Rust→Kotlin 回调（事件 JSON、音视频包、采集控制、输入注入、隐私黑幕、剪切板等）与 **37 个** Kotlin→Rust `external fun`（配置、发现、Host/Client 生命周期、输入、分辨率/编解码/帧率/码率/隐私控制、文件传输、手柄与 500 ms 遥测拉取）。

### 7.2 16 KB ELF 页大小对齐与 Android 15–17 适配

- `android/build-rust.sh`：自动选取 NDK `28.2.13676358`（或最高版本），注入 **`-C link-arg=-Wl,-z,max-page-size=16384`** 编译 `aarch64-linux-android`，并通过 `llvm-readelf -l` 校验全部 ELF `LOAD` 段对齐为 `0x4000`（16 KB）。
- `android/app/build.gradle.kts`：`compileSdk = 37` / `minSdk = 31` / `targetSdk = 36`、`abiFilters += "arm64-v8a"`、Release 开启 R8 代码与资源压缩（`isMinifyEnabled = true`, `isShrinkResources = true`）、**`packaging.jniLibs.useLegacyPackaging = false`**（确保 APK 内 `.so` 不压缩且按 16 KB 边界映射），`proguard-rules.pro` 保留 `NativeBridge` 并在 `nativeInit` 启动校验全部 18 个回调签名。

### 7.3 Android 被控端管线 (`ScreenCaptureService.kt`, `RemoteControlAccessibilityService.kt`)

- **Android 15+ 前台服务合规采集 (`ScreenCaptureService`)**：
  - 严格先调用 `startForeground(..., FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)` 再执行 `getMediaProjection`，捕获 `SecurityException` 上报 `host_error` 并实现 `onTimeout()` 清理。
  - **零拷贝编码**：`VirtualDisplay (AUTO_MIRROR)` → `MediaCodec.createInputSurface()`（`COLOR_FormatSurface`、`VBR`、`KEY_LOW_LATENCY = 1`、`KEY_PREPEND_HEADER_TO_SYNC_FRAMES = 1`）；分辨率切换/编解码器热切换时复用现有 `VirtualDisplay`（`resize` + 替换 `surface`），HEVC 失败自动回退 H.264。
  - 独立 `"lanremote-enc"` 线程（`MAX_PRIORITY`）缓存 `CODEC_CONFIG` (CSD) 并在关键帧缺失 SPS（H.264 NAL 7 / HEVC NAL 33）时前置拼接后回调 Rust。
  - **可选音频采集**：基于 `AudioPlaybackCaptureConfiguration` 录制 48 kHz 立体声 5 ms（480 `short`）分片。
- **非 Root 控屏与隐私黑幕 (`RemoteControlAccessibilityService`)**：
  - 将归一化坐标映射至 `currentWindowMetrics.bounds`，以 `dispatchGesture` 实现点击/长按/拖拽/滚轮，右键/返回触发 `GLOBAL_ACTION_BACK`、中键触发 `GLOBAL_ACTION_HOME`，文本通过 `FOCUS_INPUT` 节点的 `ACTION_SET_TEXT` / `ACTION_IME_ENTER` 注入；挂载不可点击的 `TYPE_ACCESSIBILITY_OVERLAY` 青色圆点远端光标。
  - 隐私黑幕同样通过 `TYPE_ACCESSIBILITY_OVERLAY` 实现（`screenBrightness = 0.08f`）；锁定本地输入时拦截触摸并提供红色「退出被控」按钮与 **600 ms 三击紧急退出**。

### 7.4 Android 控制端管线与 Compose UI

- **`HardwareVideoDecoder.kt`**：`ReentrantLock` 同步、`MediaCodec` 零拷贝直出 `SurfaceView`（`releaseOutputBuffer(idx, true)`）。自动提取 H.264 SPS/PPS 或 HEVC VPS/SPS/PPS，支持在 `Surface` 尚未就绪时暂存最新关键帧并于 `attachSurface` 时立即灌入；编码器/分辨率变化自动重建，低延迟参数失败自动回退标准 `MediaFormat`。
- **`LowLatencyAudioPlayer.kt`**：48 kHz 立体声 `AudioTrack`（`PERFORMANCE_MODE_LOW_LATENCY`、`WRITE_NON_BLOCKING`），遇 `ERROR_DEAD_OBJECT` 自动释放重建。
- **外设与网络辅助**：`GamepadInputMapper`（15 键 + 双扳机 + 0.08 死区双摇杆 + 十字键帽）、`ClipboardBridge`（`lastWrittenText` 防回环）、`MulticastLockHelper`（持有 Wi-Fi `MulticastLock` 接收 mDNS）。
- **UI 与文件安全 (`MainActivity.kt`, `AppViewModel.kt`, `ui/*`)**：
  - `MainActivity` 转发硬件键鼠/手柄事件；文件选择（`OpenMultipleDocuments`）在 `Dispatchers.IO` 净化文件名并验证 `canonicalPath` 后暂存至 `cacheDir/outgoing/<uuid>/`，自动清理 1 小时前残留。
  - `AppViewModel` 以 `StateFlow<AppUiState>` 驱动，活跃会话每 **500 ms** 轮询 `nativeGetTelemetryJson`，全局使用 `optNonNullString()` 规避 `"null"` 陷阱。
  - `HomeScreen` 按 `600.dp` 宽度自适应单/双栏；`SessionScreen` 提供统一 `awaitEachGesture` **触控板模式**（默认：相对位移 + 单指点/双指右击/双指滚轮）与**直触/实体鼠标模式**切换。

---

## 8. 异常恢复、内存与并发安全不变量

### 8.1 会话生命周期与清理状态机

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> PreAuth: 收到 QUIC 连接 (Semaphore 16)
    PreAuth --> Idle: 超时 (10s) / 认证失败 / 限流
    PreAuth --> Active: 认证成功并获取 session_lock
    Active --> Active: 动态调分辨率 / 切屏 / 热切编码 / 隐私切换
    Active --> Preempted: 新控制端连入 (exit_tx)
    Active --> Disconnecting: Goodbye / 网络断开 / 热键 / 进程信号
    Preempted --> Cleanup
    Disconnecting --> Cleanup
    Cleanup --> Idle: SessionCleanupGuard::drop 恢复全部硬件与输入状态
```

### 8.2 RAII 与平台恢复清单

`SessionCleanupGuard::drop`（幂等且受 `disconnect_notified` 保护）与信号处理器（`SIGINT`/`SIGTERM`）确保按序执行：

1. 关闭 QUIC 连接、停止音视频采集，中止全部受管异步任务（包括 `writer_task`，防关闭等待挂死）。
2. 通过 `SessionInputTracker::release_all_held`（追踪最多 128 个按住按键与全部鼠标键）+ `platform.input().release_all()` 释放卡住的键鼠。
3. 调用 `virtual_gamepad().release_all()` 复位虚拟手柄（Xbox 360 归零/卸载）。
4. 关闭隐私模式：恢复物理屏亮度（`DisplayServices`/`IOKit`/`DDC/CI`/`GNOME D-Bus`）、恢复硬件 CRTC Gamma（Linux `FullBlack` Watchdog 停止）、移除黑幕窗口、卸载 `CGEventTap` / `WH_*_LL` 输入锁定钩子。
5. 调用 `displays().restore_all_modes()` 还原被控端原始分辨率与刷新率，并清除 `active_session`（仅当 `exit_tx.same_channel` 匹配当前会话，防止误清接管后的新会话）。

### 8.3 已固化的核心工程不变量

| 领域 | 不变量 / 约束 | 防止的严重缺陷 |
| --- | --- | --- |
| **WGSL 着色器** | 严禁在 `@fragment` 等入口函数内调用另一入口函数，公共逻辑抽离为普通 helper（`sample_nv12_rgb`） | macOS 启动即触发 `wgpu error: entry point cannot be called` 崩溃 |
| **macOS 签名与 TCC** | 必须通过 `scripts/install_macos.sh` 使用稳定证书重签安装，且**禁止**启用 `--options runtime`（因 `dlopen` 私有 `DisplayServices.framework`） | 直接覆盖二进制导致 `CDHash` 失效、TCC 权限反复弹窗 |
| **macOS ARC 与队列排水** | ARC 托管的 `NSWindow` 关闭前必须 `setReleasedWhenClosed:NO`；销毁编码器/回调前必须 `dispatch_sync` 排空 `SCStream` 串行队列 | 断连重连触发 `EXC_BAD_ACCESS` 双重释放 / use-after-free |
| **通道弱引用** | 长生命周期回调（`on_emergency_exit`、`ActiveSessionControl`、Tokio 托盘转发）必须持有 `WeakUnboundedSender` / `Weak<dyn SystemTray>` | 强引用导致 `writer_task.await` 永久死锁、状态无法恢复 |
| **Android JSON 边界** | Kotlin 使用 `optNonNullString()`，Rust `normalize_fingerprint` 拒绝字面 `"null"` | 重连快速连接生成的设备时误报 `TLS fingerprint mismatch: expected null` |
| **Linux QUIC 调优** | 关闭 UDP GSO（`enable_segmentation_offload(false)`）且将 `max_ack_delay` 压至 `1 ms` | 首帧 IDR 触发 `sendmsg EIO` 突发丢包与 25 ms 延迟尾峰 |

---

## 9. 测试体系、质量门禁与构建打包架构

### 9.1 四层验证金字塔

1. **单元与组件测试 (`cargo test --workspace`)**：覆盖协议编解码、IMA-ADPCM 无状态往返、TLS 前缀校验、`vault.key` v1/v2 加解密、文件路径安全净化、Windows 剪切板 DIB/PNG 编解码、`RgbaLz4` 边界校验与 `MockPlatformBackend` 行为。
2. **回环端到端集成测试 (`crates/lanremote-core/tests/e2e_session.rs`)**：
   - `full_loopback_session_covers_all_five_requirements`：覆盖视频、分辨率协商、键鼠、剪切板、SHA-256 文件传输、隐私黑幕完整链路。
   - `wrong_pin_returns_clear_auth_error_not_connection_lost`：确保认证错误不被断连提示吞没。
   - `disconnect_restores_host_state_completely`：验证断连后显示模式、亮度、黑幕、紧急回调引用计数全部归零恢复。
3. **自动化探针与视觉回归**：
   - `lanremote --verify-peer <IP:PORT> --password <PWD> --expect-video`：跨机无界面 6 阶段端到端回归。
   - `lanremote --capture-ui <DIR>`：隔离环境生成 8 张全状态 UI 截图，用于视觉与布局回归检查。
4. **跨平台合格性测试规范 (`docs/qa/tri-platform-qualification-test-cases.md`)**：共 **59 条**用例（模块 A–K），核心量化准出指标：

| 指标 | 合格阈值 |
| --- | --- |
| Android 冷启动耗时 | `< 1000 ms`（`am start -W`） |
| 同网段局域网 RTT | 平均 `≤ 12 ms`，最小 `≤ 5 ms` |
| 1080p 硬件解码耗时（macOS） | 平均 `≤ 2.0 ms`，最小 `≤ 1.0 ms` |
| 1080p 高帧率模式 | 实测 `≥ 110 FPS`（请求 120 FPS） |
| 4K 编码帧率（Linux 零拷贝 → NVENC） | H.264 / H.265 均 `≥ 58 FPS` |
| QUIC 握手超时 / PIN 审批超时 | `8 s` / `60 s` |
| 隐私与分辨率异常恢复率 | `100%` |
| Android ELF `LOAD` 段对齐 | 全部 `Align = 0x4000`（16 KB） |
| 30 分钟长稳资源泄漏 | 内存增长 `< 10%`，FD 增长 `< 10` |

### 9.2 四端构建与分发管线

| 平台 | 构建脚本 / 命令 | 关键产物 | 关键打包特性 |
| --- | --- | --- | --- |
| **macOS** | `cargo build --release -p lanremote-app` + `./scripts/install_macos.sh` | `/Applications/LANRemote.app`、`~/.local/bin/lanremote` | 生成 `AppIcon.icns`、自动证书签名、无 Hardened Runtime、按需重置 TCC |
| **Windows (本机)** | `cargo build --release -p lanremote-app`（+ `makensis scripts\lanremote.nsi`） | `target\release\lanremote.exe`、`dist\LANRemote-0.1.0-x64-setup.exe` | 嵌入图标与 `VERSIONINFO`、无控制台窗口、自动配置入站 `UDP 29480` 防火墙规则 |
| **Windows (交叉)** | `./scripts/build_windows_installer.sh` | `dist/LANRemote-0.1.0-x64-setup.exe`、`dist/LANRemote-0.1.0-x64-portable.zip` | `cargo-xwin` + `llvm-rc` + `makensis` + `zip` + SHA-256 摘要输出 |
| **Linux (X11)** | `cargo build --release -p lanremote-app` + `./scripts/install_linux.sh` | `~/.local/bin/lanremote`、`.desktop` 启动器与 512px 图标 | 核心库静态链接 + 桌面/加速库运行时 `dlopen`，广泛兼容 Ubuntu 24.04 等发行版 |
| **Android 15–17** | `./android/build-rust.sh` + `gradle -p android assembleDebug` | `liblanremote_android.so`、`app-debug.apk` | NDK 28+ `-Wl,-z,max-page-size=16384` + `llvm-readelf` 校验 + `useLegacyPackaging = false` |
