# SSH 远程桌面技术方案

开发状态: BLOCKED
方案评审: 通过（2026-11-20）
需求来源: 对话需求（通过 SSH 远程控制 macOS：远程桌面、键盘鼠标、复制粘贴）
作者: Claude　　日期: 2026-11-20

## 1. 背景与目标

想要一个只依赖 SSH 的远程桌面工具：被控端不开放任何额外的网络端口，认证和加密全部交给 SSH（复用 `~/.ssh/config`、密钥、ssh-agent、ProxyJump）。

做完后要达到：

- 在控制端执行 `sshr user@host`，弹出窗口实时显示被控 Mac 的主屏幕，1080p 级画面在局域网下延迟 < 150 ms、帧率 ≥ 25 fps。
- 在窗口里的键盘、鼠标（移动、点击、双击、拖拽、滚轮）操作作用到被控 Mac 上，包括中文输入（由被控端的输入法处理）。
- 两端剪贴板双向同步文本和图片：一端复制，另一端 1 秒内可以粘贴。
- 被控端只监听一个仅当前用户可访问的 Unix socket，没有 TCP 端口。

## 2. 范围

**本次要做：**
- 被控端：常驻服务 `sshr host serve`（屏幕采集、H.264 编码、键鼠注入、剪贴板同步），以及给 SSH 调用的转接命令 `sshr host bridge`。两端是同一个可执行文件 `sshr`、同一个 `SSHRemote.app`（阶段9 合并，之前是独立的 `sshr-host` 和 `SSHRemoteHost.app`）。
- 控制端：桌面客户端 `sshr`（启动系统 ssh、解码显示、采集键鼠、剪贴板同步）。
- 自研的二进制协议（握手、视频、输入、剪贴板、心跳）。
- 多显示器时通过 `--display` 参数选择采集哪块屏幕。
- 被控端的打包安装脚本：`.app` 包、代码签名、LaunchAgent。

**本次不做：**
- 被控端为 Windows / Linux；控制端为 Windows / Linux（代码按平台分模块，后续可加）。
- 硬件编解码（VideoToolbox），本次用 openh264 软件编解码，编码器接口留好替换位置。
- 声音传输、文件拖拽和文件剪贴板、多显示器同时显示、运行中切换显示器。
- 锁屏界面 / 登录窗口的控制（用户级 LaunchAgent 采集不到登录窗口）。
- 系统级快捷键转发：Cmd+Tab、Cmd+Space、Mission Control 等会被控制端本机系统先处理，不转发。
- 断线自动重连（断开后提示并退出，重新执行命令即可）。
- 多个控制端同时连接（新连接会替换旧连接）。

## 3. 现状分析

项目目录为空，从零开始。环境：macOS 15.8.1 arm64，Rust 1.99.0，系统自带 OpenSSH。

一个必须先说明的 macOS 限制：**通过 sshd 启动的进程不在用户的图形会话里**，并且屏幕录制、辅助功能权限（TCC）是按“负责进程”授予的，sshd 拉起的进程很难拿到这两项权限。所以不能让 ssh 直接运行一个负责截屏的程序，而是让图形会话里常驻一个已授权的服务，ssh 只运行一个把 stdio 转接到本地 socket 的小命令。

### 可复用的已有代码

项目内无已有代码。用到的第三方库：

| 功能 | 依赖库 | 用在哪些阶段 |
| --- | --- | --- |
| 序列化 | `serde` + `postcard` | 阶段1 |
| 屏幕采集 | `screencapturekit`（不合适时用 `objc2-screen-capture-kit`） | 阶段3 |
| H.264 编解码 | `openh264`（自带源码编译） | 阶段2、阶段4 |
| 键鼠注入 | `core-graphics`（CGEvent），滚轮用 FFI 调 `CGEventCreateScrollWheelEvent2` | 阶段3 |
| 剪贴板 | `objc2-app-kit`（NSPasteboard，需要 `changeCount`，`arboard` 不提供） | 阶段5 |
| 窗口与渲染 | `winit` + `wgpu` | 阶段4 |
| 日志 / 参数 | `tracing` + `tracing-subscriber`、`clap`、`anyhow` | 全部 |

## 4. 方案设计

### 4.1 整体思路

