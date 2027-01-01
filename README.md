# sshr：只走 SSH 的远程桌面（macOS / Windows）

在控制端执行 `sshr user@host`，弹出窗口实时显示被控电脑（Mac 或 Windows）的屏幕，可以用键盘鼠标操作，两端剪贴板双向同步。

- 认证和加密全部交给系统 `ssh`：复用 `~/.ssh/config`、密钥、ssh-agent、ProxyJump。
- 被控端不监听任何 TCP 端口，只有一个仅当前用户可访问的本机通道：Mac 上是 Unix socket（`~/Library/Application Support/sshr/host.sock`，权限 0600），Windows 上是只允许本人连接的命名管道（`\\.\pipe\sshr-host-<用户 SID>`）。
- 画面：Mac 上 ScreenCaptureKit 采集 + 硬件编码，Windows 上 DXGI Desktop Duplication 采集 + openh264 软件编码。画质分标准 / 高清 / 原画三档（默认高清），帧率可选 15 / 30 / 60 fps（默认 30）。连接中在 Mac 屏幕顶部菜单栏的“设置”菜单或主界面里随时切换，不用重连；窗口标题显示当前画质和实际帧率。
- 键鼠：移动、点击、双击、拖拽、滚轮、键盘（含中文输入，由被控端输入法处理）。
- 剪贴板：文本和图片双向同步，单次上限 32 MB。
- 只有一个 app：Mac 上是 `SSHRemote.app`，Windows 上是 `SSHRemote.exe`（另有命令行用的 `sshr.exe`），控制端和被控端都装它，打开是一个主界面：连接其他电脑、设置默认画质和帧率、查看并启用本机被控。Mac 和 Windows 可以互相控制。
- 两端都要用同一版本：本版本协议升到 v3，和 0.2.x 不能互连，Mac 用户也要两端一起升级。

## 架构

```
控制端 Mac                                     被控端 Mac
┌────────────────────┐  ssh -T host           ┌──────────────────────────────┐
│ sshr               │  sshr host bridge      │ sshr host bridge（sshd 拉起）│
│  ├ 解码 + 显示     │ ◄═══ SSH 通道 ═══════► │   stdin/stdout ⇄ Unix socket │
│  ├ 键鼠采集        │                        └──────────────┬───────────────┘
│  └ 剪贴板同步      │                                       │ host.sock (0600)
└────────────────────┘                        ┌──────────────▼───────────────┐
                                              │ sshr host serve（LaunchAgent │
                                              │ 图形会话内，已授权）          │
                                              │  ├ 屏幕采集 → H.264 编码      │
                                              │  ├ 注入键鼠                   │
                                              │  └ 剪贴板同步                 │
                                              └──────────────────────────────┘
```

sshd 拉起的进程不在图形会话里，也拿不到屏幕录制、辅助功能权限，所以被控端常驻一个已授权的服务（`sshr host serve`），ssh 只运行一个把 stdio 转到本地 socket 的小命令（`sshr host bridge`）。两端是同一个可执行文件 `sshr`，`sshr host ...` 是被控端的功能；服务直接运行 app 的主程序，所以授权记在 `SSHRemote` 名下。

## 终端会话（命令行）

不开远程桌面，也能在被控 Mac 上运行和操作 Claude Code 会话、普通终端。会话由被控端的会话服务（`com.sshr.sessiond`）持有：断网、关掉客户端后继续运行，重新连接时恢复整屏画面和之前的输出（最多 5000 行）。只走 SSH，不监听网络端口。被控端目前只支持 Mac，两端都要 0.4.0 以上。

被控端在主界面点“启用被控”（或执行 `sshr host install`）时会一起装好会话服务，之后登录就自动启动，不用再打开 app。控制端在终端里执行（`sshr` 在 `/Applications/SSHRemote.app/Contents/MacOS/sshr`）：

```sh
sshr term user@host                                # 列出会话，按提示新建、进入、恢复或关闭
sshr term user@host --new claude '~/work/demo'     # 在被控端的目录里新建 Claude 会话（~ 要加引号）
sshr term user@host --new shell                    # 新建终端
sshr term user@host --attach 3                     # 进入编号为 3 的会话
```

