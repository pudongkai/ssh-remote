# 支持 Windows 技术方案

开发状态: BLOCKED（阶段 3–10 已完成；阶段 11 需要 Windows 真机，阶段 12、13 为可选，本轮按用户要求不做）
方案评审: 待评审
需求来源: 对话需求（控制端、被控端都支持 Windows，Mac↔Windows、Windows↔Windows 任意组合；先做控制端，再做被控端）
作者: Claude　　日期: 2026-12-13

## 1. 背景与目标

sshr 目前只支持 macOS：控制端和被控端都是 `SSHRemote.app`。现在要让 Windows 电脑也能当控制端和被控端，任意组合都能用：

| 控制端 → 被控端 | 现状 | 本方案完成后 |
| --- | --- | --- |
| Mac → Mac | 可用 | 行为不变，不能退化 |
| Windows → Mac | 不可用 | 可用（先做） |
| Mac → Windows | 不可用 | 可用 |
| Windows → Windows | 不可用 | 可用 |

做完后要达到：

- 支持 Windows 10 1809 及以上、Windows 11，x86_64；aarch64（Windows on ARM）只做编译检查，不承诺发布。
- Windows 控制端：从开始菜单打开 `SSHRemote` 显示和 Mac 版相同的主界面，能连接 Mac 或 Windows 被控端，画面、键鼠、剪贴板（文本 + 图片）可用；`sshr.exe user@host` 命令行用法与 Mac 版一致。
- Windows 被控端：主界面点“启用被控”后，后台服务在当前用户的桌面会话里运行，登录后自动启动；Mac 或 Windows 控制端通过 ssh 连接后能看到画面、操作键鼠、同步剪贴板。
- 被控端仍然不监听任何 TCP 端口，只有一个仅当前用户可访问的本机通道（Windows 上是命名管道）。
- macOS 上 `cargo test --workspace`、`cargo clippy --workspace --all-targets` 每个阶段都通过，Mac↔Mac 行为不变。

## 2. 范围

**本次要做：**
- 平台无关的抽象：本机中转（local IPC）、配置/日志/数据目录、弹窗、外部进程启动参数，两端共用。
- 协议 v3：`HelloAck` 带被控端系统，`Hello` 带控制端系统；键码对照表放在 `sshr-proto`。
- Windows 控制端：窗口渲染（已有 winit + wgpu + egui）、键盘码转换、Windows 凭据管理器、askpass 走命名管道、调用系统 `ssh.exe`、远端系统判断与远端命令拼接、中文字体。
- Windows 被控端：DXGI Desktop Duplication 截屏、BGRA→I420 + openh264 编码、SendInput 注入、Win32 剪贴板、防止息屏、计划任务常驻、`install / uninstall / check`。
- 打包：cargo-xwin 交叉编译检查、`.ico` 图标与资源、NSIS 每用户安装包 + zip、`scripts/package-windows.sh`、README Windows 章节。

**本次不做：**
- Linux 两端。
- Windows 锁屏界面、UAC 安全桌面、登录界面的显示和操作（需要 SYSTEM 服务 + 会话内代理进程，工作量大，见 4.6）。
- 发送 Ctrl+Alt+Del（SAS）。
- 控制端在 Windows 上转发 Win 键、Alt+Tab、Ctrl+Esc 等系统快捷键（需要低级键盘钩子，列为后续可选）。
- Media Foundation 硬件编码、GPU 颜色转换（列为后续可选阶段，接口留好）。
- 代码签名的实际购买与接入（只写方案，见第 9 节待决定问题）。
- 声音、文件传输等 Mac 版也没有的功能。

## 3. 现状分析

环境：本机只有 macOS（arm64），已装 `cargo-xwin`；rustup 的 stable 工具链损坏（`rustup target list --installed` 报 missing manifest），需要先修复（见第 6 节、阶段 1）。Windows 侧只能交叉编译检查，功能必须在真实 Windows 上验证。

`Cargo.lock` 里已经有 `windows 0.62.2`、`windows-sys 0.52/0.59/0.61`（wgpu、winit 带进来的），新增依赖直接用 `windows 0.62`，不再引入第二个版本。

### 3.1 按文件分类

**跨平台可直接复用（不用改或只改少量）：**

| 位置 | 内容 |
| --- | --- |
| `proto/src/message.rs`、`frame.rs`、`queue.rs`、`clipboard.rs`、`time.rs`、`error.rs`、`logging.rs` | 消息、分帧、魔数查找、优先级队列、剪贴板分块、时间戳、日志初始化 |
| `proto/src/transport.rs` | `Connection`、读写线程；只有 `impl ShutdownWrite for UnixStream` 需要按平台拆开 |
| `clipboard/src/engine.rs`、`worker.rs`、`backend.rs`、`native.rs` | 同步规则、防回环、轮询线程、`ClipboardBackend` trait；`native.rs::spawn_native` 按平台选后端 |
| `host/src/media.rs`、`video/*`（`slot.rs`、`size.rs`、`encoder.rs`、`pipeline.rs`、`fake_source.rs`、`frame.rs`） | 画质档位、帧槽、openh264 编码、编码管线、假采集源；`RawFrame` 已支持 I420/NV12 |
| `host/src/platform/mod.rs`、`platform/fake.rs` | `Platform` / `FrameSource` / `InputInjector` / `ClipboardSync` 抽象，非 mac 时已回退 `FakePlatform` |
| `host/src/session.rs` | 会话主循环；只有 `Transport.socket: Option<UnixStream>` 需要换成本机通道类型 |
| `client/src/session.rs`、`decode.rs`、`render.rs`、`shader.wgsl`、`geometry.rs`、`view.rs`、`headless.rs`、`egui_window.rs`、`home.rs`、`widgets.rs`、`theme.rs`、`banner.rs`、`launcher.rs`、`prefs.rs`（解析部分）、`remote.rs` | 会话、解码、渲染（BT.601 limited range）、坐标换算、主界面；`remote.rs` 需要加 Windows 的进程创建标志 |

**macOS 专用（Windows 需要另写实现或替代）：**

| 位置 | macOS 依赖 | Windows 对应 |
| --- | --- | --- |
| `host/src/macos/capture.rs`、`frame_info.rs`、`pixel_buffer.rs` | ScreenCaptureKit | DXGI Desktop Duplication（4.4.1） |
| `host/src/macos/vt_encoder.rs` | VideoToolbox | 先用默认 openh264；Media Foundation 后续可选 |
| `host/src/macos/input.rs`、`input_state.rs` | CGEvent；`input_state.rs` 里坐标换算、`ScrollAccumulator`、按键记录是纯逻辑 | SendInput（4.4.3）；纯逻辑部分移到平台无关模块共用 |
| `host/src/macos/power.rs` | IOPMAssertion | `SetThreadExecutionState`（4.4.5） |
| `host/src/macos/permissions.rs` | TCC（录屏、辅助功能） | 无授权；改为检查会话与桌面状态（4.4.6） |
| `host/src/macos/mod.rs` | `CGDisplay` 列显示器 | DXGI 枚举输出 |
| `host/src/install.rs` | launchd、plist、`plutil`、`statvfs`（`libc`）、`std::os::unix` | 计划任务（4.5） |
| `host/src/launcher.rs` | Finder 打开时安装服务 + 请求授权 | Windows 上由主界面完成，`sshr-host` 无参数时只打印帮助（现有回退） |
| `host/src/server.rs` | `UnixListener`、`getpeereid`、`geteuid`、目录 0700/socket 0600、`MetadataExt`（dev/ino/mtime） | 命名管道 + SID 校验（4.2）；构建指纹改用 Windows 文件元数据 |
| `host/src/bridge.rs` | `UnixStream`、`AsFd`、半关闭 | 命名管道；stdin 结束时直接关闭管道（4.2.4） |
| `host/src/logging.rs`、`cli.rs` | `$HOME/Library/Logs` | `%LOCALAPPDATA%\sshr\logs`（4.3） |
| `proto/src/transport.rs` | `UnixStream` 的 `ShutdownWrite` | 移到 local IPC 模块 |
| `proto/src/lib.rs` 文档示例 | doctest 用 `std::os::unix::net::UnixStream` | 改成泛型 `Read + Write` 示例 |
| `proto/src/dialog.rs` | `osascript` | `MessageBoxW` / `TaskDialogIndirect`（4.3） |
| `clipboard/src/macos.rs` | NSPasteboard | Win32 剪贴板（4.4.4） |
| `client/src/askpass.rs` | `UnixListener` + 0700 临时目录；`read_to_string` 依赖半关闭 | 命名管道 + 长度前缀（4.2.5） |
| `client/src/keychain.rs` | `security-framework`，**没有 cfg 隔离**，非 mac 目标现在就编译不过 | Windows 凭据管理器（4.6.3） |
| `client/src/menu.rs` | muda 菜单栏（非 mac 已有空实现） | 见 4.6.2 |
| `client/src/reopen.rs`、`aspect.rs` | Dock 点击、NSWindow 宽高比（非 mac 已有空实现） | Windows 不需要 reopen；宽高比用 letterbox，后续可选 `WM_SIZING` |
| `client/src/app.rs` | `with_default_menu(false)`；“关闭主界面只隐藏窗口”依赖 Dock 点击找回 | Windows 上关闭主界面即退出（4.6.1） |
| `client/src/fonts.rs` | `/System/Library/Fonts/SFNS.ttf`、苹方、冬青黑体 | Segoe UI + 微软雅黑（4.6.1） |
| `client/src/input.rs` | `PhysicalKey::to_scancode()` 在 mac 上正好是 mac 虚拟键码；**在 Windows 上返回的是 PC 扫描码，直接当 mac 键码发出去会全部错位** | 用对照表把扫描码转成 mac 键码（4.7） |
| `client/src/cli.rs` | 远端命令 `/bin/sh -c` 查找 `/Applications/SSHRemote.app`；`--command` 用 `sh -c` | 远端系统判断 + Windows 远端命令（4.5.4）；本地 `--command` 在 Windows 上用 `cmd /C` |
| `client/src/host_service.rs` | `launchctl` 状态、TCC、`open x-apple.systempreferences:` | 计划任务状态、`ms-settings:` 链接（4.6.4） |
| `client/src/prefs.rs` | `$HOME/Library/Application Support/sshr` | `%APPDATA%\sshr`（4.3） |
| `client/Cargo.toml` | `egui-wgpu` 开了 `macos-window-resize-jitter-fix` | 改为只在 mac 目标上开（4.6.1） |
| `scripts/*.sh` | `build-apps.sh`、`package.sh`、`install-*.sh`、`make-icons.sh` 都是 mac 专用 | 新增 `check-windows.sh`、`package-windows.sh`，`make-icons.sh` 加 `.ico` |
| 测试 | `host/tests/e2e.rs` 用 `std::os::unix::fs`；`install_plist.rs`、`client/tests/clipboard.rs` 已 `cfg(macos)`；`client/tests/headless.rs` 的 `--command` 用单引号（sh 语法）；`client/src/cli.rs` 测试调 `/bin/sh` | 按平台拆分或加 cfg（第 7 节） |

### 3.2 所有平台相关代码位置（逐条）

`cfg(target_os)`、`cfg(unix)`、`libc::`、`std::os::unix`/`std::os::fd` 的全部位置：

- `proto/src/transport.rs:6`（`UnixStream`）、`proto/src/lib.rs:7`（doctest）、`proto/src/dialog.rs:61`（`osascript`）、`dialog.rs:119/130`（测试 cfg）。
- `clipboard/src/lib.rs:11/22`、`clipboard/src/native.rs:78/83`、`clipboard/src/test_support.rs:111/117/125`。
- `host/src/lib.rs:7/9/12`（`install`、`launcher`、`macos` 模块）、`host/src/cli.rs:40/43/90/95/104/111`（`Install`/`Uninstall` 子命令和 `launch`）、`host/src/platform/mod.rs:108/113`。
- `host/src/server.rs:5-7`（`AsFd`、unix fs/net）、`server.rs:121-143`（`getpeereid`、`geteuid`）、`server.rs:33`（`HOME`）。
- `host/src/bridge.rs:7-8`、`host/src/session.rs:6`。
- `host/src/install.rs:10-11/44/121-122/256`（unix ffi/fs、`HOME`、`statvfs`、`getuid`）。
- `host/src/logging.rs:12`（`HOME`）。
- `host/tests/e2e.rs:4/148`、`host/tests/install_plist.rs:3`。
- `client/src/askpass.rs:13-14`、`client/src/keychain.rs:4`（无 cfg）、`client/src/prefs.rs:99`（`HOME`）、`client/src/fonts.rs:12/16/80`（mac 字体路径）。
- `client/src/aspect.rs:5/8/48`、`client/src/reopen.rs:6/9/64`、`client/src/menu.rs:48/51/116/119`、`client/src/host_service.rs:86/131`、`client/src/app.rs:54`。
- `client/src/cli.rs:12/146-148/204/218`（`$HOME/Applications`、`/bin/sh`）、`cli.rs` 的 `transport_command` 里 `sh -c`。
- `client/src/input.rs:5/11`（`to_scancode`）。
- `client/tests/clipboard.rs:3`、`client/tests/headless.rs:17-37`。
- Cargo：`host/Cargo.toml` 的 `libc`（非 target 限定）和 mac 依赖段；`client/Cargo.toml` 的 `egui-wgpu` feature、mac 依赖段；`clipboard/Cargo.toml` 的 mac 依赖段。

## 4. 方案设计

