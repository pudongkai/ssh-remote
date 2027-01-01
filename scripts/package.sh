#!/usr/bin/env bash
# Builds the drag-to-install disk image:
#   dist/sshr-<version>-macos-<arch>.dmg (+ .sha256), volume "SSH Remote <version>":
#     SSHRemote.app       drag to Applications; open it to connect to another
#                         Mac or to let this one be controlled
#     Applications        link to /Applications
#     使用说明.txt
# Options are passed to build-apps.sh (e.g. --adhoc).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

VERSION="$(workspace_version)"
NAME="sshr-$VERSION-macos-$(uname -m)"
DIST="$ROOT/dist"
STAGE="$DIST/$NAME"
DMG="$DIST/$NAME.dmg"

assemble() {
    log "assembling $STAGE"
    rm -rf "$STAGE" "$DMG" "$DMG.sha256"
    mkdir -p "$STAGE"
    # ditto keeps the bundles' code signatures intact.
    ditto "$ROOT/target/SSHRemote.app" "$STAGE/SSHRemote.app"
    ln -s /Applications "$STAGE/Applications"
    write_notes >"$STAGE/使用说明.txt"
    cp "$ROOT/packaging/icons/Client.icns" "$STAGE/.VolumeIcon.icns"
}

# The custom-icon flag has to be set on the mounted volume root, so the image
# is built writable first. Optional: needs SetFile from the Xcode command line tools.
set_volume_icon() {
    if ! command -v SetFile >/dev/null 2>&1; then
        log "SetFile not found, volume keeps the default icon"
        return
    fi
    local mnt
    mnt="$(mktemp -d)"
    hdiutil attach -quiet -nobrowse -noautoopen -mountpoint "$mnt" "$1"
    SetFile -a C "$mnt"
    hdiutil detach -quiet "$mnt"
    rmdir "$mnt"
}

write_notes() {
    cat <<'EOF_NOTES'
SSH Remote：只走 SSH 的 macOS 远程桌面

安装：把 SSHRemote.app 拖到旁边的“Applications”（应用程序）文件夹。
控制端和被控端用的是同一个 app，两台 Mac 都装它。打开后是主界面：

被控端（被远程控制的 Mac）：
  1. 从“应用程序”里打开 SSHRemote.app，在“本机被控”里点“启用被控”。
     它会安装并启动后台服务，并请求“录屏与系统录音”和“辅助功能”权限。
  2. 在 系统设置 → 隐私与安全性 → 录屏与系统录音、辅助功能 中打开 SSHRemote，
     然后回到主界面再点一次“启用被控”（重启服务），提示“被控服务已启动”即可。
  3. 打开 系统设置 → 通用 → 共享 → 远程登录。
  4. 服务不会在开机或登录时自动启动；重启或注销后，需要被远程控制时再打开 app 点一次“启用被控”。

控制端：
  1. 打开 SSHRemote.app，在主界面输入被控端的 user@host 点“连接”。
     默认画质和帧率在主界面设置；连接后也可在屏幕顶部菜单栏的“设置”里临时切换。
  2. 需要能用 ssh 密钥（或 ssh-agent）免密码登录被控端；首次连接的主机，
     先在终端执行一次 ssh user@host，确认 host key。
  3. 命令行用法：/Applications/SSHRemote.app/Contents/MacOS/sshr user@host

终端会话（不开远程桌面，直接看和操作被控端上的 Claude Code 会话）：
  1. 在主界面“最近连接”里点那台电脑的“终端”。命令行用 sshr term user@host。
  2. “其他位置运行中”列出没有通过 sshr 打开的 Claude 会话，例如离开前在系统“终端”里开的。
     点开可以看进度：只读，不是原终端画面，回复写完一段才会出现。
  3. 想接着操作就点“继续会话”：会先请你确认，然后结束原来的 claude（正在做的事会中断），
     在这里打开同一段对话。由 T3 Code 等程序启动的只能看，页面上会写明原因。
  4. 看不到“其他位置运行中”时，可能是没有这样的会话，也可能是被控端还是旧版：
     被控端也要装新版，并重新点一次“启用被控”（会结束正在运行的终端会话，Claude 对话可以恢复）。

如果 dmg 是用浏览器下载的，打开前先在终端去掉隔离属性：
  xattr -d com.apple.quarantine sshr-*.dmg

从旧版本升级：旧版本分成 SSHRemoteHost.app 和 SSHRemote.app 两个 app。
装好新版并在被控端主界面点过“启用被控”后，把 SSHRemoteHost.app 移到废纸篓，
并在系统设置的两项权限里删掉旧的 SSHRemoteHost 条目。两端都要升级到新版才能连接。

卸载：被控端先在终端执行
  /Applications/SSHRemote.app/Contents/MacOS/sshr host uninstall
再把 SSHRemote.app 移到废纸篓。只当控制端用的 Mac 直接删除 SSHRemote.app 即可。
EOF_NOTES
}

verify() {
    codesign --verify --strict "$STAGE/SSHRemote.app"
    "$STAGE/SSHRemote.app/Contents/MacOS/sshr" --help >/dev/null
    "$STAGE/SSHRemote.app/Contents/MacOS/sshr" host --help >/dev/null
}

make_dmg() {
    local rw="$DIST/$NAME.rw.dmg"
    log "creating $DMG"
    hdiutil create -quiet -volname "SSH Remote $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDRW -ov "$rw"
    set_volume_icon "$rw"
    hdiutil convert -quiet "$rw" -format UDZO -ov -o "$DMG"
    rm -f "$rw"
    hdiutil verify -quiet "$DMG"
    (cd "$DIST" && shasum -a 256 "$(basename "$DMG")" >"$(basename "$DMG").sha256")
}

"$ROOT/scripts/build-apps.sh" "$@"
assemble
verify
make_dmg
log "package: $DMG"
cat "$DMG.sha256" >&2