- 在会话里按 `Ctrl+]` 回到列表，会话继续运行。
- 断线后自动重连并恢复画面；重连期间按键不会发出去，按 `Ctrl+C` 退出。用密码登录的主机每次重连都要重新输入密码，建议配置密钥登录。
- 列表里还有最近 30 天的 Claude 历史会话，可以恢复；标着“运行中”的已经在 sshr 里运行，选它直接进入。正在别处运行的 Claude 会话不在历史里，单独列在“其他位置运行中”，见下一节。
- 被控端重启或会话服务重启后，原来的会话显示“已结束”，输入编号恢复：Claude 会话接着原来的对话，终端重新打开。
- 项目放在“文稿”“桌面”“下载”等受保护目录时，第一次要在被控端本机上允许访问；放在 `~/work` 这类普通目录没有这个问题。
- 会话服务按登录 shell 的配置启动 `claude`，`~/.zshrc` 里的 PATH、别名和代理设置都有效。
- 日志：被控端 `~/Library/Logs/sshr-sessiond.log`，控制端 `~/Library/Logs/sshr-term.log`。会话列表保存在 `~/Library/Application Support/sshr/sessions.json`。

### 查看和继续在别处运行的 Claude 会话

被控 Mac 上不是用 sshr 打开的 Claude Code 会话（例如你离开前在系统“终端”里开的）也会列出来，在“其他位置运行中”一组，写着名称、在哪里运行（“终端”或启动它的程序）、状态（忙、空闲、等确认）和目录。桌面的终端会话窗口、`sshr term` 和两个手机 App 都能用：

- **看进度**：桌面和手机点开那一行，命令行输入 `x1` 这样的编号。能看到对话和工具调用，有新内容自动显示。这是只读进度，不是原终端的画面：不能输入，回复写完一段才会出现。命令行按回车返回列表。
- **继续会话**：桌面和手机点“继续会话”，命令行输入 `c`，确认后 sshr 会结束原来的 claude，再在这里打开同一段对话，之后就能输入。原来的 claude 正在做的事和它启动的后台任务会中断，建议等它空闲后再继续；权限模式、模型等启动参数不会带过来，可以进入后重新设置。原来的 claude 十几秒内没有退出时不会强行结束，也不会继续。继续时断线的，重新连上后会话出现就自动打开，30 秒内没有出现才提示没有收到结果。
- **只能看、不能继续的**：不是在终端里启动的（例如 T3 Code），先在那个程序里结束它，再从历史会话恢复；同一个会话有几个进程在运行，或者同时也在 sshr 里运行，先退出多余的。页面上会写明原因。
- 正在别处运行的会话不能从历史会话恢复，避免两边同时写坏对话记录。

限制：被控端也要升级到带这个功能的版本，否则看不到这一组；要重新点一次“启用被控”（或执行 `sshr host install`）让会话服务更新。只认默认目录 `~/.claude` 下的会话，设置了 `CLAUDE_CONFIG_DIR` 的看不到。

## 终端会话（Android App）

手机上也能查看和操作被控 Mac 上的 Claude Code 会话和终端，支持 Android 9 以上。安装团队发的 APK，或按 [mobile/android/README.md](mobile/android/README.md) 自己构建。

1. 被控 Mac 装好 0.4.0 以上并启用被控，在“系统设置 → 通用 → 共享”里打开“远程登录”。手机不在同一个网络时先连上 VPN。
2. 在 App 里点“添加电脑”，填地址和用户名。默认用密钥登录：点“保存并复制”，把公钥加到被控 Mac 的 `~/.ssh/authorized_keys`（一行一个）；也可以改用密码登录。密钥和密码加密保存在手机里。
3. 第一次连接时核对主机指纹。Android 17 以上会问是否允许访问附近的设备，连接同一个局域网里的电脑需要允许。

用法：

- 点终端画面弹出键盘直接输入；底部输入框适合写长内容和用语音输入，按发送后整段发出。上面一排是快捷键，权限确认可以直接按 1 / 2 / 3。
- 双指缩放改字号，横屏可用，上下滑动看之前的输出，长按选择和复制。
- 断网、切换网络、切到后台后回来会自动重连并恢复画面。断开时发送的内容会保存，重连后自动发出；没写完的内容留在输入框里。