### 4.1 整体思路

```
控制端（Mac 或 Windows）                          被控端（Mac 或 Windows）
┌──────────────────────────┐  ssh -T host          ┌─────────────────────────────────────┐
│ sshr / SSHRemote          │  <远端命令> bridge    │ sshr host bridge（sshd 拉起）        │
│  ├ 解码 + 显示            │ ◄══ SSH 通道 ═══════► │  stdin/stdout ⇄ 本机通道             │
│  ├ 键鼠采集 → mac 键码    │                       └──────────────┬──────────────────────┘
│  └ 剪贴板同步             │                 Mac: host.sock (0600)│ Windows: \\.\pipe\sshr-host-<SID>
└──────────────────────────┘                       ┌──────────────▼──────────────────────┐
                                                    │ sshr host serve（用户桌面会话内）    │
                                                    │ Mac: LaunchAgent  Windows: 计划任务  │
                                                    │  ├ 截屏 → H.264                      │
                                                    │  ├ 注入键鼠（mac 键码 → 本机键码）   │
                                                    │  └ 剪贴板同步                        │
                                                    └─────────────────────────────────────┘
```

整体结构不变：被控端常驻一个在用户桌面会话里的服务，ssh 只运行把 stdio 转到本机通道的 `bridge`。Windows 上这一点同样必要：sshd 拉起的进程在 session 0，看不到用户桌面，不能截屏也不能注入输入。

改动分三层：
1. **平台无关抽象**（`sshr-proto`）：`local_ipc`（本机通道）、`paths`（目录）、`dialog`（弹窗）、`keymap`（键码对照表）、`process`（子进程创建参数）。
2. **控制端 Windows 适配**（`sshr-client`）：凭据、字体、菜单、键盘码、ssh.exe、远端命令。
3. **被控端 Windows 平台**（`sshr-host/src/windows/`、`sshr-clipboard/src/windows.rs`）：实现现有 `Platform` trait，会话和编码管线不动。

### 4.2 本机中转：`sshr_proto::local_ipc`

#### 4.2.1 模块结构与接口

新增 `crates/proto/src/local_ipc/{mod.rs, unix.rs, windows.rs}`，两端共用（host 的 serve/bridge，client 的 askpass）：

- `Endpoint`：Unix 上是 socket 路径（`PathBuf`），Windows 上是管道名（`String`，形如 `\\.\pipe\...`）。`Endpoint::from_env_or(default)` 兼容现有 `SSHR_SOCKET` 环境变量（Windows 上它的值是管道名）。
- `LocalListener::bind(&Endpoint) -> Result<LocalListener>`、`accept() -> io::Result<LocalStream>`；accept 内部完成“只允许同一用户”的校验，校验失败返回错误并记日志。
- `LocalStream::connect(&Endpoint)`：连接后也校验对端（服务端）是同一用户。
- `LocalStream` 实现 `Read`、`Write`、`ShutdownWrite`，以及 `try_clone()` 和 `shutdown()`（两个方向都关，用来让阻塞的读线程返回，取代 `session.rs` 里对 `UnixStream::shutdown` 的调用）。
- `host_endpoint() -> Result<Endpoint>`：被控服务的默认地址；`private_endpoint(tag) -> Result<Endpoint>`：askpass 这种一次性的私有通道。
- 纯函数 `pipe_name_for(sid: &str, tag: &str) -> String`、`askpass_pipe_name(sid, pid, nonce)`，在 Mac 上也编译，方便单测。

迁移：`host/src/server.rs` 的 `bind_socket`、`prepare_socket_dir`、`remove_stale_socket`、`peer_uid`、`check_peer`、`own_uid` 整体搬进 `local_ipc/unix.rs`（行为与测试原样保留）；`server.rs` 只保留会话替换逻辑，`socket_path()` 改名 `endpoint()`。`bridge.rs`、`session.rs` 的 `Transport.socket` 改为 `Option<LocalStream>`。`transport.rs` 的 `impl ShutdownWrite for UnixStream` 移到 `local_ipc/unix.rs`。

#### 4.2.2 Windows 命名管道

- **管道名**：`\\.\pipe\sshr-host-<用户 SID>`，askpass 用 `\\.\pipe\sshr-askpass-<SID>-<pid>-<16 字节随机数 hex>`。用 SID 而不用用户名：SID 不含空格和非 ASCII 字符，改用户名也不变，域账户也唯一；sshd 用密钥登录拉起的 bridge 和桌面会话里的服务是同一个 SID。
- **ACL**：`CreateNamedPipeW` 传 `SECURITY_ATTRIBUTES`，安全描述符用 SDDL `D:P(A;;GA;;;<SID>)` 生成（`ConvertStringSecurityDescriptorToSecurityDescriptorW`）：受保护的 DACL，只有当前用户 SID 有权限，不继承，管理员和 SYSTEM 也不在列表里。
- **标志**：`PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED`；第一个实例加 `FILE_FLAG_FIRST_PIPE_INSTANCE`（防止别的进程抢先创建同名管道冒充服务，也用来发现“已有一个 serve 在运行”，对应 Unix 版的 `already running` 报错）；`PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS`。
- **对端校验**（ACL 之外再查一次，和 Unix 版 `getpeereid` 对应）：服务端 `GetNamedPipeClientProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `OpenProcessToken` → `GetTokenInformation(TokenUser)` → `EqualSid` 与自身比较；客户端用 `GetNamedPipeServerProcessId` 做同样的检查，防止连到冒充的服务端。
- **accept 循环**：每次 `ConnectNamedPipe` 成功后，先创建下一个实例再把当前实例交给会话线程，保证始终有一个实例在等待连接。`ERROR_PIPE_CONNECTED` 视为成功。
- **不存在“残留 socket 文件”**：管道随进程消失，`remove_stale_socket` 在 Windows 上是空操作；`install`/`uninstall` 里删 socket 的步骤在 Windows 上跳过。
- **客户端连接**：`CreateFileW` 打开管道；遇到 `ERROR_PIPE_BUSY` 用 `WaitNamedPipeW` 等最多 2 秒再试。

#### 4.2.3 为什么必须用重叠 I/O

现有代码对同一个连接开两个线程：读线程阻塞在 `read`，写线程同时 `write`（`Connection::spawn`、`bridge::run_bridge`）。Windows 上用同步方式打开的句柄，同一个文件对象上的 I/O 是串行的：读线程阻塞时，写线程的 `WriteFile` 会一直等，连接会卡死。所以 `LocalStream` 的 Windows 实现用 `FILE_FLAG_OVERLAPPED` 打开，每次 `read`/`write` 发起重叠操作后用各自的事件等待完成（对外仍是阻塞的 `Read`/`Write` 接口），读写互不阻塞。`try_clone` 用 `DuplicateHandle`，每个克隆有自己的事件。`shutdown()` 用 `CancelIoEx` 取消挂起的操作，再 `DisconnectNamedPipe`（服务端）或关闭句柄（客户端），读线程收到错误后按 EOF 处理。`ERROR_BROKEN_PIPE`、`ERROR_PIPE_NOT_CONNECTED`、`ERROR_OPERATION_ABORTED` 在 `read` 里统一转成 `Ok(0)`。

#### 4.2.4 半关闭的替代

命名管道没有半关闭。现有代码用到半关闭的地方：

1. `transport.rs` 写线程结束时 `shutdown_write`，让对端读到 EOF。Windows 的 `LocalStream::shutdown_write` 是空操作：会话结束时 `session.rs::shutdown` 会调用 `LocalStream::shutdown()` 关闭整个连接，对端同样读到 EOF。告别消息（`Bye`/`Error`）在关闭之前已经由写线程写出并 flush，不会丢。
2. `bridge.rs` stdin 结束后半关闭 socket，再等最多 `DRAIN_GRACE` 让服务端把剩余数据发完。Windows 上 stdin 结束说明控制端已经走了，bridge 直接关闭整个管道并退出，服务端读到 EOF 后正常收尾。这一点在 `bridge.rs` 里按平台分支，并写注释说明。

#### 4.2.5 askpass

`client/src/askpass.rs` 改用 `local_ipc`：

- `Responder::start` 用 `private_endpoint("askpass")` 创建监听；Unix 上仍是 0700 临时目录里的 socket，Windows 上是带随机数的私有管道（ACL 同上）。
- 请求和回复都改成“4 字节大端长度 + UTF-8 内容”，不再依赖 `read_to_string` 等对方半关闭。助手进程和主程序是同一个可执行文件，同一版本内格式一致，不涉及兼容问题。
- 环境变量 `SSHR_ASKPASS_SOCKET` 名字保留，值是 socket 路径或管道名。
- Windows 上非阻塞 accept + 轮询改为：监听线程阻塞在 `ConnectNamedPipe`，`Drop` 时从另一个线程用 `CancelIoEx` 取消。

#### 4.2.6 备选：Windows 上的 AF_UNIX

Windows 10 1803 起支持 AF_UNIX socket，能保留半关闭语义。没选它的原因：Rust 标准库不支持，要用第三方 crate（`uds_windows`，维护不活跃）；取对端身份只有 `SIO_AF_UNIX_GETPEERPID`；socket 文件的权限走 NTFS ACL，语义和 0600 不同，需要另外处理；部分杀毒软件和旧版本有兼容问题。命名管道是 Windows 上本机 IPC 的常规做法，ACL 在创建时一次设好，对端身份 API 完整。也考虑过 `interprocess` crate，但它在 Windows 上的并发读写和 ACL 定制都不如直接用 `windows` crate 可控，自己写约 300 行。

### 4.3 路径、弹窗、子进程

**`sshr_proto::paths`**（新增）：

| 用途 | macOS（不变） | Windows |
| --- | --- | --- |
| 数据目录（构建指纹 `host.build` 等） | `~/Library/Application Support/sshr` | `%LOCALAPPDATA%\sshr` |
| 配置目录（`client.conf`） | `~/Library/Application Support/sshr` | `%APPDATA%\sshr` |
| 日志目录 | `~/Library/Logs` | `%LOCALAPPDATA%\sshr\logs` |
| 服务日志 | `sshr-host.log` | `sshr-host.log`（同名） |
| 被控服务地址 | `<数据目录>/host.sock` | `\\.\pipe\sshr-host-<SID>` |

Windows 上用 `SHGetKnownFolderPath(FOLDERID_LocalAppData / FOLDERID_RoamingAppData)` 取目录，失败时用环境变量 `LOCALAPPDATA`/`APPDATA`。调用方：`host/src/logging.rs::default_log_file`、`host/src/server.rs`、`host/src/install.rs::Layout`、`client/src/prefs.rs::prefs_dir`。目录在 Windows 上默认只有本人可访问（用户配置文件 ACL），不做 0700 检查。

**`sshr_proto::dialog`**：保留 `alert`、`confirm`、`args_without_psn` 接口，拆成 `dialog/macos.rs`（现有 osascript）和 `dialog/windows.rs`：
- `alert`：`MessageBoxW`，`MB_ICONINFORMATION`/`MB_ICONERROR`，加 `MB_SETFOREGROUND | MB_TOPMOST`（askpass 的弹窗在后台线程弹出，要保证在最前面）。
- `confirm`（askpass 的“信任并连接”）：`TaskDialogIndirect`，按钮文字可以自定义；它要求 Common Controls v6，可执行文件要嵌入清单（4.8.3）。清单缺失或调用失败时退回 `MessageBoxW(MB_OKCANCEL)`。
- `args_without_psn` 在 Windows 上原样返回参数。

**`sshr_proto::process`**（新增，很小）：`configure_background(&mut Command)`，Windows 上设置 `CREATE_NO_WINDOW`，防止图形程序启动 `ssh.exe`、`schtasks.exe` 时闪出黑色控制台窗口；mac 上为空操作。`client/src/remote.rs::RemoteProcess::spawn`、`host` 的 `install` 都调用它。

### 4.4 被控端 Windows 平台实现

新增 `crates/host/src/windows/`，结构和 `macos/` 对齐：

```
windows/mod.rs        WinPlatform：displays / permissions / frame_source / input_injector / clipboard / keep_display_awake
windows/displays.rs   DXGI 枚举适配器和输出 → DisplayInfo；记录每个输出的桌面坐标、旋转、DPI
windows/capture.rs    DuplicationSource：采集线程、ACCESS_LOST 重建
windows/convert.rs    BGRA → I420（缩放、旋转），纯函数
windows/input.rs      SendInput 注入
windows/power.rs      SetThreadExecutionState + 唤醒显示器
windows/session.rs    会话/桌面状态检查（替代 TCC 权限）
windows/dpi.rs        进程 DPI 感知设置
```

`platform/mod.rs::native_platform` 增加 `#[cfg(windows)]` 分支返回 `WinPlatform`。`macos/input_state.rs` 里与 OS 无关的部分（`DisplayRect`、`normalized_to_global`、`ScrollAccumulator`、按键/按钮记录）移到 `host/src/input_common.rs`，两边共用；`CGEventFlags` 相关的保留在 `macos/`。

#### 4.4.1 截屏：DXGI Desktop Duplication

