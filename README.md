# LANRemote

基于 Rust + 原生平台桥接（macOS / Linux X11 / Android 15–17）的低延迟跨平台局域网远程控制与串流软件。

## 核心特性

- **低延迟传输**：`quinn` QUIC + TLS 1.3（SHA-256 指纹固定），独立高优先级输入流（`StreamKind::Input`）、带序号鼠标移动数据报、5 ms 立体声音频数据报（PCM16 无损 / IMA-ADPCM 自动回退）与手柄状态数据报。
- **硬件编解码与零拷贝渲染**：
  - **H.264 / H.265 实时切换**：支持运行期热切换与自动回退。
  - **macOS**：`ScreenCaptureKit` + `VideoToolbox` 编解码，NV12 `IOSurface` 零拷贝直出 Metal / `wgpu`。
  - **Linux (X11)**：核显优先 `VAAPI` / `QSV` → 独显 `NVENC`（含 4K GLX/CUDA 零拷贝管线与 `XShmGetImage` 自动回退），支持 1080p@120 FPS 与 4K@60+ FPS。
  - **Android 15–17 (API 35–37)**：`MediaProjection` + `MediaCodec` 零拷贝硬编解码直出 `SurfaceView`，16 KB ELF 页对齐（`0x4000`），支持无障碍服务非 Root 远程控制与隐私黑幕。
- **真实渲染分辨率切换与防拉伸**：支持被控端分辨率、控制端分辨率、预设分辨率（720P / 1080P / 1440P / 4K）与自定义分辨率；支持跨比例等比适配防止画面拉伸。
- **自动发现与认证**：mDNS 局域网自动发现 + IP/端口直连；支持 6 位动态配对码审批、Argon2id 无人值守密码与本地加密记住密码（`vault.key`）。
- **共享剪切板与文件传输**：双向文本/图片剪切板同步，支持嵌套目录/文件分块传输与 SHA-256 校验，超阈值自动弹窗确认。
- **隐私保护与断连完整恢复**：支持物理屏熄灭/黑幕与本地输入锁定（macOS 支持 `Ctrl+Option+Command+Esc` 紧急退出）；断连/异常/崩溃时自动恢复显示模式、亮度、虚拟手柄、按住的键鼠与瞬态悬浮状态。
- **多语言与统一设计**：支持简体中文 / English / 繁體中文与深浅主题；三端统一品牌图标与自适应布局（含桌面端全屏模式与固定宽度悬浮栏）。

## 目录结构

```text
├── assets/                   # 统一品牌图标源 (assets/icon.png)
├── crates/
│   ├── lanremote-protocol/   # 协议消息、视频/音频/手柄/输入分帧与校验
│   ├── lanremote-platform/   # 平台抽象与 macOS / Linux / Windows / Mock 实现
│   ├── lanremote-core/       # QUIC 传输、TLS 指纹、mDNS、认证、剪切板、文件传输、Host/Client 引擎
│   ├── lanremote-app/        # 桌面端 GUI (eframe/egui wgpu) 与 CLI
│   └── lanremote-android/    # Android JNI 桥接库 (liblanremote_android.so)
├── android/                  # Android 15–17 Kotlin + Jetpack Compose 工程
├── scripts/                  # macOS / Linux 本地安装脚本
└── docs/
    ├── ARCHITECTURE.md       # 架构设计说明
    └── qa/                   # 三端合格性测试用例规范 (59 条)
```

## 构建与安装

### 环境要求

- **通用**：Rust 工具链（`edition = 2021`）
- **macOS**：macOS 12.3+，Xcode Command Line Tools
- **Linux**：Ubuntu 24.04 / X11 开发库（`libx11`, `libxrandr`, `libxfixes`, `libxext`, `libavcodec`, `libswscale`, `libpulse` 等）
- **Android**：JDK 17+，Android SDK（`compileSdk 37` / `minSdk 35`），NDK 28+，Rust target `aarch64-linux-android`

### 桌面端（macOS / Linux）

```bash
# 运行工作区单元测试与回环端到端测试
cargo test --workspace

# 编译 Release 版本
cargo build --release -p lanremote-app

# 安装到本机
./scripts/install_macos.sh   # macOS -> /Applications/LANRemote.app
./scripts/install_linux.sh   # Linux -> ~/.local/bin/lanremote + .desktop
```

常用 CLI 参数：

```bash
lanremote --host-only --port 29480            # 无界面被控端模式
lanremote --codec h265                        # 默认使用 H.265 编码
lanremote --verify-peer <IP>:29480 --password <PWD> --expect-video
lanremote --capture-ui ./ui-audit             # 导出隔离演示截图（不修改真实配置）
```

### Android 15–17

```bash
# 1. 添加交叉编译目标并构建 16 KB 页对齐的 liblanremote_android.so
rustup target add aarch64-linux-android
./android/build-rust.sh

# 2. 编译 Debug APK
gradle -p android assembleDebug

# 3. 安装到设备或模拟器（模拟器直连宿主机默认地址为 10.0.2.2:29480）
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
```

## 文档

- [架构设计](docs/ARCHITECTURE.md)
- [三端合格性测试用例规范](docs/qa/tri-platform-qualification-test-cases.md)

## 开源协议

本项目采用双开源协议，你可以任选其一使用：

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

除非你明确声明，否则任何有意提交以包含在本项目中的贡献（如 Apache-2.0 协议所定义），均默认按上述双协议许可，无额外条款。
