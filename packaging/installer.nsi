; ZipNest 0.4.28 native installer (NSIS Unicode)
Unicode True
!include "MUI2.nsh"

!define APPNAME "ZipNest"
!define VERSION "0.6.1"
; This installer is a 32-bit process, so plain $PROGRAMFILES would resolve to
; "C:\Program Files (x86)" on 64-bit Windows. ZipNest ships as x64, so force
; the 64-bit location. InstallDirRegKey below still reads HKCU\...\ZipNest's
; InstallLocation, which is written from this same (now 64-bit) path.
!define INSTDIR "$PROGRAMFILES64\ZipNest"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ZipNest"

; User-facing failures. Kept as defines so every site stays in sync. The text is
; plain: NSIS stores !define text verbatim, so a "$\r$\n" in here would show up
; in the message literally. Line breaks therefore live at the MessageBox calls.
!define ZN_RUNNING_MSG "ZipNest 仍在运行，请先关闭它再继续。"
!define ZN_RUNNING_MSG_EN "ZipNest is still running. Please close it, then run setup again."
!define ZN_WIN11_MSG "Win11 右键菜单注册失败（ZipNest 其余功能正常）。"
!define ZN_WIN11_MSG_EN "Windows 11 context menu registration failed. The rest of ZipNest works normally."
; Shown when a file could not be written because something still holds it. The
; installer no longer lets NSIS pop its own per-file Abort/Retry/Ignore dialog.
!define ZN_BUSY_MSG "有文件正被占用，没能写入（通常是 ZipNest 还在运行，或杀毒软件正在扫描）。请关闭 ZipNest 后点「重试」。"
!define ZN_BUSY_MSG_EN "Some files could not be written because they are still in use (ZipNest running, or a virus scan). Close ZipNest, then choose Retry."
!define ZN_BUSY_GIVEUP_MSG "仍有文件被占用，这次没能更新它们。请关闭 ZipNest（或重启电脑）后重新运行安装包。"
!define ZN_BUSY_GIVEUP_MSG_EN "Some files are still in use and were not updated. Close ZipNest (or reboot) and run the installer again."

; Forced-kill consent (see ZN_TRY_CLOSE_RUNNING). Ten polite close requests can
; fail because the window is busy with a job -- force-killing that loses the
; user's extraction -- so we ask first and never decide for them.
!define ZN_BUSY_FILE "$APPDATA\ZipNest\busy"
!define ZN_FORCE_ASK_MSG "ZipNest 仍在运行，没有响应关闭请求。「强制关闭」会立即结束它，未完成的解压/压缩会丢失。是否强制关闭并继续？"
!define ZN_FORCE_ASK_MSG_EN "ZipNest is still running and did not respond to the close request. Forcing it closed ends it immediately and any unfinished extraction or compression is lost. Force it closed and continue?"
!define ZN_FORCE_BUSY_MSG "ZipNest 正在解压/压缩中，并且没有响应关闭请求。「强制关闭」会丢弃这个正在进行的任务。是否强制关闭并继续？"
!define ZN_FORCE_BUSY_MSG_EN "ZipNest is in the middle of an extraction or compression and did not respond to the close request. Forcing it closed discards that job. Force it closed and continue?"
; What a /S (silent) install answers when the user cannot be asked. The default
; is "no": an unattended deployment must never kill somebody's job, so it
; aborts with ZN_ERR_RUNNING instead. Define ZN_FORCE_STOP_IN_SILENT (or pass
; it on the makensis command line) to opt in to force-stopping unasked.
!ifdef ZN_FORCE_STOP_IN_SILENT
  !define ZN_FORCE_ASK_SD IDYES
!else
  !define ZN_FORCE_ASK_SD IDNO
!endif

; Exit codes. NSIS exits 0 unless told otherwise, so every failure path used to
; look like success to an unattended deployment (`/S` shows no dialog either).
!define ZN_ERR_RUNNING 2
!define ZN_ERR_FILES 3
!define ZN_ERR_WIN11 4

; Machine-wide "default programs" registration.
;
; The app itself only writes HKCU (it never asks for elevation) and that is what
; actually decides the handler. This adds ZipNest to the system's classic
; *Set Program Associations* list, which is what an older Windows reads when a
; user goes looking for "默认程序" by hand — the same thing 7-Zip/WinRAR/Bandizip
; installers do. This installer is elevated anyway.
;
; Measured on the maintainer's box (Windows 11 26H1, build 28020): the classic
; IApplicationAssociationRegistrationUI page was removed from that build (it
; answers E_INVALIDARG for every name, including machine-wide ones such as
; Microsoft Edge), and Windows' own "set default apps" page is a dead end for a
; normal user. That is why v0.4.13 stopped sending people there: the app writes
; the per-user association record itself (delete the protected key, recreate it
; with a computed hash — see crates/zipnest-ipc/src/user_choice.rs). This
; machine-wide entry stays so ZipNest is listed in Windows' 默认应用 page, which
; remains the supported way for the *user* to hand a format back.
;
; One macro per extension, expanded explicitly below: NSIS has no arrays.
!macro ZN_HKLM_CAPABILITIES ext
  WriteRegStr HKLM "Software\RegisteredApplications" "ZipNest" "Software\ZipNest\Capabilities"
  WriteRegStr HKLM "Software\ZipNest\Capabilities" "" "ZipNest"
  WriteRegStr HKLM "Software\ZipNest\Capabilities" "ApplicationName" "ZipNest"
  WriteRegStr HKLM "Software\ZipNest\Capabilities" "ApplicationDescription" "ZipNest archive manager"
  WriteRegStr HKLM "Software\ZipNest\Capabilities\FileAssociations" ".${ext}" "ZipNest.${ext}"
