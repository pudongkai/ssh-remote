# 第三方代码

`terminal-emulator` 和 `terminal-view` 来自 Termux 仓库里的两个同名库，用来解析和显示终端：

- 来源：<https://github.com/termux/termux-app>，标签 `v0.118.3`，提交 `5b657c6adf4304e5198951ce815fe0205dcac29c`
- 许可：Apache License 2.0（全文见 `LICENSE-APACHE-2.0.txt`）。这两个库源自 [Android Terminal Emulator](https://github.com/jackpal/Android-Terminal-Emulator)，Termux 仓库的 `LICENSE.md` 把它们列为 GPLv3 的例外。Termux 主程序和 `termux-shared` 是 GPLv3，不使用，也不要从那里复制代码。
- `WcWidth.java` 移植自 [jquast/wcwidth](https://github.com/jquast/wcwidth)（MIT）。

改过的文件开头都有一行 `Modified for SSHRemote: …` 说明改了什么。没有带进来的部分：本机子进程（`JNI.java`、`jni/`、`ByteQueue.java`）和原来的 Gradle 脚本。

App 里“开源许可”页显示的内容在 `app/src/main/assets/licenses/`，其中 `rust.txt` 由 `scripts/mobile-licenses.py` 生成，`crates/mobile-core` 的依赖变化后重新运行。