## 终端会话（iOS App）

iPhone 上的用法和 Android App 一样，支持 iOS 16 以上，目前要按 [mobile/ios/README.md](mobile/ios/README.md) 自己构建。不同的地方：

- 密钥和密码存在这台手机的钥匙串里。用密码登录时，系统可能会问要不要把密码也存到“密码”App，选“以后”不影响使用。
- 第一次连接同一个局域网里的电脑时，系统会问是否允许访问“本地网络”，需要允许；拒绝过的话在系统设置里打开。
- 键盘打开时，快捷键右边多一个收起键盘的按钮。

## macOS 安装（dmg）

打开 `sshr-<版本>-macos-<架构>.dmg`，里面有 `SSHRemote.app`、`Applications` 快捷方式和 `使用说明.txt`。把 `SSHRemote.app` 拖到 `Applications` 上即可，控制端和被控端都装这一个。

从 Finder 打开 `SSHRemote.app` 会显示主界面，分三块：

- **连接其他 Mac**：输入 ssh 目标后点“连接”，或点“最近连接”里的主机；用密码登录的主机在密码框里填密码，勾选“记住密码”会在登录成功后存到钥匙串；画面在另一个窗口显示，主界面显示连接状态和“断开”按钮，连接失败的原因（含 ssh 最后几行输出）也显示在这里。
- **默认画质与帧率**：新连接使用的画质（标准 / 高清 / 原画）和帧率（15 / 30 / 60 fps），会记住；连接中可在菜单栏“设置”里临时切换。
- **本机被控**：显示后台服务是否运行、录屏与系统录音 / 辅助功能权限、远程登录（SSH）是否开启，缺什么就有“打开系统设置”链接；“启用被控”安装并启动服务，“停止被控”移除服务。

最近连接和默认设置保存在 `~/Library/Application Support/sshr/client.conf`。

如果 dmg 是用浏览器下载的，会带隔离属性，自签名的 app 打不开。打开 dmg 前先执行：

```sh
xattr -d com.apple.quarantine sshr-*.dmg
```

用 `scp`、U 盘拷贝的 dmg 一般不带隔离属性；浏览器下载、AirDrop 收到的需要先去掉。

### 被控端（被远程控制的 Mac）

1. 把 `SSHRemote.app` 拖进“应用程序”，然后从“应用程序”里打开它，在主界面“本机被控”里点“启用被控”（不要直接在 dmg 里打开，那样会提示先拖到“应用程序”）。
2. 首次启用时它会：
   - 写入 `~/Library/Application Support/sshr/com.sshr.host.plist`（指向 `/Applications/SSHRemote.app` 里的 `sshr host serve`），加载并启动后台服务，服务意外退出时会自动拉起；服务**不会**在开机或登录时自动启动，重启或注销后需要再次打开 app 点“启用被控”；
   - 写入 `~/Library/LaunchAgents/com.sshr.sessiond.plist` 并启动终端会话服务，它在登录后自动启动（见“终端会话”）；
   - 请求“录屏与系统录音”和“辅助功能”权限，系统会弹出授权提示；
   - 在主界面显示结果。
3. 在 **系统设置 → 隐私与安全性 → 录屏与系统录音**、**辅助功能** 中打开 `SSHRemote`，然后回到主界面**再点一次**“启用被控”（按钮此时叫“重启被控服务”）：它会重启服务让权限生效，提示“被控服务已启动”即完成。
4. 打开 **系统设置 → 通用 → 共享 → 远程登录**。

以后每次点“启用被控 / 重启被控服务”都会重新安装并重启服务，可以用来升级或修复；终端会话服务只在 app 的位置或版本变化时重启，重启会结束正在运行的会话（其中的 Claude 对话之后可以恢复）。有终端会话正在运行时，主界面更新或重启服务前会先提示会话数，可以选“现在更新”或“以后再说”；点“停止被控”会结束所有终端会话，有会话在运行时同样先提示会话数并要求确认；下面的 `host install` 只打印提醒，不会停下来询问。不想打开 app 时也可以在终端执行：