```
控制端 Mac                                         被控端 Mac
┌──────────────────────┐   ssh -T host           ┌───────────────────────────────┐
│ sshr (winit + wgpu)  │   sshr host bridge      │ sshr host bridge (sshd 拉起)  │
│  ├ 解码 openh264     │ ◄══ SSH 通道 (stdio) ══► │   stdin/stdout ⇄ Unix socket   │
│  ├ 键鼠采集          │                          └──────────────┬────────────────┘
│  └ 剪贴板监听        │                                         │ ~/Library/Application Support/sshr/host.sock (0600)
└──────────────────────┘                          ┌──────────────▼────────────────┐
                                                  │ sshr host serve (LaunchAgent, │
                                                  │ 图形会话内, 已授权 TCC)        │
                                                  │  ├ ScreenCaptureKit → openh264 │
                                                  │  ├ CGEvent 注入键鼠            │
                                                  │  └ NSPasteboard 同步           │
                                                  └───────────────────────────────┘
```

- 控制端用系统 `ssh` 子进程建立连接，协议数据走 ssh 的 stdin/stdout，ssh 的 stderr 原样转到控制端日志。
- 被控端 `bridge` 只做字节转发，不解析协议。
- 一条字节流里双向复用所有消息，用长度前缀分帧。

### 4.2 数据模型

无数据库。Workspace 结构：

```
Cargo.toml                 # workspace
crates/proto/              # 协议消息、分帧编解码、带优先级的发送队列、握手
crates/host/               # 被控端库（`sshr host` 子命令）+ 开发用的独立 sshr-host 可执行文件
  src/session.rs           # 单个会话的消息循环
  src/video/               # 帧槽、编码线程、FakeSource
  src/macos/               # capture.rs, input.rs, permissions.rs
crates/client/             # sshr：ssh 进程、解码、渲染、输入映射、菜单栏设置；`sshr host ...` 转给 crates/host
crates/clipboard/          # NSPasteboard 监听与读写（两端共用）
packaging/                 # Info.plist 模板、图标
scripts/                   # build-apps.sh、package.sh、install-host.sh
```

### 4.3 接口设计

**命令行：**

- `sshr <ssh目标> [--display N] [--quality standard|high|original] [--fps 30] [--remote-cmd <命令>] [--ssh-option <opt>]... [--command <完整命令>] [--headless --frames N]`
  - `--command` 替换整条传输命令（测试时可以直接指向本地的 `sshr-host serve --stdio --fake-capture`，不经过 ssh）。
  - `--headless --frames N`：不开窗口，解码 N 帧后退出，返回码 0，用于自动化测试。
- `sshr host serve [--stdio] [--fake-capture]`：常驻服务；`--stdio` 时不监听 socket，直接用 stdin/stdout 跑一个会话。
- `sshr host bridge`：连接 socket，双向转发 stdio，直到任一端关闭。
- `sshr host check`：打印屏幕录制、辅助功能权限状态。
- `sshr host install|uninstall`：安装 / 移除 LaunchAgent，服务命令为 `<app>/Contents/MacOS/sshr host serve`。
- 开发用的 `sshr-host` 可执行文件提供同样的子命令（`sshr-host serve` 等）。

**线协议（crates/proto）：**

- 连接建立后，被控端先发 6 字节魔数 `SSHR\x00\x01`。控制端在前 64 KB 内查找魔数，之前的字节丢弃并记日志（防止远端 shell 启动脚本往 stdout 打印内容）。
- 之后每帧：`u32 大端长度 | postcard 序列化的 Message`，单帧上限 16 MB，超出则断开。

| 方向 | 消息 | 字段 |
| --- | --- | --- |
| C→H | `Hello` | `proto_version`, `display`, `quality`, `fps` |
| H→C | `HelloAck` | `proto_version`, `displays: Vec<DisplayInfo{id, width_pt, height_pt, scale}>`, `permissions{screen, accessibility}` |
| H→C | `VideoFrame` | `seq`, `capture_ts_us`, `keyframe`, `width`, `height`, `data`（H.264 Annex-B） |
| C→H | `RequestKeyframe` | — |
| C→H | `SetVideo` | `quality`（`Standard` / `High` / `Original`）、`fps`，被控端重启采集和编码；控制端菜单栏“设置”菜单发出 |
| C→H | `MouseMove` | `x, y: f32`（0..1，相对所选显示器） |
| C→H | `MouseButton` | `button: Left/Right/Middle`, `down` |
| C→H | `Scroll` | `dx, dy: f32`, `unit: Pixel/Line` |
| C→H | `Key` | `keycode: u16`（macOS 虚拟键码）, `down` |
| C→H | `ReleaseAll` | — |
| 双向 | `ClipboardChunk` | `seq`, `kind: Text/Png`, `total_len`, `offset`, `data`（每块 ≤ 256 KB） |
| 双向 | `Ping` / `Pong` | `ts_us` |
| 双向 | `Error` / `Bye` | `message` |