!macroend

Name "${APPNAME}"
OutFile "ZipNest_0.6.1_x64-setup.exe"
InstallDir "${INSTDIR}"
InstallDirRegKey HKCU "${UNINSTKEY}" "InstallLocation"
RequestExecutionLevel admin
SetCompressor /SOLID lzma

; The setup exe's own version resource. Without this, right-click → 属性 →
; 详细信息 on the downloaded installer shows no version at all, so two downloads
; from different releases look identical in Explorer.
VIProductVersion "0.6.1.0"
VIAddVersionKey "ProductName" "ZipNest"
VIAddVersionKey "FileDescription" "ZipNest 安装程序"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "MIT License"
VIAddVersionKey "OriginalFilename" "ZipNest_${VERSION}_x64-setup.exe"

; The setup .exe's own icon, the MUI page icon, and the embedded uninstaller's
; icon. None of these existed before, so NSIS shipped its generic icon: that is
; why Explorer and third-party uninstall tools showed a blank/default icon for
; ZipNest_<ver>_x64-setup.exe. The app's exe already carries this icon (app.rc);
; these make the installer and its uninstaller match it.
; Path is relative to this script, and makensis runs from packaging\.
!define ZN_ICON "..\apps\zipnest-native\src\assets\zipnest.ico"
Icon "${ZN_ICON}"
UninstallIcon "${ZN_ICON}"
!define MUI_ICON "${ZN_ICON}"
!define MUI_UNICON "${ZN_ICON}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
; Finish page: two checkboxes, both checked by default.
;   - "运行 ZipNest" is MUI's own run checkbox.
;   - "创建桌面快捷方式" rides on MUI's "show readme" checkbox: that is the only
;     other checkbox MUI2 draws on this page, and with
;     MUI_FINISHPAGE_SHOWREADME_FUNCTION set MUI calls that function instead of
;     opening a file. MUI_FINISHPAGE_SHOWREADME itself still has to be defined
;     (empty is fine) because the whole block in Finish.nsh -- including the
;     FUNCTION branch -- sits inside `!ifdef MUI_FINISHPAGE_SHOWREADME`.
; The shortcut is created by ZNCreateDesktopShortcut below, NOT in the install
; section, so clearing this box really means "no desktop icon".
!define MUI_FINISHPAGE_RUN "$INSTDIR\zipnest.exe"
!define MUI_FINISHPAGE_RUN_TEXT "运行 ZipNest"
!define MUI_FINISHPAGE_SHOWREADME ""
!define MUI_FINISHPAGE_SHOWREADME_TEXT "创建桌面快捷方式"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION ZNCreateDesktopShortcut
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; Close a running ZipNest so its exe/dll are not locked while we overwrite
; them. The polite phase never force-kills: ZipNest may be mid-extraction, and
; killing it destroys that work (and can leave a half-written archive). Only
; when it is *still* running after 10 polite close requests do we ask the user
; whether to force it; /F then runs only after an explicit "yes". A silent
; install answers "no" unless ZN_FORCE_STOP_IN_SILENT is defined, so an
; unattended deployment never kills somebody's job behind their back.
;
; Declining aborts with ZN_ERR_RUNNING -- the install stops and says why rather
; than overwriting files under a live process.
;
; $0 = taskkill exit code (0 = a request was delivered / a kill succeeded;
;      128 = process not found, i.e. it is gone), $1 = pid_var (kept for the
;      callers' signature), $2 = polite retries, $3 = forced-kill retries,
;      $R0-$R3 = scratch belonging to ZN_IS_ZIPNEST_RUNNING.

; Is zipnest.exe running right now? Leaves 1 in $R0 when it is, 0 when not.
;
; tasklist is used instead of the named mutex because the uninstaller may run
; elevated / for another user, where Local\ mutexes are not the same object;
; a process list is the honest answer either way. The filter matches by image
; name, and with /NH the only lines that can appear start with "zipnest.exe"
; (otherwise tasklist prints an "INFO: no tasks" line), so a prefix test is
; enough and no output parsing of dates/columns is needed.
!macro ZN_IS_ZIPNEST_RUNNING
  StrCpy $R0 0
  nsExec::ExecToStack '"$SYSDIR\tasklist.exe" /FI "IMAGENAME eq zipnest.exe" /NH'
  Pop $R1 ; exit code -- 0 even when nothing matched, so the text decides
  Pop $R2 ; captured output
  StrCpy $R3 $R2 11
  ; equal -> fall through and set 1; not equal -> skip the StrCpy.
  StrCmp $R3 "zipnest.exe" 0 +2
  StrCpy $R0 1
!macroend

!macro ZN_TRY_CLOSE_RUNNING pid_var label_prefix
  StrCpy ${pid_var} 0
  StrCpy $2 0
  StrCpy $3 0

  ; Phase 1: polite close request (no /F); N attempts, ~1s apart.
  ${label_prefix}_gentle:
    nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /IM zipnest.exe'
    Pop $0
    IntCmp $0 0 ${label_prefix}_gentle_more ${label_prefix}_gentle_more ${label_prefix}_gone
  ${label_prefix}_gentle_more:
    Sleep 1000
    IntOp $2 $2 + 1
    IntCmp $2 10 ${label_prefix}_ask ${label_prefix}_gentle ${label_prefix}_gentle

  ; Phase 2: ten polite requests did not get rid of it. Ask.
  ; A second opinion from the process list: taskkill can report success while
  ; the process is a zombie for a moment, and an idle window that ignored
  ; WM_CLOSE must not be treated as "gone".
  ${label_prefix}_ask:
    !insertmacro ZN_IS_ZIPNEST_RUNNING
    IntCmp $R0 0 ${label_prefix}_gone
    ; A job in progress is the dangerous case: force-killing that loses the
    ; user's extraction. The app publishes %APPDATA%\ZipNest\busy while one
    ; runs, so the warning can say which of the two it is.
    IfFileExists "${ZN_BUSY_FILE}" 0 ${label_prefix}_ask_idle
      MessageBox MB_YESNO|MB_ICONEXCLAMATION "${ZN_FORCE_BUSY_MSG}$\r$\n$\r$\n${ZN_FORCE_BUSY_MSG_EN}" /SD ${ZN_FORCE_ASK_SD} IDYES ${label_prefix}_forced
      Goto ${label_prefix}_declined
    ${label_prefix}_ask_idle:
    ; Idle window: it just refused to go, nothing is being lost by forcing it.
    MessageBox MB_YESNO|MB_ICONEXCLAMATION "${ZN_FORCE_ASK_MSG}$\r$\n$\r$\n${ZN_FORCE_ASK_MSG_EN}" /SD ${ZN_FORCE_ASK_SD} IDYES ${label_prefix}_forced

  ; No permission: do not touch it. Aborting is a failure, and the exit code
  ; is the only thing a silent/scripted install can observe.
  ${label_prefix}_declined:
    DetailPrint "ZipNest 仍在运行，未获允许强制关闭，安装已中止"
    SetErrorLevel ${ZN_ERR_RUNNING}
    Abort

  ; Phase 3: the user said yes -- force it, then re-check that it is gone.
  ${label_prefix}_forced:
    nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /F /IM zipnest.exe'
    Pop $0
    ; 0 = killed, 128 = already gone, both mean we can carry on.
    IntCmp $0 0 ${label_prefix}_gone ${label_prefix}_force_more ${label_prefix}_force_more
  ${label_prefix}_force_more:
    Sleep 500
    IntOp $3 $3 + 1
    IntCmp $3 12 ${label_prefix}_abort ${label_prefix}_forced ${label_prefix}_forced

  ; Even /F did not work: refuse to overwrite its files.
  ${label_prefix}_abort:
    MessageBox MB_OK|MB_ICONSTOP "${ZN_RUNNING_MSG}$\r$\n$\r$\n${ZN_RUNNING_MSG_EN}" /SD IDOK
    SetErrorLevel ${ZN_ERR_RUNNING}
    Abort
  ${label_prefix}_gone:
!macroend

Function CloseRunningZipNest
  !insertmacro ZN_TRY_CLOSE_RUNNING $1 zn_kill
FunctionEnd

; "创建桌面快捷方式" on the finish page, called by MUI only when the box is
; still checked. An upgrade does not touch an existing shortcut, so clearing the
; box skips creating one rather than deleting the one a user already has; the
; uninstaller keeps removing "$DESKTOP\ZipNest.lnk" either way.
Function ZNCreateDesktopShortcut
  CreateShortCut "$DESKTOP\ZipNest.lnk" "$INSTDIR\zipnest.exe" "" "$INSTDIR\zipnest.exe" 0
  ; Refresh the shell icon cache so the new shortcut icon shows immediately.
  System::Call "shell32::SHChangeNotify(i 0x08000000, i 0, i 0, i 0)"
FunctionEnd

; Same as above, for the uninstall section (which may only call un.* functions).
Function un.CloseRunningZipNest
  !insertmacro ZN_TRY_CLOSE_RUNNING $1 zn_ukill
FunctionEnd

Section "Install"
  ; Close a running ZipNest first, or its exe/dll are locked and writes fail.
  Call CloseRunningZipNest

  ; Updating used to copy straight over the installed files, so any transient
  ; lock -- the process that just exited, a virus scan, Explorer holding the
  ; shell extension -- made NSIS show its own "cannot write file" dialog with
  ; Abort/Retry/Ignore, and one Retry click got past it.
  ;
  ; Two changes remove that dialog entirely:
  ;   1. the old files are removed first with a silent retry loop. `Delete`
  ;      never prompts (it only sets the error flag), so a lock that clears a
  ;      moment later is waited out.
  ;   2. the copy uses `SetOverwrite try`, which skips a file it cannot write
  ;      WITHOUT any dialog. A skipped file is reported once, at the end, in
  ;      our own words with a Retry button.
  SetOverwrite try
  StrCpy $4 0
  StrCpy $5 0
zn_copy_retry:
  ClearErrors
  Delete "$INSTDIR\zipnest.exe"
  Delete "$INSTDIR\zipnest_shell.dll"
  Delete "$INSTDIR\uninstall.exe"
  RMDir /r "$INSTDIR\Assets"
  Delete "$INSTDIR\Win11Shell\ZipNestShell.msix"
  Delete "$INSTDIR\Win11Shell\install.ps1"
  Delete "$INSTDIR\Win11Shell\uninstall.ps1"
  Delete "$INSTDIR\Win11Shell\ZipNestCodesign.cer"
  Delete "$INSTDIR\engines\7z.dll"
  ; The exe is what a running instance holds; wait for it to really go away
  ; (taskkill returning is not the same as the file handle being closed).
  IfFileExists "$INSTDIR\zipnest.exe" 0 zn_copy_rename_dll
    Sleep 600
    IntOp $4 $4 + 1
    IntCmp $4 10 zn_copy_rename_dll zn_copy_retry zn_copy_retry

zn_copy_rename_dll:
  ; A DLL loaded into Explorer cannot be deleted, but it can be renamed; the
  ; copy below then writes a fresh one and the leftover goes on the next boot.
  IfFileExists "$INSTDIR\zipnest_shell.dll" 0 zn_copy_files
    Delete /REBOOTOK "$INSTDIR\zipnest_shell.old.dll"
    Rename "$INSTDIR\zipnest_shell.dll" "$INSTDIR\zipnest_shell.old.dll"
    Delete /REBOOTOK "$INSTDIR\zipnest_shell.old.dll"

zn_copy_files:
  ClearErrors
  SetOutPath "$INSTDIR"
  File "..\dist-portable\ZipNest\zipnest.exe"
  SetOutPath "$INSTDIR\engines"
  File "..\dist-portable\ZipNest\engines\7z.dll"
  SetOutPath "$INSTDIR\engines\sfx"
  File "..\dist-portable\ZipNest\engines\sfx\7z.sfx"
  File "..\dist-portable\ZipNest\engines\sfx\7zCon.sfx"
  SetOutPath "$INSTDIR\licenses"
  ; /nonfatal: these three are documentation, not payload. A missing one must not
  ; abort a release (CI's first run did exactly that, because the emit script had
  ; skipped THIRD-PARTY.txt); emit-portable.ps1 now always writes it.
  File /nonfatal "..\dist-portable\ZipNest\licenses\7zip.txt"
  ; The SFX stubs are 7-Zip binaries too and carry a different license text
  ; (LGPL/BSD-style, binary distribution) than the engine's; the third-party file
  ; collects the Rust dependencies' texts.
  File /nonfatal "..\dist-portable\ZipNest\licenses\7zip-sfx.txt"
  File /nonfatal "..\dist-portable\ZipNest\licenses\userchoicelatest.txt"
  File /nonfatal "..\dist-portable\ZipNest\licenses\THIRD-PARTY.txt"

  ; Windows 11 modern context menu: per-user signed sparse package.
  ; zipnest_shell.dll stays in the install dir (the package's external location);
  ; the signed Win11Shell\ZipNestShell.msix carries the manifest + assets.
  SetOutPath "$INSTDIR"
  File "..\dist-portable\ZipNest\zipnest_shell.dll"
  ; The logo assets the shell resolves the package's Square44x44Logo against.
  ; With `-ExternalLocation $INSTDIR` the manifest's relative `Assets\…` paths
  ; point here, not into the .msix; without this folder the taskbar draws its
  ; generic grey square for context-menu launches.
  SetOutPath "$INSTDIR\Assets"
  File "..\dist-portable\ZipNest\Assets\*.png"
  SetOutPath "$INSTDIR\Win11Shell"
  File "..\dist-portable\ZipNest\Win11Shell\ZipNestShell.msix"
  File "..\dist-portable\ZipNest\Win11Shell\ZipNestCodesign.cer"
  File "..\dist-portable\ZipNest\Win11Shell\install.ps1"
  File "..\dist-portable\ZipNest\Win11Shell\uninstall.ps1"

  ; Back to normal overwrite behavior for the rest of the install.
  SetOverwrite on
  IfErrors 0 zn_copy_ok
    IntOp $5 $5 + 1
    IntCmp $5 3 zn_copy_giveup zn_copy_ask zn_copy_giveup
  zn_copy_ask:
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${ZN_BUSY_MSG}$\r$\n$\r$\n${ZN_BUSY_MSG_EN}" /SD IDCANCEL IDRETRY zn_copy_retry
    Goto zn_copy_giveup
  zn_copy_giveup:
    MessageBox MB_OK|MB_ICONEXCLAMATION "${ZN_BUSY_GIVEUP_MSG}$\r$\n$\r$\n${ZN_BUSY_GIVEUP_MSG_EN}" /SD IDOK
    ; Files are missing, so this install did NOT succeed. Without this the
    ; process still exited 0 and an unattended deployment recorded a success.
    SetErrorLevel ${ZN_ERR_FILES}
    ; Remember the failure: the registry block below must not advertise this
    ; as the new version while the old exe is still on disk.
    StrCpy $R4 1
    Goto zn_copy_ok
  zn_copy_ok:

  ; uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "ZipNest"
  StrCmp $R4 1 zn_version_keep
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
zn_version_keep:
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "ZipNest contributors"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  ; Without this, Apps & Features / uninstall managers fall back to a generic
  ; icon for the ZipNest entry instead of the app icon.
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\zipnest.exe$\",0"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1

; Start menu shortcut, then the desktop one.
;
; The desktop shortcut is normally the finish page's optional step (see
; ZNCreateDesktopShortcut). A silent install (/S) never shows that page, so
; without the `IfSilent` branch below an unattended install produced a machine
; with no desktop icon and no way to notice.
  CreateDirectory "$SMPROGRAMS\ZipNest"
  CreateShortCut "$SMPROGRAMS\ZipNest\ZipNest.lnk" "$INSTDIR\zipnest.exe" "" "$INSTDIR\zipnest.exe" 0
  CreateShortCut "$SMPROGRAMS\ZipNest\卸载 ZipNest.lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\uninstall.exe" 0
  ; Explicit labels, not `IfSilent 0 +2`: relative jumps are easy to get
  ; backwards, and this branch must only run when the finish page is absent.
  IfSilent zn_desktop_shortcut
  Goto zn_desktop_shortcut_done
zn_desktop_shortcut:
  Call ZNCreateDesktopShortcut
zn_desktop_shortcut_done:
  ; Refresh the shell icon cache so the new shortcut icon shows immediately.
  System::Call "shell32::SHChangeNotify(i 0x08000000, i 0, i 0, i 0)"

  ; Claim the archive extensions (ZIP/7Z/RAR/...) and the context menus right
  ; here, so a machine where ZipNest is never launched still opens archives
  ; with it -- registering only from the app's Settings dialog (<= 0.4.7) is
  ; why a fresh install was never the default. The exe also writes the
  ; "applications" and "capabilities" keys Windows needs to list ZipNest under
  ; 设置 → 应用 → 默认应用. Runs per-user (HKCU), no elevation beyond the
  ; installer's own.
  ;
  ; Two rules this step has to follow, both learned from the v0.4.8 report of an
  ; install that sat on this very screen forever on another machine:
  ;
  ;   1. NEVER wait for it. v0.4.8 used `nsExec::ExecToLog`, which blocks until
  ;      the child exits AND closes its output pipe. A build that does not know
  ;      the flag (an *older* zipnest.exe left behind because the copy above was
  ;      skipped -- `SetOverwrite try` does that silently) treats it as "no
  ;      arguments" and opens its window instead, which never returns. `Exec`
  ;      only starts the process, so nothing the child does can hold the
  ;      installer here. Registration is idempotent, and the app re-applies it
  ;      on first launch, so the result is never actually lost.
  ;   2. Say in the log what happened. The Details pane is what a user
  ;      screenshots when something stalls; a silent step is undiagnosable.
  DetailPrint "注册压缩包默认打开方式…"
  GetDLLVersion "$INSTDIR\zipnest.exe" $5 $6
  ; $5 = (major<<16)|minor, $6 = (build<<16)|revision. Anything below 0.4.9
  ; predates the flag, so do not start it at all (that is also how a skipped
  ; file replacement shows up). 0.4.9 = $5 4, $6 589824.
  ;
  ; The branch order is not cosmetic: IntCmpU takes [equal] [less] [greater],
  ; which was verified against 0.3.x / 0.4.8 / 0.4.9 / 0.4.10 / 0.5.0 / 1.0.0
  ; before shipping. Written the other way round a 0.3.x build reads as "new
  ; enough" (it opens a stray window) and 0.5.0+ as "too old" (which is the
  ; v0.4.8 "not the default after install" bug all over again).
  IntCmpU $5 4 zn_assoc_minor_eq zn_assoc_too_old zn_assoc_new_enough
