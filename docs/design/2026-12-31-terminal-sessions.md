# 远程终端会话（Claude Code 会话与空白终端）技术方案

开发状态: TODO
方案评审: 通过（2026-12-31）
需求来源: 对话需求（在外面用电脑和手机经 aTrust 查看、操作公司 Mac 上的 Claude Code 会话，能开空白终端；和远程桌面同一个 app，只走 SSH）
作者: Claude　　日期: 2026-12-31

## 1. 背景与目标

团队平时在公司电脑的终端里用 Claude Code 开发。人在外面时现在只能用远程桌面，弱网下画面卡、延迟高，而大多数时候其实只需要看 Claude 的会话、回一句话。现有的 t3code 要经过它的官方服务器，有安全顾虑；tmux 体验不好，团队不想用；也不用 Web 终端和 Claude Code 自带的 Remote Control。

网络前提已经验证：电脑端 aTrust 能代理 sshr；Android、iOS 手机开 aTrust 后，第三方 SSH 客户端能连上公司 Mac 的 22 端口，敲字流畅，切换网络时连接会断开、需要重连。

本方案在 sshr 里加“终端会话”：被控端 Mac 上一个常驻的会话服务持有伪终端，里面跑 `claude` 或用户的 shell；桌面客户端和手机 App 通过 SSH 连上去查看、输入。

完成后要达到的效果（都在真机上检查）：

1. 在桌面客户端里对一台被控 Mac 打开“终端会话”窗口，能看到会话列表，能在指定项目目录新建 Claude 会话、新建空白终端，画面和本机终端里跑 `claude` 一样，能输入、能用 Esc / Ctrl+C / Shift+Tab 等按键。
2. 关掉会话窗口、断网或客户端退出后，会话在被控端继续运行；重新打开时立刻看到当前完整画面和之前的输出。
3. 被控端会话服务重启或电脑重启后，原来的 Claude 会话出现在列表里标为“已结束”，点“恢复”用 `claude --resume` 接着原来的对话。
4. 列表里能看到这台电脑最近 30 天的 Claude Code 历史会话（包括在普通终端里跑过的），可以选一条在新会话里恢复。
5. iPhone 和 Android 手机开 aTrust 后，用 App 连上公司 Mac，能完成 1～4 的操作；切换 Wi-Fi / 移动网络、App 切到后台再回来后自动重连，几秒内恢复画面，输入框里没发出去的内容不丢。
6. 整个过程被控端不监听新的网络端口，除了 SSH 之外不经过任何其他服务器。

## 2. 范围

**本次要做：**
- 被控端（只做 macOS）：会话服务 `sshr host sessiond`，独立的 LaunchAgent；伪终端会话管理、画面状态、会话信息持久化、Claude 历史会话扫描。
- 通道：`sshr host term-bridge`，把 SSH 的 stdio 转到会话服务的本机 socket；新的会话协议（复用现有帧格式）。
- 桌面客户端（macOS 和 Windows 都能用）：每台主机一个“终端会话”窗口，含会话列表、终端画面、快捷键栏，断线自动重连。
- 命令行客户端 `sshr term <主机>`：在本机终端里列出、新建、进入会话，用于开发调试和不想开界面的场景。
- 手机端：Rust 公共库（SSH、会话协议、自动重连，用 UniFFI 导出）；iOS App 和 Android App（原生界面，终端显示用现成组件）。
- 安装：主界面“本机被控”和 `sshr host install` 同时安装会话服务。

**本次不做：**
- Windows 被控端的会话服务：用户确定先只支持 Mac，协议和客户端都不区分平台，以后补 ConPTY 实现即可。
- 手机端远程桌面：工作量大（H.264 硬解、触控映射），先把会话做好，后面另开方案。
- 接管在普通终端里已经在运行的 claude 进程：拿不到它的终端输入。只能从历史会话里用 `--resume` 恢复（同一会话不要两边同时写）。
- hooks 状态上报和消息推送：用户确定不做，需要的人自己用 Claude Code hooks 接。
- 结构化的聊天界面（Agent SDK）：用户确定 Claude 会话也跑在伪终端里，看到的是原样的 Claude Code 界面。
- tmux、Web 终端、Claude Code Remote Control：用户明确不用。
- 文件传输、端口转发、多人协作权限：和本需求无关。

## 3. 现状分析

**整体结构。** Rust workspace（`Cargo.toml`，`members = ["crates/*"]`，版本 0.3.3），没有 tokio，全部是同步代码加线程，线程间用 `crossbeam-channel`。`crates/proto` 放协议、帧、本机通道、路径、日志；`crates/host` 是被控端；`crates/client` 是控制端，依赖 `sshr-host`，所以同一个可执行文件 `sshr` 也是被控端。GUI 是自己拼的 `winit 0.30` + `wgpu` + `egui 0.37`（`crates/client/src/egui_window.rs::EguiWindow`）。

**协议。** 帧格式 `u32 大端长度 | postcard(Message)`（`crates/proto/src/frame.rs`：`encode_frame`、`write_frame`、`FrameReader`，`find_magic` 跳过登录 shell 打印的杂讯）。`crates/proto/src/lib.rs` 定义 `PROTO_VERSION = 3`、`MAGIC`、`MAX_FRAME_LEN`、`PING_INTERVAL = 2s`、`IDLE_TIMEOUT = 15s`。`Message` 在 `src/message.rs`，postcard 按变体序号编码。收发线程在 `src/transport.rs::Connection::spawn`，只要求一对 `Read`/`Write`，按 `Message::priority()` 分队列。`FrameReader` 和 `encode_frame` 目前写死了 `Message` 类型。