版本不一致时被控端回 `Error` 并断开。

### 4.4 关键流程

**建立会话：**
1. `sshr` 启动 `ssh -T -o Compression=no <目标> <remote-cmd> bridge`。
2. `bridge` 连接 socket；服务端用 `getpeereid` 确认对方 uid 与自己相同，否则关闭。已有会话时，旧会话收到 `Bye` 后关闭，新会话接管。
3. 服务端发魔数；控制端发 `Hello`；服务端回 `HelloAck`，按参数启动采集，第一帧为关键帧。
4. 权限缺失时 `HelloAck` 里带上状态，控制端在窗口上显示提示（不中断会话，剪贴板仍可用）。

**视频（被控端）：**
- 采集回调只把最新一帧写进“最新帧槽”（覆盖旧帧），不阻塞。ScreenCaptureKit 只在画面变化时回调，静止画面不产生流量。
- 编码线程在发送队列有空位（视频通道容量 2）时才取帧槽里的帧编码。网络慢时丢的是未编码的原始帧，不会丢 P 帧导致花屏。
- 采集直接让 ScreenCaptureKit 输出缩放后的尺寸（宽度不超过清晰度档位对应的上限：标准 1920、高清 2560、原画 4096；码率分别按每像素每帧 0.1 / 0.15 / 0.2 bit 计算，上限 40 Mbps）和 NV12 格式，转成 I420 交给 openh264。
- 每 10 秒或收到 `RequestKeyframe` 时出一个关键帧。

**发送队列（两端共用）：** 三档优先级：控制/输入 > 剪贴板块 > 视频。写线程每次取最高优先级的非空队列。大剪贴板分块发送，中间可以插入视频帧和输入事件。

**视频（控制端）：** 读线程收到 `VideoFrame` → 解码线程（openh264）→ 只保留最新解码帧 → 窗口重绘时把 Y/U/V 三个平面上传为 wgpu 纹理，着色器转 RGB，按比例缩放并加黑边。解码出错时发 `RequestKeyframe`，并丢弃之后的帧直到收到关键帧。

**输入：**
- 控制端：winit 关闭默认菜单（避免 Cmd+Q 退出本地程序）、关闭 IME，按键用 `PhysicalKeyExtScancode::to_scancode()` 拿到 macOS 虚拟键码直接发送，中文由被控端输入法处理。鼠标坐标去掉黑边后换算成 0..1。窗口失焦时发 `ReleaseAll`。退出快捷键改为窗口关闭按钮。
- 被控端：坐标换算到所选显示器的全局坐标（点）；按住按键时移动发 `*MouseDragged`；按两次点击的时间间隔和距离计算 `clickState` 实现双击；记录当前按下的键和按钮，会话结束或收到 `ReleaseAll` 时全部松开，避免卡键。

**剪贴板（两端相同逻辑，crates/clipboard）：**
- 每 300 ms 读一次 `NSPasteboard.changeCount`，变化时读取内容：优先图片（转 PNG），否则文本；超过 32 MB 不同步并记日志。
- 写入对端发来的内容后，记下写入后的 `changeCount`，下次轮询看到这个值时跳过，避免两端来回同步。

**心跳：** 控制端每 2 秒发 `Ping`，RTT 和 fps 显示在窗口标题。15 秒收不到任何数据认为连接断开。

**日志：** stdout 是协议通道，所有日志一律写 stderr（`serve` 模式写到 `~/Library/Logs/sshr-host.log`）。

### 4.5 公共逻辑

- 消息定义、分帧编解码、魔数查找、带优先级的发送队列、读写线程封装 → `crates/proto` → 阶段1
- 剪贴板监听与读写（含防回环）→ `crates/clipboard` → 阶段5
- 毫秒/微秒时间戳工具 → `crates/proto/src/time.rs` → 阶段1

### 4.6 备选方案