zn_assoc_minor_eq:
  IntCmpU $6 589824 zn_assoc_new_enough zn_assoc_too_old zn_assoc_new_enough
zn_assoc_too_old:
  DetailPrint "zipnest.exe 仍是旧版本（安装时被占用未替换），跳过自动注册；下次启动 ZipNest 时会补上"
  Goto zn_assoc_done
zn_assoc_new_enough:
  Exec '"$INSTDIR\zipnest.exe" --register-integration'
  ; Give it a moment, then report the registry truth rather than an exit code
  ; we would have to block for. 1.5 s is far more than the write takes.
  Sleep 1500
  ReadRegStr $0 HKCU "Software\Classes\.zip" ""
  StrCmp $0 "ZipNest.zip" zn_assoc_ours zn_assoc_missing
zn_assoc_missing:
  DetailPrint "自动注册没有生效（可能是系统策略），可在 ZipNest 设置 → 系统集成里手动开启"
  Goto zn_assoc_done
zn_assoc_ours:
  ; The Classes default is *our own* value, so on its own it proves only that
  ; the write worked. What actually decides a double-click is Windows' per
  ; extension record, which since v0.4.13 the app rewrites itself (delete the
  ; protected key, recreate it with a computed hash). Windows 11 24H2+ reads
  ; UserChoiceLatest first, so that store is checked before the classic key.
  ReadRegStr $1 HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.zip\UserChoiceLatest\ProgId" "ProgId"
  StrCmp $1 "" zn_assoc_legacy zn_assoc_check
