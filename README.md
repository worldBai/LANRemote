# LANRemote

一款面向局域网的低延迟跨平台远程控制与屏幕串流软件。支持 **macOS、Windows、Linux 和 Android** 四端自由互联，每台设备都可以作为控制端或被控端。所有画面、声音与文件均在局域网内点对点直连传输，不经过第三方服务器中转，兼具接近本地操作的流畅度与可靠的数据隐私。

## 软件功能

### 四端自由互联

无论是在办公室用笔记本控制工位主机、用平板躺着操控电脑、还是远程协助排查手机界面，都能在同一套工具里无缝完成：

| 平台 | 系统要求 | 支持角色 | 体验亮点 |
| --- | --- | --- | --- |
| **macOS** | macOS 12.3+ | 控制端 / 被控端 | 原生硬件加速、声音同步、隐私黑屏防窥与系统托盘常驻 |
| **Windows** | Windows 10/11 (64 位) | 控制端 / 被控端 | 硬件加速（含光标合成与软编兜底）、低延迟声音同步、笔记本/外接屏防窥调光、手柄透传、配置权限保护与安装自动放行防火墙 |
| **Linux** | Ubuntu 24.04 等 X11 桌面 | 控制端 / 被控端 | 优先调用核显/独显硬件加速，支持高帧率与 4K 超清串流、适合开发机常驻 |
| **Android** | Android 12–17 | 控制端 / 被控端 | 手机/平板自适应界面，触控板与直触双操作模式、悬浮组合键工具条，免 Root 远程控屏 |

### 流畅跟手，高清低延迟

- **局域网直连低延迟**：画面、声音与操作指令走独立通道，避免传大文件或网络轻微抖动时出现操作卡顿、鼠标漂移。
- **高画质与高帧率**：最高支持 **4K 超清画质**与 **120 FPS** 流畅帧率；支持根据网络和设备性能自由调节帧率与码率。
- **硬件加速与随时切换**：充分调用各平台硬件加速能力降低 CPU 占用和耗电；会话中可随时在 **H.264 / H.265** 之间无感切换，设备不支持时自动回退保障画面可用。
- **动态码率自适应与断线无感重连**：默认启用 **ABR 动态码率调节**，遇到 Wi-Fi 波动自动平滑降码率防卡顿，链路恢复后自动回升；无人值守会话遇到网络瞬断支持指数退避**静默自动重连**并恢复原会话状态。

### 多屏、分辨率与外设全适配

- **多显示器一键切换**：被控端接有多块屏幕时，可在工具栏中随时切换正在观看和操作的显示器。
- **灵活分辨率与防拉伸**：支持一键切换为「被控端原分辨率」「控制端适配分辨率」、常用预设（720P / 1080P / 1440P / 4K）以及自定义分辨率；可选同步调整被控端屏幕分辨率，跨比例显示时自动等比适配，画面不变形、不拉伸。
- **实时声音同步**：被控端系统声音实时传回控制端，支持一键静音与独立音量调节。
- **键鼠与游戏手柄**：除了日常办公鼠标模式，还提供 **FPS 锁鼠模式**（支持灵敏度调节）与远端光标显示模式；支持跨平台游戏手柄透传，局域网内也能畅玩电脑游戏。

### 免配置发现，安全可控

- **自动发现、一键重连与局域网唤醒（WoL）**：打开软件即可自动发现同一局域网内的在线设备并同步硬件 MAC；支持通过 IP 地址与端口手动直连，常用设备自动保存，支持对休眠/关机主机一键发送 **Wake-on-LAN** 远程唤醒。
- **双模式安全验证**：
  - **临时协助**：使用 6 位动态配对码发起连接，需被控端本机弹窗确认后才允许接入，防止误连或偷连。
  - **无人值守**：可设置固定访问密码随时直连，并支持在控制端加密记住密码。
- **全程加密与防冒充**：所有连接均在局域网内端到端加密，并校验设备身份，防止流量被窃听或设备被冒名顶替。

### 跨设备剪切板与高速文件互传

- **共享剪切板**：在两台设备之间直接复制、粘贴文字与图片；可自定义自动同步体积上限（默认 50 MB），遇到大文件时弹窗确认后再接收，避免意外占用空间或带宽。
- **拖拽传文件与文件夹**：支持将单个文件、多个文件乃至整个嵌套文件夹直接拖入远程窗口高速发送，传输过程实时显示进度并自动校验文件完整性。

### 隐私防窥与断连自动复原

