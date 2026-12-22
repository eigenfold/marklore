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

!macro markloreProbeLocked FILE
  StrCpy $R0 "0"
  ${If} ${FileExists} "${FILE}"
    System::Call 'kernel32::CreateFileW(w "${FILE}", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p .r0 ?e'
    Pop $1
    ${If} $0 != -1
      ${If} $0 != 0
        System::Call 'kernel32::CloseHandle(p r0)'
      ${EndIf}
    ${ElseIf} $1 == 32
      StrCpy $R0 "1"
    ${EndIf}
  ${EndIf}
!macroend

!macro markloreEnsureNotRunning TAG
  probe_${TAG}:
  !insertmacro markloreProbeLocked "$INSTDIR\Marklore.exe"
  ${If} $R0 != "1"
    !insertmacro markloreProbeLocked "$INSTDIR\marklore-mcp.exe"
  ${EndIf}
  ${If} $R0 != "1"
    Goto done_${TAG}
  ${EndIf}

  ${Unless} ${Silent}
    MessageBox MB_YESNO|MB_ICONEXCLAMATION "$(MSG_RUNNING_CLOSE)" IDYES try_close_${TAG}
    Abort
  ${EndUnless}

  try_close_${TAG}:
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_EXE", w "$INSTDIR\Marklore.exe")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_MCP_EXE", w "$INSTDIR\marklore-mcp.exe")'
  nsExec::ExecToStack "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command $\"$$t=$$env:MARKLORE_INSTALL_EXE;$$u=$$env:MARKLORE_INSTALL_MCP_EXE;$$m='(^|\s)\x22?--mcp\x22?(\s|$$)';$$q={Get-CimInstance Win32_Process -Filter 'Name=''Marklore.exe'' OR Name=''marklore-mcp.exe'''|?{$$_.ExecutablePath -in $$t,$$u}};$$s={param($$p)$$p.ExecutablePath -eq $$u -or $$p.CommandLine -match $$m};if(&$$q|?{!(&$$s $$_)}){try{Start-Process $$t '--quit' -WindowStyle Hidden -Wait}catch{};for($$i=0;$$i -lt 6 -and (&$$q|?{!(&$$s $$_)});$$i++){Start-Sleep -m 250}};foreach($$p in &$$q){$$a=@('/PID',$$p.ProcessId,'/T');if(&$$s $$p){$$a+='/F'};Start-Process taskkill.exe $$a -WindowStyle Hidden -Wait};for($$i=0;$$i -lt 10 -and (&$$q);$$i++){Start-Sleep -m 500}$\""
  Pop $2
  Pop $3
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_EXE", p 0)'
  System::Call 'kernel32::SetEnvironmentVariableW(w "MARKLORE_INSTALL_MCP_EXE", p 0)'

  !insertmacro markloreProbeLocked "$INSTDIR\Marklore.exe"
  ${If} $R0 != "1"
    !insertmacro markloreProbeLocked "$INSTDIR\marklore-mcp.exe"
  ${EndIf}
  ${If} $R0 != "1"
    Goto done_${TAG}
  ${EndIf}

  ${If} ${Silent}
    Abort
  ${EndIf}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(MSG_STILL_RUNNING)" IDRETRY probe_${TAG}
  Abort

  done_${TAG}:
!macroend