**客户端连接。** `crates/client/src/cli.rs::Args::transport_command` 拼出 `ssh -T -o Compression=no … target <remote>`，macOS 被控端的 `<remote>` 由 `remote_command` / `host_bridge_script` 生成：在 `/Applications` 或 `~/Applications` 找到 `SSHRemote.app` 后 `exec … host bridge`。每次连接起一个 ssh 进程（`crates/client/src/remote.rs::RemoteProcess`），没有用 ControlMaster。密码登录走 askpass（`crates/client/src/askpass.rs`）加钥匙串（`crates/client/src/keychain/`）。会话线程通过 `EventSink` 发 `Event`，经 `app.rs::UiEvent` 回到 winit 事件循环，主界面状态在 `home.rs::ConnState`。

**被控端 Mac。** `crates/host/src/bridge.rs::forward` 在 stdin/stdout 和 `LocalStream` 之间双向转发，不解析内容。`crates/host/src/server.rs` 监听 `host.sock`，只保留一个当前会话（新连接顶掉旧的）。socket 路径在 `crates/proto/src/local_ipc/unix.rs::host_endpoint`（`~/Library/Application Support/sshr/host.sock`，目录 0700，校验对端 uid）。LaunchAgent 在 `crates/host/src/install/macos.rs`：`LABEL = "com.sshr.host"`，plist 放在数据目录，`Agent` 封装 `launchctl bootout / bootstrap gui/<uid> / print`，不开机自启。子命令在 `crates/host/src/cli.rs::Command`（Serve、Bridge、Check、Install、Uninstall）。

**客户端界面。** 主界面 `crates/client/src/home.rs::HomeUi::show`，分“连接其他电脑”“最近连接”“默认画质与帧率”“本机被控”几块，窗口 540×880，操作以 `HomeAction` 交给 `app.rs`。远程画面是同一进程里另一个 winit 窗口（`view.rs::SessionView`），由 `app.rs::Active` 持有，同时最多一个。

**终端相关。** 项目里没有任何伪终端或终端模拟的代码和依赖；子进程管理都是 `std::process::Command`。

**测试。** 单元测试在各文件里；集成测试 `crates/host/tests/e2e.rs`（跑真实二进制 `serve --stdio --fake-capture`）、`crates/client/tests/headless.rs`；辅助在 proto 的 `test-support` feature（`KillOnDrop`、`poll_until`）。常用检查：`cargo test -p …`、`cargo clippy --all-targets -- -D warnings`；Windows 用 `scripts/check-windows.sh`。

### 可复用的已有代码

| 功能 | 已有实现（文件:类/方法） | 用在哪些阶段 |
| --- | --- | --- |
| 帧编解码、magic、跳过 shell 杂讯 | `crates/proto/src/frame.rs`：`encode_frame`、`write_frame`、`write_magic`、`FrameReader::find_magic` / `read_message`（阶段1 改成泛型） | 1、2、3、4、5 |
| 收发线程、心跳、发送队列 | `crates/proto/src/transport.rs::Connection::spawn`、`src/queue.rs` | 2、4 |
| 仅本人可访问的本机 socket | `crates/proto/src/local_ipc`：`LocalListener::bind_private`、`LocalStream`、`unix.rs::host_endpoint`（照着加 `term_endpoint`） | 2、3 |
| stdio 与本机 socket 双向转发 | `crates/host/src/bridge.rs::forward`、`stdio_files` | 3 |
| LaunchAgent 生成、加载、状态 | `crates/host/src/install/macos.rs`：`render_plist`、`write_plist`、`Agent`、`service_running`、`service_outdated` | 3 |
| 数据目录、日志目录、日志初始化 | `crates/proto/src/paths.rs`：`data_dir`、`log_dir`；`crates/host/src/logging.rs`：`init_file_or_stderr`、`log_panics_to` | 2、3 |
| 拼 ssh 命令、远端定位 SSHRemote.app | `crates/client/src/cli.rs`：`transport_command`、`remote_command`、`host_bridge_script` | 3、4 |
| ssh 子进程、stderr 末尾几行 | `crates/client/src/remote.rs`：`RemoteProcess`、`StderrTail` | 3、4 |
| 密码登录 | `crates/client/src/askpass.rs`、`keychain/` | 4 |
| egui 窗口、主界面区块、后台任务回 UI | `egui_window.rs::EguiWindow`、`home.rs::section` / `HomeAction`、`host_service.rs` 的 spawn + `UiEvent` 写法 | 4 |
| 客户端配置 | `crates/client/src/prefs.rs::Prefs` | 4 |
| 集成测试辅助 | `sshr-proto` 的 `test-support`：`KillOnDrop`、`poll_until` | 2、3 |

## 4. 方案设计

### 4.1 整体思路

```
桌面客户端 / 手机 App
   │  ssh（桌面：系统 ssh 进程；手机：russh）经 aTrust
   ▼
公司 Mac：sshd 拉起 `sshr host term-bridge`（stdio ⇄ term.sock）
   ▼  ~/Library/Application Support/sshr/term.sock（0600，校验 uid）
sshr host sessiond（LaunchAgent com.sshr.sessiond，在用户图形会话里，登录后自动启动）
   ├─ 会话表：每个会话 = 伪终端 + 子进程 + 画面状态（vt100）+ 订阅者
   │    ├─ claude：$SHELL -l -c 'exec claude --session-id <uuid>'，工作目录为项目目录
   │    └─ shell：$SHELL -l
   ├─ sessions.json：会话信息持久化（用于重启后恢复）
   └─ Claude 历史扫描：~/.claude/projects/*/*.jsonl
```

几个关键选择：

