# Windows 被控端 SYSTEM 服务技术方案

开发状态: BLOCKED
方案评审: 通过（2026-12-15）
需求来源: 对话需求（被控端改成和 UU 远程一样的 SYSTEM 服务架构，UAC 窗口和锁屏界面也能远程看到、远程操作，包括远程输入密码解锁）
作者: Claude　　日期: 2026-12-15

## 1. 背景与目标

Windows 被控端现在是每个用户一个计划任务（`SSHRemote Host (<用户名>)`），以该用户身份运行在他的桌面会话里，管理员账户为最高权限运行。UAC 提权窗口、锁屏和登录界面显示在 Winlogon 安全桌面上，只有 SYSTEM 身份的进程能访问，所以这些时候控制端只能看到黑屏（被控端发 `CaptureBlocked`），也点不了。

UU 远程、TeamViewer、RustDesk 的做法是：一个以 SYSTEM 运行在会话 0 的系统服务，在控制台会话里以 SYSTEM 令牌拉起工作进程；工作进程跟着“当前接收输入的桌面”切换，在普通桌面和安全桌面上都能抓屏、注入键鼠。本方案照这个结构改造被控端。

完成后要达到的效果（都在真机上检查）：

1. 被控端弹出 UAC 窗口时，控制端能看到它，能点“是”/“否”。
2. 被控端锁屏（Win+L）后，包括锁屏后屏幕已熄灭的情况，控制端能看到锁屏界面，能点开并输入密码解锁。
3. 被控端重启后、还没有人登录时，控制端能连上、看到登录界面并登录。
4. 不是本机管理员的账户即使能 ssh 登录这台电脑，也连不上被控端。
5. 从现在的计划任务模式升级后，原来的连接方式（控制端命令、地址）不变，控制端不用升级。

## 2. 范围

**本次要做：**
- 新的被控端运行模式“系统服务模式”：Windows 服务 `SSHRemoteHost`（LocalSystem，自动启动）+ 控制台会话里的 SYSTEM 工作进程。
- 工作进程跟随输入桌面（普通桌面 / UAC / 锁屏 / 登录界面）切换抓屏、键鼠注入和唤醒屏幕。
- 新的本机管道：全机唯一的系统管道，只允许本机管理员组的账户连接，两端互相核验身份。
- 安装、卸载、状态查询、升级：管理员启用被控时安装系统服务（一次 UAC），停用时卸载；主界面和安装程序跟着改。
- 从计划任务模式自动迁移：安装系统服务时删除本用户的计划任务。

**本次不做：**
- 发送 Ctrl+Alt+Del（SAS）。Windows 10/11 默认锁屏不需要按 Ctrl+Alt+Del；开启了“要求按 Ctrl+Alt+Del”策略的电脑本次不支持远程解锁，以后再加 `SendSAS`。
- 控制端自动重连。控制台会话变化（注销、切换用户）时工作进程要换会话重启，当前连接会断开，用户手动重连。锁屏、UAC 不换会话，不会断。
- 远程桌面（RDP）会话、快速切换用户后在后台的会话：只服务“控制台会话”（屏幕上正在显示的那个）。
- macOS 被控端：不变。
- 控制端：不改。远程命令仍是 `.\AppData\Local\Programs\SSHRemote\sshr.exe host bridge`，提示信息由 `bridge` 打印到 stderr，现有控制端会显示 ssh 输出的最后几行（`crates/client/src/launcher.rs::failure_message`）。
- 安装程序改成全机安装（装到 Program Files）：不做，见 4.6。
- 非管理员账户的系统服务模式：标准用户装不了系统服务，继续用计划任务模式。

## 3. 现状分析