- **DPI 感知**：`serve` 启动时第一件事调用 `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`（同时写进清单）。否则多显示器不同缩放时拿到的坐标是虚拟化过的，截屏尺寸和注入坐标都会错；`IDXGIOutput5::DuplicateOutput1` 也要求这一点。
- **显示器列表**（`displays.rs`）：`CreateDXGIFactory1` → `EnumAdapters1` → `EnumOutputs`，只取 `AttachedToDesktop` 的输出；主显示器（桌面坐标包含 (0,0)）排第一，其余按桌面坐标从左到右，与 Mac 上“0 号是主屏”的习惯一致。`DisplayInfo`：`id` 为列表下标，`scale = GetDpiForMonitor / 96`，`width_pt/height_pt = 像素尺寸 / scale`（按旋转后的方向），语义与 mac 的“点”对齐，控制端窗口尺寸计算不用改。
- **采集线程**（`capture.rs`）：每个 `start` 起一个线程：`D3D11CreateDevice`（在该输出所属的适配器上）→ 优先 `IDXGIOutput5::DuplicateOutput1`（格式列表 `DXGI_FORMAT_B8G8R8A8_UNORM`，HDR 显示器也拿到 8 位 BGRA），不可用时 `IDXGIOutput1::DuplicateOutput`。循环里 `AcquireNextFrame(超时 = 1 帧间隔)`：
  - `LastPresentTime == 0`（只有鼠标变化）跳过；
  - 否则 `CopyResource` 到 CPU 可读的 staging 纹理（两个轮流用，减少 `Map` 等待），`ReleaseFrame`，`Map` 后交给 `convert.rs`，结果写入 `FrameSlot`；
  - 按 `fps` 控制最小帧间隔，画面不变时不产出帧（编码管线已处理静止画面）。
  - `minor_change`：`GetFrameDirtyRects` 求脏区面积，阈值逻辑与 `macos/frame_info.rs::FrameInfo::is_minor_change` 相同，把它移到 `video/` 下共用。
  - `slot.is_closed()` 或 `CaptureHandle::stop` 时退出线程。
- **光标**：不画进画面。和 mac 版（`shows_cursor = false`）一致，控制端显示本机光标，避免光标跟着视频延迟。
- **分辨率、旋转**：`DXGI_OUTDUPL_DESC.Rotation` 不是 `IDENTITY` 时，得到的纹理是未旋转的扫描方向，`convert.rs` 在转换时同时旋转 90/180/270 度。分辨率变化会触发 `ACCESS_LOST`，重建后帧尺寸变化，编码管线的 `ensure_encoder` 已会重建编码器并发关键帧。
- **ACCESS_LOST / 桌面切换**：`DXGI_ERROR_ACCESS_LOST`（分辨率变化、全屏独占程序、桌面切换）→ 释放 duplication，等 200 ms 后重建，连续失败时等待时间逐步加长到 2 s 再重试，不退出线程；`E_ACCESSDENIED`（当前是 UAC 安全桌面或锁屏）同样处理，只是日志降为 debug，避免刷屏。`DXGI_ERROR_WAIT_TIMEOUT` 是正常情况。`DXGI_ERROR_UNSUPPORTED`（双显卡笔记本上进程跑在独显而输出接在集显）→ 换另一个适配器重试，并在日志里提示。
- **颜色**：输出 BT.601 limited range，与控制端 `shader.wgsl` 和 openh264 路径一致。

#### 4.4.2 颜色转换与编码

- `convert.rs::bgra_to_i420(src, src_stride, src_w, src_h, rotation, dst_w, dst_h) -> RawFrame`：先按旋转换算坐标，缩放用双线性（缩小比例大于 2 时先 2x2 平均再双线性），色度 2x2 平均。输出尺寸由现有 `video/size.rs::output_size` 根据画质档位给出（偶数宽高）。纯 Rust、无系统依赖，在 Mac 上单测。
- 编码：`WinPlatform` 不覆盖 `encoder_factory`，使用默认 `openh264_factory`。`RawFrame::to_i420` 对 I420 输入不复制。
- 性能预期：2560 宽的高清档，CPU 转换 + openh264 在 4 核以上机器上应能到 30 fps；需要在真机上测，不够时优先做 GPU 转换（4.10 后续阶段）：`ID3D11VideoProcessor` 一次完成缩放、旋转、BGRA→NV12，输出直接走 `RawFrame::from_nv12_planes`，与 mac 采集路径一致；再往后是 Media Foundation H.264 硬件编码，通过 `Platform::encoder_factory` 接入，与 `vt_encoder` 同一位置。

#### 4.4.3 键鼠注入：SendInput

`windows/input.rs::WinInjector` 实现 `InputInjector`：

- **鼠标移动**：`normalized_to_global` 先算出该显示器上的像素坐标（显示器桌面坐标来自 `displays.rs`），再映射到虚拟桌面的 0..65535：`ax = (px - SM_XVIRTUALSCREEN) * 65535 / (SM_CXVIRTUALSCREEN - 1)`，y 同理；`MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`。映射函数 `to_absolute(px, py, virtual_rect)` 是纯函数，在 Mac 上单测（含主屏左侧有负坐标显示器的情况）。
- **按键**：左/右/中键 `MOUSEEVENTF_{LEFT,RIGHT,MIDDLE}{DOWN,UP}`。双击由 Windows 自己按时间和距离判断，不需要 mac 版的 `ClickTracker`。
- **滚轮**：`ScrollUnit::Line` 每行 `WHEEL_DELTA`（120）；`ScrollUnit::Pixel`（Mac 触控板）按 `PIXELS_PER_NOTCH`（初值 40 点，真机调整）折算成 120 的分数，用 `ScrollAccumulator` 累计，允许小于 120 的值（支持高精度滚动的程序会平滑滚动）。纵向 `MOUSEEVENTF_WHEEL`，横向 `MOUSEEVENTF_HWHEEL`；正负号在真机上与 Mac 被控端对照确认。
- **键盘**：协议里的 mac 键码经 `sshr_proto::keymap::mac_to_win_scancode` 转成扫描码，`KEYEVENTF_SCANCODE`（扩展键加 `KEYEVENTF_EXTENDEDKEY`）。用扫描码而不是 VK：与键盘布局无关，输入法和游戏都按物理键处理，与 mac 键码“按物理位置”的语义一致。对照表里没有的键码忽略并记 debug 日志。
- **修饰键**：被控端只做一一对应：`kVK_Command`(0x37) → 左 Win、`kVK_RightCommand`(0x36) → 右 Win、`kVK_Control`(0x3B) → 左 Ctrl、`kVK_RightControl`(0x3E) → 右 Ctrl、`kVK_Option`(0x3A) → 左 Alt、`kVK_RightOption`(0x3D) → 右 Alt、`kVK_Shift`/`kVK_RightShift` → Shift。Mac 控制端用 Cmd+C 在 Windows 上复制的需求由控制端交换修饰键解决（4.7.2），被控端不管控制端是什么系统。`kVK_Function`(0x3F) 没有对应键，忽略。
- **release_all**：用共用的按键记录，先松开普通键，最后松开修饰键和鼠标按键（与 mac 版顺序相同）。
- **限制**：UIPI 不允许普通权限进程向管理员权限的窗口注入（`SendInput` 返回成功但对方收不到）；UAC 弹窗和锁屏在安全桌面上，也收不到。`check` 和日志里说明。是否让服务以最高权限运行见第 9 节。

#### 4.4.4 剪贴板：`clipboard/src/windows.rs::WinClipboard`

实现 `ClipboardBackend`，两端共用（Windows 控制端也用它）：

- **线程与窗口**：`ClipboardWorker` 线程上创建一个仅消息窗口（`HWND_MESSAGE`），`OpenClipboard(hwnd)`。不用 `OpenClipboard(NULL)`：文档说明那样调用 `EmptyClipboard` 后 `SetClipboardData` 可能失败。`OpenClipboard` 失败（别的程序正占着）时每 10 ms 重试，最多 10 次，仍失败就跳过这一轮。
- **变化检测**：`change_count` 返回 `GetClipboardSequenceNumber()`。自己写入也会让序号变化，`SyncEngine` 已经按内容去重防回环，不用特殊处理。
- **文本**：`CF_UNICODETEXT`（UTF-16）。读取时 CRLF → LF，写入时 LF → CRLF，线上统一用 LF，Mac 端行为不变。
- **图片**：读取顺序：注册格式 `"PNG"`（浏览器、Office 放的）→ `CF_DIBV5` → `CF_DIB`；DIB 用 `png` crate 编成 PNG（处理自下而上的行序、BI_BITFIELDS、32 位 alpha 全 0 时视为不透明）。写入时同时放 `"PNG"` 和 `CF_DIB`（画图等老程序只认 DIB），两者在一次 `OpenClipboard` 里写完。
- **大小上限**：沿用 32 MB（引擎里已有）。
- **测试用私有剪贴板**：Windows 没有具名剪贴板。`SSHR_PASTEBOARD` 设置时在 Windows 上用 `test_support` 里的内存后端（进程内）代替系统剪贴板，保证 e2e 测试不碰系统剪贴板；跨进程的剪贴板 e2e 只在 mac 上跑，Windows 剪贴板只做真机手工验证和单进程读写单测（在 Windows 上跑）。
- `clipboard/Cargo.toml`：`png` 在 Windows 目标上改为必选依赖。

#### 4.4.5 防止息屏

`windows/power.rs::keep_display_awake()` 返回一个守卫，内部起一个专用线程：调用 `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)`（这个状态绑定在调用线程上，所以要有一个会话期间一直活着的线程），然后等待守卫释放，释放时在同一线程上调用 `SetThreadExecutionState(ES_CONTINUOUS)` 恢复。显示器已经熄灭时，`ES_DISPLAY_REQUIRED` 不一定能点亮，所以会话开始时再注入一次 0 位移的相对鼠标移动来唤醒显示器，然后等最多 3 秒让 DXGI 输出恢复（和 mac 版 `WAKE_WAIT` 一致）。系统已经睡眠时 sshd 也不会响应，这一点与 Mac 相同。

#### 4.4.6 “权限”检查

Windows 没有录屏、辅助功能授权，`permissions()` 正常情况返回 `screen: true, accessibility: true`。`windows/session.rs` 检查的是“服务是否在能看到桌面的位置”：

- 当前进程的会话 ID（`ProcessIdToSessionId`）不是 0，且等于活动控制台会话（`WTSGetActiveConsoleSessionId`）；否则（session 0、或者用户通过远程桌面 RDP 登录、或者被快速用户切换到后台）`screen=false, accessibility=false`。
- `OpenInputDesktop` 失败或名字不是 `Default` 表示当前在安全桌面（UAC、锁屏、Ctrl+Alt+Del 界面），日志说明“锁屏 / UAC 期间无法显示和操作”。

`sshr host check` 在 Windows 上打印：系统版本、会话 ID 与活动控制台会话、当前输入桌面、DPI 感知状态、显示器列表（序号、像素尺寸、缩放、旋转、所属显卡）、计划任务状态、sshd 服务状态、管道名。

协议 v3 里顺便加一个可选消息 `HostNotice { kind: NoticeKind }`（`CaptureBlocked` / `CaptureResumed`），被控端进入锁屏或 UAC 安全桌面时发给控制端，控制端在窗口标题显示“被控端处于锁屏或 UAC 界面”，避免用户以为卡死。mac 被控端不发这个消息。

### 4.5 常驻与安装（Windows）

#### 4.5.1 方式选择：计划任务

不能用 Windows 服务：服务在 session 0，看不到用户桌面，截屏和注入都不行（要做到需要 SYSTEM 服务 + 在用户会话里拉起代理进程，属于本次不做的锁屏/UAC 支持）。

在“用户登录时启动的计划任务”和“HKCU Run 键”里选**计划任务**，理由：

| | 计划任务（选用） | HKCU Run 键 |
| --- | --- | --- |
| 立即启动 / 停止 / 查询状态 | `schtasks /Run`、`/End`、`/Query`，对应 mac 的 `launchctl kickstart/bootout/print` | 没有，只能自己按进程查找、杀进程 |
| 意外退出后自动拉起 | 支持（RestartOnFailure，最短间隔 1 分钟） | 不支持 |
| 运行时间限制 | 可设为不限制 | 无 |
| 需要管理员 | 不需要（任务以本人身份、仅登录时运行） | 不需要 |
| 运行位置 | 用户登录后的桌面会话 | 同左 |

#### 4.5.2 实现：`schtasks.exe` + XML

`host/src/install.rs` 拆成 `install/mod.rs`（公共接口 `install`、`uninstall`、`service_running`、`service_outdated`、`Layout`）+ `install/macos.rs`（现有代码原样搬入）+ `install/windows.rs`。Windows 版用 `schtasks.exe` 而不是 Task Scheduler COM 接口：和 mac 版调用 `launchctl` 的写法一致，代码量小，XML 渲染是纯函数可在 Mac 上单测（对应 `render_plist`）。

- 任务名：`SSHRemote Host (<用户名>)`，放在根目录（普通用户在任务计划程序里新建文件夹可能需要管理员，放根目录避免这个问题；真机确认）。
- `render_task_xml(exe, args, user_sid) -> String`，关键设置：
  - `LogonTrigger`，`UserId` 为当前用户 SID；
  - `Principal`：`LogonType = InteractiveToken`，`RunLevel = LeastPrivilege`（是否改为 `HighestAvailable` 见第 9 节）；
  - `Settings`：`ExecutionTimeLimit = PT0S`（默认 72 小时会被杀，必须改）、`MultipleInstancesPolicy = IgnoreNew`、`DisallowStartIfOnBatteries = false`、`StopIfGoingOnBatteries = false`、`RestartOnFailure`（间隔 PT1M，次数 999）、`Hidden = true`、`Priority = 4`（默认 7 是低优先级，会影响编码帧率）；
  - `Exec`：`<安装目录>\SSHRemote.exe host serve`（图形子系统程序，不会出现控制台窗口）。