- **会话服务单独一个进程和 LaunchAgent**，不放进现有的 `host serve`。plist 放在 `~/Library/LaunchAgents`（`RunAtLoad` + `KeepAlive`），用户登录后自动运行，公司 Mac 重启并登录后不用打开 app 就能远程用会话（现有的 `com.sshr.host` 仍然不自启）。`host serve` 要录屏和辅助功能权限，“重启被控服务”、升级、权限变更都会重启它，放在一起会把正在跑的 Claude 会话一起关掉。会话服务跑在 `gui/<uid>` 域里，claude 能正常读到钥匙串里的登录凭据（sshd 拉起的进程通常读不到），环境也和本机终端一致。
- **画面状态在被控端维护**：每个会话用 `vt100` 解析输出，客户端订阅时先收到一份“恢复画面”的字节流（历史行 + 当前屏幕 + 光标和模式，全是普通终端控制序列），之后收原始输出。这样客户端只需要一个普通的终端模拟器，手机上可以直接用 SwiftTerm / Termux terminal-view，不用懂我们的画面格式。
- **会话走单独的 SSH 连接和单独的协议**，和远程桌面完全分开：不开远程桌面也能用会话，视频流卡住不影响终端，远程桌面现有的“只保留一个当前会话”也不受影响。
- **终端尺寸跟最近操作的客户端**：多台设备同时看一个会话时，最近一次发输入或刚订阅的那台的尺寸生效，被控端对伪终端发 resize，claude 会按新宽度重排；其他设备按新尺寸显示（多出的部分空白或横向截断）。

### 4.2 数据模型

**会话信息**（内存 + `~/Library/Application Support/sshr/sessions.json`，每次变化原子写入：写临时文件再 rename）：

| 字段 | 说明 |
| --- | --- |
| `id` | 会话 id（u64，单调递增，持久化保存下一个值） |
| `kind` | `Claude` / `Shell` |
| `cwd` | 工作目录（绝对路径） |
| `claude_session_id` | Claude 会话 uuid（新建时生成并用 `--session-id` 传入，恢复时等于被恢复的 id）；Shell 为空 |
| `title` | 显示名：Claude 取历史里第一条提问的前 40 字，拿不到时用目录名；Shell 用 `shell · <目录名>`；终端设置的窗口标题（OSC 0/2）优先 |
| `created_at` / `last_active_at` | 创建时间、最后一次有输出或输入的时间（Unix 秒） |
| `state` | `Running` / `Exited { code }` / `Lost`（服务重启后上次还在运行的会话） |

`Exited` 的会话保留最后画面，直到用户关闭；`Lost` 只有信息没有画面。列表最多保留 50 条已结束会话，超出时删最旧的。

**Claude 历史会话**（扫描得来，不持久化）：读 `~/.claude/projects/` 下最近 30 天修改过的 `*.jsonl`，每个文件只读前 64KB 和文件信息：

| 字段 | 来源 |
| --- | --- |
| `claude_session_id` | 文件名（uuid） |
| `cwd` | jsonl 里第一条带 `cwd` 字段的记录 |
| `title` | 第一条 `type=user` 的文本消息前 40 字 |
| `updated_at` | 文件修改时间 |

解析失败的文件跳过（Claude Code 的格式可能变，不能因为一个文件报错整个列表出不来）。结果按 `updated_at` 倒序，最多 100 条，缓存 30 秒。

**最近项目目录**：从 sessions.json 和历史会话里取 `cwd` 去重，作为“新建”时的候选目录。

**客户端配置**：桌面沿用 `client.conf`，新增按主机记的 `term_font_size=<target> <n>`。手机端存主机列表（名称、地址、端口、用户名、认证方式、主机公钥指纹），私钥放 Keychain / Android Keystore。

### 4.3 接口设计

#### 4.3.1 命令行

| 命令 | 说明 |
| --- | --- |
| `sshr host sessiond [--log-stderr]` | 会话服务主程序（LaunchAgent 调用） |
| `sshr host term-bridge` | stdio ⇄ `term.sock`，会话服务没在运行时先 `launchctl kickstart` 再等最多 5 秒，仍不行就输出中文提示退出 |
| `sshr host install` / `uninstall` / `check` | 同时安装 / 移除 / 检查 `com.sshr.sessiond` |
| `sshr term <ssh 目标> [--new claude <目录> \| --new shell \| --attach <id>]` | 命令行客户端；不带参数时列出会话让用户选。进入会话后本机终端进 raw 模式，`Ctrl+]` 回到列表 |

#### 4.3.2 会话协议

放在 `crates/proto/src/term.rs`，复用帧格式 `u32 长度 | postcard`，magic 用 `b"SSHT\x00\x01"`（和远程桌面区分，连错通道时直接报错），协议版本 `TERM_PROTO_VERSION = 1`，和远程桌面的 v3 互不影响。`TermMessage` 的变体只能追加到末尾；`Hello` 固定是第 0 个变体、`proto_version` 是它的第一个字段（和现有 `peek_hello_version` 同样的规则）。

客户端 → 服务端：

| 消息 | 字段 | 回复 |
| --- | --- | --- |
| `Hello` | `proto_version, client_name, client_kind(Desktop/Cli/Ios/Android)` | `HelloAck { proto_version, host_version, home_dir, user }`，版本不符回 `Error{VersionMismatch}` 后断开 |
| `ListSessions` | — | `Sessions(Vec<SessionInfo>)` |
| `ListHistory` | — | `History(Vec<HistoryItem>)` |
| `ListDirs` | `path: Option<String>` | `Dirs { recent: Vec<String>, path, entries: Vec<String> }`：`path` 为空时只给最近项目目录；否则列这个目录下的子目录（不含隐藏目录，最多 500 个） |
| `Create` | `kind, cwd, resume: Option<String>, cols, rows` | `Created(SessionInfo)`，并自动订阅这个会话 |
| `Attach` | `id, cols, rows` | `Snapshot { id, data }`，之后持续推 `Output` |
| `Detach` | `id` | — |
| `Input` | `id, data: bytes` | —（写入失败回 `Error`） |
| `Resize` | `id, cols, rows` | — |
| `Restart` | `id` | 对 `Exited`/`Lost` 的会话：Claude 用 `--resume <claude_session_id>` 在原目录重新启动，Shell 重新开 shell；回 `Created` 并订阅 |
| `Close` | `id` | 运行中的先发 SIGHUP，3 秒后 SIGKILL；从列表删除，广播 `Removed` |
| `Ping` | `seq` | `Pong { seq }` |

