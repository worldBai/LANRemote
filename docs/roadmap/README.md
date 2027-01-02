# LANRemote 五版本升级路线图总览（`v0.2.0` – `v1.0.0`）

- **基线版本**：`0.1.0`（`PROTOCOL_VERSION = 1`，ALPN `lanremote/1`，默认端口 `UDP 29480`）
- **覆盖周期**：未来 5 个核心里程碑版本（`v0.2.0` → `v0.3.0` → `v0.4.0` → `v0.5.0` → `v1.0.0`）
- **关联架构基线**：[../ARCHITECTURE.md](../ARCHITECTURE.md)
- **关联质量门禁**：[../qa/tri-platform-qualification-test-cases.md](../qa/tri-platform-qualification-test-cases.md)

---

## 1. 文档索引

| 版本 | 文档链接 | 核心定位 | 线协议版本 |
| --- | --- | --- | --- |
| **`v0.2.0`** | [v0.2.0-resilience-and-foundation.md](v0.2.0-resilience-and-foundation.md)<br/>↳ 实施计划：[v0.2.0-development-plan.md](v0.2.0-development-plan.md) | 连接韧性（自动重连 + ABR v1）、日常高频体验（WoL / 自启 / Android 快捷键栏）、万行原生桥接拆分与四端 CI/CD | `v1`（完全兼容 `0.1.0`） |
| **`v0.3.0`** | [v0.3.0-media-and-capabilities.md](v0.3.0-media-and-capabilities.md)<br/>↳ 实施计划：[v0.3.0-development-plan.md](v0.3.0-development-plan.md) | 协议 `v2` 能力协商、Opus 低延迟下行音频（PLC/FEC）、YUV 4:4:4 办公真彩与 HDR/10-bit（P010） | `v2`（双 ALPN 向下兼容 `v1`） |
| **`v0.4.0`** | [v0.4.0-os-deep-integration.md](v0.4.0-os-deep-integration.md) | Windows Service（锁屏/UAC 控屏）+ D3D11→DX12 零拷贝解码 + 虚拟屏 IDD；Linux Wayland 原生后端（PipeWire + Portal + `libei`） | `v2`（扩展能力位） |
| **`v0.5.0`** | [v0.5.0-multi-display-and-networking.md](v0.5.0-multi-display-and-networking.md) | 多显示器独立多窗口并发同屏、双向远程文件管理器 + 断点续传、IPv6 双栈、Tailscale/WireGuard 组网优化与可选私有打洞/盲中继 | `v2`（新增流类型 `5`/`6`） |
| **`v1.0.0`** | [v1.0.0-ecosystem-and-production.md](v1.0.0-ecosystem-and-production.md) | iOS / iPadOS 控制端（UniFFI + SwiftUI + Metal）、1 主控 + N 只读协作投屏、5 段延迟瀑布诊断中心、Ed25519 签名自动更新与公证分发 | `v2`（1.0 长期稳定冻结） |

---

## 2. 跨版本演进依赖关系图

```mermaid
flowchart LR
    V01["v0.1.0 基线<br/>四端互通 / H.264&H.265 / QUIC v1"]
    V02["v0.2.0 韧性与基建<br/>CI 门禁 / 桥接拆分 / 自动重连 / ABR v1"]
    V03["v0.3.0 协议与媒体升级<br/>ALPN v2 能力协商 / Opus / 4:4:4 / HDR"]
    V04["v0.4.0 系统级深度整合<br/>Win Service+DX12零拷贝+IDD / Linux Wayland"]
    V05["v0.5.0 多屏与跨网段生产力<br/>多屏多窗口 / 断点续传文件管理 / IPv6+自建Relay"]
    V10["v1.0.0 全生态与正式版<br/>iOS&iPadOS / 1对多协作 / 延迟诊断 / 自动更新"]

    V01 --> V02
    V02 -->|"模块化平台层 + CI 防回归"| V03
    V03 -->|"P010/4:4:4 管线 + v2 能力协商"| V04
    V03 -->|"v2 多流扩展基础"| V05
    V04 -->|"四端系统能力完备"| V05
    V05 -->|"稳定核心引擎导出 XCFramework"| V10
```

### 为什么按此顺序演进

