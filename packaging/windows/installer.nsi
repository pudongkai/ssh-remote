; Per-user installer for Windows, built by scripts/package-windows.sh:
;   makensis -DVERSION=0.3.0 -DVERSION_NUM=0.3.0.0 -DSTAGE=<dir> -DICON=<ico> -DOUTFILE=<exe> installer.nsi
; STAGE holds SSHRemote.exe, sshr.exe and 使用说明.txt. The file is UTF-8 with
; a BOM so makensis reads the Chinese text correctly.
;
; The install folder is fixed: controllers run
; .\AppData\Local\Programs\SSHRemote\sshr.exe on this computer over ssh.

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!macro Require NAME
    !ifndef ${NAME}
        !error "${NAME} is not defined (see scripts/package-windows.sh)"
    !endif
!macroend
!insertmacro Require VERSION
!insertmacro Require VERSION_NUM
!insertmacro Require STAGE
!insertmacro Require ICON
!insertmacro Require OUTFILE

!define APP_NAME "SSH Remote"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\SSHRemote"
!define NOTES "使用说明.txt"

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"

Name "${APP_NAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\SSHRemote"
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "${VERSION_NUM}"
VIAddVersionKey /LANG=0 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=0 "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey /LANG=0 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "LegalCopyright" "${APP_NAME}"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\SSHRemote.exe"
!define MUI_FINISHPAGE_RUN_TEXT "打开 SSHRemote"
!define MUI_FINISHPAGE_SHOWREADME "$INSTDIR\${NOTES}"
!define MUI_FINISHPAGE_SHOWREADME_TEXT "查看使用说明"
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED

!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; 1 when this user's host task existed before the upgrade, so it is set up
; again for the new files.
Var HostWasEnabled
; 1 when the system service SSHRemoteHost exists. It runs its own copy of
; sshr.exe in Program Files, so it is neither stopped nor uninstalled here;
; `host install` updates that copy after the files are replaced.
Var SystemService

; Runs `sshr.exe <args>` from the install folder, logging its output.
!macro RunSshr ARGS
    DetailPrint "sshr.exe ${ARGS}"
    nsExec::ExecToLog '"$INSTDIR\sshr.exe" ${ARGS}'
    Pop $0
    DetailPrint "sshr.exe ${ARGS}: $0"
!macroend

; A running executable cannot be opened for writing. The host service runs
; SSHRemote.exe too, so this is checked after it is stopped. Returns from the
; enclosing function with 0 on the stack when the user cancels.
!macro WaitFileClosed FILE ID MESSAGE
    ${If} ${FileExists} "$INSTDIR\${FILE}"
        retry_${ID}:
        ClearErrors
        FileOpen $0 "$INSTDIR\${FILE}" a
        ${If} ${Errors}
            MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${MESSAGE}" /SD IDCANCEL IDRETRY retry_${ID}
            Push 0
            Return
        ${EndIf}
        FileClose $0
    ${EndIf}
!macroend

!macro DefineWaitUntilClosed PREFIX
    Function ${PREFIX}WaitUntilClosed
        !insertmacro WaitFileClosed "SSHRemote.exe" gui "SSHRemote 正在运行。请关闭它的窗口后点“重试”。"
        !insertmacro WaitFileClosed "sshr.exe" console "sshr 命令行正在运行。请结束它（或关闭运行它的终端窗口）后点“重试”。"
        Push 1
    FunctionEnd
!macroend
!insertmacro DefineWaitUntilClosed ""
!insertmacro DefineWaitUntilClosed "un."

; Uses the same task name and check as `sshr host install` (schtasks /Query);
; `sc query` fails for a service that does not exist, also for standard users.
Function DetectHost
    StrCpy $HostWasEnabled 0
    ReadEnvStr $1 USERNAME
    nsExec::Exec 'schtasks.exe /Query /TN "SSHRemote Host ($1)"'
    Pop $0
    ${If} $0 == 0
        StrCpy $HostWasEnabled 1
    ${EndIf}
    DetailPrint "被控服务之前已启用：$HostWasEnabled"
    StrCpy $SystemService 0
    nsExec::Exec 'sc.exe query SSHRemoteHost'
    Pop $0
    ${If} $0 == 0
        StrCpy $SystemService 1
    ${EndIf}
    DetailPrint "已安装系统服务：$SystemService"