- **隐私黑幕与防误触**：在公共场合远程操作办公电脑时，可一键开启隐私黑幕并降低被控端物理屏幕亮度、锁定本地键鼠防止旁人窥屏或误操作；支持配置为「有连接时自动开启」。
- **随时紧急退出**：被控端本地始终保留紧急退出入口（快捷键或屏幕退出按钮），可随时一键收回控制权并恢复桌面。
- **断连自动复原**：无论是正常断开、网络中断还是程序异常退出，被控端都会自动恢复原始分辨率、屏幕亮度、隐私黑幕与所有按键状态，不留残余影响。

### 顺手好用的日常体验

- **多语言与深浅主题**：内置简体中文、繁體中文与 English 三种界面语言，支持深色 / 浅色外观自由切换。
- **沉浸式操作界面**：桌面端支持系统托盘后台常驻（关闭窗口自动最小化到托盘）、全屏模式以及可折叠、可停靠的悬浮工具栏，尽量把屏幕空间留给远程画面。
- **无界面后台与开机自启**：桌面端设置页支持一键开启**开机自动启动（后台静默驻留托盘）**；同时支持在开发机或服务器场景下以纯后台无界面方式（或 Linux `systemd --user` 服务）运行被控端。

---

## 编译与安装

### 通用前提

- 安装 Rust 工具链（`edition = 2021`，推荐通过 `rustup` 安装最新稳定版）。
- 可先运行工作区测试验证基础编译环境：

```bash
cargo test --workspace
```

### macOS

**环境要求**：

- macOS 12.3+
- Xcode Command Line Tools（`xcode-select --install`）

**编译与安装步骤**：

```bash
# 1. 编译 Release 版本
cargo build --release -p lanremote-app

# 2. 打包签名并安装到 /Applications/LANRemote.app（同时软链 CLI 到 ~/.local/bin/lanremote）
./scripts/install_macos.sh
```

**签名与权限说明**：

- 安装脚本会自动查找本机的 `Developer ID Application` 或 `Apple Development` 证书进行签名（可通过环境变量 `CODESIGN_IDENTITY` 指定证书），未找到证书时回退为 ad-hoc 签名。
- macOS TCC 权限（屏幕录制 / 辅助功能）绑定应用签名；更新版本时**请务必通过 `./scripts/install_macos.sh` 重新安装**，不要直接覆盖 `.app` 内的二进制文件。
- 若从异常签名或 ad-hoc 签名切换后仍提示权限失效，可执行以下命令重置后重新授权：

```bash
./scripts/install_macos.sh --reset-tcc
```

### Windows (x64)

#### 方式 A：在 Windows 本机编译

**环境要求**：

- Windows 10/11 x64
- Visual Studio Build Tools（勾选 MSVC C++17 与 Windows SDK）
- Rust `x86_64-pc-windows-msvc` 工具链

**编译步骤**：

```powershell
# 编译 Release 版本（产物：target\release\lanremote.exe，构建脚本自动嵌入图标与版本信息）
cargo build --release -p lanremote-app
```

如需使用 NSIS 生成安装包（安装时会自动添加入站 UDP `29480` 防火墙规则）：

```powershell
cargo build --release -p lanremote-app --target x86_64-pc-windows-msvc
makensis scripts\lanremote.nsi
# 产物：dist\LANRemote-0.2.1-x64-setup.exe
```

> **提示**：Windows 作为被控端使用虚拟手柄透传功能时，需另行安装 `ViGEmBus` 驱动。

#### 方式 B：在 macOS / Linux 交叉编译 Windows 安装包与便携版

**环境要求**：

- Rust target：`rustup target add x86_64-pc-windows-msvc`
- `cargo-xwin`
- LLVM（包含 `llvm-rc`，用于嵌入图标与版本资源）
- NSIS（`makensis`）与 `zip`

**打包步骤**：

```bash
./scripts/build_windows_installer.sh
```

执行完成后会在 `dist/` 目录生成以下产物并输出 SHA-256 校验值：

- `dist/LANRemote-0.2.1-x64-setup.exe`（NSIS 安装包）
- `dist/LANRemote-0.2.1-x64-portable.zip`（便携版压缩包）

### Linux (X11)

**环境要求**：

- Ubuntu 24.04 或兼容的 X11 发行版
- 编译依赖：`build-essential`、`pkg-config` 及 X11 / FFmpeg 开发库
- 推荐运行时库：`libpulse0`、`libxtst6`、`libgtk-3-0`、`libayatana-appindicator3-1`（用于音频、键鼠注入与系统托盘）

```bash
# Ubuntu / Debian 依赖安装示例
sudo apt update && sudo apt install -y \
  build-essential pkg-config \
  libx11-dev libxext-dev libxrandr-dev libxfixes-dev \
  libavcodec-dev libavutil-dev libswscale-dev \
  libpulse0 libxtst6 libgtk-3-0 libayatana-appindicator3-1
```

**编译与安装步骤**：

