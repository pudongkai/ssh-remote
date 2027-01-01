# Android App

在手机上查看和操作被控 Mac 上的 Claude Code 会话和终端。连接、会话协议、自动重连在 `crates/mobile-core`（Rust），这里只有界面。

## 构建

需要：JDK 17 以上、Android SDK（platform 37.2、build-tools）、NDK、Rust 和 `cargo-ndk`；设好 `ANDROID_HOME`，装了多个 NDK 时再设 `ANDROID_NDK_HOME`。

```bash
cd mobile/android
./gradlew assembleDebug                 # app/build/outputs/apk/debug/app-debug.apk
./gradlew assembleRelease               # app/build/outputs/apk/release/app-release.apk，需要签名密钥
./gradlew testDebugUnitTest lint        # 单元测试和静态检查
```

- 构建时会先运行 `scripts/build-mobile-android.sh`，编出 `arm64-v8a`（手机）和 `x86_64`（模拟器）的库和 Kotlin 接口；Rust 代码没变时跳过。
- 版本号取自根目录 `Cargo.toml`。
- 支持 Android 9（API 28）以上。

## 发布签名

release 包用团队自己的密钥签名。**同一个 App 的后续版本必须用同一个密钥，密钥丢了就只能让所有人卸载重装，请备份。** 密钥和密码不进仓库，默认从 `~/sshr-signing-android/signing.properties` 读取，也可以用环境变量 `SSHR_ANDROID_SIGNING` 指定另一个文件：

```properties
storeFile=/绝对路径/release.p12
storePassword=……
keyAlias=sshr
keyPassword=……
```

没有这个文件时 `assembleRelease` 会直接报错并说明。新建密钥：

```bash
keytool -genkeypair -keystore release.p12 -storetype PKCS12 -alias sshr -keyalg RSA -keysize 4096 -validity 10950 -dname "CN=SSHRemote"
```

## 代码结构

| 位置 | 内容 |
| --- | --- |
| `app/…/SshrApp.kt`、`MainActivity.kt` | 应用状态、页面切换、回到前台和被系统结束后的恢复 |
| `app/…/session/` | `HostController`（一台主机的连接和页面状态）、`OpenSession`（会话和终端之间的转接、尺寸）、`NetworkMonitor`、快捷键 |
| `app/…/data/` | 主机列表、加密保存的密钥和密码（Android Keystore）、输入框草稿 |
| `app/…/ui/` | 页面（Jetpack Compose） |
| `third_party/` | 终端解析和显示，来源和许可见其中的 README |

## 在模拟器里试

模拟器里本机的地址是 `10.0.2.2`。启动模拟器时去掉 `http_proxy` 之类的环境变量，否则它的连接会走代理。
