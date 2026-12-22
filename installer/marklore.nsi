; NSIS installer for Marklore Preview (per-user, side-by-side with Electron).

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

!define APP_NAME "Marklore Preview"
!define APP_PUBLISHER "eigenfold"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\MarklorePreview"
; Must match UNINSTALLER in crates/marklore-core/src/data_dir.rs.
!define UNINST_EXE "Uninstall Marklore.exe"

Name "${APP_NAME} ${APP_VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Marklore Preview"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
ShowInstDetails show
ShowUninstDetails show

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "associations.nsh"

!define MUI_ICON "${APP_ICON}"
!define MUI_UNICON "${APP_ICON}"
!define MUI_ABORTWARNING
!define MUI_UNABORTWARNING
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

LangString MSG_RUNNING_CLOSE ${LANG_ENGLISH} "${APP_NAME} is currently running from this folder. Close it to continue?"
LangString MSG_RUNNING_CLOSE ${LANG_SIMPCHINESE} "${APP_NAME} 正在此文件夹中运行。是否关闭后继续？"

LangString MSG_STILL_RUNNING ${LANG_ENGLISH} "${APP_NAME} is still running from this folder. Please close it and retry."
LangString MSG_STILL_RUNNING ${LANG_SIMPCHINESE} "${APP_NAME} 仍在此文件夹中运行，请手动关闭后重试。"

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

Function .onInit
  SetShellVarContext current
FunctionEnd

Function un.onInit
  SetShellVarContext current
FunctionEnd

Section "$(SEC_MAIN_NAME)" SecMain
  SetShellVarContext current
  !insertmacro markloreEnsureNotRunning "inst"

  SetOutPath "$INSTDIR"
  File "/oname=Marklore.exe" "${APP_EXE}"
  File "/oname=marklore-mcp.exe" "${APP_MCP_EXE}"
  File "/oname=LICENSE" "${APP_LICENSE}"
  File "/oname=THIRD-PARTY-NOTICES.txt" "${APP_NOTICES}"
  WriteUninstaller "$INSTDIR\${UNINST_EXE}"

  CreateShortcut "$SMPROGRAMS\Marklore Preview.lnk" "$INSTDIR\Marklore.exe" "" "$INSTDIR\Marklore.exe" 0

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
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  !insertmacro markloreEnsureNotRunning "un"
  !insertmacro markloreUnregisterIfOurs

  Delete "$SMPROGRAMS\Marklore Preview.lnk"
  Delete "$INSTDIR\Marklore.exe"
  Delete "$INSTDIR\marklore-mcp.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\${UNINST_EXE}"
  ; Never use /r: keep any user files or portable data\ folder untouched.
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