服务端主动推送：

| 消息 | 说明 |
| --- | --- |
| `Output { id, data }` | 订阅中的会话的新输出（原始字节，服务端每 16ms 或攒满 32KB 合并一次） |
| `Snapshot { id, data }` | 订阅时、或这个订阅者积压太多被丢弃输出后，重发一份完整画面 |
| `SessionChanged(SessionInfo)` | 新建、状态变化、标题变化，发给所有连接 |
| `Removed { id }` | 会话被关闭 |
| `Error { code, message }` | `VersionMismatch`、`NoSuchSession`、`BadDirectory`、`ClaudeNotFound`、`TooManySessions`、`Io` |

`SessionInfo` 就是 4.2 的会话信息加 `cols, rows`；`HistoryItem` 是 4.2 的历史会话加 `active_session: Option<u64>`（已经有运行中的会话在用这个 Claude 会话时，客户端点它直接进入那个会话，不重复恢复）。

**限制**：同时运行的会话最多 20 个；单个 `Input` 最多 64KB；`Snapshot` 里的历史最多 5000 行。

### 4.4 关键流程

#### 4.4.1 新建 Claude 会话

1. 客户端 `ListDirs` 拿最近项目目录，用户选一个或输入路径（手机上也可以逐级浏览）。
2. `Create{kind: Claude, cwd, resume: None, cols, rows}`。服务端检查目录存在；生成 uuid；用 `portable-pty` 开伪终端，`TERM=xterm-256color`、`COLORTERM=truecolor`、`LANG` 沿用登录环境（缺省 `en_US.UTF-8`），执行 `$SHELL -l -c 'exec claude --session-id <uuid>'`（恢复时是 `--resume <id>`）。用登录 shell 是为了拿到用户的 PATH（nvm、homebrew 等），LaunchAgent 自带的环境里没有。
3. 启动后 3 秒内退出、且输出里有 `command not found` 时，回 `Error{ClaudeNotFound}`，提示在被控端终端里确认 `claude` 能运行。
4. 会话加入会话表，写 sessions.json，广播 `SessionChanged`，回 `Created` 并把这个连接加为订阅者。

#### 4.4.2 输出、订阅与画面恢复

- 每个会话一个读线程，从伪终端读到的字节同时：喂给 `vt100::Parser`（滚动历史 5000 行）；追加到每个订阅者的发送缓冲。
- 订阅（`Attach` / `Create` / `Restart`）时，在会话锁内生成 `Snapshot`：先输出历史行（`rows_formatted` 拼成带颜色的行，逐行换行推进滚动区），再清屏输出当前屏幕（`contents_formatted`），最后恢复光标位置、光标显示、备用屏幕、应用光标键、括号粘贴、鼠标模式等状态（`vt100::Screen` 的对应 getter）。生成快照和登记订阅者在同一把锁里完成，保证快照之后的输出一个字节不丢也不重复。
- 订阅者发送缓冲超过 4MB（网络卡住、手机在后台）时丢弃缓冲，标记“需要重发快照”，等它可写时发一份新的 `Snapshot`。这样慢的客户端不会拖住会话，也不会让服务端内存无限增长。
- 画面恢复的公共逻辑在 `crates/host/src/term/screen.rs::snapshot`，单元测试用录制的 claude 输出（含中文、emoji、宽字符、颜色）比较：把快照喂给一个新的 `vt100::Parser`，屏幕内容和原 parser 一致。

#### 4.4.3 输入与尺寸

- `Input` 原样写入伪终端主端。按键到字节的转换在客户端做（桌面在 4.5 的 `keys.rs`，手机由终端组件做），服务端不解释。
- `Resize`：更新会话尺寸，`portable-pty` 的 `resize`（内部发 SIGWINCH），同时 `vt100::Parser::set_size`。收到某个连接的 `Input` 时，如果它订阅时报的尺寸和当前不同，先按它的尺寸 resize（“跟最近操作的客户端”）。

#### 4.4.4 会话结束与服务重启

- 子进程退出：读线程读到 EOF 后 `wait` 拿退出码，状态改 `Exited{code}`，保留 parser，广播 `SessionChanged`。
- 会话服务启动时读 sessions.json，把上次是 `Running` 的改成 `Lost`。用户点“恢复”时走 `Restart`。
- 服务正常退出（launchctl bootout、SIGTERM）时，向所有子进程发 SIGHUP；Claude Code 收到后会保存会话记录，之后可以 `--resume`。

#### 4.4.5 连接与自动重连（桌面和手机共用的规则）

- 连接：建 SSH 连接 → 执行远端命令（和远程桌面同样的 `host_bridge_script` 定位方式，把 `host bridge` 换成 `host term-bridge`）→ 跳过杂讯找到 magic → `Hello` / `HelloAck` → `ListSessions`。
- 判定断开：每 5 秒 `Ping`，15 秒没收到任何数据就认为断开；ssh 进程退出（桌面）或 SSH 通道关闭（手机）立即认为断开。
- 重连：断开后立刻重连，失败按 1、2、4、8 秒间隔重试，最多等 15 秒一次，一直重试直到用户关闭窗口；手机端收到系统网络变化通知、从后台回到前台时跳过等待立刻重连。认证失败、主机指纹不符、版本不符不自动重试，直接显示原因。
- 重连成功后：重新 `ListSessions`，对之前打开着的会话重新 `Attach`（带当前尺寸），收到 `Snapshot` 后整屏替换。
- 断开期间：界面显示“重连中…”，终端画面保留最后状态；输入框的内容不清空，键盘直接输入的按键丢弃（避免重连后误执行一串积压的按键），输入框里点“发送”的内容在重连成功、收到快照后再发。

#### 4.4.6 桌面客户端