- 文件写成 UTF-16 LE 带 BOM（`schtasks /XML` 对编码要求严格），写在 `%LOCALAPPDATA%\sshr\task.xml`。
- `install`：检查安装位置（不能是临时目录或压缩包内，对应 mac 的 `check_install_location`）→ `schtasks /End` + 等旧进程退出（用管道是否还能连上判断）→ `schtasks /Create /TN <名> /XML <文件> /F` → `schtasks /Run` → 等待管道可连接且 1 秒后仍可连接（对应 mac 的 `wait_running` + `STABLE_AFTER`）。
- `uninstall`：`/End`、`/Delete /F`，删除 `task.xml` 和构建指纹，日志保留。
- `service_running`：能连上管道即为运行中（比解析 `schtasks /Query` 的本地化输出可靠）。
- `service_outdated`：构建指纹改为“文件大小 + 最后修改时间 + 创建时间”（`std::os::windows::fs::MetadataExt`），`server::exe_fingerprint` 按平台实现。
- `cli.rs` 里 `Install`、`Uninstall` 子命令的 `cfg(target_os = "macos")` 改为 `cfg(any(macos, windows))`。

#### 4.5.3 日志

服务日志：`%LOCALAPPDATA%\sshr\logs\sshr-host.log`；计划任务的启动失败由任务计划程序自己记录（“任务计划程序”里的历史记录），另外服务启动早期的 panic 用 `std::panic::set_hook` 写进同一个日志文件（Windows 上没有 launchd 那样的 stdout/stderr 重定向）。日志只追加，暂不做轮转，与 mac 一致。

#### 4.5.4 远程启动命令与远端系统判断

Windows 上的 OpenSSH Server 默认用 `cmd.exe /c <命令>` 执行远端命令，管理员也可能把默认 shell 改成 PowerShell。控制端拼远端命令前必须知道远端是什么系统，但 `HelloAck` 是在远端命令已经执行之后才收到的，所以不能只靠握手。

**做法：记住 + 首次自动判断 + 可手动指定。**

1. `client.conf` 按主机记住远端系统：新增行 `remote_os=<target> windows|macos`（`Prefs::parse` 遇到不认识的行会跳过，旧版本读新文件不出错）。命令行增加 `--remote-os auto|macos|windows`（默认 auto），主界面在“最近连接”里显示系统图标。
2. 未知主机先用现有的 mac 命令（`/bin/sh -c '...'`），Mac 被控端行为和现在完全一样。
3. 握手失败且满足以下任一条件时，认为远端是 Windows，用 Windows 命令重新连一次：ssh 退出码为 9009（cmd.exe“找不到命令”的退出码，不随系统语言变化）；或 stderr 里有 `CommandNotFoundException`（PowerShell 的错误 ID，不翻译）。不用中英文错误文字判断：中文 Windows 上 cmd 的报错是 GBK 编码，传到控制端是乱码。重连成功后记住为 `windows`。
4. 重连需要再登录一次：用密码登录时，新建一个 `Responder` 并传入同一个密码，用户不会被问两次。只在第一次连接未知 Windows 主机时多花一次 ssh 握手的时间。
5. `HelloAck.host_os` 到达后再核对一次，和记住的不一致就更新记录。

**Windows 远端命令**：`.\AppData\Local\Programs\SSHRemote\sshr.exe host bridge`。

- Win32-OpenSSH 执行远端命令时的工作目录是用户主目录（真机确认），所以用相对路径，不用写用户名，也不需要环境变量（cmd 写 `%LOCALAPPDATA%`、PowerShell 写 `$env:LOCALAPPDATA`，没法同一个字符串兼容两种 shell）。
- 路径没有空格，不需要引号：PowerShell 里带引号的路径要写成 `& "..."` 才能执行，cmd 里又不认 `&` 这种写法；不带空格就两边都能直接执行。这也是推荐装到 `%LOCALAPPDATA%\Programs\SSHRemote`（每用户安装、无空格）而不是 `C:\Program Files` 的原因之一。
- 找不到程序时 cmd 返回 9009、PowerShell 返回 `CommandNotFoundException`，控制端据此提示“被控端未安装 SSHRemote（应安装在 %LOCALAPPDATA%\Programs\SSHRemote）”，与 mac 的退出码 127 提示对应。
- 装在别处时用 `--remote-cmd`，与现在一致。
- `cli.rs` 拆出 `remote_command(os: RemoteOs) -> String` 纯函数，测试覆盖两种系统。

**备选（没选）**：
- 先单独 ssh 一次试探系统：每次连接都多一次登录，ControlMaster 在 Windows 的 ssh.exe 上不可用，代价太高。
- 写一条在 sh、fish、cmd、PowerShell 5.1 下都能执行的命令：`||` 在 PowerShell 5.1 是语法错误，`&` 在 sh 是后台、在 PowerShell 是调用符，找不到可靠的写法。
- 把安装目录加到 PATH 然后只发 `sshr host bridge`：mac 上 ssh 的非交互 PATH 不含 app 路径，Windows 上 sshd 是否加载用户 PATH 也不确定。

### 4.6 控制端 Windows

#### 4.6.1 窗口、渲染、字体、程序形态

- **winit + wgpu + egui**：本身跨平台。`client/Cargo.toml` 把 `egui-wgpu` 的 `macos-window-resize-jitter-fix` 移到 `[target.'cfg(target_os = "macos")'.dependencies]` 里单独开（Cargo 会合并 feature），其他平台只开 `winit`。wgpu 在 Windows 上默认选 DX12，不可用时 Vulkan/DX11（wgpu 30 的 `Backends::all()` 已包含），不用改代码；在只有基本显示适配器的虚拟机里需要真机确认能起来。
- **事件循环**：`app.rs::create_event_loop` 的 mac 分支保留。Windows 上“关闭主界面只隐藏窗口”改为“关闭主界面即退出”（没有 Dock 图标可以把窗口找回来）；有连接时先断开再退出。`reopen.rs` 不用改（非 mac 已是空实现）。
- **单实例**：Windows 上重复打开会启动第二个进程。用命名互斥量 `Local\sshr-client-<SID>` 判断，已有实例时通过私有管道通知它把主界面带到前台，然后自己退出。
- **字体**（`fonts.rs`）：Windows 上拉丁字母用 `%WINDIR%\Fonts\segoeui.ttf` / `seguisb.ttf`，中文用 `msyh.ttc` / `msyhbd.ttc`（微软雅黑），`y_offset` 在真机上调。没有中文字体时界面全是方框，这一步必须做。
- **宽高比**：`aspect.rs` 非 mac 为空实现，窗口自由缩放时画面加黑边，功能不受影响；之后可以子类化窗口处理 `WM_SIZING` 实现等比缩放（可选）。
- **两个可执行文件**：Windows 程序在编译时就决定是控制台程序还是图形程序。图形程序从资源管理器打开不会弹黑框，但在命令行里没有输出、cmd 也不等它结束；控制台程序反过来。所以 Windows 上出两个文件，代码相同：
  - `SSHRemote.exe`（`windows_subsystem = "windows"`）：开始菜单快捷方式、主界面、计划任务里的 `host serve`；
  - `sshr.exe`（控制台）：命令行 `sshr user@host`、sshd 调用的 `sshr host bridge`、ssh 调用的 askpass 助手。
  在 `client/Cargo.toml` 增加第二个 `[[bin]]`（`src/bin/sshremote.rs`，只是带属性地调用同一个入口函数）。mac 上不打包第二个文件。

#### 4.6.2 菜单栏

Windows 没有全局菜单栏，muda 在 Windows 上是把菜单栏挂到某个窗口上（`init_for_hwnd`）。挂到画面窗口有两个问题：占掉一行高度；更重要的是 Windows 上按 Alt 会激活菜单栏，Alt 键就发不到被控端了。

推荐做法：Windows 上画面窗口**不挂菜单栏**，画质 / 帧率在主界面调整：主界面的“默认画质与帧率”在有连接时同时作用于当前连接（发 `SetVideo`），这在 mac 上同样适用，属于增强。命令行模式（没有主界面）用 `--quality`、`--fps`。`menu.rs` 的非 mac 空实现保留。备选是用 muda 的右键弹出菜单（`ContextMenu::show_context_menu_for_hwnd`）由一个快捷键打开，但所有快捷键都会和发给被控端的按键冲突。见第 9 节问题 5。

#### 4.6.3 凭据存储

`keychain.rs` 改成 `keychain/mod.rs`（`load`、`save`、`forget` 接口不变）+ `keychain/macos.rs`（现有 security-framework 代码）+ `keychain/windows.rs`：

- 用 `windows` crate 直接调 `CredReadW` / `CredWriteW` / `CredDeleteW`，`CRED_TYPE_GENERIC`，`TargetName = "SSH Remote (ssh password)/<target>"`，`UserName = <target>`，`Persist = CRED_PERSIST_LOCAL_MACHINE`（不随域漫游配置同步到别的电脑）。
- 不用 `keyring` crate：它的 Windows 后端也就是这几个 API，而我们已经依赖 `windows` crate；`keyring` 3.x 到 4.x 的 feature 变化较大，多一层依赖不划算。
- 主界面“记住密码”的提示文字按系统显示“钥匙串”或“Windows 凭据管理器”。

#### 4.6.4 ssh.exe 与 askpass

- **ssh 程序**：Windows 上优先用 `%SystemRoot%\System32\OpenSSH\ssh.exe`（系统自带，Windows 10 1809 起默认安装），不存在再按 PATH 找 `ssh.exe`。不直接用 PATH，是因为 Git for Windows 等会把它们自带的 ssh 放在前面，行为和配置文件位置都不同。`--ssh-program` 参数可以覆盖。
- **创建标志**：`CREATE_NO_WINDOW`（4.3 的 `process::configure_background`）。
- **askpass**：除了 `SSH_ASKPASS`（指向 `sshr.exe`，控制台程序，能把回答写到 ssh 的管道）和 `SSH_ASKPASS_REQUIRE=force`，Windows 上再设 `DISPLAY=sshr`。系统自带的 OpenSSH 版本：Windows 10 为 7.7 / 8.1，Windows 11 为 8.6 / 9.5。`SSH_ASKPASS_REQUIRE` 是 8.4 才有的，旧版本只在“没有终端且设了 DISPLAY”时才用 askpass（VS Code Remote-SSH 在 Windows 上也是这么做的）。有没有控制台由 `CREATE_NO_WINDOW` 决定（隐藏控制台仍是控制台），这一点必须在 Windows 10 自带的 ssh 上实测；如果旧版 ssh 仍去读隐藏控制台导致卡住，改用 `DETACHED_PROCESS`（完全没有控制台）。仍不行时，在旧版 ssh 上只支持密钥登录，主界面提示升级 OpenSSH（`winget install Microsoft.OpenSSH.Preview`）。启动前用 `ssh -V` 读版本记日志。
- **首次连接确认指纹**：依赖 askpass，同上；旧版不支持时提示先在终端里用 `ssh` 连一次。
- **`--command`**（调试、测试用）：Windows 上用 `cmd /C`，用 `CommandExt::raw_arg` 传命令行，避免 Rust 按 MSVC 规则再加一层引号。
- **本机被控面板**（`host_service.rs`）：Windows 分支：服务状态（管道是否可连接）、“远程登录（SSH）”（127.0.0.1:22 可连接，与 mac 相同）；不显示录屏/辅助功能两行，改为显示“桌面会话正常 / 当前是远程桌面会话或 session 0”。“打开系统设置”链接：OpenSSH 服务器未安装时打开 `ms-settings:optionalfeatures`，并说明需要管理员在“服务”里把 `sshd` 设为自动启动；通过 `ShellExecuteW` 打开。`HostStatus` 改为按系统给出检查项列表，`home.rs` 按列表画行，不再写死三行。

#### 4.6.5 界面文字

“连接到 Mac”“其他 Mac 可以通过 SSH 查看和控制这台 Mac”等文字改成“连接其他电脑”“这台电脑”；`launcher.rs` 的失败提示按远端系统说明安装位置。README 标题从“只走 SSH 的 macOS 远程桌面”改为“只走 SSH 的远程桌面（macOS / Windows）”。

### 4.7 协议兼容与键码

#### 4.7.1 协议 v3

`PROTO_VERSION` 从 2 升到 3。postcard 不是自描述格式，给结构体加字段旧版本就解不出来，所以必须升版本：

| 消息 | 变化 |
| --- | --- |
| `Hello` | 新增 `client_os: Os` |
| `HelloAck` | 新增 `host_os: Os`、`host_version: String`（如 `0.3.0`，用于提示升级） |
| 新增 `HostNotice` | `kind: NoticeKind`（`CaptureBlocked` / `CaptureResumed`），H→C，可选，见 4.4.6 |

`Os` 是 `enum { MacOs, Windows, Other }`，放在 `message.rs`。`HelloAck.permissions` 保留，含义不变（Windows 上见 4.4.6）。

版本不一致时的行为不变：被控端回 `Error` 并提示“两端都升级”。这意味着发布 Windows 支持的版本后，Mac 用户也要两端一起升级（与 0.1 → 0.2 时一样）。

#### 4.7.2 键码继续用 macOS 虚拟键码

