# 离线激活码技术方案

开发状态: TODO
方案评审: 待评审
需求来源: 对话需求：按机器发码、不用服务器（做法 A）
作者: pudongkai　　日期: 2026-12-02

## 1. 背景与目标

SSHRemote.app 准备收费。用户买了才能用，不搭服务器。一份购买对应一个激活码，可以在两台 Mac 上生效：一台当控制端，一台当被控端。

离线方式没法统计"已经激活了几次"，所以改成在激活码里写明它能用在哪两台 Mac 上：用户购买时把两台 Mac 的机器码都发给作者，签出的码只在这两台上有效。控制端和被控端是同一个 App、共用一个激活文件，一台 Mac 激活后控制和被控都能用。

做完后：
- 未激活的 App 打开主界面能看到本机机器码，可以一键复制；不能发起远程连接，也不能被别人连接。
- 作者用签发工具输入一到两个机器码，得到激活码；用户在这两台 Mac 上分别粘贴，App 离线验证通过后能正常连接和被控，重启 App 仍保持已激活。
- 同一个激活码粘贴到第三台 Mac 上，验证不通过。
- 控制端已激活、被控端未激活时，连接失败，控制端显示"被控端尚未激活"。
- 激活码改动任何一个字符，验证不通过。

## 2. 范围

**本次要做：**
- 机器码：从本机硬件编号算出，界面上显示并可复制。
- 激活码：作者私钥签名，内含一到两个机器码、到期日（可为永久）、授权编号；App 内置公钥离线验证。
- 签发工具：作者本机使用的命令行工具，生成密钥对、签发激活码。私钥只存在作者电脑上，不进仓库。
- 控制端限制：未激活时，主界面和命令行窗口方式（`sshr user@host`）都不能发起连接。
- 被控端限制：未激活时，主界面"启用被控"不可点；后台服务每次有人连进来时检查激活，未激活则拒绝，并把原因发给控制端。
- 主界面"激活"卡片：显示机器码、粘贴激活码、显示激活状态和到期日。

**本次不做：**
- 联网激活、作废已发出的激活码、统计激活次数的服务器（做法 B）。激活码能用在哪两台 Mac 上，签发时就定好，之后换电脑要找作者重签。
- 试用期。
- 命令行激活命令（如 `sshr activate <码>`）：激活只在主界面做。
- `--headless` 模式不检查激活：它只解码画面、不显示也不能操作，供自动化测试用。
- 防破解（代码混淆、反调试）：本地验证总能被改程序跳过，本次只防普通用户共享激活码。

## 3. 现状分析

- 入口：`crates/client/src/main.rs` 按参数分三条路：`sshr host ...` 走被控端；无参数走主界面（`launcher::run` → `app::run_home`）；其余是命令行窗口方式（`run_window` → `app::run_cli`）或 `--headless`。
- 发起连接都经过 `crates/client/src/app.rs` 的 `Shell::connect`：主界面的 `HomeAction::Connect` 和命令行的 `pending` 参数都调用它。连接限制放在这里，两种方式一起覆盖。
- 主界面：`crates/client/src/home.rs` 的 `HomeUi::show` 依次画"连接到 Mac""画质与帧率""本机被控"三张卡片，用 `widgets.rs` 的 `card`、`primary_button` 和 `Note`。
- 本地存储：`crates/client/src/prefs.rs` 把设置存在 `~/Library/Application Support/sshr/client.conf`（`prefs_dir()`）。激活码存在同一目录；被控端服务以同一用户运行，读同一个文件。
- 被控端：`crates/host/src/session.rs` 的 `drive` 收到 `Hello` 后回 `HelloAck` 再开始采集；返回 `End::Fatal(消息)` 时会把消息作为 `Message::Error` 发给控制端，控制端显示为连接失败原因。系统相关能力都通过 `crates/host/src/platform/mod.rs` 的 `Platform` trait 提供，macOS 实现在 `crates/host/src/macos/mod.rs`，测试用 `platform/fake.rs`。
- 依赖：工作区里没有签名、哈希、base32 相关的库。