- 主界面“最近连接”每一项加一个“终端”按钮，“连接其他电脑”区块加“打开终端会话”按钮，打开这台主机的终端会话窗口（同一进程里的新 winit 窗口；每台主机最多一个，可以同时开多台主机、也可以和远程画面窗口同时开）。
- 窗口布局：左侧会话列表（运行中、已结束、历史会话三组，加“新建 Claude 会话”“新建终端”），右侧终端画面，底部一行快捷键（Esc、Tab、Shift+Tab、Ctrl+C、↑、↓、1、2、3）和可选的多行输入框（Enter 发送、Shift+Enter 换行，发送时整段作为括号粘贴加回车，避免 Claude 把换行当成提交）。
- 终端画面获得焦点时，键盘直接发给会话（按 `keys.rs` 转换），⌘C/⌘V（Windows 上 Ctrl+Shift+C/V）复制粘贴，粘贴走括号粘贴。鼠标拖选复制、滚轮看历史（在客户端自己的 vt100 历史里滚，不发给远端；远端开了鼠标模式时滚轮发给远端）。
- 终端渲染：客户端也用 `vt100::Parser` 维护画面，`term_view.rs` 用 egui 的 painter 按单元格画背景、文字（等宽字体，中文按 2 列宽）、光标。只在画面有变化时重画。
- 认证：沿用现有的 askpass 和钥匙串，同一台主机远程桌面记住的密码会话窗口也能用。

#### 4.4.7 手机端

- **公共库 `crates/mobile-core`**：
  - SSH 用 `russh`（客户端，tokio 运行时只在这个 crate 内部使用）。认证支持 ed25519 密钥和密码；主机公钥第一次连接时把指纹交给 App 让用户确认并保存，以后不符就拒绝连接。
  - 实现 4.3.2 的协议客户端和 4.4.5 的重连规则；不做终端模拟，`Snapshot` / `Output` 原样交给 App。
  - UniFFI 导出：`Client::new(config, listener)`、`connect`、`disconnect`、`network_changed()`、`list_history`、`list_dirs`、`create`、`attach`、`detach`、`input`、`resize`、`restart`、`close`；`listener` 回调 `on_state(Connecting/Connected/Reconnecting{reason}/Failed{reason})`、`on_sessions`、`on_snapshot(id, data)`、`on_output(id, data)`、`on_host_key(fingerprint) -> bool`。
  - 密钥：`generate_ed25519()` 返回私钥 PEM 和 `authorized_keys` 格式的公钥；私钥由 App 存到 Keychain / Keystore，连接时传给库。
- **iOS App（`mobile/ios`）**：SwiftUI，终端显示用 SwiftTerm（MIT），`NWPathMonitor` 监听网络变化，`scenePhase` 回到前台时调用 `network_changed()`。
- **Android App（`mobile/android`）**：Kotlin + Jetpack Compose，终端显示用 Termux 仓库里的 `terminal-view` / `terminal-emulator` 两个库（Apache 2.0，源自 Android Terminal Emulator；Termux 主程序是 GPLv3，不使用），只用它们解析和显示终端，连接仍走 `mobile-core`；用 JitPack 引入或把两个库的源码放进 `mobile/android/third_party/` 并保留 LICENSE，`ConnectivityManager.NetworkCallback` 监听网络变化。
- **两个 App 的界面一致**：主机列表（新增主机时默认生成 ed25519 密钥并显示公钥，提供复制和分享，用户自己加到 Mac 的 `~/.ssh/authorized_keys`；也可以改用密码登录，密码存 Keychain / Keystore）→ 会话列表（运行中、已结束、历史会话；新建 Claude 会话选目录；新建终端）→ 会话页（终端画面、快捷键栏、底部输入框，可用系统键盘的语音输入；双指缩放字号；横屏可用）。
- 构建：`scripts/build-mobile-ios.sh`（cargo 编 `aarch64-apple-ios`、`aarch64-apple-ios-sim`，打 xcframework，生成 Swift 绑定）、`scripts/build-mobile-android.sh`（`cargo-ndk` 编 `arm64-v8a`、`x86_64`，生成 Kotlin 绑定）。

### 4.5 公共逻辑

| 公共逻辑 | 位置 | 负责实现的阶段 |
| --- | --- | --- |
| 帧编解码泛型化（`encode_frame` / `write_frame` / `FrameReader` 支持任意 `Serialize`/`Deserialize` 消息类型，现有 `Message` 用法不变） | `crates/proto/src/frame.rs` | 阶段1 |
| 会话协议 `TermMessage`、`SessionInfo`、`HistoryItem`、错误码、常量 | `crates/proto/src/term.rs` | 阶段1 |
| 会话 socket 路径 `term_endpoint` | `crates/proto/src/local_ipc/unix.rs` | 阶段1 |
| 画面快照生成 | `crates/host/src/term/screen.rs` | 阶段2 |
| 会话协议同步客户端（握手、请求、推送分发、心跳，桌面和命令行共用） | `crates/client/src/term/conn.rs` | 阶段3 |
| 远端命令拼接（`term-bridge` 版本的 `host_bridge_script`） | `crates/client/src/cli.rs` | 阶段3 |
| 重连规则（间隔表、哪些错误不重试） | `crates/proto/src/term.rs::reconnect`（纯函数，桌面和手机公共库都调用） | 阶段1 |
| 按键 → 终端字节（桌面） | `crates/client/src/term/keys.rs` | 阶段4 |

### 4.6 备选方案

