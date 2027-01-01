# 第三方代码

`SwiftTerm` 用来解析和显示终端：

- 来源：<https://github.com/migueldeicaza/SwiftTerm>，标签 `v1.21.0`，提交 `222bb3b8dfeeb64ebc37873f5564e5fd241fcbb5`
- 许可：MIT（全文见 `SwiftTerm/LICENSE`）

改过的文件开头都有一行 `Modified for SSHRemote: …`（自己加的文件是 `Added for SSHRemote`，改写的是 `Rewritten for SSHRemote`）说明改了什么。主要改动：画面尺寸由被控端决定，可以比屏幕大；看历史和选择文字时画面不动。没有带进来的部分：macOS 界面（`Mac/` 里只留了 iOS 也要用的 `MacAccessibilityService.swift`）、本机子进程（`LocalProcess.swift`、`Pty.swift`、`HeadlessTerminal.swift`）、SwiftUI 包装、文档、测试和原来的构建插件。

升级时先换成新版本的文件，再对照上面的说明把改动加回去。

App 里“开源许可”页显示的内容在 `SSHRemote/Licenses/`。