线上统一编码保持 mac 虚拟键码，在 Windows 一侧转换。理由：
- Mac↔Mac 两端完全不用改，不会退化；mac 被控端直接用键码生成 CGEvent。
- mac 键码本身就是按物理位置定义的（和 PC 扫描码一样），不会因为键盘布局不同而错位，用作中间编码没有信息损失。
- 只需要一张“mac 键码 ↔ Windows 扫描码”对照表，放在 `sshr_proto::keymap`，被控端（mac→扫描码）和控制端（扫描码→mac）共用同一张表，双向转换在 Mac 上就能单测。
- 改用 USB HID 码之类的中立编码更干净，但要同时改 mac 的两端，换来的只是概念上的整洁。

对照表要点（`keymap.rs`，约 120 项）：字母、数字、符号、F1–F20、方向键、编辑键区、小键盘、修饰键；PC 键盘上 mac 没有的键按 Apple 的物理位置约定：PrintScreen ↔ F13（0x69）、ScrollLock ↔ F14（0x6B）、Pause ↔ F15（0x71，Pause 的扫描码序列特殊，单独处理或先不支持）、Insert ↔ `kVK_Help`（0x72）、NumLock ↔ `kVK_ANSI_KeypadClear`（0x47）、菜单键 ↔ `kVK_ContextualMenu`（0x6E）、ISO 键 ↔ `kVK_ISO_Section`（0x0A ↔ 0x56）；日文键：英数/かな ↔ 無変換/変換/かな（0x66/0x68 ↔ 0x7B/0x79/0x70）、¥ ↔ 0x7D、_ ↔ 0x73、小键盘逗号 ↔ 0x7E。扩展键用 `0xE0xx` 表示。

**控制端在 Windows 上的采集**（`client/src/input.rs`）：`to_scancode()` 在 Windows 上返回的是 PC 扫描码（扩展键带 `0xE000`），经 `keymap::win_scancode_to_mac` 转成 mac 键码再发送；mac 上继续直接用 `to_scancode()`（行为不变）。

**修饰键交换**（控制端负责，被控端只做一一对应）：控制端从 `HelloAck.host_os` 知道被控端系统，与本机系统“不同家族”时默认交换 Ctrl 与 Cmd/Win，让用户按自己习惯的复制粘贴键：

| 组合 | 物理键 → 发送的 mac 键码 → 被控端收到 |
| --- | --- |
| Mac → Windows | Cmd → `kVK_Control` → Ctrl；Control → `kVK_Command` → Win；Option → Alt |
| Windows → Mac | Ctrl → `kVK_Command` → Cmd；Win → `kVK_Control` → Control；Alt → Option |
| 同系统 | 不交换 |

交换逻辑是纯函数 `swap_modifiers(keycode, client_os, host_os, enabled)`，放在 `client/src/input.rs`，可在 Mac 上单测。主界面加开关“跨系统时交换 Ctrl 和 Cmd”（默认开，按主机记住）。注意：Windows 控制端交换后，被控 Mac 上的 Control 要用 Win 键发，而 Win 键在本机常被开始菜单截走（见下）；终端里的 Ctrl+C 这类场景用户可以临时关掉交换。默认值见第 9 节问题 2。

**Windows 控制端本机拦截的按键**：Win 键、Alt+Tab、Ctrl+Esc、Ctrl+Alt+Del 等由 Windows 先处理，不会到达窗口（与 mac 上 Cmd+Tab 相同的限制）。Alt+F4 会被系统转成关闭窗口：画面窗口收到 `CloseRequested` 时如果 Alt 正按着且刚收到 F4，就转发给被控端而不关闭窗口。低级键盘钩子（`WH_KEYBOARD_LL`）可以转发 Win 键等，列为后续可选。

### 4.8 构建与打包

#### 4.8.1 交叉编译检查

- 先修复本机 rustup stable 工具链，再 `rustup target add x86_64-pc-windows-msvc`（可选 `aarch64-pc-windows-msvc`）。
- 新增 `scripts/check-windows.sh`：`cargo xwin check --workspace --all-targets --target x86_64-pc-windows-msvc`，再跑 `cargo xwin clippy ... -- -D warnings`；`--arm64` 参数切到 aarch64。第一次运行 cargo-xwin 会下载 MSVC CRT 和 Windows SDK 到缓存目录（约 1 GB，需要接受微软许可，脚本里设 `XWIN_ACCEPT_LICENSE=1`）。
- `cargo xwin build --release` 也能在 Mac 上产出可运行的 `.exe`（打包用），但测试只能在 Windows 上跑（`cargo xwin test --no-run` 至少检查测试能编译）。
- 需要确认的编译点：`openh264-sys2` 用 clang-cl 交叉编译 C++ 源码（不带 nasm 汇编，性能略低；Windows 上本地编译可开汇编）；资源编译需要 `llvm-rc`（Homebrew 的 llvm 里有），见 4.8.3。

#### 4.8.2 产物形式

推荐 **NSIS 每用户安装包为主、zip 便携包为辅**：

- `sshr-<版本>-windows-x64-setup.exe`（NSIS）：`RequestExecutionLevel user`，安装到 `%LOCALAPPDATA%\Programs\SSHRemote\`（`SSHRemote.exe`、`sshr.exe`、`使用说明.txt`），开始菜单快捷方式，`HKCU\...\Uninstall` 卸载项；卸载程序先运行 `sshr.exe host uninstall`。升级安装前先 `sshr.exe host uninstall` 停掉旧服务（文件被占用时无法覆盖），装完如果之前启用过被控就重新 `host install`。
- `sshr-<版本>-windows-x64.zip`：同样两个 exe，给不想运行安装包的用户；被控端要求解压到上面的固定目录（主界面“启用被控”时检查，不在该目录就提示，或者提供“复制到标准位置并启用”按钮）。
- 选 NSIS 而不是 MSI：`makensis` 可以在 Mac 上用 Homebrew 安装并直接出包，整个出包流程在 Mac 上完成；WiX（MSI）、Inno Setup 都要在 Windows 上运行。每用户安装不需要管理员，和 Mac 版拖进“应用程序”的体验接近。
- 同时生成 `.sha256`。

#### 4.8.3 图标、资源、清单

- `scripts/make-icons.sh` 增加生成 `packaging/icons/Client.ico`：用 `sips` 从 `Client.png` 缩放出 16/24/32/48/64/128/256 像素 PNG，再用一个只依赖 Python 标准库的小脚本打成 ICO（PNG 压缩条目）；生成结果提交进仓库，构建时不需要运行。
- `packaging/windows/sshr.rc`：图标、版本信息（`VERSIONINFO`，版本号由 `build.rs` 从 `CARGO_PKG_VERSION` 填入）、清单。
- `packaging/windows/sshr.manifest`：`dpiAwareness = PerMonitorV2`、Common Controls v6（`TaskDialogIndirect` 需要）、`activeCodePage = UTF-8`、`supportedOS`（Windows 10/11）。
- `client/build.rs` 用 `embed-resource` 编译 rc，只在 Windows 目标上执行；交叉编译时它需要 `llvm-rc`，找不到就打印警告并跳过资源（编译检查仍能通过，正式出包时脚本要求必须有）。

#### 4.8.4 代码签名

- 不签名：浏览器下载的安装包会出现 SmartScreen“已保护你的电脑”，要点“更多信息 → 仍要运行”；截屏 + 注入输入的程序也更容易被杀毒软件误报。内部使用可以接受，README 写明。
- 正式发布推荐 **Azure Trusted Signing**（按月付费，证书由微软托管，可以在 Mac 上用 `jsign` 签名）；或者购买 OV 代码签名证书（现在都要求放在硬件令牌或云 HSM 里，同样用 `jsign`/`osslsigncode`）。EV 证书已经不再自动获得 SmartScreen 信誉，不值得多花钱。
- `package-windows.sh` 预留 `--sign` 参数：设置了签名配置就对两个 exe 和安装包签名。

#### 4.8.5 `scripts/package-windows.sh`

1. `cargo xwin build --release --target x86_64-pc-windows-msvc -p sshr-client`（产出 `sshr.exe`、`sshremote.exe` 后改名为 `SSHRemote.exe`）；
2. 检查 exe 带图标和清单（`llvm-readobj --coff-resources`）；
3. 生成 `使用说明.txt`（UTF-8 带 BOM，记事本能正确显示中文）；
4. 打 zip；`makensis -DVERSION=... packaging/windows/installer.nsi` 出安装包；
5. 可选签名；写 `.sha256` 到 `dist/`。

### 4.9 依赖

`windows = "0.62"` 加到 workspace 依赖，各 crate 在 `[target.'cfg(windows)'.dependencies]` 里只开自己需要的 feature：

| crate | features |
| --- | --- |
| proto（local_ipc、paths、dialog、process） | `Win32_Foundation`、`Win32_Security`、`Win32_Security_Authorization`、`Win32_Storage_FileSystem`、`Win32_System_Pipes`、`Win32_System_IO`、`Win32_System_Threading`、`Win32_System_Com`、`Win32_UI_Shell`、`Win32_UI_WindowsAndMessaging`、`Win32_UI_Controls` |
| clipboard | `Win32_Foundation`、`Win32_System_DataExchange`、`Win32_System_Memory`、`Win32_System_Ole`、`Win32_Graphics_Gdi`、`Win32_UI_WindowsAndMessaging` |
| host | `Win32_Foundation`、`Win32_Graphics_Dxgi`、`Win32_Graphics_Dxgi_Common`、`Win32_Graphics_Direct3D`、`Win32_Graphics_Direct3D11`、`Win32_Graphics_Gdi`、`Win32_UI_Input_KeyboardAndMouse`、`Win32_UI_WindowsAndMessaging`、`Win32_UI_HiDpi`、`Win32_System_Power`、`Win32_System_StationsAndDesktops`、`Win32_System_RemoteDesktop`、`Win32_System_Threading`、`Win32_Security`；后续硬件编码再加 `Win32_Media_MediaFoundation` |
| client | `Win32_Foundation`、`Win32_Security_Credentials`、`Win32_System_Threading`（单实例互斥量）、`Win32_UI_Shell` |

其他：
- `embed-resource`（client 的 build-dependency，只在 Windows 目标生效）。
- `png`：clipboard 在 Windows 目标上必选。
- `libc`：host 的 `libc` 依赖移到 `[target.'cfg(unix)'.dependencies]`（它在 Windows 上虽然能编译，但用到的 `getpeereid`、`statvfs` 没有）。
- 不新增 `keyring`、`interprocess`、`uds_windows`、`dirs`。

### 4.10 公共逻辑

- 本机通道（Unix socket / 命名管道、对端身份校验）→ `crates/proto/src/local_ipc/` → 阶段 2
- 目录、弹窗、子进程创建参数 → `crates/proto/src/{paths,dialog,process}.rs` → 阶段 3
- 键码对照表 → `crates/proto/src/keymap.rs` → 阶段 4
- 坐标换算、滚动累计、按键记录 → `crates/host/src/input_common.rs`（从 `macos/input_state.rs` 移出）→ 阶段 9
- 脏区“小变化”判断 → `crates/host/src/video/`（从 `macos/frame_info.rs` 移出）→ 阶段 8

### 4.11 备选方案

- **Windows 被控端用 SYSTEM 服务 + 会话代理**：能支持锁屏、UAC、登录界面，开机未登录也能连，但需要管理员安装、要处理会话切换和桌面切换、安全面更大。这次先用计划任务，后续有需求再做。
- **所有平台改用 Rust 实现的 SSH（russh）**：可以不依赖系统 ssh、统一 askpass，但 `~/.ssh/config`、ProxyJump、agent 都要重做，和“认证全交给系统 ssh”的原则冲突。
- **控制端 Windows 上用 Win32 原生界面**：现有 egui 界面已经跨平台，没必要。
- **截屏用 Windows.Graphics.Capture（WGC）**：能截单个窗口、在 Windows 10 1903+ 可用，但 1809 不支持，且会在被截的屏幕上显示黄色边框（关掉边框要 Windows 11）；DXGI Desktop Duplication 覆盖 1809 起所有版本，延迟更低。

## 5. 兼容性与上线

- 协议升到 3：旧版（0.2.x）和新版互连时提示“两端都升级”。发布说明里写明 Mac 用户也要两端一起升级。
- Mac 端行为：远端命令、socket 路径、LaunchAgent、钥匙串、菜单栏、键码全部不变；新增的只有协议字段、主界面“交换 Ctrl/Cmd”开关和“有连接时主界面改画质即时生效”。
- Windows 被控端前提：已安装并启动 OpenSSH Server（需要管理员一次性操作：设置 → 可选功能 → OpenSSH 服务器，然后在“服务”里把 `sshd` 设为自动并启动）；被控用户登录在本机桌面上（不是远程桌面会话）。管理员账户用密钥登录时，公钥要放在 `C:\ProgramData\ssh\administrators_authorized_keys`，而不是用户目录下的 `authorized_keys`（Win32-OpenSSH 的默认配置），README 写明。
- Windows 被控服务默认登录后自动启动（与 mac“不自动启动”不同，见第 9 节问题 1）。
- 卸载：安装包的卸载程序或 `sshr.exe host uninstall`；日志 `%LOCALAPPDATA%\sshr\logs` 保留；凭据管理器里的密码在“从最近连接移除主机”时删除，与 mac 相同。
- 离线激活码方案（`2026-12-02-offline-license.md`，尚未开发）如果先上线，Windows 的机器码需要另外定义（如注册表 `HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid`），两份方案开发时互相对齐。

## 6. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 本机 rustup stable 工具链损坏 | 所有阶段无法编译 | 阶段 1 先修复（`rustup toolchain uninstall stable && rustup toolchain install stable`），再 `rustup target add x86_64-pc-windows-msvc` |
| 本机只有 Mac，Windows 功能只能交叉编译检查 | 截屏、注入、剪贴板、计划任务、ssh.exe 行为无法在本机验证 | 每个 Windows 阶段的完成标准分成“Mac 上可完成”和“需 Windows 真机”两部分；真机准备好 sshd 后，大部分检查可以从 Mac 通过 ssh 远程执行（见第 7 节） |
| 命名管道同步句柄读写互相阻塞 | 连接卡死 | 必须用重叠 I/O（4.2.3），阶段 2 在 Windows 上用并发读写单测覆盖 |
| Windows 10 自带 OpenSSH（7.7/8.1）不支持 `SSH_ASKPASS_REQUIRE` | 主界面里密码登录、首次确认指纹不可用，或者 ssh 卡在隐藏控制台 | `DISPLAY` + `SSH_ASKPASS`；必要时 `DETACHED_PROCESS`；都不行就提示升级 OpenSSH 或用密钥；真机在 Win10 自带版本上测 |
| ssh 远端命令的工作目录不是用户主目录 | Windows 远端命令的相对路径失效 | 真机确认；不成立时改为在安装时写一个固定位置的启动脚本，或要求 `--remote-cmd` |
| cmd/PowerShell 找不到命令时的退出码与预期不同 | 远端系统自动判断失败 | 真机在 cmd、PowerShell 5.1、PowerShell 7 三种默认 shell 下确认；保留 `--remote-os` 和主界面手动选择 |
| DXGI 在双显卡笔记本、虚拟机（基本显示适配器）、远程桌面会话中失败 | 黑屏 | 按适配器重试；`check` 打印原因；虚拟机和 RDP 会话写进 README 的限制 |
| CPU 颜色转换 + openh264 帧率不够（4K 屏） | 高清/原画档卡顿 | 默认高清档上限 2560；真机测性能，不够时做 GPU VideoProcessor（阶段 13） |
| UIPI、UAC 安全桌面、锁屏 | 管理员窗口和 UAC 弹窗无法操作，锁屏无法解锁 | 文档写明；`HostNotice` 提示；是否以最高权限运行由用户决定 |
| 计划任务在普通用户下创建失败（组策略禁止、新建文件夹需要管理员） | 无法启用被控 | 任务放根目录；失败时显示 `schtasks` 原始输出；备选退回 HKCU Run 键 + 自行拉起 |
| 未签名 exe 被 SmartScreen 拦截、被杀毒软件误报 | 用户不敢装 | 文档说明；正式发布前签名（第 9 节问题 4） |
| `openh264-sys2`、`embed-resource` 在 cargo-xwin 下交叉编译不过 | Mac 上无法出 Windows 包 | 阶段 1 先验证；不行就在 Windows 机器上本地构建出包 |
| openh264 专利授权（自行编译不在 Cisco 授权范围） | 对外分发风险，与 mac 版相同 | 对外分发前换 Media Foundation 硬件编码（阶段 13） |
| winit 在 Windows 上 Alt 键、IME 行为 | Alt 组合键丢失或触发本机菜单 | 画面窗口不挂菜单栏；`set_ime_allowed(false)`；真机检查 Alt+Tab 之外的 Alt 组合 |

## 7. 测试方案

**Mac 上可以跑的（纯逻辑，所有平台都编译）：**
- `proto`：`keymap` 双向往返（每个 mac 键码转扫描码再转回相等）、扩展键标记、修饰键对照；`local_ipc::pipe_name_for` / `askpass_pipe_name`（只含合法字符、长度不超过 256、不同 SID/pid 不同）；Unix 版 `local_ipc` 现有全部测试（从 `server.rs` 迁过来）；askpass 长度前缀编解码；`Hello`/`HelloAck` v3 往返、旧版本号被拒。
- `host`：`render_task_xml`（转义、`ExecutionTimeLimit=PT0S`、触发器带 SID、参数顺序，对应 `install_plist.rs`）；`bgra_to_i420`（纯色、渐变、奇数源尺寸、缩放、90/180/270 旋转、stride 大于宽度）；`to_absolute` 坐标映射（负坐标显示器、多显示器、边界 0 和 65535）；滚轮像素折算；显示器排序（主屏第一）；`input_common` 迁移后的原有测试。
- `clipboard`：CRLF/LF 转换；DIB（24/32 位、自下而上、BI_BITFIELDS、alpha 全 0）↔ PNG 转换（纯函数部分）。
- `client`：`remote_command(RemoteOs::Windows)`、`remote_command(RemoteOs::MacOs)` 与现有字符串一致；远端系统判断（退出码 9009、`CommandNotFoundException`、正常失败不误判）；`swap_modifiers` 各组合；`prefs` 的 `remote_os` 行解析与旧文件兼容；字体路径选择。
- 每个阶段都跑 `cargo test --workspace` 和 `cargo clippy --workspace --all-targets -- -D warnings`（macOS），以及 `scripts/check-windows.sh`。

**需要在 Windows 上跑的：**
- 单测：`local_ipc` Windows 实现（ACL 只含本人 SID、其他用户无法连接需要第二个账户手工验证、并发读写不阻塞、`shutdown` 让阻塞的读返回、`FIRST_PIPE_INSTANCE` 报“已在运行”）；`WinClipboard` 读写（会改系统剪贴板，标 `#[ignore]`，手动执行）；凭据读写删。
- 集成测试（Windows 上 `cargo test --workspace`）：`host/tests/e2e.rs` 的 stdio 视频流、版本不一致、管道 + bridge 握手与会话替换（按平台换掉 unix 权限检查）；`client/tests/headless.rs`（`--command` 按平台拼 `cmd /C`，exe 名加 `.exe`）。
- 真机端到端（第 8 节各阶段列出），包括 Mac→Windows、Windows→Mac、Windows→Windows。