1. **先治理与防回归，再叠加高复杂度特性**：`v0.1.0` 中 `linux_bridge.c`（9,373 行）与 `macos_bridge.m`（5,103 行）单文件体量过大且缺少自动化 CI。`v0.2.0` 先完成子模块拆分与四端流水线，避免后续引入 HDR/10-bit、4:4:4 和 Wayland 时陷入巨型文件合并冲突与隐性回归。
2. **一次性完成线协议向后兼容架构升级**：`v0.1.0` 采用 `postcard` 枚举位置编码且握手无特性协商字段。`v0.2.0` 保持 `v1` 线格式不变；`v0.3.0` 通过 QUIC 双 ALPN（`lanremote/2` 优先、回退 `lanremote/1`）+ `PeerCapabilities` 协商一次性解决跨版本演进问题，确保局域网内不同版本的设备可长期混布互通。
3. **自底向上扩展边界**：先打通媒体上限（`v0.3.0`）与操作系统底层壁垒（`v0.4.0`），再在稳定的单流内核之上扩展多屏并发、远程文件系统与跨网段路由（`v0.5.0`），最后将成熟核心复用到 iOS/iPadOS 并补齐协作、自动更新与正式版签收体系（`v1.0.0`）。

---

## 3. 跨版本协议与互通兼容矩阵

| 控制端 \ 被控端 | `v0.1.0` / `v0.2.0` (ALPN `v1`) | `v0.3.0` / `v0.4.0` (ALPN `v2`+`v1`) | `v0.5.0` / `v1.0.0` (ALPN `v2`+`v1`) |
| --- | --- | --- | --- |
| **`v0.1.0` / `v0.2.0`** | `lanremote/1`（H.264/H.265 + PCM16/ADPCM） | 自动回退 `lanremote/1` | 自动回退 `lanremote/1` |
| **`v0.3.0` / `v0.4.0`** | 客户端检测到旧端自动回退 `lanremote/1` | `lanremote/2`（协商 Opus/4:4:4/HDR/10-bit） | `lanremote/2`（按能力位交集启用基础单屏/媒体能力） |
| **`v0.5.0` / `v1.0.0`** | 客户端检测到旧端自动回退 `lanremote/1` | `lanremote/2`（自动禁用多屏并发与文件浏览新流） | `lanremote/2`（全量多屏、断点续传、协作投屏） |

---

## 4. Workspace 模块演进热力图

| 模块 / 目录 | `v0.2.0` | `v0.3.0` | `v0.4.0` | `v0.5.0` | `v1.0.0` |
| --- | --- | --- | --- | --- | --- |
| `crates/lanremote-protocol` | 轻度（仅文档/常量） | **重度**（`v2` 握手、Opus、像素标志） | 轻度（SAS/系统状态码） | **中度**（多屏流 `5`、文件系统流 `6`） | 轻度（协作角色与诊断时间戳） |
| `crates/lanremote-platform` | **重度**（C/ObjC 拆分、开机自启） | **重度**（`win_video` 拆分、4:4:4/P010/HDR） | **重度**（Win Service/DX12/IDD、Linux Wayland） | 中度（多实例采集并发） | 轻度（采集/编码精确打点） |
| `crates/lanremote-core` | **重度**（重连状态机、ABR v1、WoL） | 中度（双 ALPN、能力交集、Opus 编解码） | 轻度（服务 IPC 桥接） | **重度**（双栈 IPv6、续传、多屏调度） | **重度**（1 主 N 从会话池、自动更新） |
| `crates/lanremote-app` | 中度（重连 HUD、WoL/自启 UI） | **重度**（P010/4:4:4/HDR WGSL 着色器） | 中度（DX12 共享纹理导入、服务状态 UI） | **重度**（多 Viewport 副屏窗口、文件管理器） | 中度（延迟瀑布图、观众权限管理、更新弹窗） |
| `crates/lanremote-android` & `android/` | 中度（R8 启用、悬浮组合键工具条） | 中度（Opus 与 10-bit/HDR 解码适配） | 轻度（协议对齐） | 中度（远程文件浏览 UI、IPv6/Relay 配置） | 中度（只读观看模式、延迟面板、签名升级） |
| **新增顶层工程** | `.github/workflows/` | — | `crates/lanremote-win-service`（可选 bin） | `crates/lanremote-relay`（可选独立 bin） | `crates/lanremote-ios` + `ios/` SwiftUI 工程 |
