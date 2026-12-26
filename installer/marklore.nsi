; NSIS installer for Marklore (per-user). It replaces the older versions:
; older-versions.nsh.

!ifndef APP_VERSION
  !error "APP_VERSION must be defined"
!endif
!ifndef APP_VERSION_QUAD
  !error "APP_VERSION_QUAD must be defined"
!endif
!ifndef APP_EXE
  !error "APP_EXE must be defined"
!endif
!ifndef APP_MCP_EXE
  !error "APP_MCP_EXE must be defined"
!endif
!ifndef APP_LICENSE
  !error "APP_LICENSE must be defined"
!endif
!ifndef APP_NOTICES
  !error "APP_NOTICES must be defined"
!endif
!ifndef APP_ICON
  !error "APP_ICON must be defined"
!endif
!ifndef OUT_FILE
  !error "OUT_FILE must be defined"
!endif

Unicode true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define APP_NAME "Marklore"
!define APP_PUBLISHER "eigenfold"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Marklore"
; Must match UNINSTALLER in crates/marklore-core/src/data_dir.rs.
!define UNINST_EXE "Uninstall Marklore.exe"

Name "${APP_NAME} ${APP_VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Marklore"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
ShowInstDetails show
ShowUninstDetails show

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "associations.nsh"
!include "older-versions.nsh"

!define MUI_ICON "${APP_ICON}"
!define MUI_UNICON "${APP_ICON}"
!define MUI_ABORTWARNING
!define MUI_UNABORTWARNING
!define MUI_DIRECTORYPAGE_TEXT_TOP "$(MSG_OLDER_VERSIONS)"
!define MUI_FINISHPAGE_RUN "$INSTDIR\Marklore.exe"
!define MUI_FINISHPAGE_RUN_TEXT "$(MSG_LAUNCH_APP)"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${APP_LICENSE}"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"

LangString MSG_LAUNCH_APP ${LANG_ENGLISH} "Launch ${APP_NAME}"
LangString MSG_LAUNCH_APP ${LANG_SIMPCHINESE} "运行 ${APP_NAME}"

LangString MSG_OLDER_VERSIONS ${LANG_ENGLISH} "Setup installs ${APP_NAME} in the folder below. It removes older versions of ${APP_NAME} and keeps your notes and settings."
LangString MSG_OLDER_VERSIONS ${LANG_SIMPCHINESE} "${APP_NAME} 将安装到下面的文件夹。安装时会移除旧版本，您的笔记和设置都会保留。"

LangString MSG_OTHER_DRIVE ${LANG_ENGLISH} "The preview keeps its settings beside its program, in $PreviewDir. Please choose a folder on that drive."
LangString MSG_OTHER_DRIVE ${LANG_SIMPCHINESE} "预览版的设置与程序放在一起，位于 $PreviewDir。请选择同一磁盘上的文件夹。"

LangString MSG_OLD_LEFT ${LANG_ENGLISH} "${APP_NAME} is installed, but an older version could not be removed completely:$\r$\n$OldLeft$\r$\n$\r$\nPlease run this setup again. If this message comes back, delete the files of the older version there yourself."
LangString MSG_OLD_LEFT ${LANG_SIMPCHINESE} "${APP_NAME} 已安装，但有一个旧版本未能完全移除：$\r$\n$OldLeft$\r$\n$\r$\n请再运行一次本安装程序。如果仍出现此提示，请手动删除其中的旧版程序文件。"

LangString MSG_RUNNING_CLOSE ${LANG_ENGLISH} "${APP_NAME} is running from $INSTDIR. Close it to continue?"
LangString MSG_RUNNING_CLOSE ${LANG_SIMPCHINESE} "${APP_NAME} 正在 $INSTDIR 中运行。是否关闭后继续？"

LangString MSG_STILL_RUNNING ${LANG_ENGLISH} "${APP_NAME} is still running from $INSTDIR. Please quit it, also from its icon in the notification area, and retry."
LangString MSG_STILL_RUNNING ${LANG_SIMPCHINESE} "${APP_NAME} 仍在 $INSTDIR 中运行。请退出它（包括任务栏通知区域中的图标）后重试。"

