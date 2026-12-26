; HKCU file association, startup cleanup, and running-instance guard for
; Marklore. Modeled on Electron's build/installer.nsh and matching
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
; Must match OWNED in crates/marklore-core/src/selfupdate.rs.
!define UPDATE_LIST "marklore-update-files.txt"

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
  !insertmacro markloreRestoreAttrs "$SMPROGRAMS\Marklore.lnk" $ShortcutAttrs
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

; Probe the file named $4 in the update folder, and delete it when $R1 is
; "delete" and nothing was in the way so far.
Function un.UpdateFile
  ${If} $4 == ""
    Return
  ${EndIf}
  StrCpy $UpdatePath "${UPDATE_DIR}\$4"
  !insertmacro markloreProbeLocked "$UpdatePath" $UpdateAttrs
  ${If} $R1 == "delete"
  ${AndIf} $R0 == "ready"
    !insertmacro markloreDeleteChecked "$UpdatePath" delete_failed
    StrCpy $UpdateAttrs ""
    Return
    delete_failed:
    StrCpy $R0 "denied"
  ${EndIf}
  !insertmacro markloreRestoreAttrs "$UpdatePath" $UpdateAttrs
FunctionEnd

; Turn the line in $4 into the name on it, or into nothing when an update
; gives no such name: previous-<pid>[-<n>].exe, previous-mcp-<pid>[-<n>].exe
; and the three staged files.
Function un.UpdateName
  StrCpy $5 $4 "" -1
  ${If} $5 == "$\n"
    StrCpy $4 $4 -1
  ${EndIf}
  ${If} $4 == "new.exe"
  ${OrIf} $4 == "new-mcp.exe"
  ${OrIf} $4 == "pending.next"
    Return
  ${EndIf}
  StrCpy $7 0 ; digits in current part
  StrCpy $5 $4 9
  StrCpy $6 $4 "" -4
  ${If} $5 == "previous-"
  ${AndIf} $6 == ".exe"
    StrCpy $5 $4 -4 9
    StrCpy $6 $5 4
    ${If} $6 == "mcp-"
      StrCpy $5 $5 "" 4
    ${EndIf}
    StrCpy $6 0 ; number of dashes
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
  ${EndIf}
  ${If} $7 == 0
    StrCpy $4 ""
  ${EndIf}
FunctionEnd

; Open a file of the update folder in $3, or leave that empty. The probe
; notices one that is in use.
!macro markloreOpenUpdate NAME
  StrCpy $UpdatePath "${UPDATE_DIR}\${NAME}"
  !insertmacro markloreProbeLocked "$UpdatePath" $UpdateAttrs
  !insertmacro markloreRestoreAttrs "$UpdatePath" $UpdateAttrs
  ClearErrors
  FileOpen $3 "$UpdatePath" r
  ${If} ${Errors}
    StrCpy $3 ""
  ${EndIf}
!macroend

; Only what an update made, known by its list and its record. Other files in
; the folder stay. Use the same selection for probing and deleting.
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
  ; An update lists its files before it makes them.
  StrCpy $R4 ""
  !insertmacro markloreOpenUpdate "${UPDATE_LIST}"
  ${If} $3 != ""
    StrCpy $R4 "ours"
    ${Do}
      ClearErrors
      FileRead $3 $4
      StrCpy $5 $4 "" -1
      ${If} $5 != "$\n" ; the end, or a line cut short before its file was made
        ${ExitDo}
      ${EndIf}
      Call un.UpdateName
      ${If} $4 == ""
        StrCpy $R4 ""
        ${ExitDo}
      ${EndIf}
      Call un.UpdateFile
    ${Loop}
    FileClose $3
  ${EndIf}
  ; Versions without the list name the backups on lines 4 and 5 of the record,
  ; and cleared the staged names before they wrote it.
  StrCpy $R5 ""
  !insertmacro markloreOpenUpdate "pending"
  ${If} $3 != ""
    FileRead $3 $4
    FileRead $3 $4
    StrLen $5 $4
    ${If} $5 == 65 ; a SHA-256 sum and its line end
      StrCpy $R5 "ours"
      FileRead $3 $4
      FileRead $3 $4
      FileRead $3 $R6
      Call un.UpdateName
      Call un.UpdateFile
      StrCpy $4 $R6
      Call un.UpdateName
      Call un.UpdateFile
      StrCpy $4 "new.exe"
      Call un.UpdateFile
      StrCpy $4 "new-mcp.exe"
      Call un.UpdateFile
      StrCpy $4 "pending.next"
      Call un.UpdateFile
    ${EndIf}
    FileClose $3
  ${EndIf}
  ; Last, for another try: what names the files.
  ${If} $R4 != ""
    StrCpy $4 "${UPDATE_LIST}"
    Call un.UpdateFile
  ${EndIf}
  ${If} $R5 != ""
    StrCpy $4 "pending"
    Call un.UpdateFile
  ${EndIf}
  ; The lock of an update is empty.
  !insertmacro markloreOpenUpdate "update.lock"
  ${If} $3 != ""
    FileSeek $3 0 END $5
    FileClose $3
    ${If} $5 == 0
      StrCpy $4 "update.lock"
      Call un.UpdateFile
    ${EndIf}
  ${EndIf}