```sh
/Applications/SSHRemote.app/Contents/MacOS/sshr host install   # 安装 / 重启服务
/Applications/SSHRemote.app/Contents/MacOS/sshr host check     # 打印权限和显示器（终端里可能按终端程序判断权限）
grep "permissions at startup" ~/Library/Logs/sshr-host.log | tail -1   # 服务自己的权限，期望 screen=true accessibility=true
```

服务管理：

```sh
launchctl print gui/$(id -u)/com.sshr.host        # 状态（state = running）
launchctl kickstart -k gui/$(id -u)/com.sshr.host # 重启
tail -f ~/Library/Logs/sshr-host.log              # 服务日志
cat ~/Library/Logs/sshr-host.launchd.log          # 启动失败、崩溃时的输出
```

### 从旧版本升级

旧版本分成 `SSHRemoteHost.app`（被控端）和 `SSHRemote.app`（控制端）两个 app，协议也不兼容，两端都要升级。被控端装好新版并在主界面点过一次“启用被控”后（服务会改为指向新 app），把 `SSHRemoteHost.app` 移到废纸篓，并在系统设置的两项权限里删掉旧的 `SSHRemoteHost` 条目。

### 控制端

把 `SSHRemote.app` 拖进“应用程序”，打开后在主界面输入被控端的 `user@host`（或 `~/.ssh/config` 里的 Host 别名）连接，最近连接过的主机会列在下面。连接失败时主界面显示原因和 ssh 最后几行输出。

从 Finder 打开时没有终端，ssh 的提问由 app 回答（`SSH_ASKPASS`）：

- 密钥或 ssh-agent 能登录的主机不用填密码；需要密码时，填在主界面的密码框里。没填密码而主机要求密码、或密码不对，主界面会提示并把光标放到密码框。
- 勾选“记住密码”时，登录成功后密码按主机存到登录钥匙串（项目名 `SSH Remote (ssh password)`），点“最近连接”会自动使用；密码被拒绝时自动删除，从最近连接里移除主机时一起删除。
- 首次连接的主机会弹窗显示主机指纹，点“信任并连接”后写入 `~/.ssh/known_hosts`，和终端里回答 yes 一样。
- 密码不经过命令行参数或环境变量：app 在一个只有当前用户能访问的临时目录里开 Unix socket，ssh 调起的 `sshr` 通过它取回答，连接结束后删除。

命令行用法（可以加到 PATH 或建别名）：

```sh
/Applications/SSHRemote.app/Contents/MacOS/sshr user@host
alias sshr=/Applications/SSHRemote.app/Contents/MacOS/sshr
sshr --display 1 mac-mini      # 第二块显示器
sshr --quality standard --fps 20 --ssh-option Port=2222 user@host
```

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `<target>` | — | ssh 目标，`user@host` 或 Host 别名 |
| `--display N` | 0 | 显示被控端第几块显示器 |
| `--quality Q` | high | 清晰度：`standard`（宽度上限 1920）、`high`（2560，码率更高）、`original`（原始分辨率，最宽 4096，码率最高）。连接中可在“设置”菜单切换 |
| `--fps N` | 30 | 帧率，最高 60。连接中可在“设置”菜单切换 |
| `--remote-cmd CMD` | 见下 | 被控端执行 `CMD bridge`，例如 `'~/bin/sshr host'` |
| `--remote-os OS` | auto | 被控端系统：`auto`、`macos`、`windows`。auto 时用上次连接记住的系统，没有记录就先按 Mac 试，失败后按 Windows 再连一次 |
| `--ssh-program PATH` | ssh | 使用的 ssh 程序。Windows 上依次找 `%ProgramFiles%\OpenSSH\ssh.exe`（单独安装的新版）、`%SystemRoot%\System32\OpenSSH\ssh.exe`，都没有再按 PATH 找 `ssh.exe` |
| `--ssh-option OPT` | — | 传给 ssh 的 `-o OPT`，可重复 |
| `--command CMD` | — | 不用 ssh，改为运行这条 shell 命令，用它的 stdio 传输（调试用） |
| `--headless --frames N` | — | 不开窗口，解码 N 帧后退出（测试连通性用） |