### 可复用的已有代码

| 功能 | 已有实现（文件:类/方法） | 用在哪些阶段 |
| --- | --- | --- |
| 设置目录路径 | `crates/client/src/prefs.rs:prefs_dir` | 阶段3（改为 `pub(crate)`） |
| 卡片、按钮、提示样式 | `crates/client/src/widgets.rs:card/primary_button`、`home.rs:Note` | 阶段3 |
| 剪贴板写入（复制机器码） | egui 自带 `ctx.copy_text` | 阶段3 |
| 拒绝连接并告诉控制端原因 | `crates/host/src/session.rs:drive` 返回 `End::Fatal` | 阶段4 |
| 主界面显示连接失败原因 | `crates/client/src/app.rs:on_stopped` → `launcher::failure_summary` | 阶段4（无需改动） |

## 4. 方案设计

### 4.1 整体思路

```
用户的两台 Mac（App）                       作者 Mac
机器码 A、B  ─────── 用户发给作者 ──────►  sshr-license issue --machine A --machine B
                                               └ 用私钥签名 {机器码 A、B, 到期日, 编号}
激活码  ◄────────────── 作者发给用户 ──────  激活码 = base32(内容 + 签名)
两台 Mac 各自粘贴同一个激活码；App 用内置公钥验证签名，并检查本机机器码在码里、未过期
```

签名用 Ed25519：没有私钥就算不出有效签名，改动激活码任何一位签名都对不上。激活码里写了允许的机器码，复制到第三台电脑上找不到本机机器码。

检查激活的地方有三处：控制端发起连接前（`Shell::connect`）、主界面"启用被控"按钮、被控端服务每次有人连进来时（`session.rs:drive`）。

新增两个 crate：
- `crates/license`（库 `sshr-license`）：机器码、激活码格式、签名和验证。App 和签发工具共用。
- `crates/license-tool`（可执行文件 `sshr-license`）：作者用的签发工具，不打进 App。

### 4.2 数据模型

**机器码**
- 硬件编号：`ioreg -rd1 -c IOPlatformExpertDevice` 输出里的 `IOPlatformUUID`。这个编号跟着主板走，重装系统不变。
- 机器码 = `SHA-256("sshr-machine-v1" + IOPlatformUUID)` 的前 10 字节，按 base32（RFC 4648，不带填充）编码成 16 个字符，每 4 个字符一组用 `-` 连接，如 `K7QM-2XPA-9RTE-B4NC`。这样不直接暴露原始硬件编号，也便于用户口头或文字转述。
- 输入时忽略大小写、空格和 `-`。

**激活码内容**（14 + 10×n 字节，小端序，n 为机器码个数）

| 字段 | 长度 | 说明 |
| --- | --- | --- |
| 格式版本 | 1 | 当前为 1 |
| 机器码个数 n | 1 | 1 或 2，其他值视为格式错误 |
| 机器码 | 10×n | 各机器码的原始 10 字节，不能重复 |
| 到期日 | 4 | 距 1970-01-01 的天数，0 表示永久；到期日当天结束前有效 |
| 签发日 | 4 | 距 1970-01-01 的天数，仅供作者查记录 |
| 授权编号 | 4 | 作者自己编的序号，用于对账 |

激活码 = base32(内容 + Ed25519 签名 64 字节)，每 5 个字符一组用 `-` 连接，开头加 `SSHR-`。两台机器时内容 34 字节，编码后 157 个字符。签名覆盖全部内容。签发时也允许只写一个机器码（比如只单独卖控制端），格式不变。

**存储**
- 激活码原文存在 `~/Library/Application Support/sshr/license`。每次启动重新完整验证，文件被复制到别的电脑也不会生效。
- 公钥写死在 `crates/license/src/public_key.rs`。私钥放在作者电脑的 `~/.config/sshr-license/signing.key`（权限 0600），由签发工具生成，不进仓库。

### 4.3 接口设计