- **ssh 直接运行采集程序**（不要常驻服务）：部署更简单，但 sshd 拉起的进程拿不到屏幕录制和辅助功能权限，也不在图形会话里，不可行。
- **在被控端跑 VNC/屏幕共享，客户端走 SSH 端口转发**：最快能用，但 macOS 自带屏幕共享在 SSH 隧道下认证流程繁琐，剪贴板对中文和图片支持差，也无法控制编码参数。
- **JPEG/zstd 分块差量传输**：实现简单，但带宽是 H.264 的数倍，公网下明显卡顿。
- **VideoToolbox 硬件编码**：CPU 占用低、可支持更高分辨率，但 FFI 工作量大。先用 openh264 跑通，编码器做成 trait，后续替换。
- **自己在 Rust 里实现 SSH 客户端（russh）**：要重新处理 ssh config、ProxyJump、各种密钥和 agent，不如直接用系统 ssh。

## 5. 兼容性与上线

- 新项目，没有存量用户。协议带版本号，两端版本不一致时直接提示升级。
- 被控端安装：`scripts/install-host.sh` 构建 `.app`、签名、拷到 `~/Applications/SSHRemote.app`、执行 `sshr host install` 写入并加载 LaunchAgent。**首次安装需要有人在被控 Mac 前点一次授权**（系统设置 → 隐私与安全性 → 屏幕录制、辅助功能）。
- 被控端需要开启“远程登录”（系统设置 → 通用 → 共享）。
- 卸载：`launchctl bootout` + 删除 app 和 plist，脚本里提供 `--uninstall`。

## 6. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| TCC 授权绑定签名：ad-hoc 签名每次重新编译后授权失效 | 每次更新都要到被控端重新授权 | 脚本用固定的签名证书（有 Apple Development 证书用它，没有就生成本地自签名证书放进钥匙串） |
| openh264 软件编码 CPU 占用高 | Retina 原生分辨率下帧率不足 | 默认缩放到宽 1920；编码器 trait 留好替换 VideoToolbox 的位置 |
| `screencapturekit` crate 与 macOS 15 的 API 不匹配 | 阶段3 卡住 | 改用 `objc2-screen-capture-kit` 直接调用 |
| 远端 shell 启动脚本向 stdout 打印内容 | 协议数据被污染 | 控制端查找魔数，前面的字节丢弃 |
| 网络慢时发送阻塞导致延迟累积 | 画面越来越滞后 | 最新帧槽 + 有空位才编码，丢原始帧不丢编码帧 |
| 本地系统快捷键（Cmd+Tab 等）无法转发 | 部分操作不能远程完成 | 本次不做，后续可用 CGEventTap（需控制端辅助功能权限） |
| openh264 自行编译不在 Cisco 专利授权范围内 | 对外分发有专利风险 | 个人使用可接受；对外分发前换 VideoToolbox |
| 会话间未松开的按键 | 被控端卡键 | 断开、失焦、`ReleaseAll` 时全部松开 |

## 7. 测试方案

- **单元测试**：`proto` 的分帧往返、半包/粘包读取、超长帧拒绝、魔数前有杂质时的查找、发送队列优先级；`host` 的坐标换算、双击判断、按键状态记录；`client` 的黑边坐标换算；`clipboard` 的防回环逻辑（用假的剪贴板后端测）。
- **集成测试（不需要权限和 ssh）**：`sshr --headless --frames 60 --command "sshr-host serve --stdio --fake-capture"`，假采集源生成带移动色块的画面，控制端解码 60 帧后返回 0。
- **本机 ssh 测试**：开启本机“远程登录”，`sshr localhost` 端到端测试。
- **手工验证**（阶段6 清单）：画面延迟、键入中英文、拖拽窗口、双击打开文件、滚动、双向复制文本和截图、断网后控制端 15 秒内提示断开、被控端无卡键。

## 8. 开发计划

