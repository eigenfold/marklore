; HKCU file association, startup cleanup, and running-instance guard for
; Marklore Preview. Modeled on Electron's build/installer.nsh and matching
; crates/marklore-gate/src/desktop.rs and desktop_login.rs.

!macro markloreForgetIfOurs VALUE
  ; True when VALUE starts with '"$INSTDIR\Marklore.exe"' (quoted).
  StrCpy $R8 '"$INSTDIR\Marklore.exe"'
  StrLen $R9 $R8
  StrCpy $R7 "${VALUE}" $R9
!macroend

!macro markloreUnregisterIfOurs
  ReadRegStr $R6 HKCU "Software\Classes\Marklore.Markdown\shell\open\command" ""
  !insertmacro markloreForgetIfOurs $R6
  ${If} $R7 == $R8
    DeleteRegKey HKCU "Software\Classes\Marklore.Markdown"
    DeleteRegKey HKCU "Software\Marklore\Capabilities"
    DeleteRegKey /ifempty HKCU "Software\Marklore"
    DeleteRegValue HKCU "Software\RegisteredApplications" "Marklore"
    DeleteRegValue HKCU "Software\Classes\.md\OpenWithProgids" "Marklore.Markdown"
    DeleteRegValue HKCU "Software\Classes\.markdown\OpenWithProgids" "Marklore.Markdown"
    System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  ${EndIf}

  ReadRegStr $R6 HKCU "Software\Classes\Marklore.Other\shell\open\command" ""
  !insertmacro markloreForgetIfOurs $R6
  ${If} $R7 == $R8
    DeleteRegKey HKCU "Software\Classes\Marklore.Other"
    DeleteRegValue HKCU "Software\Marklore\Capabilities\FileAssociations" ".diff"
    DeleteRegValue HKCU "Software\Marklore\Capabilities\FileAssociations" ".patch"
    DeleteRegValue HKCU "Software\Classes\.diff\OpenWithProgids" "Marklore.Other"
    DeleteRegValue HKCU "Software\Classes\.patch\OpenWithProgids" "Marklore.Other"
    System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  ${EndIf}

  ReadRegStr $R6 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Marklore"
  !insertmacro markloreForgetIfOurs $R6
  ${If} $R7 == $R8
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Marklore"
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Marklore"
  ${EndIf}
!macroend

; Keep the result of all probes in $R0. Only FILE_NOT_FOUND and
; PATH_NOT_FOUND mean there is nothing to replace.
!define UPDATE_DIR "$INSTDIR\marklore-gate-update"

Var AppAttrs
Var McpAttrs
Var LicenseAttrs
Var NoticesAttrs
Var UninstAttrs
Var ShortcutAttrs
Var UpdateAttrs
Var UpdatePath

!macro markloreRestoreAttrs FILE ATTR
  ${If} ${ATTR} != ""
    StrCpy $0 ${ATTR}
    System::Call 'kernel32::SetFileAttributesW(w "${FILE}", i r0) i .r1'
    ${If} $1 == 0
      StrCpy $R0 "denied"
    ${Else}
      StrCpy ${ATTR} ""
    ${EndIf}
  ${EndIf}
!macroend

!macro markloreRestorePrograms
  !insertmacro markloreRestoreAttrs "$INSTDIR\Marklore.exe" $AppAttrs
  !insertmacro markloreRestoreAttrs "$INSTDIR\marklore-mcp.exe" $McpAttrs
  !insertmacro markloreRestoreAttrs "$INSTDIR\LICENSE" $LicenseAttrs
  !insertmacro markloreRestoreAttrs "$INSTDIR\THIRD-PARTY-NOTICES.txt" $NoticesAttrs
  !insertmacro markloreRestoreAttrs "$INSTDIR\${UNINST_EXE}" $UninstAttrs
  !insertmacro markloreRestoreAttrs "$SMPROGRAMS\Marklore Preview.lnk" $ShortcutAttrs
!macroend