FunctionEnd

; Stops the old host so its files can be replaced. With the system service
; only a leftover task of this user can hold them; it is ended, not deleted,
; since `host uninstall` would remove the system service too.
Function StopOldHost
    ${If} $SystemService == 1
        ${If} $HostWasEnabled == 1
            ReadEnvStr $1 USERNAME
            nsExec::ExecToLog 'schtasks.exe /End /TN "SSHRemote Host ($1)"'
            Pop $0
        ${EndIf}
    ${ElseIf} ${FileExists} "$INSTDIR\sshr.exe"
        !insertmacro RunSshr "host uninstall"
    ${EndIf}
FunctionEnd

; Task mode only: the system service keeps running its own copy meanwhile.
Function RestoreHost
    ${If} $SystemService == 1
        Return
    ${EndIf}
    ${If} $HostWasEnabled == 1
        !insertmacro RunSshr "host install"
        ${If} $0 != 0
            MessageBox MB_OK|MB_ICONEXCLAMATION "被控服务没能重新启用。请打开 SSHRemote，在“本机被控”里点“启用被控”。" /SD IDOK
        ${EndIf}
    ${EndIf}
FunctionEnd

; Copies the new sshr.exe to the system service (one UAC prompt). When the
; prompt is declined, the service keeps running the old version.
Function UpdateSystemService
    ${If} $SystemService == 1
        !insertmacro RunSshr "host install"
        ${If} $0 != 0
            MessageBox MB_OK|MB_ICONEXCLAMATION "被控系统服务没有更新到新版本（需要管理员账户在“用户账户控制”窗口里点“是”），旧版本仍在运行。可以稍后打开 SSHRemote，在“本机被控”里点“启用被控”再试。" /SD IDOK
        ${EndIf}
    ${EndIf}
FunctionEnd

Section "Install"
    SetShellVarContext current
    Call DetectHost
    Call StopOldHost
    Call WaitUntilClosed
    Pop $0
    ${If} $0 == 0
        ; Give the old files their service back before giving up.
        Call RestoreHost
        Abort "SSHRemote 正在运行，安装已取消。"
    ${EndIf}

    SetOutPath "$INSTDIR"
    File "${STAGE}/SSHRemote.exe"
    File "${STAGE}/sshr.exe"
    File "${STAGE}/${NOTES}"
    WriteUninstaller "$INSTDIR\uninstall.exe"

    CreateShortCut "$SMPROGRAMS\SSHRemote.lnk" "$INSTDIR\SSHRemote.exe" "" "$INSTDIR\SSHRemote.exe" 0

    WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_NAME}"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\SSHRemote.exe"
    WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
    WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
    WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" $0

    ; Point the service at the new files (no-op when it was never enabled).
    Call RestoreHost
    Call UpdateSystemService
SectionEnd

Section "Uninstall"
    SetShellVarContext current
    ; Removes this user's task, and the system service if there is one (one UAC prompt).
    ${If} ${FileExists} "$INSTDIR\sshr.exe"
        !insertmacro RunSshr "host uninstall"
    ${EndIf}
    Call un.WaitUntilClosed
    Pop $0
    ${If} $0 == 0
        Abort "SSHRemote 正在运行，卸载已取消。"
    ${EndIf}

    Delete "$INSTDIR\SSHRemote.exe"
    Delete "$INSTDIR\sshr.exe"
    Delete "$INSTDIR\${NOTES}"
    Delete "$INSTDIR\uninstall.exe"
    RMDir "$INSTDIR"
    Delete "$SMPROGRAMS\SSHRemote.lnk"
    DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