**需要人或 Windows 机器配合的事项：**
- 一次性准备（需要人、需要管理员）：一台 Windows 11 和一台 Windows 10（22H2，自带 OpenSSH 8.1）；装好 OpenSSH Server 并设为自动启动；把 Mac 的公钥加进去（管理员账户放 `administrators_authorized_keys`）；被控用户登录在本机桌面；最好有一台双显示器且缩放不同的机器、一台中文系统。
- 准备好以后，以下可以由 Mac 通过 ssh 远程完成：`scp` 拷 exe、运行 `sshr.exe host check`、`host install`、`schtasks /Query`、`sshr --headless --frames 60 win-box`、把收到的帧解码成 PNG 检查画面内容、在 Windows 上跑 `cargo test`（如果装了 Rust）。
- 必须有人在 Windows 机器前完成的：从开始菜单打开主界面看界面和中文字体；SmartScreen 提示；物理键盘输入（中英文、组合键、Alt+F4）；多显示器、旋转屏、改缩放；UAC 弹窗和锁屏时的表现；注销重新登录后服务自动启动；剪贴板与本机应用（记事本、画图、浏览器、微信截图）之间的复制粘贴。

## 8. 开发计划

每个阶段结束时 macOS 上 `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings` 必须通过；从阶段 1 起 `scripts/check-windows.sh` 的通过范围逐步扩大，到阶段 5 起要求整个 workspace 通过。标【真机】的检查需要 Windows 机器，不阻塞下一阶段的开发，但发布前必须全部完成。

- [x] 阶段1：工具链与 Windows 编译检查基线
  - 目标：修好本机工具链，建立交叉编译检查脚本，弄清楚当前代码在 Windows 目标上哪里编译不过。
  - 改动文件：`scripts/check-windows.sh`（新）、`scripts/common.sh`、`crates/host/Cargo.toml`（`libc` 改为 unix 目标）、`crates/client/Cargo.toml`（`egui-wgpu` 的 mac feature 移到 mac 依赖段）、`crates/proto/src/lib.rs`（doctest 改为泛型）。
  - 完成标准：`rustup target list --installed` 列出 `x86_64-pc-windows-msvc`；`scripts/check-windows.sh -p sshr-proto -p sshr-clipboard` 通过（这两个 crate 现在只差 `transport.rs` 的 `UnixStream`，本阶段先用 `cfg(unix)` 隔离）；host、client 的编译错误清单记录在本方案的阶段进展里；确认 `openh264-sys2` 能用 cargo-xwin 编译；macOS 测试和 clippy 全过。
  - 进展：
    - 工具链：`rustup target list --installed` 含 `x86_64-pc-windows-msvc`；cargo-xwin 已装；`scripts/common.sh` 新增 `use_llvm_tools`（把 Homebrew llvm 的 `clang-cl`、`llvm-rc` 放进 PATH）和 `windows_target`。
    - `scripts/check-windows.sh -p sshr-proto -p sshr-clipboard` 通过（check + clippy `-D warnings`）；`transport.rs` 的 `UnixStream` 实现和三个 socket 测试用 `cfg(unix)` 隔离。
    - `cargo xwin build -p openh264-sys2 --target x86_64-pc-windows-msvc` 通过（clang-cl 编译 C++ 源码，不带汇编）。
    - macOS 上 `cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo test --workspace` 除下面说明的计时类测试外全过。顺带修了 `askpass::private_dir` 并发测试下目录名可能重复的问题（加进程内序号）。
    - 本机会话里的计时限制：本次开发所在会话的进程计时器被系统限流（33 ms 的 sleep 实际约 170 ms），`host/tests/e2e.rs::stdio_streams_video`（要求 10 秒内 ≥200 帧）稳定失败，`clipboard` 的 `worker` 两个计时测试偶发失败；未改动的 HEAD 上同样失败，与本阶段改动无关，需要在普通终端里复跑确认。另外 `TMPDIR` 路径过长时 askpass 测试的 socket 路径会超过 `SUN_LEN`，跑测试时用 `TMPDIR=/tmp`。
    - Windows 目标上 `sshr-host` 编译错误（`cargo xwin check -p sshr-host --all-targets`，第一轮共 26 个，lib test 29 个；修掉后编译器可能报出后续错误）：
      - `server.rs`：`libc`（`getpeereid` 等）未链接；`std::os::unix`、`std::os::fd` 不存在；`PermissionsExt::{mode,from_mode}`、`DirBuilderExt::mode`、`MetadataExt::{uid,dev,ino,mtime,mtime_nsec}`、`FileTypeExt::is_socket`、`Stdin/Stdout::as_fd` 不可用 → 阶段 2（local_ipc）、阶段 3（paths）处理。
      - `bridge.rs`：`std::os::unix::net`、`std::os::fd`、`Stdin/Stdout::as_fd` → 阶段 2。
      - `session.rs`：`std::os::unix` → 阶段 2。
      - `cli.rs:67`：非 macOS 下 `service_prefix` 未使用（警告，clippy 下会变成错误）→ 阶段 6。
    - `sshr-client` 依赖 `sshr-host` 的 lib，编译在 host 处中止，自身错误还看不到。按源码检查预计会出错的地方：`keychain.rs`（无条件使用 `security_framework`）、`askpass.rs`（`std::os::unix::{fs,net}`）；`fonts.rs`、`prefs.rs` 能编译但路径写死为 macOS → 阶段 2、3、5 处理。`aspect`、`menu`、`reopen`、`host_service` 已有非 macOS 分支。