LangString MSG_CANNOT_CHANGE ${LANG_ENGLISH} "Cannot change the program files. Close Marklore and the AI connection, check folder permissions and try again."
LangString MSG_CANNOT_CHANGE ${LANG_SIMPCHINESE} "无法更改程序文件。请关闭 Marklore 和 AI 连接，检查文件夹权限后重试。"

LangString SEC_MAIN_NAME ${LANG_ENGLISH} "${APP_NAME}"
LangString SEC_MAIN_NAME ${LANG_SIMPCHINESE} "${APP_NAME}"

VIProductVersion "${APP_VERSION_QUAD}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "${APP_NAME} Installer"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "Copyright (c) 2026 ${APP_PUBLISHER}"

VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "ProductVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "LegalCopyright" "Copyright (c) 2026 ${APP_PUBLISHER}"

; Offer the folder that a person chose for an older version, unless /D= names
; one. NSIS takes that off $CMDLINE, so ask Windows for the command line.
Function .onInit
  SetShellVarContext current
  ReadRegStr $0 HKCU "${UNINST_KEY}" "InstallLocation"
  ${If} $0 != ""
    Return
  ${EndIf}
  System::Call 'kernel32::GetCommandLineW() w .r0'
  ${While} $0 != ""
    StrCpy $1 $0 4
    ${If} $1 == " /D="
      Return
    ${EndIf}
    StrCpy $0 $0 "" 1
  ${EndWhile}
  Call FindOld
  ${If} $ElectronDir != ""
    StrCpy $INSTDIR $ElectronDir
  ${EndIf}
  ReadRegStr $0 HKCU "${PREVIEW_KEY}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} $0 != "$LOCALAPPDATA\Programs\Marklore Preview"
    StrCpy $INSTDIR $0
  ${EndIf}
FunctionEnd

Function un.onInit
  SetShellVarContext current
FunctionEnd

; Every file that a setup or uninstall makes beside the live names. The names
; are fixed, so that the next run knows what a killed one left:
; -old-<name>.tmp is a whole copy of a live file, -new-<name>.tmp waits to
; take a live name, -part.tmp is a copy being written.
!define SETUP_FILE "$INSTDIR\marklore-setup"

; A name must not reach the disk before what it names. $0 is 0 on failure.
; A copy may be read-only as its source, and a scanner may hold a new file for
; a moment. Uses $1 and $2.
!macro markloreFlush FILE
  StrCpy $0 0
  StrCpy $2 20
  SetFileAttributes "${FILE}" NORMAL
  ${Do}
    System::Call 'kernel32::CreateFileW(w "${FILE}", i 0x40000000, i 7, p 0, i 3, i 0, p 0) p .r1'
    ${If} $1 != -1
      ${ExitDo}
    ${EndIf}
    Sleep 250
    IntOp $2 $2 - 1
  ${LoopUntil} $2 == 0
  ${If} $1 != -1
    System::Call 'kernel32::FlushFileBuffers(p r1) i .r0'
    System::Call 'kernel32::CloseHandle(p r1)'
  ${EndIf}
!macroend

; Keep a copy on the same volume until the last operation succeeds.
; An assistant can reopen a file at any time after the probes.
!macro markloreSaveFile SRC NAME DST FAIL
  StrCpy ${DST} ""
  System::Call 'kernel32::CopyFileW(w "${SRC}", w "${SETUP_FILE}-part.tmp", i 0) i .r0 ?e'
  Pop $2
  ${If} $0 != 0
    !insertmacro markloreFlush "${SETUP_FILE}-part.tmp"
    ${If} $0 != 0
      System::Call 'kernel32::MoveFileExW(w "${SETUP_FILE}-part.tmp", w "${SETUP_FILE}-old-${NAME}.tmp", i 1) i .r0'
    ${EndIf}
    ${If} $0 == 0
      Delete "${SETUP_FILE}-part.tmp"
      Goto ${FAIL}
    ${EndIf}
    StrCpy ${DST} "${SETUP_FILE}-old-${NAME}.tmp"
  ${ElseIf} $2 != 2
  ${AndIf} $2 != 3
    Delete "${SETUP_FILE}-part.tmp"
    Goto ${FAIL}
  ${EndIf}