zn_assoc_legacy:
  ReadRegStr $1 HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.zip\UserChoice" "ProgId"
zn_assoc_check:
  StrCmp $1 "ZipNest.zip" zn_assoc_registered zn_assoc_other
zn_assoc_other:
  DetailPrint "已登记，但 .zip 的默认程序仍是 $1；可在 ZipNest 设置 → 系统集成里点「设为默认解压软件」再试一次"
  Goto zn_assoc_done
zn_assoc_registered:
  DetailPrint "已把 ZipNest 登记为压缩包的默认打开程序"
  DetailPrint "如果双击压缩包仍用别的程序打开，请打开 ZipNest → 设置 → 系统集成，点一下「设为默认解压软件」"
zn_assoc_done:

  ; Machine-wide capabilities, so ZipNest shows up in Windows' own 默认应用
  ; page (see the ZN_HKLM_CAPABILITIES comment) and the user always has a
  ; supported way to hand a format back to another program. Failing here is not
  ; fatal: the per-user half above is what makes ZipNest the handler.
  ;
  ; SetRegView 64: this is a 32-bit installer, so without it every HKLM write
  ; below lands in SOFTWARE\WOW6432Node and the 64-bit 默认应用 page (which
  ; reads the 64-bit view) never sees ZipNest. The uninstaller switches back
  ; for its deletes.
  SetRegView 64
  ClearErrors
  DetailPrint "登记系统「默认程序」条目…"
  !insertmacro ZN_HKLM_CAPABILITIES zip
  !insertmacro ZN_HKLM_CAPABILITIES 7z
  !insertmacro ZN_HKLM_CAPABILITIES rar
  !insertmacro ZN_HKLM_CAPABILITIES tar
  !insertmacro ZN_HKLM_CAPABILITIES gz
  !insertmacro ZN_HKLM_CAPABILITIES tgz
  !insertmacro ZN_HKLM_CAPABILITIES bz2
  !insertmacro ZN_HKLM_CAPABILITIES xz
  !insertmacro ZN_HKLM_CAPABILITIES iso
  !insertmacro ZN_HKLM_CAPABILITIES zst
  !insertmacro ZN_HKLM_CAPABILITIES tzst
  !insertmacro ZN_HKLM_CAPABILITIES lzma
  !insertmacro ZN_HKLM_CAPABILITIES arj
  !insertmacro ZN_HKLM_CAPABILITIES lzh
  !insertmacro ZN_HKLM_CAPABILITIES xar
  !insertmacro ZN_HKLM_CAPABILITIES cpio
  !insertmacro ZN_HKLM_CAPABILITIES rpm
  !insertmacro ZN_HKLM_CAPABILITIES deb
  !insertmacro ZN_HKLM_CAPABILITIES wim
  !insertmacro ZN_HKLM_CAPABILITIES swm
  !insertmacro ZN_HKLM_CAPABILITIES dmg
  !insertmacro ZN_HKLM_CAPABILITIES squashfs
  !insertmacro ZN_HKLM_CAPABILITIES vhd
  !insertmacro ZN_HKLM_CAPABILITIES vhdx
  !insertmacro ZN_HKLM_CAPABILITIES udf
  !insertmacro ZN_HKLM_CAPABILITIES apfs
  !insertmacro ZN_HKLM_CAPABILITIES ext
  !insertmacro ZN_HKLM_CAPABILITIES ext2
  !insertmacro ZN_HKLM_CAPABILITIES ext3
  !insertmacro ZN_HKLM_CAPABILITIES ext4
  !insertmacro ZN_HKLM_CAPABILITIES vmdk
  !insertmacro ZN_HKLM_CAPABILITIES qcow
  !insertmacro ZN_HKLM_CAPABILITIES z
  IfErrors 0 zn_hklm_ok
    DetailPrint "系统『默认程序』条目写入被拒绝（权限或策略），不影响压缩包默认打开方式"
  zn_hklm_ok:
  SetRegView 32

