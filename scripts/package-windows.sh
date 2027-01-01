#!/usr/bin/env bash
# Cross-builds the Windows x64 release on macOS or Linux and packages it:
#   dist/sshr-<version>-windows-x64-setup.exe   per-user NSIS installer into
#                                               %LOCALAPPDATA%\Programs\SSHRemote
#   dist/sshr-<version>-windows-x64.zip         the same files in SSHRemote\
#   (+ a .sha256 next to each)
# Both hold SSHRemote.exe (GUI: Start menu, main window, host service),
# sshr.exe (console: command line, `sshr host bridge`, askpass) and 使用说明.txt.
#
# --sign signs both executables and the installer with the command in
# $SSHR_WINDOWS_SIGN_COMMAND, run as `<command> <file>` and expected to sign the
# file in place (e.g. a jsign wrapper for Azure Trusted Signing).
#
# Needs cargo-xwin, LLVM (clang-cl, llvm-rc, llvm-readobj; on Ubuntu the
# clang, clang-tools, llvm and lld packages),
# makensis and python3. .github/workflows/windows-client.yml runs it on Ubuntu.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

usage() {
    echo "usage: $0 [--sign]" >&2
    exit 2
}

SIGN=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --sign) SIGN=1 ;;
        -h | --help) usage ;;
        *) echo "unknown option: $1" >&2; usage ;;
    esac
    shift
done

TARGET="$(windows_target)"
VERSION="$(workspace_version)"
NAME="sshr-$VERSION-windows-x64"
DIST="$ROOT/dist"
STAGE="$DIST/$NAME/SSHRemote"
ZIP="$DIST/$NAME.zip"
SETUP="$DIST/$NAME-setup.exe"
BUILD="$ROOT/target/$TARGET/release"
NOTES="使用说明.txt"

check_tools() {
    command -v cargo-xwin >/dev/null || { log "cargo-xwin not found; run: cargo install cargo-xwin"; exit 1; }
    command -v makensis >/dev/null || { log "makensis not found; run: brew install makensis (macOS) or apt install nsis (Ubuntu)"; exit 1; }
    use_llvm_tools
    command -v llvm-rc >/dev/null || { log "llvm-rc not found; run: brew install llvm (macOS) or apt install llvm (Ubuntu)"; exit 1; }
    if [[ $SIGN -eq 1 && -z "${SSHR_WINDOWS_SIGN_COMMAND:-}" ]]; then
        log "--sign needs SSHR_WINDOWS_SIGN_COMMAND: a command run as '<command> <file>' that signs the file in place"
        log "(e.g. a jsign wrapper for Azure Trusted Signing or an OV certificate); unsigned builds leave out --sign"
        exit 1
    fi
}

# The C runtime is linked statically so the exes run on machines without the
# Visual C++ Redistributable (VCRUNTIME140.dll).
build() {
    log "cargo xwin build --release --target $TARGET -p sshr-client (static CRT)"
    (cd "$ROOT" && XWIN_ACCEPT_LICENSE=1 RUSTFLAGS="-C target-feature=+crt-static" \
        cargo xwin build --release --target "$TARGET" -p sshr-client)
}

# check_no_imports <what> <pattern> <exe>...: fails when an exe statically
# imports a DLL whose name matches the pattern.
check_no_imports() {
    local what="$1" pattern="$2" exe deps
    shift 2
    for exe in "$@"; do
        deps="$(llvm-readobj --coff-imports "$exe" | grep -i 'Name: ' || true)"
        if grep -qiE "$pattern" <<<"$deps"; then
            log "$exe imports $what:"
            grep -iE "$pattern" <<<"$deps" >&2
            exit 1
        fi
        log "no $what imports: $(basename "$exe")"
    done
}

# build.rs skips the resources with only a warning when llvm-rc is missing;
# a release must have them.
check_resources() {
    local exe listing
    for exe in "$@"; do
        listing="$(llvm-readobj --coff-resources "$exe")"
        for kind in GROUP_ICON MANIFEST VERSIONINFO; do
            if ! grep -q "Type: $kind " <<<"$listing"; then
                log "$exe has no $kind resource (was llvm-rc on PATH during the build?)"
                exit 1
            fi
        done
        log "resources ok: $(basename "$exe")"
    done
}

assemble() {
    log "assembling $STAGE"
    rm -rf "$DIST/$NAME" "$ZIP" "$ZIP.sha256" "$SETUP" "$SETUP.sha256"
    mkdir -p "$STAGE"
    cp "$BUILD/sshremote.exe" "$STAGE/SSHRemote.exe"
    cp "$BUILD/sshr.exe" "$STAGE/sshr.exe"
    write_notes >"$STAGE/$NOTES"
    check_resources "$STAGE/SSHRemote.exe" "$STAGE/sshr.exe"
    local exes=("$STAGE/SSHRemote.exe" "$STAGE/sshr.exe")
    # A release must not depend on the VC++ runtime DLLs.
    check_no_imports "VC++ runtime" 'vcruntime|msvcp|api-ms-win-crt|ucrtbase' "${exes[@]}"
    # Windows editions without the media features lack these DLLs; they are
    # loaded at run time so the exes still start there.
    check_no_imports "Media Foundation" 'Name: (mfplat|mf|mfreadwrite)\.dll' "${exes[@]}"
}