```bash
# 1. 编译 Release 版本
cargo build --release -p lanremote-app

# 2. 安装到 ~/.local/bin/lanremote 并注册图标与桌面启动器 (.desktop)
./scripts/install_linux.sh
```

### Android 12–17 (API 31–37)

**环境要求**：

- JDK 17+
- Android SDK（`compileSdk 37` / `minSdk 31` / `targetSdk 36`）
- Android NDK 28+（`android/build-rust.sh` 优先使用 `28.2.13676358`，未安装时自动选用最高版本）
- Gradle 与 Rust target `aarch64-linux-android`
- 请确保已设置 `ANDROID_SDK_ROOT`（或 `ANDROID_HOME`），并确认 `android/local.properties` 中的 `sdk.dir` 指向正确路径

**编译与安装步骤**：

```bash
# 1. 添加 Android 交叉编译目标
rustup target add aarch64-linux-android

# 2. 编译并校验 16 KB ELF 页对齐的 native 库
#    输出：android/app/src/main/jniLibs/arm64-v8a/liblanremote_android.so
./android/build-rust.sh

# 3. 编译 APK（二选一）
gradle -p android assembleDebug
# gradle -p android assembleRelease

# 4. 安装到设备或模拟器（模拟器直连宿主机默认地址为 10.0.2.2:29480）
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
```

> **提示**：Android 作为被控端时，需在系统设置中开启「无障碍服务」以允许远程输入注入，并在发起屏幕共享时授予录屏权限。

---

## 常用 CLI 参数

桌面端二进制 `lanremote` 支持以下命令行参数：

| 参数 | 说明 |
| --- | --- |
| `--host-only` | 以无界面被控端模式运行（适合后台常驻或无人值守） |
| `--minimized` | 启动 GUI 但默认隐藏主窗口直接驻留系统托盘（适合开机自启） |
| `--install-systemd-user` | （Linux）生成并启用 `~/.config/systemd/user/lanremote-host.service` 无头常驻服务 |
| `--uninstall-systemd-user` | （Linux）停用并移除 `lanremote-host.service` 用户服务 |
| `--port <PORT>` | 自定义监听 UDP 端口（默认 `29480`） |
| `--password <PWD>` | 临时设置无人值守访问密码（`--host-only` 下会持久化保存哈希） |
| `--auto-privacy` | 有控制端连入时自动开启隐私熄屏 |
| `--codec <h264\|h265>` | 指定视频编码器（支持 `h264` / `h265` / `hevc`） |
| `--verify-peer <IP:PORT>` | 无界面端到端验证指定远端主机 |
| `--expect-video` | 在 `--verify-peer` 模式下强制要求收到解码后的真实视频帧 |
| `--capture-ui <DIR>` | 导出隔离演示 UI 截图到指定目录后退出（不修改真实配置） |

常用示例：

```bash
lanremote --host-only --port 29480 --auto-privacy
lanremote --codec h265
lanremote --verify-peer 192.168.1.100:29480 --password <PWD> --expect-video
lanremote --capture-ui ./ui-audit
```

---

## 目录结构

```text
├── assets/                   # 统一品牌图标资源 (icon.png / icon.ico)
├── crates/
│   ├── lanremote-protocol/   # 协议消息、音视频/手柄/输入分帧与校验
│   ├── lanremote-platform/   # 平台抽象与 macOS / Windows / Linux / Mock 原生桥接
│   ├── lanremote-core/       # QUIC 传输、TLS 指纹、mDNS、认证、剪切板、文件传输、Host/Client 引擎
│   ├── lanremote-app/        # 桌面端 GUI (eframe/egui wgpu) 与 CLI
│   └── lanremote-android/    # Android JNI 桥接库 (liblanremote_android.so)
├── android/                  # Android 15–17 Kotlin + Jetpack Compose 工程与 build-rust.sh
├── scripts/
│   ├── install_macos.sh      # macOS 打包、签名、TCC 检查与本地安装脚本
│   ├── install_linux.sh      # Linux 本地安装脚本 (.desktop / 图标 / 二进制)
│   ├── build_windows_installer.sh  # 跨平台交叉编译 Windows 安装包与便携版脚本
│   └── lanremote.nsi         # Windows NSIS 安装包定义文件
└── docs/
    ├── ARCHITECTURE.md       # 架构设计说明
    └── qa/                   # 三端合格性测试用例规范
```

## 文档

- [技术架构文档](docs/ARCHITECTURE.md)（底层传输协议、零拷贝编解码/渲染管线、安全认证与状态恢复细节）
- [三端合格性测试用例规范](docs/qa/tri-platform-qualification-test-cases.md)

## 开源协议

本项目采用双开源协议，你可以任选其一使用：

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

除非你明确声明，否则任何有意提交以包含在本项目中的贡献（如 Apache-2.0 协议所定义），均默认按上述双协议许可，无额外条款。