| 部分 | 现在的做法 | 文件 |
| --- | --- | --- |
| 子命令分发 | `serve` / `bridge` / `check` / `install` / `uninstall`，客户端可执行文件里加前缀 `host` | `crates/host/src/cli.rs`、`crates/client/src/lib.rs::run_host` |
| 本机管道 | 名字 `\\.\pipe\sshr-host-<本人 SID>`；受保护的 DACL 只放行本人 SID；服务端用 `ImpersonateNamedPipeClient` 核对对方 SID 等于自己，客户端用 `GetNamedPipeServerProcessId` + `OpenProcessToken` 核对服务端 SID 等于自己；客户端以 `GENERIC_READ \| GENERIC_WRITE` 打开 | `crates/proto/src/local_ipc/{mod.rs,windows.rs}`（`host_endpoint`、`PipeSecurity::only`、`check_pipe_client`、`check_peer_pid`、`open_pipe`） |
| 服务与会话 | `serve_socket` 循环 accept，每个连接一个会话线程，新会话握手后替换旧会话；构建指纹写在 `%LOCALAPPDATA%\sshr\host.build` | `crates/host/src/server.rs`、`session.rs`、`media.rs` |
| 抓屏 | DXGI 桌面复制，在 `dxgi-capture` 线程；`E_ACCESSDENIED` 视为安全桌面，发 `CaptureBlocked`，失败后按 200 ms→2 s 的间隔重建 | `crates/host/src/windows/capture.rs` |
| 键鼠注入 | 在会话线程里直接 `SendInput`；失败只记一次日志 | `crates/host/src/windows/input/sendinput.rs` |
| 唤醒屏幕 | `power::wake_display` 在会话线程里用 `SendInput` 发一次零距离鼠标移动 | `crates/host/src/windows/power.rs` |
| 桌面状态 | `SessionState`：进程会话、控制台会话、输入桌面名（私有函数 `input_desktop_name`，只读打开） | `crates/host/src/windows/session.rs` |
| 剪贴板 | `sshr-clipboard` 线程上的消息窗口，轮询序号 | `crates/clipboard/src/windows.rs` |
| 路径与日志 | 数据和日志都在 `%LOCALAPPDATA%\sshr` | `crates/proto/src/paths.rs`、`crates/host/src/logging.rs` |
| 安装 | `schtasks /XML` 注册计划任务；管理员未提权时以管理员身份重跑 `host install` | `crates/host/src/install/windows.rs`、`install/windows/{service.rs,elevate.rs}` |
| 主界面 | 查询运行状态、启用、停用、版本变化后自动重装 | `crates/client/src/host_service.rs` |
| 安装程序 | 装到 `%LOCALAPPDATA%\Programs\SSHRemote`，安装前 `host uninstall`、安装后按原状态 `host install`，卸载时 `host uninstall` | `packaging/windows/installer.nsi` |

当前代码里没有任何 Windows 服务相关代码，也没有 `SetThreadDesktop` / `CreateProcessAsUserW` / `DuplicateTokenEx`。

### 可复用的已有代码

| 功能 | 已有实现（文件:类/方法） | 用在哪些阶段 |
| --- | --- | --- |
| 命名管道监听、重叠 I/O、取消 | `proto/src/local_ipc/windows.rs::LocalListener`、`LocalStream` | 阶段1 |
| 管道客户端身份（模拟取令牌） | `local_ipc/windows.rs::TokenUserInfo::of_pipe_client` | 阶段1 |
| SDDL 转安全描述符 | `local_ipc/windows.rs::PipeSecurity` | 阶段1 |
| 会话与输入桌面名 | `host/src/windows/session.rs::SessionState`、`input_desktop_name`（改为 `pub(crate)`） | 阶段3 |
| 抓屏重建与失败间隔 | `host/src/windows/capture.rs::Worker`、`retry_delay` | 阶段3 |
| 以管理员身份重跑 | `host/src/install/windows/elevate.rs::{can_elevate, run_elevated}` | 阶段4 |
| 等服务起来（按管道判断） | `install/windows/service.rs::wait_running` | 阶段4 |
| 服务用的可执行文件选择 | `install/windows.rs::service_exe`、`proto::paths::WINDOWS_CONSOLE_EXE` | 阶段4 |
| 计划任务结束与删除 | `install/windows/service.rs::Task::{end, delete}` | 阶段4 |
| 文件日志、panic 写日志 | `host/src/logging.rs::{init_file, log_panics_to}` | 阶段2 |
| SCM 交互（服务入口、状态上报、安装、启停、查询） | `windows-service` crate（新增依赖） | 阶段2、4 |

## 4. 方案设计

### 4.1 整体思路

```
控制端 ──ssh──> sshd（会话 0，以 ssh 用户身份）
                 └─ %USERPROFILE%\AppData\Local\Programs\SSHRemote\sshr.exe host bridge
                      │ 服务 SSHRemoteHost 已安装：只连系统管道 \\.\pipe\sshr-host-system
                      │ 未安装：连本人管道（计划任务模式）
                      ▼
服务 SSHRemoteHost（LocalSystem，会话 0）
  "C:\Program Files\SSHRemote\sshr.exe" host service
   ├─ 监听控制台会话变化（登录、注销、切换用户）
   └─ 在控制台会话里以 SYSTEM 令牌拉起并看护工作进程：
        "C:\Program Files\SSHRemote\sshr.exe" host serve --system
          ├─ 监听系统管道，只接受本机管理员组的账户
          ├─ 抓屏线程、注入线程、保持亮屏线程（唤醒屏幕）都跟随输入桌面（Default ↔ Winlogon）
          └─ 其余（编码、剪贴板、会话替换）沿用现有代码
```

两种运行模式并存：

| | 系统服务模式（新） | 计划任务模式（现有） |
| --- | --- | --- |
| 谁能用 | 管理员账户（启用时弹一次 UAC） | 标准用户 |
| 进程身份 | SYSTEM，控制台会话 | 本人，本人桌面会话 |
| UAC / 锁屏 / 登录界面 | 能看能操作 | 黑屏 |
| 没人登录时 | 能连 | 不能 |
| 管道 | `\\.\pipe\sshr-host-system` | `\\.\pipe\sshr-host-<SID>` |
| 谁能连 | 本机管理员组成员 | 本人 |
| 日志 | `%ProgramData%\SSHRemote\logs` | `%LOCALAPPDATA%\sshr\logs` |