- **用 tmux / dtach / abduco 保持会话**：用户不想用 tmux；dtach 类工具不保存画面，重连时看不到之前的输出，还要另外做会话列表，不如自己管伪终端。
- **直接用 T3 Code**：调研结论是它用 Claude Agent SDK 而不是伪终端，手机 App 不支持 SSH，只能内网 HTTP 配对；默认开着使用统计，版本 0.1.x 迭代极快，fork 维护成本高。借鉴了它的终端接口划分（open / attach / write / resize）、Claude 历史会话扫描和恢复、手机端前后台切换后的重连。
- **Claude 会话用 Agent SDK 做聊天界面**：手机上体验更好，但用户确定 Claude 会话也跑在伪终端里，和空白终端用同一套，并且和本机终端里看到的一致。
- **画面状态用 `alacritty_terminal`**：功能更全，但没有“把当前画面导出成控制序列”的接口，要自己写；`vt100` 自带 `contents_formatted` / `rows_formatted`，正好满足快照需求，桌面渲染也够用。
- **只存原始输出、重连时整段回放**：Claude Code 不停重绘，原始输出很大，回放慢且容易错乱；改成维护画面状态后只发一屏加历史。
- **会话合进 `host serve`**：见 4.1，重启被控服务会关掉会话。
- **手机端用 Flutter / React Native 跨平台**：终端显示组件和以后的远程桌面视频解码都要写原生插件，省不了多少；原生界面加 Rust 公共库，两端共用协议和重连逻辑。
- **手机走 mosh 保持连接**：需要 aTrust 转发 UDP，且 mosh 只管一个 shell，会话保持和画面恢复本方案已经在服务端做了，重连代价只剩 SSH 握手。

## 5. 兼容性与上线

- 远程桌面协议、`host.sock`、`com.sshr.host` 都不变，老版本客户端照常连远程桌面；会话功能要求被控端也升级到新版本，客户端连到没有 `term-bridge` 的老被控端时，显示“被控端版本过低，请升级到 0.4.0 以上”（根据 ssh 输出里的未知子命令判断）。
- 版本号升到 0.4.0（根目录 `Cargo.toml` 的 `[workspace.package] version`、`Cargo.lock`、`README.md`）。
- 安装：`sshr host install` 和主界面“启用被控 / 重启被控服务”同时安装两个 LaunchAgent；“重启被控服务”只重启 `com.sshr.host`，会话服务仅在可执行文件路径或版本变化时重启（重启前在主界面提示“有 N 个会话正在运行，升级会结束它们，之后可以恢复”）。
- 回滚：卸载新版、装回 0.3.x 即可，`sessions.json` 和 `term.sock` 会被忽略；`sshr host uninstall` 会移除 `com.sshr.sessiond`。
- 手机 App 分发：Android 直接发 APK（release 构建用团队自己的签名证书，`scripts/build-mobile-android.sh` 产出）；iOS 用团队提供的 Apple 开发者账号签名，经 TestFlight 分发给团队成员。
- README 和 dmg 里的 `使用说明.txt` 增加“终端会话”和手机 App 的使用说明。

## 6. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| `vt100` 对 Claude Code 界面的某些控制序列支持不全（宽字符、emoji、同步输出模式等） | 快照恢复后画面错乱 | 阶段2 用录制的真实 claude 输出做快照一致性测试；有问题时重连客户端可发一次 resize 让 claude 自己重绘；仍不行再换 `alacritty_terminal` 自写导出 |
| 多台设备尺寸不同，来回切换时 Claude 反复重排 | 电脑上看到手机宽度的窄画面 | 尺寸跟最近操作的设备；桌面窗口重新获得焦点时按自己的尺寸 resize |
| 手机竖屏只有 40～50 列 | Claude 界面拥挤 | 支持横屏和双指缩放字号；输入框和快捷键栏减少直接在终端里打字的需要 |
| iOS 切到后台后连接很快被系统断开 | 回到前台要等重连 | 回前台立即重连；会话在服务端没断，重连后快照恢复 |
| 会话服务启动的 claude 访问“文稿”“桌面”等受保护目录时触发 macOS 隐私授权弹窗，远程时没人点 | 项目放在受保护目录时 claude 读写失败 | 使用说明里写明：项目放在这些目录下时，先在被控端本机打开一次授权，或把项目放到 `~/workspace` 这类普通目录 |
| `russh` 和 macOS sshd 的兼容性、aTrust 下的握手耗时 | 手机连不上或重连慢 | 阶段5 先在本机 sshd 和 aTrust 4G 下实测连接和重连；只用 ed25519 和常见算法 |
| 同一个 Claude 会话在普通终端和 sshr 会话里同时被写 | 会话记录混乱 | 恢复历史会话前提示“如果这个会话还在别的终端里运行，请先关掉”；`active_session` 防止 sshr 内部重复恢复 |
| 会话服务崩溃 | 所有运行中的会话结束 | LaunchAgent `KeepAlive` 自动拉起；会话信息已持久化，可以一键恢复；崩溃日志写到 `~/Library/Logs/sshr-sessiond.log` |
| Apple 开发者账号和 App 签名 | iOS App 装不到团队成员手机上 | 团队提供开发者账号，阶段7 开始前准备好（加入团队、建 App ID）；iOS 放在最后一个阶段，Android 先交付 |

## 7. 测试方案

- **单元测试**：
  - proto：`TermMessage` 编解码往返、`Hello` 变体序号固定、帧泛型化后现有 `Message` 测试全部通过、重连间隔表。
  - host：快照一致性（录制样本：claude 启动画面、带中文和 emoji 的回复、权限确认框、长输出滚动）、sessions.json 读写和 `Running → Lost` 转换、历史 jsonl 解析（正常、字段缺失、损坏、超大文件）、`ListDirs` 过滤、订阅缓冲超限后重发快照。
  - client：`keys.rs` 按键转换（方向键在普通 / 应用光标模式下、Shift+Tab、Ctrl 组合、⌥ 组合）、括号粘贴包装。