不传 `--remote-cmd` 时，Mac 被控端依次查找 `/Applications/SSHRemote.app` 和 `~/Applications/SSHRemote.app`，执行其中的 `sshr host bridge`，都没有就报“被控端未安装 SSHRemote.app”。这条命令用 `/bin/sh -c` 执行，被控端登录 shell 是 fish、zsh 都可以。stdin 不是终端时 ssh 自动加 `-o BatchMode=yes`。Windows 被控端见下面的 [Windows](#windows) 一节。

窗口标题显示往返延迟和帧率。连接断开会提示后退出，重新执行命令即可。日志级别用 `RUST_LOG` 控制，例如 `RUST_LOG=debug sshr user@host`。

## Windows

支持 Windows 10 / 11（x64）。Windows 电脑既可以控制别的电脑，也可以被控制。

### 安装

两种包内容相同，任选一种：

- `sshr-<版本>-windows-x64-setup.exe`：安装包，**不需要管理员权限**，装到 `%LOCALAPPDATA%\Programs\SSHRemote`（不能改位置），在开始菜单添加“SSHRemote”，在“设置 → 应用 → 已安装的应用”里可以卸载。升级时直接运行新版安装包：它会先停掉旧的被控服务再替换文件，之前启用过被控的话装完自动重新启用。安装前请关掉 SSHRemote 的窗口。
- `sshr-<版本>-windows-x64.zip`：便携包，里面是一个 `SSHRemote` 文件夹。只当控制端用可以解压到任何地方；要当被控端，必须解压到 `%LOCALAPPDATA%\Programs\`（即得到 `%LOCALAPPDATA%\Programs\SSHRemote\sshr.exe`），因为控制端是按这个固定位置启动被控程序的。

文件夹里有两个程序，代码相同：

| 文件 | 用途 |
| --- | --- |
| `SSHRemote.exe` | 图形程序：开始菜单打开的主界面、计划任务里运行的被控服务。从资源管理器打开不会弹黑框 |
| `sshr.exe` | 命令行程序：`sshr.exe user@host`、sshd 调用的 `sshr.exe host bridge`、ssh 调用的密码助手 |

**“Windows 已保护你的电脑”**：安装包和程序没有代码签名，从浏览器下载后第一次运行会被 SmartScreen 拦下，点“更多信息”→“仍要运行”即可；也可以先在文件“属性”里勾选“解除锁定”。截屏加键鼠注入的程序容易被杀毒软件误报，需要时把安装目录加入白名单。

### 控制端

开始菜单打开“SSHRemote”，用法和 Mac 相同：输入 `user@host` 连接，最近连接、默认画质与帧率、记住密码都在主界面。

- 优先用单独安装的 `%ProgramFiles%\OpenSSH\ssh.exe`，没有就用系统自带的 `%SystemRoot%\System32\OpenSSH\ssh.exe`（Windows 10 1809 起默认安装），读的是 `%USERPROFILE%\.ssh\config`、`%USERPROFILE%\.ssh\known_hosts`。没有时按 PATH 找 `ssh.exe`，可以用 `--ssh-program` 指定。
- 勾选“记住密码”时，密码存到 **Windows 凭据管理器**（普通凭据，名称以 `SSH Remote (ssh password)/` 开头），删除规则和 Mac 的钥匙串相同。
- 画面窗口没有菜单栏（避免 Alt 键被本机菜单截走），画质和帧率在主界面调整，对当前连接即时生效。
- 点主界面的关闭按钮会把它最小化到托盘（任务栏右下角的 SSHRemote 图标），程序和正在进行的连接继续运行。单击或双击托盘图标重新打开主界面；要退出程序，右键托盘图标选“退出”（有连接时先断开）。重复打开会把已打开的主界面带到前台。
- 跨系统连接时默认交换 Ctrl 和 Cmd/Win：Mac 控制 Windows 时按 Cmd+C 复制，Windows 控制 Mac 时按 Ctrl+C 复制；主界面可按主机关闭。
- 命令行：

```bat
%LOCALAPPDATA%\Programs\SSHRemote\sshr.exe user@host
%LOCALAPPDATA%\Programs\SSHRemote\sshr.exe --remote-os windows --quality standard pc-office
```

**Windows 10 自带 OpenSSH 的限制**：Windows 10 自带的 ssh 是 7.7 / 8.1 版，不支持 `SSH_ASKPASS_REQUIRE`，在主界面里用密码登录、首次连接确认主机指纹可能不可用。这时可以：

1. 改用密钥登录（`ssh-keygen` 生成后把公钥加到被控端），首次连接先在终端里执行一次 `ssh user@host` 确认指纹；或者
2. 升级 OpenSSH：`winget install Microsoft.OpenSSH.Preview`（装到 `C:\Program Files\OpenSSH`），SSHRemote 会优先用这个新版。Windows 11 自带的 8.6 / 9.5 版没有这个问题。

### 被控端（被远程控制的 Windows 电脑）

前提（需要管理员做一次）：

1. **安装 OpenSSH 服务器**：设置 → 系统 → 可选功能 → 添加功能 → “OpenSSH 服务器”。
2. **让 sshd 自动启动**：打开“服务”（`services.msc`），把 “OpenSSH SSH Server” 的启动类型设为“自动”并启动；或在管理员 PowerShell 里：

   ```powershell
   Set-Service sshd -StartupType Automatic
   Start-Service sshd
   ```

3. **管理员账户的公钥位置**：被控用户是管理员组成员时，Win32-OpenSSH 默认只读 `C:\ProgramData\ssh\administrators_authorized_keys`，**不读**用户目录下的 `.ssh\authorized_keys`。把公钥放进这个文件，并只允许 Administrators 和 SYSTEM 访问：

   ```powershell
   Add-Content C:\ProgramData\ssh\administrators_authorized_keys "<公钥内容>"
   icacls C:\ProgramData\ssh\administrators_authorized_keys /inheritance:r /grant "Administrators:F" /grant "SYSTEM:F"
   ```

   普通用户照常用 `%USERPROFILE%\.ssh\authorized_keys`。

然后由被控用户自己（不需要管理员）打开 SSHRemote，在“本机被控”里点“启用被控”。它会建一个计划任务 `SSHRemote Host (<用户名>)`，立即启动被控服务，以后**每次登录自动启动**，意外退出时 1 分钟内自动拉起；点“停止被控”会删除这个计划任务。也可以在命令行执行：

```bat
%LOCALAPPDATA%\Programs\SSHRemote\sshr.exe host install     & rem 安装并启动服务
%LOCALAPPDATA%\Programs\SSHRemote\sshr.exe host check       & rem 打印会话、桌面、显示器信息
%LOCALAPPDATA%\Programs\SSHRemote\sshr.exe host uninstall   & rem 停止并删除计划任务
```

服务日志在 `%LOCALAPPDATA%\sshr\logs\sshr-host.log`；计划任务启动失败的记录在“任务计划程序”里该任务的“历史记录”。

控制端连接 Windows 时，远端执行的是 `.\AppData\Local\Programs\SSHRemote\sshr.exe host bridge`（sshd 执行远端命令时的工作目录是用户主目录）。程序装在别处时用 `--remote-cmd '<路径>\sshr.exe host'`。远端是 Mac 还是 Windows 由控制端自动判断并记住（第一次连接 Windows 主机时多一次 ssh 登录），也可以用 `--remote-os windows` 直接指定；被控端的默认 shell 是 cmd 或 PowerShell 都可以。

**限制**：

- 被控用户必须**登录在这台电脑的桌面上**。通过远程桌面（RDP）登录的会话、断开的远程桌面会话、只开机没登录的状态都看不到画面；用远程桌面连过之后，要回到这台电脑前重新登录一次。
- 锁屏界面、UAC 提示（安全桌面）、以管理员身份运行的窗口无法远程操作；画面停在 UAC 或锁屏时，控制端标题会提示。
- 虚拟机里只有“基本显示适配器”、或者笔记本双显卡时，截屏可能失败（黑屏），`sshr.exe host check` 和服务日志里有原因。

### 卸载

安装包装的：“设置 → 应用 → 已安装的应用 → SSH Remote → 卸载”，它会先执行 `sshr.exe host uninstall` 停止并删除计划任务，再删除程序文件、开始菜单快捷方式和卸载项。zip 版：先执行 `sshr.exe host uninstall`，再删除文件夹。日志 `%LOCALAPPDATA%\sshr\logs`、设置 `%APPDATA%\sshr\client.conf` 保留，需要时手动删除；凭据管理器里记住的密码在“最近连接”里移除主机时删除。

## 从源码构建

需要 macOS 12.3+、Rust（stable）、Xcode 命令行工具。

```sh
cargo build --release          # 产物：target/release/sshr（app 里用的就是它）、target/release/sshr-host（只含被控端，开发调试用）
cargo test --workspace
scripts/build-apps.sh          # 生成并签名 target/SSHRemote.app
scripts/package.sh             # 生成 dist/sshr-<版本>-macos-<架构>.dmg 和 .sha256
```

- app 图标在 `packaging/icons/`：用的是 `Client.icns`（由 1024px 的 `Client.png` 生成，用 `scripts/make-icons.sh` 重新生成），构建时拷到 `Contents/Resources/AppIcon.icns`，dmg 卷图标也用它（需要 `SetFile`，没有就保留默认图标）。
- Info.plist 模板：`packaging/Info.plist.in`（`com.sshr.remote`）。
- dmg 只包含构建机的 CPU 架构（`uname -m`）。

**Windows 包**（在 Mac 或 Ubuntu 上交叉编译出包，需要 `cargo install cargo-xwin`；Mac 上 `brew install llvm makensis`，Ubuntu 上 `apt install clang clang-tools llvm lld nsis`）：

```sh
scripts/check-windows.sh       # Windows 目标的 cargo check + clippy
scripts/package-windows.sh     # 生成 dist/sshr-<版本>-windows-x64-setup.exe、.zip 和各自的 .sha256
```

- 图标 `packaging/icons/Client.ico` 由 `Client.png` 生成（`scripts/make-icons.sh --ico-only`）；`packaging/windows/` 里是资源脚本 `sshr.rc`（图标、版本信息）、清单 `sshr.manifest`（高 DPI、Common Controls v6、UTF-8）和 NSIS 脚本 `installer.nsi`。资源由 `crates/client/build.rs` 用 `llvm-rc` 编进两个 exe；没有 `llvm-rc` 时只给警告、不带资源，`package-windows.sh` 会检查并拒绝出包。
- GitHub Actions 里也能出包：在仓库的 Actions 页面选 “Windows client” → “Run workflow”（只能手动触发）。包作为这次运行的产物（Artifacts）上传；勾选 “release” 时还会附到草稿发布 `v<版本>` 上。
- 只出 x86_64 包。`--sign` 用环境变量 `SSHR_WINDOWS_SIGN_COMMAND` 指定的命令（按 `<命令> <文件>` 调用，原地签名，例如包装 `jsign` 使用 Azure Trusted Signing）给两个 exe 和安装包签名；默认不签名。

**签名**：屏幕录制、辅助功能的授权绑定在代码签名上。为了重新构建后不用重新授权，app 用固定证书签名，按以下顺序选择：

1. 环境变量 `SSHR_SIGN_IDENTITY`（证书名称或 SHA-1）；
2. 钥匙串里已有的 `Developer ID Application` / `Apple Development` 证书；
3. 名为 `SSHR Local Signing` 的自签名证书，没有就自动生成并导入登录钥匙串（不需要设为受信任）。

`--adhoc`（`build-apps.sh`、`package.sh`、`install-host.sh` 都支持）改为 ad-hoc 签名，此时每次重新构建都要重新授权。只要用同一台构建机、同一个证书出包，升级后被控端的授权不会丢失。自签名证书不能通过 Gatekeeper，所以浏览器下载的 dmg 要先去掉隔离属性（见上）。

源码目录里的安装脚本：

```sh
scripts/install-host.sh              # 构建，拷到 ~/Applications/SSHRemote.app，执行其中的 sshr host install
scripts/install-host.sh --uninstall  # sshr host uninstall，再删除 ~/Applications/SSHRemote.app
scripts/install-client.sh            # cargo install 到 ~/.cargo/bin（加 --root ~/.local 装到 ~/.local/bin）
```

同一台 Mac 上只保留一份 `SSHRemote.app`（`/Applications` 或 `~/Applications`），服务指向最后一次执行 `install`（或点“启用被控”）的那一份。

## 常见问题

**连上后黑屏 / 没有画面，或者键鼠没反应**
服务进程没有屏幕录制或辅助功能权限。在系统设置里打开 `SSHRemote` 的两项权限后，在主界面点“重启被控服务”（或执行 `launchctl kickstart -k gui/$(id -u)/com.sshr.host`），查看 `~/Library/Logs/sshr-host.log` 里的 `permissions at startup`。如果改用了 `--adhoc` 或换了签名证书，旧授权会失效，在列表里删掉旧条目重新添加。

**提示“被控端未安装 SSHRemote.app”**
被控端 `/Applications` 和 `~/Applications` 下都没有 `SSHRemote.app`。装在别处时用 `--remote-cmd '<路径>/SSHRemote.app/Contents/MacOS/sshr host'`。

**控制端 app 提示 `Permission denied` 或 `Host key verification failed`**
`Permission denied`：在主界面的密码框里填密码再连接，或配置密钥登录（`ssh-copy-id user@host`）。`Host key verification failed`：首次连接的弹窗里没有点“信任并连接”；如果是被控端重装过系统导致指纹变了，ssh 会直接拒绝，确认无误后用 `ssh-keygen -R <host>` 删掉旧指纹再连。

**提示连接不上服务 / socket 不存在**
被控端服务没在运行：`launchctl print gui/$(id -u)/com.sshr.host` 查看状态，看 `~/Library/Logs/sshr-host.launchd.log`。服务只在用户登录图形界面后运行，被控 Mac 停在登录窗口时无法连接；重启或注销后服务不会自动启动，需要在被控 Mac 上再次打开 `SSHRemote.app` 点“启用被控”。

**远端 shell 启动脚本往 stdout 打印内容**
`ssh host` 的非交互命令也会执行 `~/.zshenv` 等文件，往 stdout 打印的内容会混进协议数据。控制端会跳过协议魔数前的杂质，一般不影响；如果仍然握手失败，把这些输出改到 stderr 或只在交互式 shell 里打印。

**Cmd+Tab、Cmd+Space、Mission Control 等快捷键不生效**
这些系统快捷键会先被控制端本机系统处理，不会转发到被控端。

**被控端卡键（某个键一直按着）**
控制端窗口失焦、断开连接时会让被控端松开所有按键。如果仍然卡住，把焦点切走再切回 sshr 窗口，或重新连接。

**剪贴板**
- 只同步文本和图片，不支持文件。
- 剪贴板里同时有图片和文本时（例如从某些应用复制的内容），按图片同步。
- 图片统一以 PNG（`public.png`）写入对方剪贴板，部分只认 TIFF 等格式的应用可能无法粘贴。
- 单次内容超过 32 MB 不同步。

**多个控制端同时连接**
新连接会替换旧连接，旧控制端提示断开。

## 卸载

被控端：先停止并移除服务，再删除 app：

```sh
/Applications/SSHRemote.app/Contents/MacOS/sshr host uninstall
```

然后把 `/Applications/SSHRemote.app` 移到废纸篓。`uninstall` 会停止服务，删除 `~/Library/Application Support/sshr/com.sshr.host.plist`（以及旧版本留下的 `~/Library/LaunchAgents/com.sshr.host.plist`）和 socket，同时移除终端会话服务和它的 `~/Library/LaunchAgents/com.sshr.sessiond.plist`（正在运行的会话会结束），日志 `~/Library/Logs/sshr-*.log` 保留，需要时手动删除。系统设置里的授权条目需要手动移除；自签名证书可以在“钥匙串访问”里删除 `SSHR Local Signing`，或执行：

```sh
security delete-identity -c "SSHR Local Signing"
```

只当控制端用的 Mac：删除 `/Applications/SSHRemote.app`（`~/Library/Application Support/sshr/last_target` 记录了上次输入的目标）。用 `install-client.sh` 装的执行 `cargo uninstall sshr-client`。