**`sshr-license` 库**

```rust
pub struct MachineCode([u8; 10]);          // Display / FromStr 按 4.2 的格式
pub fn machine_code() -> Result<MachineCode>;   // 读本机硬件编号（macOS）
pub fn machine_code_from_uuid(uuid: &str) -> MachineCode;

pub struct License { pub machines: Vec<MachineCode>, pub expires: Option<Date>, pub issued: Date, pub id: u32 }

pub enum LicenseError { Malformed, BadSignature, OtherMachine, Expired(Date), UnsupportedVersion(u8) }

/// 验证激活码：格式、签名、本机机器码在 `machines` 里、到期日。`today` 由调用方传入，便于测试。
pub fn verify(code: &str, public_key: &[u8; 32], machine: &MachineCode, today: Date) -> Result<License, LicenseError>;
/// 用内置公钥和本机机器码验证，App 用这个。
pub fn verify_local(code: &str) -> Result<License, LicenseError>;
pub fn sign(license: &License, signing_key: &[u8; 32]) -> String;   // 签发工具用
```

`Date` 用"距 1970-01-01 的天数"的简单新类型，自带与 `YYYY-MM-DD` 互转，不引入日期库。

**签发工具 `sshr-license`**

```
sshr-license keygen [--key <路径>]        # 生成密钥对，私钥写入文件（已存在则拒绝覆盖），打印公钥
sshr-license pubkey [--key <路径>]        # 打印公钥，生成 public_key.rs 用
sshr-license issue --machine <机器码> [--machine <机器码>] [--expires YYYY-MM-DD] --id <编号> [--key <路径>]
                                          # 打印激活码；同时把一行记录追加到私钥同目录的 issued.log
```

**客户端**
- 新模块 `crates/client/src/activation.rs`：`ActivationState { machine: Option<MachineCode>, license: Option<License>, error: Option<String> }`，`load()` 读文件并验证，`activate(code)` 验证通过后写入文件。
- `HomeAction::Activate(String)`、`HomeAction::CopyMachineCode`。

**被控端**
- `Platform` trait 新增 `fn license(&self) -> Result<(), String>`：macOS 实现调用 `sshr_license::verify_local` 读激活文件；`FakePlatform` 默认返回 `Ok`，可设置成返回错误以便测试。
- `session.rs:drive` 收到 `Hello`、检查完协议版本后调用它，失败返回 `End::Fatal("被控端（<主机名>）尚未激活：<原因>。请在那台 Mac 上打开 SSHRemote.app 激活。")`。每次连接都重新读文件，激活后不用重启服务。

### 4.4 关键流程

**主界面**
1. 启动时 `ActivationState::load()`。
2. 未激活：卡片"激活 SSH Remote"放在最上面，显示机器码和"复制"按钮、激活码输入框和"激活"按钮、说明"把机器码发给作者购买激活码"。"连接到 Mac"卡片的连接按钮和最近连接不可点，旁边提示"激活后才能连接"。
3. 点"激活"：验证通过就保存，提示"已激活"，卡片收起成标题栏下一行小字"已激活 · 永久有效 / 有效期至 2027-12-01"。验证失败按错误类型提示：格式不对、激活码无效（签名不对）、这个激活码属于另一台电脑、已于某日到期。
4. 已激活但到期：回到未激活界面，提示"激活码已于 X 到期"。

**购买与激活**
1. 用户在控制端和被控端两台 Mac 上都装好 App，各自打开主界面，复制机器码发给作者。
2. 作者运行 `sshr-license issue --machine A --machine B --id N`，把激活码发给用户。
3. 用户在两台 Mac 上分别粘贴同一个激活码。

**被控端**
- 未激活时，"本机被控"卡片的"启用被控"按钮不可点，旁边提示"激活后才能被控"。
- 服务已经在运行、但激活过期或激活文件被删时，有人连进来就拒绝，控制端主界面显示"无法连接 …：被控端尚未激活"。