!macro markloreProbeLocked FILE ATTR
  StrCpy ${ATTR} ""
  System::Call 'kernel32::GetFileAttributesW(w "${FILE}") i .r0 ?e'
  Pop $1
  ${If} $0 == -1
    ${If} $1 != 2
    ${AndIf} $1 != 3
      StrCpy $R0 "denied"
    ${EndIf}
  ${Else}
    IntOp $1 $0 & 0x410 ; directory or reparse point
    ${If} $1 != 0
      StrCpy $R0 "denied"
    ${Else}
      IntOp $1 $0 & 1
      ${If} $1 != 0
        StrCpy ${ATTR} $0
        IntOp $0 $0 & 0xFFFFFFFE
        System::Call 'kernel32::SetFileAttributesW(w "${FILE}", i r0) i .r1'
        ${If} $1 == 0
          StrCpy ${ATTR} ""
          StrCpy $R0 "denied"
        ${EndIf}
      ${EndIf}
      ; GENERIC_WRITE | DELETE, no sharing, OPEN_EXISTING.
      System::Call 'kernel32::CreateFileW(w "${FILE}", i 0x40010000, i 0, p 0, i 3, i 0x200000, p 0) p .r0 ?e'
      Pop $1
      ${If} $0 != -1
        System::Call 'kernel32::CloseHandle(p r0)'
      ${ElseIf} $1 == 32
      ${OrIf} $1 == 33
      ${OrIf} $1 == 1224
        ${If} $R0 != "denied"
          StrCpy $R0 "busy"
        ${EndIf}
      ${ElseIf} $1 != 2
      ${AndIf} $1 != 3
        StrCpy $R0 "denied"
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro markloreRequireGone FILE FAIL
  System::Call 'kernel32::GetFileAttributesW(w "${FILE}") i .r0 ?e'
  Pop $1
  ${If} $0 != -1
    Goto ${FAIL}
  ${ElseIf} $1 != 2
  ${AndIf} $1 != 3
    Goto ${FAIL}
  ${EndIf}
!macroend

!macro markloreDeleteChecked FILE FAIL
  ClearErrors
  Delete "${FILE}"
  IfErrors ${FAIL}
  !insertmacro markloreRequireGone "${FILE}" ${FAIL}
!macroend

!macro markloreUpdateFile FILE
  StrCpy $UpdatePath "${FILE}"
  !insertmacro markloreProbeLocked "$UpdatePath" $UpdateAttrs
  ${If} $R1 == "delete"
  ${AndIf} $R0 == "ready"
    !insertmacro markloreDeleteChecked "${FILE}" delete_failed
    StrCpy $UpdateAttrs ""
  ${Else}
    !insertmacro markloreRestoreAttrs "$UpdatePath" $UpdateAttrs
  ${EndIf}
!macroend

; Only previous-<pid>[-<n>].exe and previous-mcp-<pid>[-<n>].exe
; belong to the updater. Use the same selection for probing and deleting.
Function un.UpdateFiles
  System::Call 'kernel32::GetFileAttributesW(w "${UPDATE_DIR}") i .r0 ?e'
  Pop $1
  ${If} $0 == -1
    ${If} $1 != 2
    ${AndIf} $1 != 3
      StrCpy $R0 "denied"
    ${EndIf}
    Return
  ${EndIf}
  IntOp $0 $0 & 0x410
  ${If} $0 != 16 ; a directory without the reparse attribute
    StrCpy $R0 "denied"
    Return
  ${EndIf}
  ; Check list permission separately. FindFirst also fails on no matches.
  System::Call 'kernel32::CreateFileW(w "${UPDATE_DIR}", i 1, i 7, p 0, i 3, i 0x2200000, p 0) p .r0'
  ${If} $0 == -1
    StrCpy $R0 "denied"
    Return
  ${EndIf}
  System::Call 'kernel32::CloseHandle(p r0)'
  FindFirst $3 $4 "${UPDATE_DIR}\previous-*.exe"
  ${While} $4 != ""
    StrCpy $5 $4 "" 9
    StrCpy $6 $5 4
    ${If} $6 == "mcp-"
      StrCpy $5 $5 "" 4
    ${EndIf}
    StrCpy $5 $5 -4
    StrCpy $6 0 ; number of dashes
    StrCpy $7 0 ; digits in current part
    ${While} $5 != ""
      StrCpy $8 $5 1
      ${If} $8 == "-"
      ${AndIf} $6 == 0
      ${AndIf} $7 != 0
        StrCpy $6 1
        StrCpy $7 0
      ${Else}
        IntFmt $9 "%u" $8
        ${If} $9 != $8
          StrCpy $7 0
          ${ExitWhile}
        ${EndIf}
        StrCpy $7 1
      ${EndIf}
      StrCpy $5 $5 "" 1
    ${EndWhile}
    ${If} $7 != 0
      !insertmacro markloreUpdateFile "${UPDATE_DIR}\$4"
    ${EndIf}
    FindNext $3 $4
  ${EndWhile}
  FindClose $3
  StrCpy $3 ""
  !insertmacro markloreUpdateFile "${UPDATE_DIR}\new.exe"
  !insertmacro markloreUpdateFile "${UPDATE_DIR}\new-mcp.exe"
  !insertmacro markloreUpdateFile "${UPDATE_DIR}\update.lock"
  !insertmacro markloreUpdateFile "${UPDATE_DIR}\pending.next"
  !insertmacro markloreUpdateFile "${UPDATE_DIR}\pending"
  Return

  delete_failed:
  !insertmacro markloreRestoreAttrs "$UpdatePath" $UpdateAttrs
  ${If} $3 != ""
    FindClose $3
  ${EndIf}
  StrCpy $R0 "denied"