; Register the Windows 11 context menu (per-user; ignored on Windows 10).
  Call RegisterWin11Shell
SectionEnd

; Run the packaged registration only on Windows 11 (build >= 22000). On older
; Windows the manifest is harmless but the modern menu does not exist, so skip.
Function RegisterWin11Shell
  ReadRegStr $0 HKLM "SOFTWARE\Microsoft\Windows NT\CurrentVersion" "CurrentBuildNumber"
  IntCmpU $0 22000 do_register skip_register do_register
do_register:
  ; PowerShell 7 only: resolve pwsh (preferring the non-Store install, so it
  ; also appears in %PATH%; the Store/WindowsApps copy is protected). A machine
  ; without 7 falls back to powershell.exe rather than to an empty command:
  ; nsExec with a blank executable name starts nothing at all, which would
  ; skip the context menu with no visible error.
  ; $0 is free here: it held CurrentBuildNumber, which the IntCmpU above has
  ; already consumed. $R0-$R3 are also untouched at this point.
  StrCpy $0 'powershell.exe'
  IfFileExists "$PROGRAMFILES64\PowerShell\7\pwsh.exe" 0 check_pwsh_store
    StrCpy $0 '"$PROGRAMFILES64\PowerShell\7\pwsh.exe"'
    Goto reg_exec