### 4.2 数据模型

无数据库，无配置文件。

- 服务用的可执行文件：`%ProgramFiles%\SSHRemote\sshr.exe`，由安装步骤从用户安装目录复制（见 4.6）。目录继承 Program Files 的权限，普通用户只读。
- 日志目录：`%ProgramData%\SSHRemote\logs`，安装步骤创建，设为受保护的 DACL：SYSTEM、Administrators 完全控制，Users 只读（`ProgramData` 默认允许普通用户在子目录里建文件，不改的话别人能抢先创建日志文件）。文件 `sshr-service.log`（服务）、`sshr-host.log`（工作进程）。

### 4.3 接口设计

**子命令（`crates/host/src/cli.rs`）：**

| 命令 | 说明 |
| --- | --- |
| `host service` | 只由服务控制管理器（SCM）启动；在会话 0 里运行服务主循环 |
| `host serve --system` | 只由服务拉起；在控制台会话里以 SYSTEM 运行，监听系统管道 |
| `host install` | 管理员（或能提权的管理员）：安装/更新系统服务；标准用户：注册计划任务（现状） |
| `host uninstall` | 有系统服务时停止并删除服务、删除 Program Files 下的副本（需要管理员）；同时删除本人的计划任务 |
| `host check` | 增加系统服务状态、已装版本、系统管道所有者 |
| `host bridge` | 服务已安装时只连系统管道（找不到时 15 秒内重试）；未安装时连本人管道 |

**`sshr_proto::local_ipc`（Windows）新增：**

- `system_host_endpoint() -> Endpoint`：`\\.\pipe\sshr-host-system`。
- `PipeSecurity::system()`：SDDL `O:SYD:P(A;;GA;;;SY)(A;;0x0012019B;;;BA)`。给管理员组的权限是 `FILE_GENERIC_READ | FILE_WRITE_DATA`（不含 `FILE_APPEND_DATA`，对管道来说它就是“创建管道实例”的权限，给了就能冒充服务端）。
- `LocalListener::bind_system(endpoint)`：用上面的安全描述符建管道；`accept` 时用模拟取到的对方令牌做 `CheckTokenMembership(BUILTIN\Administrators)`，不是成员的按 `PermissionDenied` 拒绝，日志写对方 SID。
- `LocalStream::connect_system(endpoint)`：以 `GENERIC_READ | FILE_WRITE_DATA` 打开（不再要 `GENERIC_WRITE`，否则会因为没有创建实例的权限而打不开），连上后 `GetSecurityInfo(OWNER_SECURITY_INFORMATION)` 读管道所有者，必须是 SYSTEM（`S-1-5-18`），否则断开。现有的 `connect`（同用户校验）不变。
- `system_service_installed() -> bool`：用 `OpenSCManagerW` + `OpenServiceW(SERVICE_QUERY_STATUS)` 查询服务是否存在（普通用户有查询权限）；放在 `crates/host` 里（用 `windows-service` crate）。

**协议：** 不变。

### 4.4 关键流程

#### 4.4.1 服务主循环（`host service`，会话 0）

用 `windows-service` crate 处理 SCM 的注册、状态上报和控制请求，接受 `STOP`、`SHUTDOWN`、`SESSIONCHANGE`。

1. 启动：初始化 `sshr-service.log`，上报 `Running`。
2. 看护循环：
   - 取控制台会话 `WTSGetActiveConsoleSessionId`；为 `0xFFFFFFFF`（会话切换中）时等 1 秒再取。
   - 没有工作进程，或工作进程不在当前控制台会话，就拉起一个（4.4.2）。
   - 等待以下任一事件：工作进程退出、收到 `SESSIONCHANGE`、停止请求。
   - 工作进程异常退出：按 1 s、2 s、4 s…最多 30 s 的间隔重拉；稳定运行 60 秒后重置间隔。
   - 收到 `SESSIONCHANGE` 后重新取控制台会话号，**只有会话号变了**才结束旧进程、按新会话重拉（锁屏、解锁不换会话号）。