!macroend

!macro markloreRecoverFile NAME TARGET FAIL
  ${If} ${FileExists} "${SETUP_FILE}-old-${NAME}.tmp"
    ; The probes are over: a read-only file could not be replaced any more.
    SetFileAttributes "${SETUP_FILE}-old-${NAME}.tmp" NORMAL
    System::Call 'kernel32::MoveFileExW(w "${SETUP_FILE}-old-${NAME}.tmp", w "$INSTDIR\${TARGET}", i 1) i .r0'
    StrCmp $0 0 ${FAIL}
  ${EndIf}
!macroend

; What stays here would stop this setup later, or outlive the uninstall.
!macro markloreRemoveLeft NAME FAIL
  ${If} ${FileExists} "${SETUP_FILE}-${NAME}.tmp"
    SetFileAttributes "${SETUP_FILE}-${NAME}.tmp" NORMAL
    !insertmacro markloreDeleteChecked "${SETUP_FILE}-${NAME}.tmp" ${FAIL}
  ${EndIf}
!macroend

; Put back or remove what a killed setup or uninstall left.
!macro markloreRecover FAIL
  ; A new companion that still waits, or no app: the pair was not complete, so
  ; the old app goes back beside the old companion. Else the new pair stays.
  ${If} ${FileExists} "${SETUP_FILE}-new-mcp.tmp"
  ${OrIfNot} ${FileExists} "$INSTDIR\Marklore.exe"
    !insertmacro markloreRecoverFile "app" "Marklore.exe" ${FAIL}
  ${EndIf}
  ; Only a first setup copies these, and it writes the uninstaller last.
  ${IfNot} ${FileExists} "$INSTDIR\${UNINST_EXE}"
    !insertmacro markloreRecoverFile "mcp" "marklore-mcp.exe" ${FAIL}
    !insertmacro markloreRecoverFile "license" "LICENSE" ${FAIL}
    !insertmacro markloreRecoverFile "notices" "THIRD-PARTY-NOTICES.txt" ${FAIL}
  ${EndIf}
  !insertmacro markloreRemoveLeft "part" ${FAIL}
  !insertmacro markloreRemoveLeft "old-app" ${FAIL}
  !insertmacro markloreRemoveLeft "old-mcp" ${FAIL}
  !insertmacro markloreRemoveLeft "old-license" ${FAIL}
  !insertmacro markloreRemoveLeft "old-notices" ${FAIL}
  !insertmacro markloreRemoveLeft "new-app" ${FAIL}
  !insertmacro markloreRemoveLeft "new-mcp" ${FAIL}
  !insertmacro markloreRemoveLeft "new-license" ${FAIL}
  !insertmacro markloreRemoveLeft "new-notices" ${FAIL}
  !insertmacro markloreRemoveLeft "new-uninstaller" ${FAIL}
!macroend

!macro markloreRestoreFile BACKUP TARGET ATTR
  ${If} ${BACKUP} != ""
    ; If this fails too, keep the copy for recovery.
    System::Call 'kernel32::MoveFileExW(w "${BACKUP}", w "${TARGET}", i 1) i .r0'
    ${If} $0 == 0
      !insertmacro markloreRestoreAttrs "${BACKUP}" ${ATTR}
      DetailPrint "${BACKUP}"
    ${EndIf}
  ${EndIf}
!macroend

; Copy an extracted file beside its live name.
!macro markloreStageFile FILE NAME DST FAIL
  StrCpy ${DST} "${SETUP_FILE}-new-${NAME}.tmp"
  System::Call 'kernel32::CopyFileW(w "$PLUGINSDIR\${FILE}", w "${DST}", i 0) i .r0'
  StrCmp $0 0 ${FAIL}
  !insertmacro markloreFlush "${DST}"
  StrCmp $0 0 ${FAIL}
!macroend