FunctionEnd

!macro markloreProbePrograms TAG
  StrCpy $R0 "ready"
  !insertmacro markloreProbeLocked "$INSTDIR\Marklore.exe" $AppAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\marklore-mcp.exe" $McpAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\LICENSE" $LicenseAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\THIRD-PARTY-NOTICES.txt" $NoticesAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\${UNINST_EXE}" $UninstAttrs
  !if "${TAG}" == "un"
    !insertmacro markloreProbeLocked "$SMPROGRAMS\Marklore Preview.lnk" $ShortcutAttrs
    StrCpy $R1 "probe"
    Call un.UpdateFiles
  !endif
  StrCmp $R0 "ready" done_${TAG}
  ; A prompt, retry or cancellation must see the original attributes.
  !insertmacro markloreRestorePrograms
  StrCmp $R0 "denied" denied_${TAG}
!macroend

!macro markloreEnsureNotRunning TAG
  probe_${TAG}:
  !insertmacro markloreProbePrograms "${TAG}"

  ${Unless} ${Silent}
    MessageBox MB_YESNO|MB_ICONEXCLAMATION "$(MSG_RUNNING_CLOSE)" IDYES try_close_${TAG}
    Abort
  ${EndUnless}

  try_close_${TAG}:
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_EXE", w "$INSTDIR\Marklore.exe")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_MCP_EXE", w "$INSTDIR\marklore-mcp.exe")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_UPDATE_DIR", w "${UPDATE_DIR}")'
  nsExec::ExecToStack "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command $\"$$t=$$env:MARKLORE_INSTALL_EXE;$$u=$$env:MARKLORE_INSTALL_MCP_EXE;$$b='^'+[regex]::Escape($$env:MARKLORE_UPDATE_DIR+'\')+'previous-(mcp-)?\d+(-\d+)?\.exe$$';$$q={Get-CimInstance Win32_Process|?{$$_.ExecutablePath -in $$t,$$u -or $$_.ExecutablePath -match $$b}};$$s={param($$p)$$p.ExecutablePath -eq $$u -or $$p.ExecutablePath -match '\\previous-mcp-[\d-]+\.exe$$' -or $$p.CommandLine -match '(^|\s)\x22?--mcp\x22?(\s|$$)'};if(&$$q|?{!(&$$s $$_)}){try{Start-Process $$t '--quit' -WindowStyle Hidden -Wait}catch{};for($$i=0;$$i -lt 6 -and (&$$q|?{!(&$$s $$_)});$$i++){Start-Sleep -m 250}};foreach($$p in &$$q){$$a=@('/PID',$$p.ProcessId,'/T');if(&$$s $$p){$$a+='/F'};Start-Process taskkill.exe $$a -WindowStyle Hidden -Wait};for($$i=0;$$i -lt 10 -and (&$$q);$$i++){Start-Sleep -m 500}$\""
  Pop $2
  Pop $3
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_EXE", p 0)'
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_MCP_EXE", p 0)'

  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_UPDATE_DIR", p 0)'
  !insertmacro markloreProbePrograms "${TAG}"
  ${If} ${Silent}
    SetErrorLevel 2
    Abort
  ${EndIf}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(MSG_STILL_RUNNING)" IDRETRY probe_${TAG}
  Abort

  denied_${TAG}:
  !insertmacro markloreRestorePrograms
  SetErrorLevel 2
  MessageBox MB_OK|MB_ICONSTOP "$(MSG_CANNOT_CHANGE)" /SD IDOK
  Abort

  done_${TAG}:
!macroend