check_pwsh_store:
  IfFileExists "$LOCALAPPDATA\Microsoft\WindowsApps\pwsh.exe" 0 reg_exec
    StrCpy $0 "pwsh"
reg_exec:
  ; This one still waits for PowerShell (its exit code decides whether we warn),
  ; and `Add-AppxPackage` can stall on a broken AppX deployment store. The line
  ; below is deliberate: if a user ever reports a stuck install again, the
  ; Details pane must show whether it stalled here or in the step above.
  DetailPrint "注册 Windows 11 右键菜单…"
  nsExec::ExecToLog '$0 -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\Win11Shell\install.ps1" -InstallDir "$INSTDIR" -PackageDir "$INSTDIR\Win11Shell"'
  Pop $0
  DetailPrint "Windows 11 右键菜单注册返回码：$0"
  ; Certificate import / Add-AppxPackage failures used to be swallowed, so the
  ; user saw "installed" but had no context menu. Report, but do not abort:
  ; only the Win11 modern menu is missing.
  IntCmp $0 0 skip_register win11_register_failed skip_register
win11_register_failed:
  ; The Win11 menu is the only thing missing, but a scripted install still
  ; deserves to see that in its exit code.
  SetErrorLevel ${ZN_ERR_WIN11}
  MessageBox MB_OK|MB_ICONEXCLAMATION "${ZN_WIN11_MSG}$\r$\n$\r$\n${ZN_WIN11_MSG_EN}" /SD IDOK
