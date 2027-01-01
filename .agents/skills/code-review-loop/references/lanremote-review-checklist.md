# LANRemote 代码审查专项检查点与验证门禁

本参考清单供 `code-review-loop` 工作流使用。各章节由 `<!-- SLICE:... -->` 标记包裹，便于 `review_fix_workflow.py` 在 Python 层零 Token 按需提取并内联注入对应 Agent prompt，无需每个 Agent 额外消耗 `read_file` 轮次整读本文件。

---

## 1. 模块专项高危陷阱清单

<!-- SLICE:core -->
### `crates/lanremote-protocol` / `lanremote-platform` / `lanremote-core`
- **Win64 句柄与常量**：Win32 预定义伪句柄（如 `HKEY_CURRENT_USER = 0x80000001`）在 64 位下必须**有符号扩展**（`0xFFFF_FFFF_8000_0001`），严禁 `0x8000_0001usize` 零扩展；`ExtraInformation` 在内核鼠标/键盘钩子中仅保留低 32 位 `ULONG`。
- **POSIX / macOS 变长结构体**：`getifaddrs` 返回的 `sockaddr_dl` 等变长结构严禁直接转为超大固定长度 Rust 引用（触发越界引用 UB），必须先读 `sa_len` 并使用裸指针按实际长度边界访问。
- **macOS / Linux 原生子模块（`src/macos/native/*.m`、`src/linux/native/*.c`）**：跨编译单元符号必须在 `macos_internal.h` / `linux_internal.h` 声明，修改 `API_AVAILABLE` 属性时头文件与实现须一致；C/ObjC 回调跨越 FFI 进入 Rust 时必须防止 unwind 跨栈（`catch_unwind`），跨线程共享坐标/状态需使用互斥锁或原子原语（`__atomic_load_n` / `Atomic*`）。
- **开机自启与外部配置生成（`autostart.rs`）**：macOS LaunchAgent XML 路径须做 XML 实体转义，布尔键解析须限定在目标 `<key>...</key>` 与下一个 `<key>` 之间；Linux Freedesktop `.desktop` `Exec=` 与 `systemd --user` `ExecStart=` 须分别遵循各自双层转义与 `%`/`$` 转义规则，调用 `systemctl --user` 必须检查 `ExitStatus`。
- **自动重连安全红线（零妥协）**：被控端主动断开/紧急退出/停服（`ControlMessage::Goodbye` 或 QUIC `ApplicationClosed(APP_CLOSE_HOST_GOODBYE)`）、密码错误/撤销（`InvalidPassword` / `MethodDisabled`）、TLS 指纹不匹配（RFC 9000 `CRYPTO_ERROR 0x0100..=0x01ff`）**必须 0 次自动重连**。`quinn` 关闭遵循 **`first-close-wins`**：多线程下 `LanRemoteHost::stop()` 必须先以 `APP_CLOSE_HOST_GOODBYE` 关闭 `endpoint`，再通过 `shutdown_tx` 唤醒 `accept` 循环。`RateLimited { retry_after_secs }` 必须遵守冷却秒数，超出剩余重连窗口则立即终止。
- **线程与连接生命周期**：阻塞在 `Condvar::wait` 的独立 OS 线程（如 `lanremote-video-dec`）若自身持有队列强引用 `Arc<Q>`，不得依赖 `impl Drop for Q` 唤醒，须在 Tokio 任务栈持独立 `CloseGuard` 并在 `disconnect()` 同步 `close()`；带外部 `timeout` 的握手（如 `connect_for_reconnect`）须用 RAII Guard 在取消/早退时关闭临时 `Endpoint` 与 `Connection`。
- **ABR 自适应码率（`abr.rs` + `client.rs`）**：客户端 `conn.stats().path.lost_packets` 仅统计上行包；下行视频流因背压 `reset` 产生的非正常流中断须计入 `downlink_stalls_delta`（防误判 `IdleHold`）。手动切换 `set_fps` / `set_bitrate` / `set_auto_bitrate` 须在同一互斥锁内同步控制器状态与控制帧发送。
- **设备配置与凭据（`config.rs`）**：mDNS 广播同步的 `mac_addr` 仅可在 `existing.mac_addr.is_none()` 时填充，严禁覆盖用户手动配置的主板有线口 WoL MAC。
<!-- END:core -->