- [x] 阶段2：本机中转模块 local_ipc
  - 目标：把 Unix socket 相关代码收进 `sshr_proto::local_ipc`，加上 Windows 命名管道实现；host 的 serve/bridge/session 和 client 的 askpass 改用它。
  - 改动文件：`crates/proto/src/local_ipc/{mod,unix,windows}.rs`（新）、`proto/src/transport.rs`、`proto/Cargo.toml`；`crates/host/src/{server,bridge,session}.rs`、`host/tests/e2e.rs`；`crates/client/src/askpass.rs`。
  - 完成标准：macOS 上原 `server.rs` 的权限/残留 socket/对端 uid 测试迁移后全部通过，e2e 的 socket + bridge 握手与会话替换通过，askpass 单测通过（长度前缀）；`pipe_name_for` 等纯函数单测通过；`scripts/check-windows.sh -p sshr-proto` 通过，`cargo xwin test -p sshr-proto --no-run --target x86_64-pc-windows-msvc` 能编译 Windows 管道测试。【真机】`cargo test -p sshr-proto` 中管道并发读写、`shutdown`、`FIRST_PIPE_INSTANCE` 测试通过；用第二个 Windows 账户连接管道被拒绝。
  - 进展：
    - 新增 `sshr_proto::local_ipc`（`mod.rs` 公共部分，`unix.rs` 搬入原 `server.rs` 的 socket 目录/残留 socket/对端 uid 逻辑和测试，`windows.rs` 命名管道）；`transport.rs` 的 `impl ShutdownWrite for UnixStream` 移入 `unix.rs`。host 的 `server`（`socket_path()` 改为 `endpoint()`）、`bridge`、`session`、`install`（取路径）和 client 的 `askpass`（4 字节大端长度前缀）改用它；e2e 的 socket 测试按平台拆出权限检查。
    - Windows 实现：SDDL `D:P(A;;GA;;;<SID>)`、`FIRST_PIPE_INSTANCE`（报 already running）、`PIPE_REJECT_REMOTE_CLIENTS`、两端按 SID 校验对端、重叠 I/O（每个句柄读写各用自己的事件）、`ERROR_PIPE_BUSY` 时 `WaitNamedPipeW` 重试 2 秒、客户端用 `SECURITY_IDENTIFICATION` 打开。
    - 与 4.2 的出入：①私有通道用 `LocalListener::bind_private(tag)` 一步完成（Unix 上要连同 0700 目录一起清理），没有单独的 `private_endpoint`；②`accept` 的取消统一用 `Canceller`（Unix 自连一次唤醒，Windows 用取消事件 + `CancelIoEx`）；③`shutdown()` 只用停止事件取消挂起的读写，不调 `DisconnectNamedPipe`，因为它会丢掉对端还没读走的数据（告别消息）；连接在最后一个句柄关闭时断开，对端先读完剩余数据再读到 EOF。`shutdown_read()` 在两个平台上都只停读，`session.rs` 的两步收尾不变。
    - 验证：macOS `cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 除已知的计时测试（`stdio_streams_video`、clipboard worker）外全过，含迁移后的 local_ipc 测试、e2e `socket_bridge_handshake_and_replacement`、askpass 测试、管道名纯函数测试；`scripts/check-windows.sh -p sshr-proto` 通过；`cargo xwin test -p sshr-proto --no-run` 能编译出 Windows 测试。附带结果：`cargo xwin check -p sshr-host --all-targets` 已能通过，只剩 `cli.rs` 的 `service_prefix` 未使用警告（阶段 6）；client 目前只卡在 `keychain.rs`。
    - Windows 上暂不写构建指纹文件（管道旁没有目录），等阶段 3 的 `paths` 提供数据目录后补上。
    - 待真机验证：`cargo test -p sshr-proto` 中管道测试（双向收发、并发读写不阻塞、`shutdown` 让阻塞的读返回、关闭后对端先读完数据再 EOF、`FIRST_PIPE_INSTANCE` 报 already running、连续 accept、取消 accept）；Windows 上 e2e 的管道 + bridge 握手与会话替换；用第二个 Windows 账户连接管道被拒绝。

- [x] 阶段3：目录、弹窗、子进程参数
  - 目标：去掉代码里写死的 `$HOME/Library/...`、`osascript`、子进程弹控制台窗口的问题。
  - 改动文件：`crates/proto/src/paths.rs`、`process.rs`（新）、`proto/src/dialog.rs` → `dialog/{mod,macos,windows}.rs`；`crates/host/src/{logging,server,cli}.rs`、`host/src/install.rs`（`Layout` 改用 `paths`）；`crates/client/src/{prefs,remote}.rs`。
  - 完成标准：macOS 上所有路径与原来一字不差（加单测对比原路径）；dialog 现有测试通过；`scripts/check-windows.sh -p sshr-proto` 通过。【真机】`MessageBoxW`、`TaskDialogIndirect` 弹窗中文显示正常、按钮文字正确。
  - 验证：macOS `cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 全过（含 `paths::current_dirs_match_the_original_home_paths` 对比原路径、dialog 原有测试）；`scripts/check-windows.sh -p sshr-proto --all-features` 通过（脚本新增 `--all-features` 以覆盖 `dialog` feature）。改动：`proto/src/{paths,process}.rs`、`proto/src/dialog/{mod,macos,windows}.rs`、`local_ipc/unix.rs`（`host_endpoint` 用 `paths`）；host `logging.rs`、`server.rs`（`build_stamp_path` 改收 `Endpoint`，Windows 上写 `%LOCALAPPDATA%\sshr\host.build`，只给默认管道写）、`install.rs`（`Layout` 用 `paths`）、`cli.rs`；client `prefs.rs`、`remote.rs`（`configure_background`）。`confirm` 在 Windows 上运行时加载 `TaskDialogIndirect`，没有 Common Controls v6 时退回 `MessageBoxW(MB_OKCANCEL)`。

- [x] 阶段4：协议 v3 与键码对照表
  - 目标：`Hello.client_os`、`HelloAck.host_os/host_version`、`HostNotice`；`keymap` 双向对照表；控制端修饰键交换的纯逻辑。
  - 改动文件：`crates/proto/src/{message,lib,keymap}.rs`；`crates/host/src/session.rs`（填 `host_os`）；`crates/client/src/{session,input}.rs`；相关测试。
  - 完成标准：`PROTO_VERSION = 3`；`keymap` 往返测试覆盖全部条目；`swap_modifiers` 各组合单测通过；mac→mac 用 `sshr --headless --command "sshr host serve --stdio --fake-capture"` 仍能解码；旧版本号握手被拒的 e2e 通过。
  - 验证：`cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 全过（proto 57、e2e 5、headless 3；`headless_decodes_frames_from_sshr_host_subcommand` 即 mac→mac `--command "sshr host serve --stdio --fake-capture"` 解码）；`scripts/check-windows.sh -p sshr-proto --all-features` 通过。改动：`proto/src/{message,lib,frame,keymap}.rs`（`Os`、`NoticeKind`、`HostNotice`、`PROTO_VERSION=3`；`keymap` 119 项一对一 + 只用于 Win→mac 的别名 PC F13/F14、カタカナ）、host `session.rs`、`tests/e2e.rs`、client `session.rs`、`input.rs`（`swap_modifiers`）、`view.rs`（按 `host_os` 交换，开关先固定为开；`CaptureBlocked` 时标题提示）、`headless.rs`。补充：被控端 `FrameReader::with_version_probe()` 用 `peek_hello_version` 读出解不开的旧/新版 Hello 的版本号，回“upgrade both sides”的 Error（e2e `version_2_hello_gets_error`）；旧版被控端那一侧无法补救，只会断开。Pause 不映射；mac F13/F14 发到 Windows 用 PrintScreen/ScrollLock。

- [x] 阶段5：控制端 Windows 可编译可运行
  - 目标：`sshr-client` 在 Windows 目标上编译通过，Windows 控制端能连接 Mac 被控端（Windows → Mac）。
  - 改动文件：`crates/client/src/keychain/{mod,macos,windows}.rs`、`fonts.rs`、`app.rs`（关闭即退出、单实例）、`input.rs`（扫描码 → mac 键码、交换修饰键）、`view.rs`（Alt+F4）、`cli.rs`（`--remote-os`、`--ssh-program`、`remote_command`、远端系统判断、`cmd /C`）、`launcher.rs`、`session.rs`（判断失败后重连）、`prefs.rs`（`remote_os` 行）、`home.rs`（交换开关、有连接时改画质即时生效、文字）、`host_service.rs`（Windows 分支先显示“本机被控将在后续版本提供”）、`src/bin/sshremote.rs`（新）、`Cargo.toml`；`client/tests/headless.rs`、`tests/common/mod.rs`。
  - 完成标准：`scripts/check-windows.sh -p sshr-client` 通过；`cargo xwin build --release -p sshr-client` 产出两个 exe；macOS 测试全过，Mac 上远端命令字符串与原来一致（单测）。【真机】Windows 11 上：主界面中文正常；用密钥连接 Mac 被控端，画面、鼠标、键盘（Ctrl+C/V 在 Mac 上复制粘贴）正常；密码登录和首次确认指纹在 Win11 自带 OpenSSH 上可用，在 Win10 自带 OpenSSH 上可用或给出升级提示；命令行 `sshr.exe user@mac` 可用；关闭主界面进程退出。
  - 验证：`cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 全过（`mac_remote_command_is_unchanged` 逐字对比原远端命令）；`scripts/check-windows.sh`（整个 workspace）通过；`cargo xwin build --release -p sshr-client` 产出 `sshr.exe`（控制台）和 `sshremote.exe`（图形，`llvm-readobj` 确认子系统）。改动：client 入口移到 `lib.rs`，`main.rs` 与 `bin/sshremote.rs` 共用；`keychain/{mod,macos,windows}.rs`；`fonts.rs`（`windows_plan`）；`input.rs`（扫描码 → mac 键码）；`view.rs`（交换开关按主机、Alt+F4 转发）；`cli.rs`（`--remote-os`、`--ssh-program`、`remote_command`、`cmd /S /C`）；`remote.rs`（`TransportCommand`、`ssh -V` 日志）；`app.rs`（关闭即退出、判断为 Windows 后重连一次、按 `host_os` 更新记录、主界面改画质即时生效）；`single_instance.rs`（新）；`launcher.rs`、`prefs.rs`（`remote_os`、`swap_modifiers` 行）、`home.rs`/`widgets.rs`/`banner.rs`（交换开关、系统标记、文字）、`host_service.rs`、`askpass.rs`（`DISPLAY=sshr`）、`tests/common`；附带 `local_ipc::current_user_sid()`、host `cli.rs` 的 `service_prefix` 警告。与方案的出入：退出码除 9009 外也接受 49（mac 的 ssh 把退出码截成低 8 位）；单实例只在主界面模式生效；headless 模式不自动重连。待真机：字体、键盘、Alt+F4、Win10/11 自带 OpenSSH 的 askpass、凭据、单实例前台、远端系统自动判断。已知：`cli.rs`/`remote.rs`/`session.rs` 部分单测直接调用 `/bin/sh`，在 Windows 上跑不起来（阶段 6 加 cfg）。

- [x] 阶段6：被控端 Windows 骨架与常驻安装
  - 目标：`sshr host serve/bridge/check/install/uninstall` 在 Windows 上可用（画面先用假采集源），主界面“本机被控”面板的 Windows 版本。
  - 改动文件：`crates/host/src/windows/{mod,session,power,dpi}.rs`（新）、`host/src/install/{mod,macos,windows}.rs`（由 `install.rs` 拆出）、`host/src/{lib,cli,server}.rs`（构建指纹）、`host/src/platform/mod.rs`、`host/Cargo.toml`；`crates/client/src/host_service.rs`、`home.rs`；`host/tests/install_task.rs`（新）。
  - 完成标准：`render_task_xml` 单测通过；macOS 的 `install_plist.rs` 和 LaunchAgent 行为不变；`scripts/check-windows.sh` 整个 workspace 通过。【真机】`sshr.exe host install` 后 `schtasks /Query /TN "SSHRemote Host (<用户>)"` 显示运行中，`host check` 输出会话、桌面、显示器信息；Mac 上 `sshr --headless --frames 60 --remote-cmd '.\AppData\Local\Programs\SSHRemote\sshr.exe host' win-box`（被控端此时用 `--fake-capture` 安装）返回 0；注销重新登录后服务自动运行；`host uninstall` 后任务和管道都消失；`cmd` 和 PowerShell 两种默认 shell 下远端系统自动判断都能成功。
  - 验证：`cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 全过（含新 `install_task.rs` 5 个、`install_plist.rs`；clipboard worker 计时测试在并行全量跑时偶发失败，clipboard 未改动，单独重跑通过）；`scripts/check-windows.sh`（整个 workspace）通过；`cargo xwin test --workspace --no-run` 能编译全部测试。改动：`host/src/install/{mod,macos,windows}.rs` + `install/windows/service.rs`（schtasks + UTF-16 XML，`render_task_xml` 纯函数在所有平台编译；服务 exe 优先同目录 `SSHRemote.exe`）；`host/src/windows/{mod,session,power,dpi,displays}.rs`（`WinPlatform`，画面暂用假采集源，注入为空实现；显示器列表本阶段用 GDI，只给 `check`）；`platform/mod.rs`、`cli.rs`（Windows `check`、install/uninstall）、`logging.rs`（panic 写日志）、`session.rs`（没发 Hello 就断开的连接只记 debug）；`proto/local_ipc` 新增 `endpoint_exists`（`WaitNamedPipeW`，主界面刷新状态不再连管道）；client `host_service.rs`/`home.rs`（检查项列表、Windows 启用/停止被控、`ms-settings:optionalfeatures`）；client 里调用 `/bin/sh` 的单测加 `#[cfg(unix)]`。已知：设置 `SSHR_SOCKET` 为非默认管道时 Windows 的 install/check 任务行不可用（只影响测试和多实例）。