skip_register:
FunctionEnd

; Remove the per-user package before its files are deleted.
Function un.UnregisterWin11Shell
  ReadRegStr $0 HKLM "SOFTWARE\Microsoft\Windows NT\CurrentVersion" "CurrentBuildNumber"
  IntCmpU $0 22000 do_unregister skip_unregister do_unregister
do_unregister:
  ; Same pwsh resolution as RegisterWin11Shell, and the same powershell.exe
  ; fallback: an empty first token makes nsExec start nothing.
  StrCpy $0 'powershell.exe'
  IfFileExists "$PROGRAMFILES64\PowerShell\7\pwsh.exe" 0 un_check_pwsh_store
    StrCpy $0 '"$PROGRAMFILES64\PowerShell\7\pwsh.exe"'
    Goto un_do_exec
un_check_pwsh_store:
  IfFileExists "$LOCALAPPDATA\Microsoft\WindowsApps\pwsh.exe" 0 un_do_exec
    StrCpy $0 "pwsh"
un_do_exec:
  nsExec::ExecToLog '$0 -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\Win11Shell\uninstall.ps1" -PackageDir "$INSTDIR\Win11Shell"'
  Pop $0
  ; Common on upgrades from an older release: uninstall.ps1 was never shipped,
  ; so the script cannot run. Files are still removed below, so just report it.
  IntCmp $0 0 skip_unregister win11_unregister_failed skip_unregister
win11_unregister_failed:
  DetailPrint "Win11 右键菜单卸载脚本执行失败（将直接删除文件）"
  MessageBox MB_OK|MB_ICONEXCLAMATION "${ZN_WIN11_MSG}$\r$\n$\r$\n${ZN_WIN11_MSG_EN}" /SD IDOK
skip_unregister:
FunctionEnd

