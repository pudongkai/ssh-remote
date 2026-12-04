# sshr：只走 SSH 的 macOS 远程桌面

在控制端执行 `sshr user@host`，弹出窗口实时显示被控 Mac 的屏幕，可以用键盘鼠标操作，两端剪贴板双向同步。

- 认证和加密全部交给系统 `ssh`：复用 `~/.ssh/config`、密钥、ssh-agent、ProxyJump。
- 被控端不监听任何 TCP 端口，只有一个仅当前用户可访问的 Unix socket（`~/Library/Application Support/sshr/host.sock`，权限 0600）。
- 画面：ScreenCaptureKit 采集 + openh264 软件编码。画质分标准 / 高清 / 原画三档（默认高清），帧率可选 15 / 30 / 60 fps（默认 30）。连接中在屏幕顶部菜单栏的“设置”菜单里随时切换，不用重连；窗口标题显示当前画质和实际帧率。
- 键鼠：移动、点击、双击、拖拽、滚轮、键盘（含中文输入，由被控端输入法处理）。
- 剪贴板：文本和图片双向同步，单次上限 32 MB。
- 只有一个 app：`SSHRemote.app`，控制端和被控端都装它，从 Finder 打开是一个主界面：连接其他 Mac、设置默认画质和帧率、查看并启用本机被控。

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

## 安装（dmg）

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
   - 请求“录屏与系统录音”和“辅助功能”权限，系统会弹出授权提示；
   - 在主界面显示结果。
3. 在 **系统设置 → 隐私与安全性 → 录屏与系统录音**、**辅助功能** 中打开 `SSHRemote`，然后回到主界面**再点一次**“启用被控”（按钮此时叫“重启被控服务”）：它会重启服务让权限生效，提示“被控服务已启动”即完成。
4. 打开 **系统设置 → 通用 → 共享 → 远程登录**。

以后每次点“启用被控 / 重启被控服务”都会重新安装并重启服务，可以用来升级或修复。不想打开 app 时也可以在终端执行：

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
| `--ssh-option OPT` | — | 传给 ssh 的 `-o OPT`，可重复 |
| `--command CMD` | — | 不用 ssh，改为运行这条 shell 命令，用它的 stdio 传输（调试用） |
| `--headless --frames N` | — | 不开窗口，解码 N 帧后退出（测试连通性用） |

不传 `--remote-cmd` 时，被控端依次查找 `/Applications/SSHRemote.app` 和 `~/Applications/SSHRemote.app`，执行其中的 `sshr host bridge`，都没有就报“被控端未安装 SSHRemote.app”。这条命令用 `/bin/sh -c` 执行，被控端登录 shell 是 fish、zsh 都可以。stdin 不是终端时 ssh 自动加 `-o BatchMode=yes`。

窗口标题显示往返延迟和帧率。连接断开会提示后退出，重新执行命令即可。日志级别用 `RUST_LOG` 控制，例如 `RUST_LOG=debug sshr user@host`。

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

然后把 `/Applications/SSHRemote.app` 移到废纸篓。`uninstall` 会停止服务，删除 `~/Library/Application Support/sshr/com.sshr.host.plist`（以及旧版本留下的 `~/Library/LaunchAgents/com.sshr.host.plist`）和 socket，日志 `~/Library/Logs/sshr-host*.log` 保留，需要时手动删除。系统设置里的授权条目需要手动移除；自签名证书可以在“钥匙串访问”里删除 `SSHR Local Signing`，或执行：

```sh
security delete-identity -c "SSHR Local Signing"
```

只当控制端用的 Mac：删除 `/Applications/SSHRemote.app`（`~/Library/Application Support/sshr/last_target` 记录了上次输入的目标）。用 `install-client.sh` 装的执行 `cargo uninstall sshr-client`。