FunctionEnd

!macro markloreProbePrograms TAG
  StrCpy $R0 "ready"
  !insertmacro markloreProbeLocked "$INSTDIR\Marklore.exe" $AppAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\marklore-mcp.exe" $McpAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\LICENSE" $LicenseAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\THIRD-PARTY-NOTICES.txt" $NoticesAttrs
  !insertmacro markloreProbeLocked "$INSTDIR\${UNINST_EXE}" $UninstAttrs
  !if "${TAG}" == "un"
    !insertmacro markloreProbeLocked "$SMPROGRAMS\Marklore.lnk" $ShortcutAttrs
    StrCpy $R1 "probe"
    Call un.UpdateFiles
  !endif
  StrCmp $R0 "ready" done_${TAG}
  ; A prompt, retry or cancellation must see the original attributes.
  !insertmacro markloreRestorePrograms
  StrCmp $R0 "denied" denied_${TAG}
!macroend

; Electron takes --quit for a start: that one only gets asked to close.
!macro markloreEnsureNotRunning TAG
  probe_${TAG}:
  !insertmacro markloreProbePrograms "${TAG}"

  !if "${TAG}" == "old"
    ; An older version in use gets $R4 half seconds to close by itself.
    ${If} ${Silent}
      ${If} $R4 > 0
        IntOp $R4 $R4 - 1
        Sleep 500
        Goto probe_${TAG}
      ${EndIf}
      SetErrorLevel 2
      Abort
    ${EndIf}
  !endif

  ${Unless} ${Silent}
    MessageBox MB_YESNO|MB_ICONEXCLAMATION "$(MSG_RUNNING_CLOSE)" IDYES try_close_${TAG}
    Abort
  ${EndUnless}

  try_close_${TAG}:
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_EXE", w "$INSTDIR\Marklore.exe")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_MCP_EXE", w "$INSTDIR\marklore-mcp.exe")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_UPDATE_DIR", w "${UPDATE_DIR}")'
  nsExec::ExecToStack "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command $\"$$t=$$env:MARKLORE_INSTALL_EXE;$$u=$$env:MARKLORE_INSTALL_MCP_EXE;$$b='^'+[regex]::Escape($$env:MARKLORE_UPDATE_DIR+'\')+'previous-(mcp-)?\d+(-\d+)?\.exe$$';$$q={Get-CimInstance Win32_Process|?{$$_.ExecutablePath -in $$t,$$u -or $$_.ExecutablePath -match $$b}};$$s={param($$p)$$p.ExecutablePath -eq $$u -or $$p.ExecutablePath -match '\\previous-mcp-[\d-]+\.exe$$' -or $$p.CommandLine -match '(^|\s)\x22?--mcp\x22?(\s|$$)|mcp\.mjs'};if(![IO.File]::Exists($$t+'\..\resources\app.asar') -and (&$$q|?{!(&$$s $$_)})){try{Start-Process $$t '--quit' -WindowStyle Hidden -Wait}catch{};for($$i=0;$$i -lt 6 -and (&$$q|?{!(&$$s $$_)});$$i++){Start-Sleep -m 250}};foreach($$p in &$$q){$$a=@('/PID',$$p.ProcessId,'/T');if(&$$s $$p){$$a+='/F'};Start-Process taskkill.exe $$a -WindowStyle Hidden -Wait};for($$i=0;$$i -lt 10 -and (&$$q);$$i++){Start-Sleep -m 500}$\""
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