!macro marklorePublishFile SRC NAME FAIL
  System::Call 'kernel32::MoveFileExW(w "${SRC}", w "$INSTDIR\${NAME}", i 1) i .r0'
  StrCmp $0 0 ${FAIL}
!macroend

; Take away a file that a stopped first setup published, or put back the one
; it replaced. A scanner may hold a new file for a moment. If this fails too,
; keep the copy for recovery.
!macro markloreTakeBack NAME BACKUP
  StrCpy $R1 20
  ${Do}
    ${If} ${BACKUP} != ""
      System::Call 'kernel32::MoveFileExW(w "${BACKUP}", w "$INSTDIR\${NAME}", i 1) i .r0'
    ${Else}
      StrCpy $0 1
      ClearErrors
      Delete "$INSTDIR\${NAME}"
      ${If} ${Errors}
        StrCpy $0 0
      ${EndIf}
    ${EndIf}
    ${If} $0 != 0
      ${ExitDo}
    ${EndIf}
    Sleep 250
    IntOp $R1 $R1 - 1
  ${LoopUntil} $R1 == 0
  ${If} $0 == 0
    DetailPrint "$INSTDIR\${NAME}"
  ${EndIf}
  StrCpy ${BACKUP} ""
!macroend

!macro markloreDeleteCopy COPY
  ${If} ${COPY} != ""
    Delete "${COPY}"
  ${EndIf}
!macroend