- **集成测试**：
  - `crates/host/tests/term_e2e.rs`：用临时目录作为数据目录和 socket 路径启动真实 `sshr host sessiond`，新建 shell 会话执行 `echo`、断开重连后快照里能看到之前的输出、resize 后 `stty size` 正确、关闭会话、重启服务后会话变 `Lost`。Claude 会话用一个假的 `claude` 脚本（放在临时 PATH 里，打印参数后等待输入）检查 `--session-id` / `--resume` 参数和工作目录。
  - `crates/client/tests/term_cli.rs`：`sshr term` 通过 `ssh` 替身（直接执行 `term-bridge` 的脚本）连真实 sessiond，完成列出、新建、输入、断开重连。
  - `crates/mobile-core/tests/`：连本机 sshd（开发机已开远程登录，`SSHR_TEST_SSH_TARGET` 未设置时跳过），走完连接、新建、输入、强制断开后自动重连、快照恢复。
- **手工验证（真机）**：
  - 桌面：第 1 节效果 1～4，加上远程桌面窗口和会话窗口同时打开互不影响；Windows 客户端连 Mac 被控端。
  - 手机：iPhone 和 Android 各走一遍效果 5，重点是 4G 下经 aTrust 使用、Wi-Fi 与 4G 切换、锁屏 1 分钟再回来、语音输入发消息、权限确认用快捷键选 1/2/3。
- **检查命令**：`cargo test --workspace`、`cargo clippy --all-targets -- -D warnings`、`scripts/check-windows.sh`（确认 Windows 客户端仍能编译）。

## 8. 开发计划

- [ ] 阶段1：会话协议与公共定义
  - 涉及模块：crates/proto（src/frame.rs、src/term.rs 新建、src/lib.rs、src/local_ipc/unix.rs、src/local_ipc/mod.rs）
  - 依赖：无
  - 验证方式：独立
  - 内容：帧编解码泛型化（现有 `Message` 调用点不改或只改类型参数）；`TermMessage` 及 4.3.2 的全部消息、`SessionInfo`、`HistoryItem`、错误码、`TERM_PROTO_VERSION`、`TERM_MAGIC`、限制常量；`reconnect` 间隔与“不重试”错误判断；`term_endpoint`（`~/Library/Application Support/sshr/term.sock`）。确认 `sshr-proto` 能为手机目标编译。单元测试见第 7 节
  - 完成标准：`cargo test -p sshr-proto` 通过；`cargo clippy -p sshr-proto --all-targets -- -D warnings` 通过；`cargo check -p sshr-proto --target aarch64-apple-ios` 和 `--target aarch64-linux-android` 通过（缺 target 时先 `rustup target add`）；`cargo test --workspace` 现有测试全部通过

- [ ] 阶段2：会话服务核心
  - 涉及模块：crates/host（src/term/mod.rs 新建、src/term/daemon.rs 新建、src/term/session.rs 新建、src/term/pty.rs 新建、src/term/screen.rs 新建、src/term/store.rs 新建、src/term/history.rs 新建、src/term/testdata/ 新建、src/lib.rs、src/cli.rs、Cargo.toml：加 `portable-pty`、`vt100`、`uuid`）、crates/host/tests/term_e2e.rs 新建
  - 依赖：阶段1
  - 验证方式：独立
  - 内容：`sshr host sessiond` 子命令；监听 `term.sock`（`bind_private`），每个连接一个线程处理 4.3.2 的请求；会话表、伪终端启动（登录 shell、环境变量、claude 参数）、读线程、`vt100` 画面与快照（4.4.2）、订阅者缓冲与超限重发、输入与 resize 规则（4.4.3）、退出与 `Lost`（4.4.4）、sessions.json、历史扫描、`ListDirs`；SIGTERM 时给子进程发 SIGHUP；日志 `~/Library/Logs/sshr-sessiond.log`。单元测试和 `term_e2e.rs` 见第 7 节
  - 完成标准：`cargo test -p sshr-host` 通过（含 `term_e2e`）；`cargo clippy -p sshr-host --all-targets -- -D warnings` 通过；每个新文件不超过 1000 行

- [ ] 阶段3：安装、通道与命令行客户端
  - 涉及模块：crates/host（src/install/macos.rs、src/term/bridge.rs 新建、src/cli.rs、src/bridge.rs）、crates/client（src/term/mod.rs 新建、src/term/conn.rs 新建、src/term/cli.rs 新建、src/cli.rs、src/lib.rs）、crates/client/tests/term_cli.rs 新建、crates/host/tests/install_plist.rs、README.md
  - 依赖：阶段2
  - 内容：`com.sshr.sessiond` 的 plist（放 `~/Library/LaunchAgents`，`RunAtLoad`、`KeepAlive`、日志路径；`uninstall` 时删除）、`install`/`uninstall`/`check` 同时处理两个服务，会话服务只在路径或版本变化时重启；`host term-bridge`（复用 `bridge::forward`，服务没运行时 kickstart 并等待）；客户端 `term-bridge` 版远端命令；`conn.rs` 同步协议客户端（握手、请求、推送分发、心跳、断开判定）；`sshr term` 命令行客户端（列出、新建、进入、`Ctrl+]` 返回列表、断开自动重连）；老被控端时的提示；README 增加命令行用法
  - 完成标准：`cargo test -p sshr-host -p sshr-client` 通过（含 `term_cli`、`install_plist`）；clippy 通过；本机执行 `sshr host install` 后 `launchctl print gui/$(id -u)/com.sshr.sessiond` 显示 running；`sshr term localhost --new shell` 能进入 shell，`Ctrl+]` 退出后再 `--attach` 能看到之前的输出
  - 试用点：在公司 Mac 上装好本阶段的版本后，用另一台电脑经 aTrust 执行 `sshr term <用户>@<公司 Mac IP>`，新建一个 Claude 会话问几句话，断开网络再连上，确认画面能恢复、对话能继续；再新建一个空白终端试用