**命令行窗口方式**
- `Shell::connect` 前检查激活；未激活时不打开窗口，`run_cli` 返回错误："SSH Remote 尚未激活。本机机器码：XXXX-…，请从 Finder 打开 SSHRemote.app 激活。"

**机器码取不到**（`ioreg` 失败，正常 Mac 上不会发生）：激活卡片显示错误，不能激活；记录日志。

### 4.5 公共逻辑

- 机器码、激活码格式、签名与验证 → `crates/license` → 阶段1。签发工具（阶段2）和客户端（阶段3）都依赖它。

### 4.6 备选方案

- **用 RSA 或 HMAC**：RSA 签名太长（256 字节以上），激活码会长到难以复制；HMAC 要把密钥放进 App，等于把签发能力也给了用户。Ed25519 签名 64 字节、验证快、只有公钥进 App。
- **机器码直接用 IOPlatformUUID**：36 个字符偏长，且会暴露硬件编号。哈希后截取 10 字节，长度够防撞，格式也更好读。
- **用 MAC 地址等做机器码**：网卡可以更换或被改，硬件编号更稳定。

## 5. 兼容性与上线

- 升级后老用户也变成未激活，需要找作者要激活码。正式发布前要确定已有用户怎么处理。
- 协议不变，被控端拒绝时复用已有的 `Message::Error`。旧版控制端连新版被控端，也能看到拒绝原因；新版控制端连旧版被控端（不检查激活）仍能连上，所以要卖的版本两端都要升级。
- 首次上线前，作者在自己电脑上运行 `sshr-license keygen` 生成真实密钥对，把公钥写进 `public_key.rs` 后再打包。**私钥要另外备份**：私钥丢了就再也签不出能被已发布版本接受的激活码。
- 回滚：回到上一个版本即可，激活文件会被忽略。

## 6. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 私钥泄露 | 别人能自己签发激活码 | 私钥不进仓库，文件 0600，另做离线备份；泄露后换密钥对并发新版本，已发出的码需重签 |
| 私钥丢失 | 无法再签发 | 上线前做离线备份 |
| 改程序跳过检查 | 被破解 | 不防，属于本次不做的范围 |
| 用户换电脑或换主板 | 原激活码在新机器上无效 | 作者用新机器码重新签发；`issued.log` 记录每个编号对应的机器码，方便核对 |
| 用户购买时还没决定被控哪台 Mac | 只能先签一台 | 可以先签只含控制端的码，之后用同一个编号补签含两台的码；具体规则作者定 |
| 用户把系统时间调早 | 有到期日的码过期后仍能用 | 可接受；卖永久码时没有这个问题 |
| 虚拟机或特殊机型取不到 IOPlatformUUID | 无法激活 | 显示错误，人工处理 |

## 7. 测试方案

- 单元测试（`crates/license`）：用测试里生成的密钥对验证以下情况：
  - 签发后能通过验证。
  - 改任何一个字节都不通过。
  - 含两台机器的码在两台上都通过，第三个机器码不通过。
  - 只含一台机器的码只在那台上通过。
  - 机器码个数为 0、3 或有重复时被拒绝（签发和解析都拒绝）。
  - 到期前一天、当天通过，第二天不通过。
  - 永久码不会过期。
  - 大小写、空格、`-` 不影响解析。
  - 未知格式版本被拒绝。
  - 机器码字符串互转。
  - 同一个硬件编号算出的机器码稳定。
- 单元测试（`crates/client`）：`ActivationState` 读写激活文件（用临时目录），坏文件当作未激活；`HomeUi` 未激活时不产生 `Connect` 动作。
- 签发工具：`keygen` 拒绝覆盖已有私钥；`issue` 生成的码能被库的 `verify` 验证通过；`--machine` 给 0 个或 3 个时报错。
- 被控端测试（`crates/host`）：`FakePlatform` 设为未激活时，会话在 `HelloAck` 前结束，控制端收到包含"尚未激活"的 `Message::Error`；已激活时会话正常。
- 手工验证：打包后两台 Mac 用同一个码分别激活，能互连；把激活文件复制到第三台 Mac 验证失效；被控端删掉激活文件后连接被拒，控制端显示原因；命令行方式未激活时报错并显示机器码。