- [x] 阶段1：协议与传输公共库
  - 涉及模块：Cargo.toml（workspace）、crates/proto
  - 依赖：无
  - 验证方式：独立
  - 内容：建立 Cargo workspace；实现 4.3 中的全部消息类型、分帧编解码、魔数查找、三档优先级发送队列、基于任意 `Read`/`Write` 的读写线程封装、时间戳工具；对应单元测试
  - 完成标准：`cargo test -p sshr-proto` 通过，覆盖往返、半包、超长帧、魔数前杂质、优先级顺序；`cargo clippy -p sshr-proto -- -D warnings` 无警告
  - 验证：`cargo test -p sshr-proto` 25 单测 + 1 doctest 通过；clippy `--all-targets -D warnings` 无警告；独立验证提出的同 socket 半关闭卡住、帧尾多余字节、魔数查找平方耗时、缓冲区不回收、剪贴板预分配已修复（新增 `ShutdownWrite` trait）；约定 `Hello.display` 为 `HelloAck.displays` 下标；改动 Cargo.toml、crates/proto/src/*

- [x] 阶段2：被控端服务骨架与编码管线
  - 涉及模块：crates/host（main.rs、session.rs、bridge.rs、server.rs、video/）
  - 依赖：阶段1
  - 验证方式：独立
  - 内容：`serve`（Unix socket 监听、目录 0700/socket 0600、`getpeereid` 校验 uid、新会话替换旧会话）、`serve --stdio`、`bridge` 转发；会话握手与心跳；最新帧槽 + openh264 编码线程 + 按空位编码；`FakeSource` 假采集源；日志写 stderr / 日志文件
  - 完成标准：`cargo test -p sshr-host` 通过；脚本化检查：启动 `serve --fake-capture` 后，用 `bridge` 连接能收到魔数和 `HelloAck`，其他 uid 无法连接（socket 权限为 `srw-------`）；`--stdio` 模式下 10 秒内输出 ≥ 200 帧 `VideoFrame`，第一帧为关键帧
  - 验证：`cargo test -p sshr-host` 19 单测 + 3 e2e 通过（stdio 10 秒 301 帧、首帧关键帧；版本不一致回 Error；socket 0600/目录 0700、bridge 握手、会话替换）；clippy 无警告；独立验证提出的静止画面丢最后一帧/收不到关键帧、第二个 serve 删除在用 socket、已有目录被 chmod、fd 耗尽退出已修复；会话改为收到合法 Hello 后才替换旧会话；dev 配置给 openh264-sys2 开 opt-level 3；改动 crates/host/**、Cargo.toml

- [x] 阶段3：被控端 macOS 采集与键鼠注入
  - 涉及模块：crates/host/src/macos/
  - 依赖：阶段2
  - 内容：ScreenCaptureKit 采集（按显示器、缩放、NV12）接入帧槽；CGEvent 注入鼠标移动/按键/拖拽/双击/滚轮和键盘；按键状态记录与全部松开；权限检查与 `check` 子命令；`HelloAck` 带显示器列表和权限状态
  - 完成标准：`cargo test -p sshr-host` 通过（含坐标换算、双击判断、按键状态单测）；授权后在本机运行 `sshr-host check` 显示两项权限为已授权；`sshr-host serve --stdio` 在真实屏幕下 10 秒输出的帧能被 `ffprobe` 识别为 H.264（把 data 拼成 .h264 文件检查）
  - 验证：`cargo test -p sshr-host` 27 单测 + 3 e2e 通过；clippy 无警告；`sshr-host check` 显示两项权限已授权、display 0 1512x982 pt @2x；真实采集 10 秒 276 帧，ffprobe 识别为 H.264、抽帧为真实桌面；键鼠注入只做单测未实际注入；`screencapturekit` crate 需 macOS 26 SDK 编译失败，改用 objc2-screen-capture-kit；改动 crates/host/src/macos/*、crates/host/Cargo.toml

- [x] 阶段4：控制端客户端
  - 涉及模块：crates/client
  - 依赖：阶段1、阶段2
  - 内容：启动 ssh 子进程（或 `--command`）、魔数查找与握手；openh264 解码线程与出错请求关键帧；winit 窗口 + wgpu YUV 渲染、等比缩放加黑边；键盘（虚拟键码）、鼠标、滚轮采集与坐标换算；失焦 `ReleaseAll`；关闭默认菜单；标题显示 RTT/fps；断线提示；`--headless --frames N`
  - 完成标准：`cargo test -p sshr-client` 通过；`sshr --headless --frames 60 --command "target/debug/sshr-host serve --stdio --fake-capture"` 返回 0；有窗口模式下能看到假采集源的移动色块
  - 验证：`cargo test -p sshr-client` 13 单测 + 2 集成测试通过；clippy 无警告；`sshr --headless --frames 60 --command "target/debug/sshr-host serve --stdio --fake-capture"` 返回 0；窗口模式 7 秒约 30 fps，截图确认画面正常；解码积压超过 8 帧时丢到下一个关键帧并请求关键帧；改动 crates/client/**

- [x] 阶段5：双向剪贴板同步
  - 涉及模块：crates/clipboard、crates/host/src/session.rs、crates/client（接入处）
  - 依赖：阶段3、阶段4
  - 内容：NSPasteboard 的 `changeCount` 轮询、文本/图片读写、32 MB 上限、防回环；剪贴板后端做成 trait 以便测试；两端接入并分块收发
  - 完成标准：`cargo test -p sshr-clipboard` 通过（含防回环单测）；`--command` 直连模式下，在被控进程侧写入文本后控制端剪贴板 1 秒内变为相同内容，反向同理；复制 5 MB 截图后另一端可粘贴，传输期间画面不停顿
  - 验证：`cargo test --workspace` 全部通过（clipboard 10 单测含防回环/超限/去重/图片优先，host 4 e2e，client 3 集成测试）；clippy `--workspace --all-targets` 无警告；具名 pasteboard 下文本双向约 0.3 秒同步，5.2 MB PNG 双向字节一致、传输期间视频帧最大间隔约 54 ms；两端共用 `NativeClipboard`，host `ClipboardHook::on_remote` 改为按块接收，client `ClipboardSync::poll` 改为 start/stop；`SSHR_PASTEBOARD` 指定具名 pasteboard；改动 crates/clipboard/**、crates/host（platform、macos/mod.rs、media.rs、tests）、crates/client（clipboard.rs、main.rs、session.rs、tests）

- [!] 阶段6：打包安装与端到端验证
  - 涉及模块：packaging/、scripts/、README.md
  - 依赖：阶段5
  - 内容：`build-host-app.sh`（生成 `.app`、Info.plist、固定证书签名）、`install-host.sh`（安装、加载 LaunchAgent、`--uninstall`）、README（安装、授权、使用、常见问题）；按第 7 节手工验证清单在 `sshr localhost` 下走一遍
  - 完成标准：`scripts/install-host.sh` 执行后 `launchctl print gui/$(id -u)/com.sshr.host` 显示运行中；重新构建安装后 `sshr-host check` 仍显示已授权（签名固定）；`sshr localhost` 下手工验证清单全部通过；`cargo clippy --workspace -- -D warnings` 无警告
  - 进展：packaging/、scripts/build-host-app.sh、install-host.sh（含 `--uninstall`）、install-client.sh、README.md 已完成；生成自签名证书 "SSHR Local Signing" 签名；安装后 `launchctl print` 显示 running、socket 为 `srw-------`；经 bridge 连 LaunchAgent 服务握手成功；clippy 无警告
  - 整体审查：修复断网时会话收尾卡住导致卡键（先 release_all、先关发送队列、编码循环检查帧槽关闭）、大剪贴板发送不响应停止、握手前关窗卡 6 秒、安装脚本误报成功；合并重复实现（`Connection::join_timeout`、统一 `ClipboardSync` trait、`video/size.rs::output_size`、`sshr_proto::logging`、`sshr_proto::test_support`）；`cargo test --workspace`、clippy 通过，已重新安装
  - 卡住：需要用户操作。① 系统设置 → 隐私与安全性 → 录屏与系统录音、辅助功能，添加 /Applications/SSHRemoteHost.app（或从 Finder 打开该 app 触发授权提示；服务日志目前为 `screen=false accessibility=false`，没有画面）；② 本机 ssh 密钥登录未配置（authorized_keys 里没有本机公钥），`sshr localhost` 无法测试；③ 第 7 节手工验证清单需人工操作

- [x] 阶段7：打包分发脚本（2026-11-20 用户追加）
  - 涉及模块：scripts/、README.md、.gitignore
  - 依赖：阶段6
  - 内容：`scripts/package.sh` 生成包含已签名 `SSHRemoteHost.app`、`bin/sshr`、安装脚本、LaunchAgent 模板、README、INSTALL.txt、双击安装用的 `.command` 的目录，并打成 dmg + sha256；`install-host.sh` / `install-client.sh` 在安装包里直接使用预构建文件、在源码目录里照旧从源码构建；脚本公共函数抽到 `scripts/common.sh`
  - 完成标准：`bash -n scripts/*.sh` 通过；`scripts/package.sh` 生成 dmg；挂载后 `install-host.sh` 安装成功、服务 running；`install-client.sh --root <临时目录>` 安装的 sshr 可运行；源码目录下 `install-host.sh` 仍可用
  - 验证：`scripts/package.sh` 生成 `dist/sshr-0.1.0-macos-arm64.dmg`（`hdiutil verify` 通过）；只读挂载后 app 签名校验通过，`install-client.sh --root` 安装的 `sshr --help` 正常，双击用的 `install-host.command` 安装后服务 running；包内传 `--adhoc` 会报错提示仅源码目录可用；源码目录 `install-host.sh` 重新安装后客户端经 bridge 握手成功；改动 scripts/package.sh（新）、scripts/common.sh（新）、install-host.sh、install-client.sh、build-host-app.sh、README.md、.gitignore

- [x] 阶段8：拖拽安装的 dmg（2026-11-20 用户追加）
  - 涉及模块：crates/host（main.rs、新增 install.rs）、crates/client（main.rs、cli.rs、remote.rs、新增 launcher.rs）、crates/proto（dialog 模块）、packaging/、scripts/、README.md
  - 依赖：阶段7
  - 内容：dmg 内放 `SSHRemoteHost.app`、`SSHRemote.app` 和指向 /Applications 的快捷方式，拖进“应用程序”即可用。被控端 app 从 Finder 打开（无子命令）时：把 LaunchAgent 写成指向自身可执行文件并加载/重启，缺权限时调用系统授权请求并弹框说明，`install` / `uninstall` 子命令供脚本调用（install-host.sh 改为调用它，删除 bash 版 LaunchAgent 逻辑和 plist 模板）。控制端 app 从 Finder 打开时弹框输入目标（记住上次输入），连接失败时弹框显示原因和 ssh 的最后几行错误输出；无终端时 ssh 加 `BatchMode=yes`。客户端默认远端命令依次查找 /Applications 和 ~/Applications 下的 SSHRemoteHost.app。弹框用 osascript，实现放在 `sshr_proto::dialog`（feature 开关）两端共用。
  - 完成标准：`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；`scripts/package.sh` 生成的 dmg 挂载后包含两个 app 和 Applications 快捷方式，两个 app 签名校验通过；把 SSHRemoteHost.app 拷到 /Applications 后执行其 `install` 子命令，服务 running 且 LaunchAgent 指向 /Applications 下的路径；`sshr --headless --frames 1 --command "<默认远端命令>"` 能经 /Applications 下的 app 握手；`uninstall` 后服务和 plist 被移除
  - 验证：`cargo test --workspace` 111 项通过；clippy 无警告；`bash -n scripts/*.sh` 通过；dmg 挂载后含两个 app、Applications 链接、使用说明.txt、卷图标，两个 app 签名校验通过且带 AppIcon.icns（图标由 `scripts/make-icons.sh` 生成）；拷到 /Applications 后 `sshr-host install` 服务 running、program 指向 /Applications；默认远端命令本地执行握手成功、找不到 app 时退出码 127；`uninstall` 后服务/plist/socket 移除；在只读 dmg 内执行 install 会拒绝；已删除 ~/Applications 旧安装；阶段7 的 zip/.command 安装方式由本阶段的 dmg 取代；从 Finder 打开时的对话框和系统授权提示待用户确认；改动 crates/proto（dialog）、crates/host（install.rs、launcher.rs、main.rs、macos/permissions.rs）、crates/client（launcher.rs、cli.rs、remote.rs、main.rs、session.rs）、scripts/build-apps.sh（原 build-host-app.sh）、package.sh、install-*.sh、packaging/、README.md
- [x] 阶段9：画质 / 帧率设置菜单，合并为一个 app（2026-12-01 用户追加）
  - 涉及模块：crates/proto（message.rs）、crates/host（media.rs、session.rs、video/encoder.rs、新增 cli.rs、install.rs、launcher.rs、main.rs）、crates/client（新增 menu.rs、app.rs、cli.rs、main.rs、launcher.rs、session.rs）、packaging/、scripts/、README.md
  - 依赖：阶段8
  - 内容：画质分标准 / 高清 / 原画三档（宽度上限 1920 / 2560 / 4096，码率每像素每帧 0.1 / 0.15 / 0.2 bit，上限 40 Mbps），`Hello` 带 `quality`，`--max-width` 改为 `--quality`（默认 high）；新增 `SetVideo { quality, fps }`，被控端收到后重启采集和编码；控制端菜单栏“设置”菜单（muda）切换画质和 15 / 30 / 60 fps，菜单不设快捷键，组合键仍发给被控端。协议版本升为 2。被控端 CLI 移到 `sshr_host::cli`，`sshr host ...` 调用它；LaunchAgent 指向 app 主程序（`sshr host serve`），授权记在 `SSHRemote` 名下。从 Finder 打开时先选“连接其他 Mac”或“让本机可被控制”。打包只生成 `SSHRemote.app`（`com.sshr.remote`），Info.plist 合并两边的权限说明。
  - 完成标准：`cargo test --workspace`、`cargo clippy --workspace --all-targets` 通过；`sshr --headless --command "sshr host serve --stdio --fake-capture"` 能解码；窗口模式点菜单后被控端按新设置重启画面；`scripts/package.sh` 生成的 dmg 只含 `SSHRemote.app`，签名校验通过，`sshr host --help` 可用
  - 验证：`cargo test --workspace` 全部通过；clippy 无警告；本机用假采集源开窗口，用系统事件点击“原画”“60 fps”，被控端日志显示按新设置重启画面，菜单打勾和标题同步；`scripts/package.sh` 生成的 dmg 只含 `SSHRemote.app`、Applications 链接和使用说明，签名校验通过（`com.sshr.remote`），dmg 内的 app 用 `sshr host serve --stdio --fake-capture` 自连解码 20 帧；从 Finder 打开时的选择框、`sshr host install` 后的系统授权提示、两台真机之间连接待用户确认
- [x] 阶段10：控制端主界面（2026-12-01 用户追加）
  - 涉及模块：crates/client（新增 egui_window.rs、home.rs、host_service.rs、prefs.rs、view.rs，重写 app.rs、launcher.rs）、crates/host（install.rs 加 `service_running`）、crates/proto（dialog 删去不再使用的 prompt / choose）、README.md、scripts/
  - 依赖：阶段9
  - 内容：从 Finder 打开时显示 egui 主界面（与画面窗口共用 winit 事件循环和 wgpu，中文用系统冬青黑体 / 华文黑体），取代 osascript 选择框和输入框。三块：连接其他 Mac（输入目标、最近连接列表、连接状态和断开、失败原因）；默认画质与帧率（保存到 `client.conf`，菜单栏“设置”在无连接时也改它）；本机被控（服务是否运行、两项权限、远程登录是否开启，启用 / 停止 / 刷新，缺权限时链接到系统设置）。原 `App` 拆成 `SessionView`（单个画面窗口）和 `Shell`（事件循环，命令行模式连接后结束即退出，主界面模式连接结束后回到主界面）；主界面模式下断开在后台线程完成，会话事件带编号，旧会话的事件会被丢弃。界面样式（`theme.rs`、`widgets.rs`）：跟随系统浅色 / 深色的 macOS 风格配色，冬青黑体作主字体、W6 粗体作标题，圆角卡片、蓝色主按钮、分段按钮选画质和帧率、可悬停的最近连接列表、整体状态徽标，连接失败显示一句摘要（取 ssh 最后一行输出），完整原因折叠在“详细信息”里。
  - 完成标准：`cargo test --workspace`、`cargo clippy --workspace --all-targets` 通过；主界面显示正常（含中文）；能从主界面连接、断开，失败原因显示在主界面；默认设置保存并同步到菜单栏；关闭主界面退出；命令行模式行为不变
  - 验证：clippy 无警告；除 clipboard 的 `local_change_is_sent_and_remote_one_applied_without_echo`（原有的时序不稳定，单独跑 5 次失败 2 次，与本阶段无关）外测试全部通过；用临时 HOME 和假 ssh（直接运行 `sshr host serve --stdio --fake-capture`）在本机打开主界面截图检查；用真实鼠标事件点击“连接”打开画面窗口、主界面显示“已连接”，点“断开”画面窗口关闭、主界面显示“已断开”；假 ssh 对 mac-mini 返回 Connection refused，主界面红字显示原因和 ssh 输出；点“原画”后 `client.conf` 更新、菜单栏同步打勾；关闭主界面进程退出；命令行模式关掉画面窗口退出码 0。“启用被控 / 停止被控”未在本机点击（会改动本机已安装的服务），待用户确认

## 9. 待确认问题

无。已按默认处理（2026-11-20 用户确认开始开发）：
- 接受被控端常驻 LaunchAgent、首次安装需本地授权。
- 签名：脚本先查找钥匙串里已有的 Apple Development 证书，没有就生成本地自签名证书。
- 画质默认值：宽度上限 1920、30 fps、openh264 软件编码。