Section "$(SEC_MAIN_NAME)" SecMain
  SetShellVarContext current

  ; Extract away from the live names. Only same-volume renames can publish
  ; these files, so an in-use destination cannot be truncated or skipped.
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  ClearErrors
  File "/oname=Marklore.exe" "${APP_EXE}"
  File "/oname=marklore-mcp.exe" "${APP_MCP_EXE}"
  File "/oname=LICENSE" "${APP_LICENSE}"
  File "/oname=THIRD-PARTY-NOTICES.txt" "${APP_NOTICES}"
  IfErrors denied_inst
  Call CheckOld
  SetOutPath "$INSTDIR"
  !insertmacro markloreEnsureNotRunning "inst"
  !insertmacro markloreRecover denied_inst
  StrCpy $R2 ""
  StrCpy $R3 ""
  StrCpy $R4 ""
  StrCpy $R5 ""
  StrCpy $R6 ""
  StrCpy $R7 ""
  StrCpy $6 ""
  StrCpy $7 ""
  StrCpy $8 ""
  !insertmacro markloreSaveFile "$INSTDIR\Marklore.exe" "app" $R2 stage_failed
  StrCpy $R8 "$R2" ; empty: there was neither an app nor an uninstaller here
  ${If} ${FileExists} "$INSTDIR\${UNINST_EXE}"
    StrCpy $R8 "installed"
  ${EndIf}
  ${If} $R8 == ""
    ; Files of these names are not from a setup. They come back if this one stops.
    !insertmacro markloreSaveFile "$INSTDIR\marklore-mcp.exe" "mcp" $6 stage_failed
    !insertmacro markloreSaveFile "$INSTDIR\LICENSE" "license" $7 stage_failed
    !insertmacro markloreSaveFile "$INSTDIR\THIRD-PARTY-NOTICES.txt" "notices" $8 stage_failed
  ${EndIf}
  ${If} $ElectronDir == $INSTDIR
  ${AndIfNot} ${FileExists} "${ELECTRON_OLD}.tmp"
    ; The new uninstaller takes its name, but this one removes the old version.
    !insertmacro markloreSaveFile "$INSTDIR\${UNINST_EXE}" "electron" $ElectronSaved stage_failed
  ${EndIf}
  ; Write every file in full before any live name changes.
  !insertmacro markloreStageFile "Marklore.exe" "app" $R3 stage_failed
  !insertmacro markloreStageFile "marklore-mcp.exe" "mcp" $R4 stage_failed
  !insertmacro markloreStageFile "LICENSE" "license" $R5 stage_failed
  !insertmacro markloreStageFile "THIRD-PARTY-NOTICES.txt" "notices" $R6 stage_failed
  StrCpy $R7 "${SETUP_FILE}-new-uninstaller.tmp"
  ClearErrors
  WriteUninstaller "$R7"
  IfErrors stage_failed
  !insertmacro markloreFlush "$R7"
  StrCmp $0 0 stage_failed
  ; Allow rename but prevent the new app from starting before the pair is ready.
  System::Call 'kernel32::CreateFileW(w "$R3", i 0x40000000, i 4, p 0, i 3, i 0, p 0) p .r5'
  StrCmp $5 -1 stage_failed
  ; An installed copy gets its uninstaller first: one from before the
  ; companion would leave that behind if this setup stops halfway.
  ${If} ${FileExists} "$INSTDIR\${UNINST_EXE}"
    !insertmacro marklorePublishFile "$R7" "${UNINST_EXE}" publish_failed
    StrCpy $R7 ""
  ${EndIf}
  !insertmacro marklorePublishFile "$R3" "Marklore.exe" publish_failed
  !insertmacro marklorePublishFile "$R4" "marklore-mcp.exe" mcp_failed
  System::Call 'kernel32::CloseHandle(p r5)'
  ${If} $R2 != ""
    Delete "$R2"
    StrCpy $R2 ""
  ${EndIf}
  ; The pair is complete and stays, whatever happens to the rest, unless
  ; there was no app before. The uninstaller marks an installed copy: a new
  ; one goes last, so that a setup that stops cannot turn a portable folder
  ; into one.
  !insertmacro marklorePublishFile "$R5" "LICENSE" text_failed
  StrCpy $R5 ""
  !insertmacro marklorePublishFile "$R6" "THIRD-PARTY-NOTICES.txt" text_failed
  StrCpy $R6 ""
  ${If} $R7 != ""
    !insertmacro marklorePublishFile "$R7" "${UNINST_EXE}" text_failed
  ${EndIf}
  !insertmacro markloreDeleteCopy $6
  !insertmacro markloreDeleteCopy $7
  !insertmacro markloreDeleteCopy $8
  Goto installed

  text_failed:
  ${If} $R8 == ""
    ; A first setup that stops leaves nothing that has no uninstall entry.
    !insertmacro markloreTakeBack "Marklore.exe" $R2
    !insertmacro markloreTakeBack "marklore-mcp.exe" $6
    ${If} $R5 == ""
      !insertmacro markloreTakeBack "LICENSE" $7
    ${EndIf}
    ${If} $R6 == ""
      !insertmacro markloreTakeBack "THIRD-PARTY-NOTICES.txt" $8
    ${EndIf}
  ${EndIf}
  Goto stage_failed

  mcp_failed:
  ; The old companion is still there. Move the new app, which cannot start
  ; yet, out of the way and put the old one back. A scanner may hold either
  ; file for a moment.
  StrCpy $R1 20
  restore_app:
  System::Call 'kernel32::MoveFileExW(w "$INSTDIR\Marklore.exe", w "$R3", i 1) i .r0'
  ${If} $R2 != ""
    System::Call 'kernel32::MoveFileExW(w "$R2", w "$INSTDIR\Marklore.exe", i 1) i .r0'
  ${EndIf}
  ${If} $0 == 0
    IntOp $R1 $R1 - 1
    ${If} $R1 > 0
      Sleep 250
      Goto restore_app
    ${EndIf}
    ; An app beside an older companion is better than none.
    System::Call 'kernel32::MoveFileExW(w "$R3", w "$INSTDIR\Marklore.exe", i 0) i .r0'
    ${IfNot} ${FileExists} "$INSTDIR\Marklore.exe"
      ; Keep both copies for recovery.
      DetailPrint "$R2"
      DetailPrint "$R3"
      StrCpy $R2 ""
      StrCpy $R3 ""
    ${EndIf}
  ${EndIf}

  publish_failed:
  System::Call 'kernel32::CloseHandle(p r5)'

  stage_failed:
  !insertmacro markloreDeleteCopy $R7
  !insertmacro markloreDeleteCopy $R6
  !insertmacro markloreDeleteCopy $R5
  !insertmacro markloreDeleteCopy $R4
  !insertmacro markloreDeleteCopy $R3
  !insertmacro markloreDeleteCopy $R2
  !insertmacro markloreDeleteCopy $6
  !insertmacro markloreDeleteCopy $7
  !insertmacro markloreDeleteCopy $8
  ${If} $ElectronSaved != ""
    ; Electron stays, and its own uninstaller goes with it. If this fails, the
    ; next setup finds the copy.
    System::Call 'kernel32::MoveFileExW(w "$ElectronSaved", w "$INSTDIR\${UNINST_EXE}", i 1)'
  ${EndIf}
  Goto denied_inst

  installed:
  SectionGetSize ${SecMain} $0
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" '"$INSTDIR\Marklore.exe",0'
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" $0
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\${UNINST_EXE}"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\${UNINST_EXE}" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1

  Call RemoveElectron
  Call RemovePreview
  ; Electron's uninstaller deletes a shortcut of this name.
  CreateShortcut "$SMPROGRAMS\Marklore.lnk" "$INSTDIR\Marklore.exe" "" "$INSTDIR\Marklore.exe" 0
  ${If} $OldLeft != ""
    SetErrorLevel 3 ; installed, but not the only version
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(MSG_OLD_LEFT)" /SD IDOK
  ${EndIf}
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  !insertmacro markloreEnsureNotRunning "un"
  !insertmacro markloreRecover denied_un
  !insertmacro markloreSaveFile "$INSTDIR\Marklore.exe" "app" $R2 denied_un
  !insertmacro markloreDeleteChecked "$INSTDIR\Marklore.exe" app_remains
  !insertmacro markloreDeleteChecked "$INSTDIR\marklore-mcp.exe" mcp_remains
  StrCpy $AppAttrs ""
  StrCpy $McpAttrs ""
  ${If} $R2 != ""
    !insertmacro markloreDeleteChecked "$R2" denied_un
  ${EndIf}
  Goto removed

  app_remains:
  ${If} $R2 != ""
    !insertmacro markloreDeleteChecked "$R2" denied_un
  ${EndIf}
  Goto denied_un

  mcp_remains:
  !insertmacro markloreRestoreFile $R2 "$INSTDIR\Marklore.exe" $AppAttrs
  Goto denied_un

  removed:
  ; Keep the recovery files until both live programs are gone.
  StrCpy $R1 "delete"
  Call un.UpdateFiles
  StrCmp $R0 "ready" 0 denied_un

  ; Another copy can have taken over the entry and the shortcut.
  ReadRegStr $0 HKCU "${UNINST_KEY}" "InstallLocation"
  Call un.RealDir
  StrCpy $R3 $0
  StrCpy $0 $INSTDIR
  Call un.RealDir
  ${If} $0 != $R3
    StrCpy $R3 ""
  ${EndIf}
  ${If} $R3 != ""
    !insertmacro markloreDeleteChecked "$SMPROGRAMS\Marklore.lnk" denied_un
    StrCpy $ShortcutAttrs ""
  ${EndIf}
  !insertmacro markloreDeleteChecked "$INSTDIR\LICENSE" denied_un
  StrCpy $LicenseAttrs ""
  !insertmacro markloreDeleteChecked "$INSTDIR\THIRD-PARTY-NOTICES.txt" denied_un
  StrCpy $NoticesAttrs ""
  !insertmacro markloreDeleteChecked "$INSTDIR\${UNINST_EXE}" denied_un
  StrCpy $UninstAttrs ""
  !insertmacro markloreUnregisterIfOurs

  ${If} $R3 != ""
    ClearErrors
    DeleteRegKey HKCU "${UNINST_KEY}"
    IfErrors denied_un
  ${EndIf}

  ; Best-effort removal of empty folders after registration is gone.
  ; Never use /r: keep any user files or portable data\ folder untouched.
  ClearErrors
  RMDir "${UPDATE_DIR}"
  ClearErrors
  RMDir "$INSTDIR"
  ClearErrors
SectionEnd