3. 停止：结束工作进程（放在 Job 对象里，`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，服务进程意外退出时也会被系统结束），上报 `Stopped`。

#### 4.4.2 在控制台会话里以 SYSTEM 拉起工作进程

1. `OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_SESSIONID | TOKEN_ADJUST_DEFAULT | TOKEN_ASSIGN_PRIMARY)`。
2. `DuplicateTokenEx(..., SecurityImpersonation, TokenPrimary)`。
3. `SetTokenInformation(TokenSessionId, <控制台会话>)`（需要 `SeTcbPrivilege`，LocalSystem 默认拥有且已启用）。
4. `CreateProcessAsUserW(token, "<ProgramFiles>\SSHRemote\sshr.exe", "... host serve --system", STARTUPINFOW{ lpDesktop: "winsta0\\default" }, CREATE_NO_WINDOW | CREATE_SUSPENDED)`（环境块传空，继承服务的环境），放进 Job 后 `ResumeThread`。
5. 工作进程的标准输出、错误不接管，它自己写 `sshr-host.log`。

#### 4.4.3 跟随输入桌面（工作进程）

`SetThreadDesktop` 只对“没有窗口和钩子的线程”有效；DXGI 桌面复制和 `SendInput` 都只对调用线程所在的桌面有效。所以：

- 新增 `windows/desktop.rs::InputDesktop`：`attach()` 用 `OpenInputDesktop(0, false, GENERIC_ALL)` 打开当前输入桌面，`SetThreadDesktop` 切过去，记下名字（`Default` / `Winlogon` / `Screen-saver`）；`changed()` 用 `input_desktop_name()` 比较名字是否变了。切换时关闭旧句柄。
- **抓屏线程**：每次（重新）建复制前先 `attach()`。`DXGI_ERROR_ACCESS_LOST`、`E_ACCESSDENIED` 时先 `attach()` 再重建，失败间隔沿用 `retry_delay`。输入桌面切换后旧复制会报 `ACCESS_LOST`，自然走这条路。`attach()` 本身失败（计划任务模式打不开 Winlogon 桌面）时照旧发 `CaptureBlocked`。
- **注入线程**：`WinInjector` 改为把事件送进自己的 `sendinput` 线程（有界通道），该线程注入前检查 `changed()`，变了就 `attach()`；`SendInput` 返回值小于请求数时 `attach()` 后重试一次。会话线程不再直接调 `SendInput`。
- **唤醒屏幕**：`power::wake_display` 的零距离鼠标移动改由保持亮屏的线程发送（该线程没有窗口，发送前临时切到输入桌面；`keep_display_awake` 调用时注入器还没创建，所以不走注入线程），锁屏且屏幕已熄灭时才能在 Winlogon 桌面上唤醒屏幕；`keep_display_awake` 的 `SetThreadExecutionState` 不受桌面影响，不改。
- **剪贴板**：线程有消息窗口，不能切桌面，留在 `Default` 桌面。安全桌面上不同步剪贴板，本来也没有用处。
- **权限检查**：`permissions()` 不改（工作进程在控制台会话里，`on_console` 本来就成立）。

计划任务模式（本人身份）也走同一套代码，行为和现在一样。

#### 4.4.4 连接与身份核验

1. `bridge`（ssh 用户身份）：
   - `system_service_installed()` 为真：只用 `connect_system`；管道不存在（工作进程重启中）时每 500 ms 重试，最多 15 秒；所有者不是 SYSTEM 时报错退出。
   - 为假：沿用现有 `connect`（计划任务模式）。
   - 连接被拒或超时，在 stderr 打印中文原因（如“被控端只允许本机管理员账户连接，当前账户 xxx 不是管理员”“被控端服务没有运行”），控制端会在失败说明里显示。
2. 工作进程 `accept`：对方不是管理员组成员就记日志 `rejected connection: <SID> not an administrator` 并断开。
3. 管理员账户连上后，看到的是控制台会话的画面，不管当前是谁登录、是否锁屏。

#### 4.4.5 安装、升级、卸载

`host install`（管理员；未提权时先通过 `elevate::run_elevated` 以管理员身份重跑）：

1. 检查本程序不在临时目录（沿用 `check_install_location`）。复制源固定为本程序所在目录下的 `sshr.exe`（`WINDOWS_CONSOLE_EXE`），不论当前运行的是 `sshr.exe` 还是 `SSHRemote.exe`。
2. 若服务存在：正在启动（`START_PENDING`）时先等它启动完，再 `ControlService(STOP)`，轮询 `QueryServiceStatus` 直到 `SERVICE_STOPPED`（各最多 10 秒），确保服务进程不再占用 Program Files 里的 `sshr.exe`。
3. 创建 `%ProgramFiles%\SSHRemote`，把 `sshr.exe` 复制到临时名再改名为 `sshr.exe`，避免半截文件。
4. 准备 `%ProgramData%\SSHRemote` 和其下的 `logs`（服务和工作进程启动时也走同一个函数 `prepare_system_dirs`）：用 `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` 打开目录本身（不跟随链接），是链接、不是目录、打不开或所有者不是 SYSTEM / Administrators 的，说明是别人建的，不跟随链接删掉后重建；然后在这个句柄上把所有者设为 Administrators、DACL 设为 4.2 的受保护 DACL（带 OICI 继承，`SetKernelObjectSecurity`，不改动已有子项）。两层目录都受保护后，普通用户无法在里面建目录或换成链接。
5. `CreateServiceW` 或 `ChangeServiceConfigW`：`SERVICE_WIN32_OWN_PROCESS`、`SERVICE_AUTO_START`、LocalSystem、命令行 `"<ProgramFiles>\SSHRemote\sshr.exe" host service`；失败恢复动作设为 1 分钟后重启。
6. `StartServiceW`，等系统管道可连且 1 秒后仍可连（沿用 `wait_running` 的写法，换成 `connect_system`）。
7. 删除本人的计划任务（若有），停掉它的进程。

第 2 步停了正在运行的服务之后，第 3～6 步任何一步失败，都先把服务重新启动（用当时在位的那份 `sshr.exe`）并记日志，再返回错误。标准用户在已装系统服务的电脑上运行 `host install` 时以退出码 3 退出（只有管理员能更新服务），安装程序据此给出单独的提示。

`host uninstall`：服务存在时（以管理员身份）停止并删除服务、删除 `%ProgramFiles%\SSHRemote`；删除本人的计划任务。

**状态查询**（主界面用）：
- `service_running()`：服务已安装时，系统管道能连上即为运行中；否则看本人管道（现状）。
- `service_outdated()`：服务已安装时，运行 `"<ProgramFiles>\SSHRemote\sshr.exe" host --version` 取已装版本，**只有本程序版本更高**时才算过时（避免多个账户装了不同版本时互相覆盖）；计划任务模式沿用指纹。
- 主界面版本过时时照旧调用 `install`，系统服务模式下会弹一次 UAC（每次升级一次）。

**安装程序（installer.nsi）**：
- `DetectHost` 增加“服务是否存在”（`sc query SSHRemoteHost`）。
- 两种模式都不运行旧版的 `host uninstall`：本人的计划任务存在时只 `schtasks /End` 结束它（不需要管理员），任务本身保留。被占用的 `sshr.exe`（控制端 ssh 会话里的 `host bridge`、终端）改名为 `sshr.exe.old` 让出文件名，下次安装时删除；`SSHRemote.exe` 不改名，旧版窗口开着会把计划任务重新指向改名后的路径，仍提示用户关闭窗口。
- 系统服务模式：不停止服务（服务用的是 Program Files 里的副本，不占用安装目录的文件），文件复制完后运行一次 `sshr.exe host install`（弹一次 UAC）。用户点“否”时服务保持旧版本继续可用；退出码 3（标准用户）时提示“本机的被控系统服务需要管理员账户更新：请用管理员账户运行安装程序。旧版本仍在运行。”
- 计划任务模式：文件复制完后运行一次新版 `sshr.exe host install`。管理员弹一次 UAC，装好系统服务并删除计划任务；标准用户重新注册计划任务。失败或用户点“否”时计划任务还在、指向安装目录里的新文件，`schtasks /Run` 把它重新启动，并提示远程控制继续按原来的方式运行。用户取消安装（窗口没关）时同样 `schtasks /Run` 恢复旧任务。
- 卸载时 `host uninstall`（服务存在时弹一次 UAC），并删除 `sshr.exe.old`。

#### 4.4.6 主界面

Windows 的检查项：
- 系统服务模式：“系统服务运行中”。
- 计划任务模式：保留现有“桌面会话”检查，并提示“当前账户不是管理员：锁屏、UAC 和登录界面无法远程操作”。

启用成功的提示加一句“锁屏、UAC 和登录界面也能远程操作；注销或切换用户时连接会断开，需要重新连接”。

### 4.5 公共逻辑

| 公共逻辑 | 位置 | 负责实现的阶段 |
| --- | --- | --- |
| 系统管道名、服务名常量（`SSHRemoteHost`） | `crates/proto/src/local_ipc/windows.rs`（管道名）、`crates/host/src/windows/system_paths.rs`（服务名、Program Files / ProgramData 路径） | 阶段1 |
| `system_service_installed()` | `crates/host/src/windows/system_paths.rs` | 阶段1 |
| 受保护 DACL 的目录创建 | `crates/host/src/windows/system_paths.rs` | 阶段2（日志目录先用到） |

### 4.6 备选方案

| 方案 | 不选的原因 |
| --- | --- |
| 安装程序改成全机安装（装到 Program Files），服务直接用安装目录的程序 | 控制端远程命令写死了用户目录路径，改了要同时升级所有控制端；安装程序要整体提权。只把服务用的程序复制一份到 Program Files，控制端和安装程序都不用改 |
| 服务直接运行用户目录里的程序 | 用户目录本人可写，任何以本人身份运行的程序都能替换它，从而以 SYSTEM 执行代码，是提权漏洞 |
| 允许名单文件（`host.conf`，每个账户启用时加进去） | 要维护文件、目录权限、变更通知；能装系统服务的本来就是管理员，管理员也能改名单，名单挡不住管理员。改为直接检查管理员组 |
| 只关掉 UAC 的安全桌面（`PromptOnSecureDesktop=0`） | 只能看到 UAC 窗口；UAC 窗口权限高于被控进程，点击会被拦截；锁屏和登录界面仍然不行；降低整机安全性 |
| 工作进程以用户令牌运行、只在安全桌面时切 SYSTEM 进程 | 两个进程间要交接会话、编码器和连接，复杂度高；UU、RustDesk 都是工作进程直接用 SYSTEM |
| 自己写 SCM 交互（`StartServiceCtrlDispatcherW` 等） | `windows-service` crate 是常用的成熟实现，处理好了服务入口的线程模型和状态上报 |

## 5. 兼容性与上线

- **控制端**：不需要升级。
- **从计划任务模式升级**：新版安装后（安装程序最后一步或主界面检测到版本变化），以管理员身份运行 `host install`，删除旧计划任务，切换到系统服务模式。用户不点 UAC 时保持计划任务模式继续可用（没有锁屏/UAC 能力），主界面给出提示。
- **回滚**：`host uninstall` 删除服务后，再用旧版本启用被控即回到计划任务模式。
- **多用户电脑**：一台电脑一个系统服务，所有管理员账户都能连，看到的是当前控制台画面（谁登录都一样），在主界面说明里写清楚。

## 6. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 被控端以 SYSTEM 运行，漏洞影响面变大 | 本机提权 | 程序在 Program Files（普通用户只读）；管道 DACL 只放行管理员组且不给创建实例的权限；协议解析沿用现有的长度和版本检查 |
| 冒充管道（服务未运行时普通用户抢先创建同名管道） | 骗取控制端的输入（含解锁密码） | `bridge` 核对管道所有者必须是 SYSTEM，不是就断开、不退回 |
| 工作进程重启的空档里，普通用户抢先创建同名管道 | 工作进程因 `FILE_FLAG_FIRST_PIPE_INSTANCE` 一直起不来（拒绝服务） | 只有本机已登录用户能做到，且只影响可用性；工作进程绑定失败时日志写出占用者进程号（`GetNamedPipeServerProcessId`），`host check` 也显示；本次不做更多防护 |
| `SetThreadDesktop` 在有窗口的线程上失败 | 抓屏或注入跟不上桌面切换 | 抓屏、注入各用专门的线程，不创建窗口；剪贴板线程不切换 |
| 锁屏要求 Ctrl+Alt+Del | 无法远程解锁 | 本次不做，`host check` 和主界面提示该策略已开启（`DisableCAD=0`） |
| DXGI 在 Winlogon 桌面上的表现（分辨率、第一帧延迟） | 切换后短时间黑屏 | 复用现有重建逻辑；阶段3 真机检查切换延迟 |
| 部分安全软件拦截 `CreateProcessAsUserW` 或服务安装 | 启用失败 | 失败时保留计划任务模式，日志写明原因 |
| 注销、切换用户时连接断开 | 要手动重连 | 本次不做自动重连；只在会话号真的变化时重启工作进程 |

## 7. 测试方案

- **单元测试（Mac 上也能跑的纯逻辑）**：管道 SDDL 字符串；工作进程命令行拼接；重拉间隔计算；版本比较（`service_outdated` 的判断）。
- **Windows 编译**：GitHub CI（`windows-client.yml`）打包即编译检查；`scripts/check-windows.sh` 可在本机做交叉检查。
- **真机验证（测试用 Windows 电脑 `pudongkai@100.104.157.43`，ssh 已配好公钥）**：
  1. 安装：从计划任务模式升级，服务运行、计划任务被删、系统管道存在且所有者为 SYSTEM。
  2. 连接：控制端正常连上，画面、键鼠、剪贴板正常。
  3. UAC：运行一个需要管理员的程序，控制端能看到 UAC 窗口并点“是”。
  4. 锁屏：Win+L 后控制端能看到锁屏，点开并输入密码解锁；等屏幕熄灭后再连，也能看到并解锁。
  5. 重启：`shutdown /r`，开机后控制端能连上登录界面并登录。
  6. 注销 / 切换用户：连接断开，重连后看到登录界面或新用户桌面。
  7. 权限：用非管理员账户 ssh 运行 `host bridge`，被拒绝，stderr 有中文原因，日志有 `not an administrator`。
  8. 多显示器（如果测试电脑能接外接显示器）：锁屏时选择的显示器正常显示。
  9. 卸载：`host uninstall` 后服务和 Program Files 副本删除。

## 8. 开发计划

- [x] 阶段1：系统管道与身份核验
  - 涉及模块：crates/proto（src/local_ipc/windows.rs、src/local_ipc/mod.rs、Cargo.toml）、crates/host（src/windows/system_paths.rs 新建、src/windows/mod.rs、src/server.rs、src/bridge.rs、src/cli.rs、Cargo.toml）
  - 依赖：无
  - 验证方式：独立
  - 内容：`system_host_endpoint`；`PipeSecurity::system`；`LocalListener::bind_system`（accept 时检查管理员组）；`LocalStream::connect_system`（以 `GENERIC_READ | FILE_WRITE_DATA` 打开，核对所有者为 SYSTEM）；`system_paths.rs`（服务名、Program Files / ProgramData 路径、`system_service_installed`，加 `windows-service` 依赖）；`serve --system` 参数（使用系统管道）；`bridge` 按 4.4.4 选择管道、重试和中文提示。单元测试覆盖 SDDL 字符串
  - 完成标准：`cargo test -p sshr-proto -p sshr-host` 通过；CI 打包（Windows 编译）通过
  - 验证：macOS `cargo test -p sshr-proto -p sshr-host`、`cargo clippy -p sshr-proto -p sshr-host --all-targets -- -D warnings` 通过；CI 打包 49479446077 通过；独立验证后修正：服务是否安装只认“服务不存在”（查询被拒也算已安装）、读管道所有者失败按身份不符处理、提示带账户名；`paths::known_folder` 改为公开供 host 复用；改动 local_ipc/windows.rs、local_ipc/mod.rs、paths.rs、host windows/system_paths.rs、server.rs、bridge.rs、cli.rs

- [x] 阶段2：系统服务与工作进程看护
  - 涉及模块：crates/host（src/windows/service/mod.rs 新建、src/windows/service/spawn.rs 新建、src/windows/mod.rs、src/cli.rs、src/logging.rs、Cargo.toml：windows 特性加 `Win32_System_JobObjects`、`Win32_System_Environment`）
  - 依赖：阶段1
  - 验证方式：独立
  - 内容：`host service` 子命令（处理 STOP/SHUTDOWN/SESSIONCHANGE）；在控制台会话以 SYSTEM 令牌拉起 `host serve --system`（4.4.2），Job 对象、失败后按间隔重拉、会话号变化时重拉；日志目录（受保护 DACL）和服务、工作进程日志。单元测试覆盖重拉间隔和命令行拼接
  - 完成标准：`cargo test -p sshr-host` 通过；CI 打包通过；在测试电脑上手工复制到 Program Files 并 `sc create` 注册后，`sc start SSHRemoteHost` 能拉起工作进程（`sshr.exe` 用户为 SYSTEM、会话为控制台会话），控制端能连上并看到普通桌面
  - 验证：macOS `cargo test -p sshr-host`、clippy 通过；CI 打包 49481769857 通过；测试电脑上手工 `sc create`/`sc start` 后工作进程为会话 1 的 SYSTEM、系统管道存在、日志目录 DACL 符合 SDDL，控制端经系统管道连上并收到画面；杀工作进程后按 1 秒、2 秒间隔重拉，`sc stop` 后工作进程退出、服务 STOPPED；服务已装未运行时 15 秒后给出中文提示；独立验证无阻塞问题，按建议排除会话 0、方案 4.4.2 去掉 CREATE_UNICODE_ENVIRONMENT（环境块传空）；改动 windows/service/mod.rs、windows/service/spawn.rs、cli.rs、logging.rs、Cargo.toml

- [x] 阶段3：跟随输入桌面
  - 涉及模块：crates/host（src/windows/desktop.rs 新建、src/windows/capture.rs、src/windows/input/sendinput.rs、src/windows/power.rs、src/windows/session.rs、src/windows/mod.rs）
  - 依赖：阶段2
  - 验证方式：独立
  - 内容：`InputDesktop`（`attach`、`changed`）；抓屏线程建复制前和 `ACCESS_LOST`/`E_ACCESSDENIED` 时切到输入桌面；`WinInjector` 改为专门的注入线程，注入前检查桌面变化，失败时切换后重试一次；唤醒屏幕在保持亮屏线程上切到输入桌面后发送；`input_desktop_name` 改为 `pub(crate)`
  - 完成标准：`cargo test -p sshr-host` 通过；CI 打包通过；测试电脑上用阶段2 的手工服务：控制端连上后 Win+L 能看到锁屏并输入密码解锁；运行需要管理员的程序能看到 UAC 窗口并点“是”；计划任务模式下锁屏仍发 `CaptureBlocked`（日志确认）
  - 试用点：控制端连上测试电脑后按 Win+L，确认能看到锁屏并输入密码解锁；再运行一个需要管理员权限的程序，确认能点 UAC 的“是”
  - 验证：macOS `cargo test -p sshr-host`、clippy 通过；CI 打包 49483599860、49485685826 通过；独立验证无阻塞问题；测试电脑上系统服务模式下锁屏时日志 `attached to input desktop from=Default to=Winlogon`、帧持续到达、无 CaptureBlocked，用协议脚本输入密码后切回 Default、解锁成功；UAC 窗口可见并点“是”后弹出管理员 cmd；修正系统服务模式下误导的日志文字；未验证：计划任务模式锁屏发 CaptureBlocked、屏幕熄灭后唤醒（并入阶段5）；改动 windows/desktop.rs、capture.rs、input/sendinput.rs、power.rs、session.rs、platform.rs

- [x] 阶段4：安装、卸载与主界面
  - 涉及模块：crates/host（src/install/windows/system_service.rs 新建、src/install/windows/service.rs、src/install/windows.rs、src/install/mod.rs、src/cli.rs 的 check 输出）、crates/client（src/host_service.rs）、packaging/windows/installer.nsi
  - 依赖：阶段2
  - 验证方式：独立
  - 内容：按 4.4.5 实现系统服务的安装、升级、卸载（等 SCM 报告停止、复制 `sshr.exe` 到 Program Files、注册服务、删除旧计划任务），标准用户继续走计划任务；`service_running`、`service_outdated`（版本比较）按模式判断；`host check` 显示服务状态、已装版本、管道所有者；主界面检查项和提示按 4.4.6；安装程序按 4.4.5 调整
  - 完成标准：`cargo test -p sshr-host -p sshr-client` 通过；CI 打包通过；测试电脑上先 `sc delete` 阶段2 的手工服务，从计划任务模式执行 `host install` 后，`sc query SSHRemoteHost` 为 RUNNING、计划任务已删除、`host check` 显示服务运行；用新安装包覆盖安装只弹一次 UAC
  - 验证：macOS `cargo test -p sshr-host -p sshr-client`、clippy 通过；CI 打包 49485685826 通过；独立验证后修正：数据和日志目录按句柄核对所有者并设受保护 DACL、计划任务模式升级只跑一次新版 `host install`（拒绝 UAC 时恢复计划任务）、安装失败时重启旧服务、标准用户退出码 3 与提示、文件占用重试、服务账户固定 LocalSystem；测试电脑上从计划任务模式 `host install` 退出码 0，服务 RUNNING（自动启动、LocalSystem、失败 60 秒后重启），计划任务已删，目录所有者 Administrators、DACL 受保护，`host check` 显示服务运行、版本 0.3.0、管道所有者 SYSTEM，再次 `host install` 升级正常；`host check` 在服务模式下不再显示用户管道状态；未验证：安装程序和主界面（网速不够传安装包，并入阶段5 由用户试）；改动 install/windows/system_service.rs、install/windows/service.rs、install/windows.rs、install/mod.rs、cli.rs、windows/system_paths.rs、logging.rs、proto local_ipc/windows.rs、client host_service.rs、installer.nsi

- [~] 阶段5：真机整体验证
  - 涉及模块：无代码改动（发现问题在对应模块修，记入修复记录）
  - 依赖：阶段3、阶段4
  - 内容：在测试电脑上按第 7 节“真机验证”逐条检查，记录结果
  - 完成标准：第 7 节真机验证 1～9 条全部通过（第 3、4 条需要用户在控制端操作确认；第 8 条没有外接显示器时记为未验证）
  - 进展：第 1、2、3、4 条（含熄屏后唤醒解锁）、第 9 条已通过（第 9 条修复见修复记录）；第 5 条重启后测试电脑的 Tailscale 在无人登录时不联网，远程连不上，需要用户到现场登录并打开 Tailscale 的 Run unattended 后再测；第 6、7 条（注销、建临时标准用户）用户暂不做；第 8 条无外接显示器，未验证
  - 阻塞：等用户到现场登录测试电脑、打开 Tailscale 的 Run unattended，并决定第 6、7 条是否测试

## 9. 规模与简化

- 阶段数：5 个；预计工时：阶段1 约 3 小时、阶段2 约 6 小时、阶段3 约 5 小时、阶段4 约 5 小时、阶段5 约 2 小时，合计约 21 小时（Windows 只能靠 CI 编译和真机验证，来回次数多，实际可能更长）。
- 交给现有能力完成：SCM 交互用 `windows-service` crate；允许谁连接直接用 Windows 管理员组，不自建名单；Windows 编译用现有 CI；抓屏重建、等服务起来、提权重跑、管道监听都复用现有代码；控制端和协议不改。
- 已经砍掉或推迟：允许名单文件（改为管理员组）；ProgramData 里的构建指纹（改为比较版本号）；安装程序升级时停止和恢复服务；控制端改动；Ctrl+Alt+Del；自动重连。
- 还可以推迟：计划任务模式在系统服务模式稳定后可以删除，但标准用户就用不了了（已确认本次保留）。

## 10. 待确认问题

无（2026-12-15 确认：允许本机管理员组的所有账户连接；保留计划任务模式给标准用户；接受升级时弹一次 UAC；Ctrl+Alt+Del 推迟）。

## 11. 修复记录

| 缺陷 | 原因 | 改动 | 提交 |
| --- | --- | --- | --- |
| `host uninstall` 第一次报“10 秒内没有停止”，重跑才成功 | 发出停止请求后服务短时间内仍报 Running，等待逻辑只在 StopPending 时等待，立刻返回 | `stop()` 改为等到 Stopped 或超时 | 783356e |