sign() {
    [[ $SIGN -eq 1 ]] || return 0
    local file
    for file in "$@"; do
        log "signing $(basename "$file")"
        $SSHR_WINDOWS_SIGN_COMMAND "$file"
    done
}

# Notepad shows Chinese text correctly with a UTF-8 BOM; CRLF line endings.
write_notes() {
    printf '\xef\xbb\xbf'
    notes_text | sed 's/$/\r/'
}

notes_text() {
    cat <<'EOF_NOTES'
SSH Remote：只走 SSH 的远程桌面（macOS / Windows）

安装：运行 sshr-*-windows-x64-setup.exe，不需要管理员权限，程序装在
  %LOCALAPPDATA%\Programs\SSHRemote
开始菜单里的“SSHRemote”打开主界面。用 zip 包时，把里面的 SSHRemote 文件夹
解压到 %LOCALAPPDATA%\Programs\ 下（被控端必须在这个位置，控制端可以放在任何地方）。

如果打开安装包时出现“Windows 已保护你的电脑”，点“更多信息”→“仍要运行”。

控制端（控制其他电脑）：
  1. 打开 SSHRemote，在主界面输入被控端的 user@host 点“连接”。
  2. 用 ssh 密钥或密码登录；密码填在主界面的密码框里，可以记住在 Windows 凭据管理器。
  3. 命令行用法：%LOCALAPPDATA%\Programs\SSHRemote\sshr.exe user@host
  4. 点主界面右上角的关闭按钮只会把它收到任务栏右下角的托盘图标里，程序和正在进行的
     连接继续运行；单击托盘图标重新打开主界面，右键托盘图标选“退出”才会退出程序。

被控端（被远程控制的这台 Windows 电脑）：
  1. 管理员一次性设置：设置 → 系统 → 可选功能 → 添加“OpenSSH 服务器”；
     然后在“服务”里把 OpenSSH SSH Server（sshd）设为“自动”并启动。
  2. 打开 SSHRemote，在“本机被控”里点“启用被控”。之后每次登录都会自动启动被控服务。
  3. 被控用户要登录在这台电脑的桌面上（不是远程桌面会话）。锁屏、UAC 提示、
     以管理员身份运行的窗口无法远程操作。
  4. 管理员账户用密钥登录时，公钥要放在
     C:\ProgramData\ssh\administrators_authorized_keys，而不是用户目录下的 .ssh\authorized_keys。

升级：直接运行新版安装包，之前启用过的被控服务会自动重新启用。两端都要升级到同一版本才能连接。

卸载：设置 → 应用 → 已安装的应用 → SSH Remote → 卸载（会先停止并移除被控服务）。
zip 版先执行 sshr.exe host uninstall，再删除文件夹。日志在 %LOCALAPPDATA%\sshr\logs，需要时手动删除。
EOF_NOTES
}

# Python's zipfile marks non-ASCII names as UTF-8, so Explorer shows 使用说明.txt correctly.
make_zip() {
    log "creating $ZIP"
    python3 - "$DIST/$NAME" "$ZIP" <<'EOF_PY'
import os, sys, zipfile
base, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
    for folder, _, files in sorted(os.walk(base)):
        for name in sorted(files):
            path = os.path.join(folder, name)
            zf.write(path, os.path.relpath(path, base))
EOF_PY
}

# Linux makensis crashes on the non-ASCII names in the script unless the
# locale is UTF-8, which minimal environments (containers) do not set.
make_installer() {
    log "creating $SETUP"
    local locale=()
    [[ "$(uname -s)" == Linux ]] && locale=(env LC_ALL=C.UTF-8)
    ${locale[@]+"${locale[@]}"} makensis -V2 -WX -DVERSION="$VERSION" -DVERSION_NUM="$(version_quad "$VERSION")" -DSTAGE="$STAGE" \
        -DICON="$ROOT/packaging/icons/Client.ico" -DOUTFILE="$SETUP" "$ROOT/packaging/windows/installer.nsi"
}

# 1.2.3-beta.1 → 1.2.3.0 for the installer's version resource.
version_quad() {
    local core="${1%%[-+]*}" parts
    IFS=. read -r -a parts <<<"$core.0.0.0"
    echo "${parts[0]}.${parts[1]}.${parts[2]}.${parts[3]}"
}

# `<hash>  <name>`, the format both shasum and sha256sum write and check.
sha256() {
    if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi
}

write_checksums() {
    local file
    for file in "$@"; do
        (cd "$DIST" && sha256 "$(basename "$file")" >"$(basename "$file").sha256")
    done
}

check_tools
build
assemble
sign "$STAGE/SSHRemote.exe" "$STAGE/sshr.exe"
make_zip
make_installer
sign "$SETUP"
write_checksums "$SETUP" "$ZIP"
log "packages:"
ls -l "$SETUP" "$ZIP" >&2
cat "$SETUP.sha256" "$ZIP.sha256" >&2