- [x] 阶段7：被控端截屏与编码
  - 目标：DXGI Desktop Duplication 采集 + BGRA→I420 + openh264，Mac 能看到 Windows 画面。
  - 改动文件：`crates/host/src/windows/{displays,capture,convert}.rs`（新）、`host/src/video/`（脏区判断移入）、`host/src/macos/frame_info.rs`、`host/src/windows/mod.rs`。
  - 完成标准：`convert.rs`、显示器排序单测在 Mac 上通过；macOS 采集行为不变。【真机】`sshr host serve --stdio` 10 秒内输出的帧拼成 `.h264` 后 `ffprobe` 识别正确、抽帧与桌面一致；Mac → Windows 窗口模式 1080p 屏幕 30 fps；改分辨率、旋转屏幕、打开 UAC 弹窗再关闭后画面自动恢复；第二块显示器（`--display 1`）可用；记录 1080p/1440p/4K 下的 CPU 占用和实际帧率。
  - 验证：`cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 全过（host lib 新增 convert 11、displays 排序 4、change 1，mac 采集原有测试不变）；`scripts/check-windows.sh`（整个 workspace）通过；`cargo xwin test --workspace --no-run`、`cargo xwin build --release -p sshr-client` 通过。改动：`host/src/windows/{capture,convert,platform}.rs`（新；`DuplicationSource`、`bgra_to_i420`、`WinPlatform` 移入 platform.rs）、`windows/displays.rs`（改用 DXGI，`monitor_at` 给阶段 8 用）、`video/change.rs`（`is_minor_change` 从 `macos/frame_info.rs` 移出共用）、`platform/mod.rs`/`media.rs`/`fake_source.rs`/`macos/capture.rs`（`FrameSource::start` 增加 `Notices` 参数，用于发 `CaptureBlocked`/`CaptureResumed`）、`cli.rs`、`Cargo.toml`。与方案的出入：staging 纹理只用一个（复制后立即读取）；小变化面积 = 脏区 + 移动区域目标面积；旋转方向按微软示例推断，需真机确认。待真机：ffprobe 抽帧、1080p 30 fps、旋转/改分辨率/UAC/锁屏恢复、`--display 1`、HDR 与 Win10 回退、双显卡、1080p/1440p/4K 的 CPU 与帧率记录。

- [x] 阶段8：被控端键鼠注入
  - 目标：SendInput 注入鼠标、滚轮、键盘，`release_all`。
  - 改动文件：`crates/host/src/windows/input.rs`（新）、`host/src/input_common.rs`（从 `macos/input_state.rs` 移出共用部分）、`host/src/macos/{input,input_state}.rs`。
  - 完成标准：`to_absolute`、滚轮折算、按键记录单测通过；macOS 原有 `input_state` 测试迁移后全过。【真机】Mac → Windows：移动、单击、双击、右键、拖拽窗口、纵横滚动方向正确；中英文输入（被控端输入法）；Cmd+C/V 复制粘贴、Cmd+A、Option+Tab 之外的 Alt 组合；多显示器（含左侧负坐标、不同缩放）点击位置准确；控制端窗口失焦后被控端无卡键；Windows → Windows 同样检查一遍。
  - 验证：`cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 全过（host lib 含 `input_common` 6、`macos::input_state` 3、`windows::input` 6）；`scripts/check-windows.sh`（整个 workspace）通过；`cargo xwin test --workspace --no-run` 通过。改动：`host/src/input_common.rs`（新，从 `macos/input_state.rs` 移出 `DisplayRect`、`normalized_to_global`、`ScrollAccumulator`、`InputState`）、`macos/{input,input_state}.rs`（只改调用方式）、`windows/input.rs`（`to_absolute`、`WheelConverter`、扫描码，所有平台编译）、`windows/input/sendinput.rs`（`WinInjector`）、`windows/{mod,platform,power}.rs`。与方案的出入：`to_absolute` 用 `ceil(offset*65536/w)`（上限 65535），保证 Windows 截断后落回原像素；`release_all` 按 mac 实际顺序（鼠标按键 → 普通键 → 修饰键）一次 `SendInput` 发出；横向滚轮取反；显示器变化时最多 2 秒内重新取坐标。方案外：mac 的 `MacInjector` 在会话期间改分辨率/排列后不更新坐标范围（未改）。

- [x] 阶段9：Win32 剪贴板
  - 目标：`WinClipboard` 后端，Windows 两端的文本和图片同步。
  - 改动文件：`crates/clipboard/src/windows.rs`（新）、`clipboard/src/{lib,native,test_support}.rs`、`clipboard/Cargo.toml`。
  - 完成标准：CRLF 转换、DIB↔PNG 单测在 Mac 上通过；macOS 剪贴板测试不变。【真机】Mac ↔ Windows、Windows ↔ Windows：中文文本双向 1 秒内同步；Windows 截图工具截图、浏览器复制图片能在 Mac 粘贴；Mac 截图能粘贴到 Windows 的画图和微信；5 MB 图片传输期间画面不停顿；`#[ignore]` 的剪贴板读写测试在 Windows 上手动执行通过。
  - 验证：`cargo clippy --workspace --all-targets -- -D warnings` 通过；`TMPDIR=/tmp cargo test --workspace` 全过（clipboard 26 个，含 dib 10、newline 3、`FakeClipboard::shared`、`busy_read_is_retried_and_other_errors_are_not`；macOS 剪贴板测试未改）；`scripts/check-windows.sh`（整个 workspace）通过；`cargo xwin test --workspace --no-run` 通过。改动：`clipboard/src/windows.rs`（`WinClipboard`，仅消息窗口、`OpenClipboard` 重试、"PNG"/`CF_DIBV5`/`CF_DIB`、两个只在 Windows 编译的 `#[ignore]` 读写测试）、`dib.rs`、`newline.rs`（纯函数，Windows 与测试构建编译）、`native.rs`（Windows 分支；`SSHR_PASTEBOARD` 时用进程内 `FakeClipboard::shared`）、`backend.rs`/`engine.rs`（新增 `ClipboardBusy`，读取时剪贴板忙不更新 `seen_count`，下一轮重读）、`test_support.rs`、`Cargo.toml`、client `tests/headless.rs`。Windows 控制端经 `spawn_native` 自动使用 `WinClipboard`。不支持 16/8 位 DIB；写入时剪贴板忙仍按原逻辑放弃这一份。

- [x] 阶段10：打包、图标与文档
  - 目标：在 Mac 上产出 Windows 安装包和 zip；README 增加 Windows 章节。
  - 改动文件：`scripts/package-windows.sh`（新）、`scripts/make-icons.sh`、`scripts/make-ico.py`（新）、`packaging/icons/Client.ico`（新）、`packaging/windows/{sshr.rc,sshr.manifest,installer.nsi}`（新）、`crates/client/build.rs`（新）、`README.md`、`.gitignore`。
  - 完成标准：`scripts/package-windows.sh` 生成 `dist/sshr-<版本>-windows-x64-setup.exe`、`.zip` 和 `.sha256`；`llvm-readobj --coff-resources` 显示两个 exe 都有图标和清单；`bash -n scripts/*.sh` 通过；macOS 的 `scripts/package.sh` 不受影响。【真机】安装包在普通用户下无需管理员即可安装、开始菜单图标正常、卸载干净（任务、文件、卸载项）；覆盖安装升级后服务指向新版本。
  - 验证：`scripts/package-windows.sh` 生成 `dist/sshr-0.2.1-windows-x64-setup.exe`（约 8.7 MiB）、`dist/sshr-0.2.1-windows-x64.zip`（约 12 MiB）和各自的 `.sha256`；脚本里 `llvm-readobj --coff-resources` 确认两个 exe 都有图标（7 个尺寸）、VERSIONINFO、清单；`makensis -WX` 无警告；`bash -n scripts/*.sh` 通过；`RC=/nonexistent/llvm-rc cargo xwin check -p sshr-client` 跳过资源并给出警告；macOS clippy、`TMPDIR=/tmp cargo test --workspace` 通过（clipboard worker 计时测试并行跑偶发失败，单独重跑 26 个全过）；`scripts/check-windows.sh` 通过；mac 的 `scripts/package.sh` 只做了 `bash -n`（build.rs 在非 Windows 目标直接返回）。改动：`scripts/{make-ico.py,package-windows.sh}`（新）、`scripts/make-icons.sh`（`--ico-only`）、`packaging/icons/Client.ico`、`packaging/windows/{sshr.rc,sshr.manifest,installer.nsi}`、`crates/client/build.rs` + `embed-resource 3.0.12`、`README.md`（Windows 章节；顺带把 mac 编码说明改为硬件编码）。签名用环境变量 `SSHR_WINDOWS_SIGN_COMMAND`。附带：控制端 Windows 上优先用 `%ProgramFiles%\\OpenSSH\\ssh.exe`（winget 装的新版），其次系统自带。

- [ ] 阶段11：真机全组合验证与收尾
  - 目标：按第 7 节手工清单把四种组合走一遍，修复发现的问题；README 常见问题补齐（OpenSSH 安装、管理员公钥位置、锁屏/UAC 限制、SmartScreen）。
  - 改动文件：视问题而定；`README.md`。
  - 完成标准：【真机】Mac→Mac 回归（画面、键鼠、剪贴板、画质切换、启用/停止被控）无退化；Mac→Windows、Windows→Mac、Windows→Windows 清单全部通过；Win10 与 Win11 各走一遍；结果记在本阶段的进展里。

- [ ] 阶段12：aarch64 编译检查（可选）
  - 目标：`aarch64-pc-windows-msvc` 编译通过，必要时出包。
  - 改动文件：`scripts/check-windows.sh`、`scripts/package-windows.sh`。
  - 完成标准：`scripts/check-windows.sh --arm64` 通过。【真机】有 ARM 设备时跑一遍阶段 11 的 Windows 被控清单。

- [ ] 阶段13：GPU 颜色转换与硬件编码（可选）
  - 目标：`ID3D11VideoProcessor` 完成缩放、旋转、BGRA→NV12；Media Foundation H.264 硬件编码通过 `Platform::encoder_factory` 接入，不可用时退回 openh264。
  - 改动文件：`crates/host/src/windows/{gpu_convert,mf_encoder}.rs`（新）、`windows/{capture,mod}.rs`、`host/Cargo.toml`。
  - 完成标准：Mac 上编译检查通过。【真机】4K 屏原画档 30 fps、CPU 占用明显低于阶段 7 记录的数值；在无硬件编码的虚拟机上自动退回 openh264。

## 9. 需要用户决定的问题

> 2026-12-13 用户确认：以下 9 条全部按推荐执行。

1. **Windows 被控服务是否登录后自动启动？** Mac 版是“不自动启动，重启后要再点一次启用被控”。推荐：Windows 上登录后自动启动（Windows 经常因为更新重启，每次都要人去点一次不现实），主界面“停止被控”会删除计划任务，用户随时可以关。
2. **跨系统时是否默认交换 Ctrl 和 Cmd/Win？** 推荐：默认交换（Mac 用户控制 Windows 时按 Cmd+C 复制，Windows 用户控制 Mac 时按 Ctrl+C 复制），主界面按主机可关闭。代价是 Windows 控制 Mac 时，Mac 的 Control 键要用 Win 键发，而 Win 键常被本机开始菜单截走，终端里 Ctrl+C 这类操作需要临时关掉交换。
3. **Windows 产物形式？** 推荐：NSIS 每用户安装包为主（无需管理员、装到 `%LOCALAPPDATA%\Programs\SSHRemote`、整个出包流程可在 Mac 上完成），同时提供 zip 便携包。不选 MSI：只能在 Windows 上构建，且默认是全机安装需要管理员。
4. **代码签名？** 推荐：内部试用阶段不签名，README 说明 SmartScreen 怎么放行；对外发布前接入 Azure Trusted Signing（费用低、Mac 上用 jsign 即可签）。需要用户决定是否申请以及以个人还是公司名义。
5. **Windows 控制端的画质/帧率切换放在哪里？** 推荐：画面窗口不挂菜单栏（Alt 键会被菜单栏截走），改为在主界面调整并对当前连接即时生效（Mac 上也一并支持）。备选是给画面窗口加 muda 菜单栏或快捷键弹出菜单，代价是占用 Alt 或某个快捷键。
6. **Windows 上出两个可执行文件（`SSHRemote.exe` 图形程序 + `sshr.exe` 命令行程序）是否可以？** 推荐：可以，这是 Windows 上同时支持“从开始菜单打开不弹黑框”和“命令行能看到输出、sshd 能调用”的常规做法（类似 `python.exe` / `pythonw.exe`）。
7. **被控服务是否以最高权限运行？** 推荐：默认普通权限。最高权限可以操作管理员权限的窗口，但启用时需要管理员确认，而且 UAC 弹窗和锁屏仍然无法操作；可以在“本机被控”里做成一个可选项，后续再加。
8. **协议升到 v3，发布后 Mac 用户必须两端一起升级，是否接受？** 推荐：接受。用户量小，0.1→0.2 时也是这样处理的；不升级版本号就无法在握手中告诉控制端被控端是什么系统。
9. **首版是否发布 aarch64（Windows on ARM）？** 推荐：首版只发 x86_64，aarch64 只做编译检查（阶段 12），有 ARM 设备可以测试后再发。

## 修复记录

| 缺陷 | 原因 | 改动 | 提交 |
| --- | --- | --- | --- |
| 命令行模式 `sshr.exe user@host` 不能输密码、确认指纹 | `configure_background` 无条件加 `CREATE_NO_WINDOW` | 只有当前进程没有控制台时才加（`proto/src/process.rs`） | 9aeb64b |
| 热插拔或改显示器排列后点击落到另一块屏 | 注入按序号找显示器，采集按设备名 | `WinInjector` 记住设备名，`displays::monitor_named` | 9aeb64b |
| Mac↔Windows 之间 Caps Lock 切换不对 | 两端 winit 上报 Caps Lock 的方式不同 | `input_common::caps_lock_keys` 按 `client_os` 转换，`media.rs` 接入 | 9aeb64b |
| 服务进程退出后计划任务不重新拉起 | `RestartOnFailure` 只管启动失败 | `render_task_xml` 加每 5 分钟重复的 `TimeTrigger`（配合 `IgnoreNew`） | 9aeb64b |
| 升级时 `sshr.exe` 被占用会写入失败 | 安装包只检查 `SSHRemote.exe` | `installer.nsi` 两个 exe 都检查；打包时 makensis 加 `-WX` | 9aeb64b |
| Mac 上 `sshr` 首次连接失败时窗口立刻关闭 | 判断要重连时没看退出码 | 只有判断为 Windows 时才不停留（`client/src/app.rs`） | 9aeb64b |
| 非控制台会话里一直提示“锁屏或 UAC” | 所有 `E_ACCESSDENIED` 都发 `CaptureBlocked` | 不在活动控制台会话时只记 warn（`windows/capture.rs`） | 9aeb64b |
| UTF-16 转换、exe 文件名多处重复实现 | 各阶段分别实现 | 合并到 `sshr_proto::win_str`、`paths::WINDOWS_{GUI,CONSOLE}_EXE` | 9aeb64b |