<!-- SLICE:desktop -->
### `crates/lanremote-app`（桌面 `eframe`/`egui` + `wgpu` UI）
- **托盘与静默启动（`--minimized`）**：`hidden_to_tray == true` 期间主循环若抑制重绘，须保证 `startup_hide_frames > 0` 仍主动请求短周期重绘并设截止时间排空；收到 `HostEvent::ApprovalRequested` 时须先入队事件再唤起窗口。
- **静默重连遮罩交互隔离**：`sess.reconnecting.is_some()` 期间须释放本地 FPS 鼠标锁定与已按下按键、收口未完成文件传输并清空失效 `pending_offers`、禁用修改远端状态的 HUD/抽屉按钮，同时保持断开/全屏/收起可用。
- **多语言一致性**：新增 UI 文案须同步覆盖 `ZhHans` / `En` / `ZhHant`（`i18n.rs`），非简中界面避免直接拼接底层硬编码中文错误串。
<!-- END:desktop -->

<!-- SLICE:android -->
### `crates/lanremote-android` & `android/`（JNI、Compose、MediaCodec、R8）与 CI/脚本
- **零嵌套锁铁律（`jni_api.rs`）**：`st.discovery`、`st.config`、`st.client`、`st.host`、`st.session_snapshot`、`st.client_peer`、`st.event_task` 严禁嵌套加锁；`AppConfig::save()`（含 `fsync`）必须在释放 `st.config.lock()` 后执行，且耗时落盘后必须在单锁内二次校验 `st.connect_gen == my_gen`。
- **软硬键盘与粘滞修饰键（`ShortcutBar.kt` + `MainActivity.kt`）**：隐藏 `BasicTextField` 哨兵必须将光标置于末尾（`TextFieldValue("\u200B", TextRange(1))`）以检测退格，绑定 `KeyboardActions(onSend/onDone)` 与 `WindowInsets.isImeVisible`；虚拟粘滞修饰键须通过共享 `StickyModifiersController` 与 `dispatchKeyEvent` 合并，在暂停输入/重连/断开时自动 `releaseAllModifiers()`。
- **Android 15+ 16KB 页对齐与 R8**：`liblanremote_android.so` 全部 ELF `LOAD` 段末尾 `Align` 列必须为 `0x4000`；`backend.rs` 新增任何 JNI 回调必须同步加入 `REQUIRED_BRIDGE_CALLBACKS` 启动自检表与 `NativeBridge.kt`（`@Keep`）。
- **`.github/workflows/` & `scripts/`**：GitHub Actions `run:` 严禁直接内联 `${{ inputs.* }}` 或分支名等不可信字符串，一律通过 `env:` 注入并做正则校验；版本号从根 `Cargo.toml` 动态提取传递（`APP_VERSION`）。
<!-- END:android -->

---

## 2. 第三步标准门禁验证命令矩阵

<!-- SLICE:gates -->
按本轮修复实际触及的模块组合执行（脚本 `select_gate_commands` 会自动生成最小必要命令）：
1. **Rust 单测 + Clippy**（触及 `core`/`platform`/`protocol` 时跑全工作区，否则按 `-p <crate>` 定向跑）：
   `cargo test --workspace && cargo clippy --workspace --all-targets`
2. **Windows 交叉类型检查**（触及 `protocol`/`platform`/`core`/`app` 时跑）：
   `PATH="/opt/homebrew/opt/llvm/bin:$PATH" cargo xwin check --workspace --exclude lanremote-android --target x86_64-pc-windows-msvc`
3. **Android NDK 28 16KB 对齐 + R8 Release 构建**（触及 `protocol`/`platform`/`core`/`android`/`lanremote-android` 时跑）：
   `./android/build-rust.sh && /Users/bai/software/gradle/gradle-8.13/bin/gradle -p android assembleDebug assembleRelease`
4. **Shell 脚本语法检查**（触及 `scripts/` 或 `android/build-rust.sh` 时跑）：
   `bash -n scripts/*.sh android/build-rust.sh`
5. **本机配置零污染保护**：严禁修改 `~/Library/Application Support/com.lanremote.LANRemote/config.json`（可通过 `shasum -a 256` 校验）。
<!-- END:gates -->