Section "Uninstall"
  ; Close a running ZipNest so its exe/dll can be deleted.
  Call un.CloseRunningZipNest
  ; Unregister the per-user package before deleting its manifest/files.
  Call un.UnregisterWin11Shell

  ; Drop the per-user shell integration while zipnest.exe still exists on disk.
  ; The app writes HKCU\Software\Classes\ZipNest.<ext> (9 extensions),
  ; HKCU\Software\Classes\*\shell\ZipNest, ...\Directory\shell\ZipNest,
  ; ...\Directory\Background\shell\ZipNest and the extensions' default values;
  ; --unregister-shell removes exactly those. HKCU\Software\Classes is not
  ; WOW64-redirected, so the 32-bit installer needs no SetRegView here.
  ;
  ; Not nsExec::ExecToLog: that blocks until the child exits, and an older
  ; zipnest.exe left behind by a skipped file copy does not know the flag — it
  ; opens its main window and never returns (the same hang v0.4.9 fixed for the
  ; install side). `Exec` starts it and returns; the short wait gives a current
  ; build time to finish its few registry writes. `--unregister-shell` was
  ; added in v0.4.3 (major 0, minor 4), so anything older is skipped.
  DetailPrint "清理右键菜单与文件关联…"
  GetDLLVersion "$INSTDIR\zipnest.exe" $5 $6
  ; IntCmpU: [equal] [less] [greater] — 0.4+ knows the flag.
  IntCmpU $5 4 zn_shell_run zn_shell_unregister_skip zn_shell_run
zn_shell_run:
  Exec '"$INSTDIR\zipnest.exe" --unregister-shell'
  Sleep 2500
  Goto zn_shell_unregistered
zn_shell_unregister_skip:
  DetailPrint "zipnest.exe 版本过旧，不支持命令行清理，跳过（将记录残留项）"
zn_shell_unregistered:

  ; Remove the machine-wide registration the install section added, so an
  ; uninstalled machine does not keep listing ZipNest in 设置 → 默认程序.
  ; The uninstaller inherits the installer's elevation, so HKLM is writable here.
  ; Same 64-bit view the install section wrote (and the one the 默认应用 page
  ; reads); the 32-bit view is cleared too for machines that ran an older build.
  SetRegView 64
  DeleteRegValue HKLM "Software\RegisteredApplications" "ZipNest"
  DeleteRegKey HKLM "Software\ZipNest"
  SetRegView 32
  DeleteRegValue HKLM "Software\RegisteredApplications" "ZipNest"
  DeleteRegKey HKLM "Software\ZipNest"
  DetailPrint "已清理系统「默认程序」条目"

  ; Program files. ClearErrors/IfErrors records whether any file survived
  ; (e.g. a running instance or AV lock) so we can skip the recursive cleanup.
  ClearErrors
  Delete /REBOOTOK "$INSTDIR\zipnest.exe"
  Delete /REBOOTOK "$INSTDIR\uninstall.exe"
  Delete /REBOOTOK "$INSTDIR\zipnest_shell.dll"
  Delete /REBOOTOK "$INSTDIR\engines\7z.dll"
  Delete /REBOOTOK "$INSTDIR\engines\sfx\7z.sfx"
  Delete /REBOOTOK "$INSTDIR\engines\sfx\7zCon.sfx"
  Delete /REBOOTOK "$INSTDIR\licenses\7zip.txt"
  Delete /REBOOTOK "$INSTDIR\licenses\7zip-sfx.txt"
  Delete /REBOOTOK "$INSTDIR\licenses\userchoicelatest.txt"
  Delete /REBOOTOK "$INSTDIR\licenses\THIRD-PARTY.txt"
  Delete /REBOOTOK "$INSTDIR\Win11Shell\ZipNestShell.msix"
  Delete /REBOOTOK "$INSTDIR\Win11Shell\ZipNestCodesign.cer"
  Delete /REBOOTOK "$INSTDIR\Win11Shell\install.ps1"
  Delete /REBOOTOK "$INSTDIR\Win11Shell\uninstall.ps1"
  IfErrors zn_uninstall_keep_dirs zn_uninstall_drop_dirs

zn_uninstall_keep_dirs:
  ; A file is still there (locked / pending reboot). Keep every directory so
  ; the leftover file is not orphaned in a deleted tree.
  Goto zn_uninstall_dirs_done

zn_uninstall_drop_dirs:
  ; Only the program's own subfolders are removed recursively: the app lets the
  ; user drop their own files next to these, and the recursive form is scoped to
  ; these directories, never to $INSTDIR itself.
  RMDir /r "$INSTDIR\Win11Shell"   ; includes the AppX registration metadata
  RMDir /r "$INSTDIR\Assets"
  RMDir /r "$INSTDIR\engines"
  RMDir /r "$INSTDIR\licenses"
  ; $INSTDIR itself is removed only when nothing but the app's own files is
  ; left in it, so a user's own file dropped in the install root survives.
  RMDir "$INSTDIR"
zn_uninstall_dirs_done:

  ; Runtime state owned by the app: settings.json (and any other per-user file
  ; the app created under that folder).
  RMDir /r "$APPDATA\ZipNest"
  ; Update cache: downloaded installers and the updater copy of the exe
  ; (%LOCALAPPDATA%\ZipNest\{updates,updater}). Nothing there is user data.
  RMDir /r "$LOCALAPPDATA\ZipNest"

  Delete "$SMPROGRAMS\ZipNest\ZipNest.lnk"
  Delete "$SMPROGRAMS\ZipNest\卸载 ZipNest.lnk"
  RMDir "$SMPROGRAMS\ZipNest"
  Delete "$DESKTOP\ZipNest.lnk"
  DeleteRegKey HKCU "${UNINSTKEY}"
SectionEnd