## 8. 开发计划

- [ ] 阶段1：激活码公共库
  - 涉及模块：crates/license（新建：Cargo.toml、src/lib.rs、src/machine.rs、src/code.rs、src/date.rs、src/public_key.rs）、Cargo.toml（工作区依赖）
  - 依赖：无
  - 验证方式：独立
  - 内容：按 4.2、4.3 实现机器码、日期类型、激活码编码与解码（支持 1～2 个机器码）、签名、验证和 `verify_local`。依赖 `ed25519-dalek`、`sha2`、`data-encoding`、`rand_core`（或 `getrandom`）。`public_key.rs` 先放占位公钥（全零，验证必然失败），注释说明由阶段2 的工具生成真实公钥后替换。
  - 完成标准：`cargo test -p sshr-license` 通过，覆盖第 7 节列出的库测试项；`cargo build` 无警告

- [ ] 阶段2：签发工具与真实密钥
  - 涉及模块：crates/license-tool（新建：Cargo.toml、src/main.rs）、crates/license/src/public_key.rs
  - 依赖：阶段1
  - 内容：实现 `keygen`、`pubkey`、`issue`（`--machine` 可写 1～2 次）三个子命令和 `issued.log`（记录编号、机器码、到期日、签发时间）。在作者电脑上运行 `keygen` 生成真实私钥（`~/.config/sshr-license/signing.key`，0600），把公钥写进 `public_key.rs`。`scripts/build-apps.sh` 不打包这个工具。
  - 完成标准：`cargo test -p sshr-license-tool` 通过（keygen 拒绝覆盖、issue 生成的码可被 verify 通过）；用本机机器码签发的码能被 `verify_local` 验证通过；`git status` 里没有私钥文件

- [ ] 阶段3：客户端接入激活
  - 涉及模块：crates/client（新建 activation.rs；Cargo.toml、main.rs、app.rs、home.rs、prefs.rs、cli.rs）、README.md
  - 依赖：阶段1
  - 内容：`ActivationState` 加载、验证、保存；主界面"激活"卡片和已激活状态行；未激活时禁用连接和"启用被控"，`Shell::connect` 统一拦截；命令行窗口方式未激活时报错并打印机器码；`--headless` 不检查。README 增加"激活"一节，写明一个码对应控制端和被控端两台 Mac。
  - 完成标准：`cargo test -p sshr-client` 通过（含第 7 节客户端测试）；`cargo build` 无警告；手工：未激活时主界面显示机器码，连接按钮和"启用被控"不可点，`sshr user@host` 输出包含机器码的错误

- [ ] 阶段4：被控端检查激活
  - 涉及模块：crates/host（Cargo.toml、src/platform/mod.rs、src/platform/fake.rs、src/macos/mod.rs、src/session.rs、tests/e2e.rs）
  - 依赖：阶段1
  - 验证方式：独立
  - 内容：`Platform::license`，macOS 实现读激活文件验证，`FakePlatform` 可设置结果；`drive` 在 `HelloAck` 前检查，未激活返回带原因的 `End::Fatal`。
  - 完成标准：`cargo test -p sshr-host` 通过，含未激活被拒和已激活正常两个用例；`cargo build` 无警告

## 9. 待确认问题

- [ ] 1. 要不要试用期（比如首次打开后免费用 7 天）？方案默认**不做**。不联网时试用期容易被重置（删掉记录文件即可）。
- [ ] 2. 激活码默认永久有效，还是按年卖？方案两种都支持，签发时 `--expires` 不填就是永久。这只影响你怎么卖，不影响开发。
- [ ] 3. 签发工具生成私钥时，要我在你这台电脑上直接生成（阶段2），还是你自己运行 `keygen`？两种结果一样，区别只是私钥由谁来创建；无论哪种，都要你自己做离线备份。
