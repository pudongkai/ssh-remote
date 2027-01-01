# iOS App

在 iPhone 上查看和操作被控 Mac 上的 Claude Code 会话和终端，界面和行为与 [Android App](../android/README.md) 一致。连接、会话协议、自动重连在 `crates/mobile-core`（Rust），这里只有界面。

## 构建

需要：Xcode 26 和 iOS 模拟器运行环境（`xcodebuild -downloadPlatform iOS`）、Rust。缺的 Rust 目标会自动安装。

```bash
xcodebuild -project mobile/ios/SSHRemote.xcodeproj -scheme SSHRemote \
    -destination 'platform=iOS Simulator,name=iPhone 17' build
scripts/test-mobile-ios.sh                                    # 单元测试和界面测试
scripts/test-mobile-ios.sh -only-testing:SSHRemoteTests       # 只跑单元测试
```

- 也可以用 Xcode 打开 `SSHRemote.xcodeproj` 直接运行。模拟器只支持 Apple 芯片的 Mac。
- 构建时会先运行 `scripts/build-mobile-ios.sh`，编出当前平台的库和 Swift 接口，放在 `target/mobile/ios/`。
- 界面测试连的是 `crates/mobile-core/examples/fake-host.rs`：只在本机监听，会话都是编造的，不执行命令。
- 版本号取自根目录 `Cargo.toml`。
- 支持 iOS 16 以上。

## 真机、签名和 TestFlight

需要 Apple 开发者账号。团队 ID 写在 `mobile/ios/Signing.local.xcconfig` 里，这个文件不进仓库：

```
DEVELOPMENT_TEAM = ……
// App ID 不是 com.sshr.ios 时再写：
// PRODUCT_BUNDLE_IDENTIFIER = ……
```

```bash
xcodebuild -project mobile/ios/SSHRemote.xcodeproj -scheme SSHRemote -destination 'generic/platform=iOS' \
    -allowProvisioningUpdates archive -archivePath target/mobile/SSHRemote.xcarchive
```

然后在 Xcode 的 Organizer 里上传到 App Store Connect，再加进 TestFlight。App 用 SSH 加密，第一次上传时要由账号负责人回答出口合规的问题。

## 代码结构

| 位置 | 内容 |
| --- | --- |
| `SSHRemote/AppModel.swift`、`UI/RootView.swift` | 应用状态、页面切换、回到前台和被系统结束后的恢复 |
| `SSHRemote/Session/` | `HostController`（一台主机的连接和页面状态）、`OpenSession`（会话和终端之间的转接、尺寸）、`RemoteTerminal`（终端画面和手势）、`NetworkMonitor`、快捷键 |
| `SSHRemote/Data/` | 主机列表、钥匙串里的密钥和密码、输入框草稿 |
| `SSHRemote/UI/` | 页面（SwiftUI） |
| `third_party/` | 终端解析和显示，来源和许可见其中的 README |

图标由 `scripts/make-icons.sh --ios-only` 生成；`SSHRemote/Licenses/rust.txt` 由 `scripts/mobile-licenses.py` 生成，`crates/mobile-core` 的依赖变化后重新运行。