- [ ] 阶段4：桌面客户端终端会话窗口
  - 涉及模块：crates/client（src/term/window.rs 新建、src/term/term_view.rs 新建、src/term/keys.rs 新建、src/term/list.rs 新建、src/term/mod.rs、src/home.rs、src/app.rs、src/prefs.rs、Cargo.toml：加 `vt100`）
  - 依赖：阶段3
  - 内容：主界面“终端”入口；每台主机一个终端会话窗口（4.4.6）：会话列表三组、新建 Claude（目录选择）/ 新建终端、恢复、关闭；`term_view.rs` 渲染、选择复制、滚动历史；`keys.rs`；快捷键栏和多行输入框；连接状态与自动重连（4.4.5）；字号记到 `client.conf`。单元测试覆盖 `keys.rs` 和括号粘贴
  - 完成标准：`cargo test -p sshr-client` 通过；clippy 通过；`scripts/check-windows.sh` 通过；本机打开窗口连 localhost，能新建 Claude 会话并对话、用 Shift+Tab 切换模式、在权限确认处按 1 通过；拔网线（或关 Wi-Fi）10 秒再恢复后窗口自动重连并恢复画面

- [ ] 阶段5：手机端公共库
  - 涉及模块：crates/mobile-core（Cargo.toml 新建、src/lib.rs 新建、src/ssh.rs 新建、src/client.rs 新建、src/reconnect.rs 新建、src/keys.rs 新建、uniffi.toml 新建、tests/live.rs 新建）、scripts/build-mobile-ios.sh 新建、scripts/build-mobile-android.sh 新建、Cargo.toml（workspace 依赖加 `russh`、`tokio`、`uniffi`）
  - 依赖：阶段1
  - 验证方式：独立
  - 内容：4.4.7 的公共库：russh 连接、密钥和密码认证、主机指纹确认、执行 `term-bridge`、协议客户端、重连（调用 `proto::term::reconnect`，加上 `network_changed()` 立即重连）、ed25519 密钥生成、UniFFI 导出；两个构建脚本生成 xcframework + Swift 绑定、Android `.so` + Kotlin 绑定
  - 完成标准：`cargo test -p sshr-mobile-core` 通过；设置 `SSHR_TEST_SSH_TARGET=<用户>@localhost` 后 `tests/live.rs` 通过（需要阶段3 已装好会话服务）；clippy 通过；`scripts/build-mobile-ios.sh` 产出 `target/mobile/SshrCore.xcframework`；`scripts/build-mobile-android.sh` 产出 `arm64-v8a` 的 `.so` 和 Kotlin 绑定

- [ ] 阶段6：Android App
  - 涉及模块：mobile/android（新建：Gradle 工程、MainActivity、HostListScreen、SessionListScreen、SessionScreen、TerminalBridge（terminal-view 适配）、KeyStore 封装、NetworkMonitor）
  - 依赖：阶段5
  - 内容：4.4.7 的界面和行为：主机管理（生成密钥、复制公钥、密码登录、指纹确认）、会话列表、新建 / 恢复 / 关闭、terminal-view 显示快照和输出、快捷键栏、输入框（断开时保留）、双指缩放、横屏、网络变化和回前台重连；release APK 签名
  - 完成标准：`cd mobile/android && ./gradlew assembleDebug assembleRelease` 成功；模拟器连开发机能新建 shell 会话并输入；真机经 aTrust 4G 走完第 7 节手机端手工验证

- [ ] 阶段7：iOS App
  - 涉及模块：mobile/ios（新建：Xcode 工程、App 入口、HostListView、SessionListView、SessionView、TerminalBridge（SwiftTerm 适配）、KeychainStore、NetworkMonitor）
  - 依赖：阶段5、阶段6
  - 内容：与阶段6 相同的界面和行为，用 SwiftUI + SwiftTerm（交互细节照 Android 版试用后的结论）
  - 完成标准：`xcodebuild -project mobile/ios/SSHRemote.xcodeproj -scheme SSHRemote -destination 'platform=iOS Simulator,name=iPhone 16' build` 成功；模拟器连本机 Mac 能新建 shell 会话并输入；真机经 aTrust 4G 走完第 7 节手机端手工验证；`xcodebuild archive` 并上传后，团队成员能在 TestFlight 里安装

## 9. 规模与简化

- 阶段数：7 个（被控端和协议 3 个，桌面 1 个，手机公共库 1 个，Android、iOS 各 1 个）；预计工时：阶段1 约 4 小时、阶段2 约 14 小时、阶段3 约 8 小时、阶段4 约 14 小时、阶段5 约 12 小时、阶段6（Android）约 16 小时、阶段7（iOS）约 14 小时，合计约 82 小时。阶段4 和阶段5 可以并行；按用户要求先做 Android，iOS 在 Android 之后。
- 交给现有能力完成：伪终端用 `portable-pty`；终端解析和画面快照用 `vt100`；手机终端显示用 SwiftTerm 和 Termux terminal-view，不自己写手机端终端模拟；SSH 认证加密桌面用系统 ssh、手机用 `russh`；网络接入用现有的 aTrust；会话恢复用 Claude Code 自带的 `--session-id` / `--resume`；跨语言绑定用 UniFFI 自动生成。
- 可以砍掉或推迟：
  - 目录逐级浏览（`ListDirs` 的 `path`）：可以只给最近项目目录加手动输入路径，影响是第一次在新目录开会话时要手打路径。
  - 历史会话列表：可以推迟，影响是普通终端里跑过的会话没法在 sshr 里恢复（sshr 自己的会话仍可恢复）。
  - 桌面多行输入框：可以推迟，桌面直接在终端里打字也能用。
  - iOS App（阶段7）：可以在 Android 试用后再做，不影响 Android 和桌面使用。

## 10. 待确认问题

无。已确认（2026-12-31）：会话服务登录后自动启动；Android 直接发 APK；iOS 由团队提供 Apple 开发者账号，用 TestFlight 分发；手机默认用 App 生成的密钥登录，保留密码登录；Android 终端显示只用 Termux 仓库里 Apache 2.0 的 `terminal-view` / `terminal-emulator` 两个库，不使用 Termux 主程序；先做 Android。

## 11. 修复记录

| 缺陷 | 原因 | 改动 | 提交 |
| --- | --- | --- | --- |
