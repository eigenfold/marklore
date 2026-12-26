; Older versions that this setup replaces: the Electron program (0.6 and before)
; and the installation that was named Marklore Preview. Their programs, entries
; and shortcuts go. Everything else in their folders stays.
;
; They go after the new program is in place, so a setup that stops at any point
; leaves a program that starts, and the next run finds what is left to do.

!define PREVIEW_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\MarklorePreview"
; electron-builder names its two keys by the UUID v5 of the app id
; io.marklore.desktop. The first is the uninstall entry. The second holds the
; folder that its uninstaller deletes with everything in it.
!define ELECTRON_GUID "141e9914-4e3c-5a33-98bc-ed8108bef26b"
!define ELECTRON_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${ELECTRON_GUID}"
!define ELECTRON_APP_KEY "Software\${ELECTRON_GUID}"
; Its uninstaller waits as .tmp in its own folder, and gets only a folder of
; this name to delete. The .tmp has the name that markloreSaveFile gives it.
!define ELECTRON_OLD "$ElectronDir\marklore-setup-old-electron"

Var ElectronDir   ; an Electron version that can be removed, or empty
Var ElectronSaved ; the .tmp when this setup made it in its own folder
Var PreviewDir    ; a preview in another folder than this one, or empty
Var OldLeft       ; where an older version stays, or empty

; Turn the folder $0 into the name that Windows gives it, or into nothing when
; it is not there. Two spellings of one folder must not pass for two folders.
!macro markloreRealDir UN
Function ${UN}RealDir
  StrCpy $1 $0
  StrCpy $0 ""
  System::Call 'kernel32::CreateFileW(w r1, i 0, i 7, p 0, i 3, i 0x02000000, p 0) p .r2'
  ${If} $2 != -1
    System::Call 'kernel32::GetFinalPathNameByHandleW(p r2, w .r0, i ${NSIS_MAX_STRLEN}, i 0) i .r1'
    System::Call 'kernel32::CloseHandle(p r2)'
  ${EndIf}
FunctionEnd
!macroend
!insertmacro markloreRealDir ""
!insertmacro markloreRealDir "un."

; Both old versions name their uninstaller alike, but Electron's deletes its
; whole folder. $1 is 6 or less for that of Electron in the folder $4, 7 for
; that of a preview, and empty when there is none.
Function OldUninstaller
  ClearErrors
  GetDLLVersion "$4\${UNINST_EXE}" $1 $2
  ${If} ${Errors}
    StrCpy $1 ""
  ${EndIf}
FunctionEnd

Function FindOld
  StrCpy $ElectronDir ""
  StrCpy $ElectronSaved ""
  StrCpy $OldLeft ""
  StrCpy $0 $INSTDIR
  Call RealDir
  StrCpy $3 $0
  ReadRegStr $PreviewDir HKCU "${PREVIEW_KEY}" "InstallLocation"
  StrCpy $0 $PreviewDir
  Call RealDir
  ${If} $0 == $3
  ${OrIf} $0 == ""
    StrCpy $PreviewDir "" ; the files here are replaced, or there are none
  ${EndIf}

  ReadRegStr $4 HKCU "${ELECTRON_KEY}" "UninstallString"
  ${If} $4 == ""
    Return
  ${EndIf}
  ; "<folder>\Uninstall Marklore.exe" /currentuser
  StrCpy $0 '\${UNINST_EXE}" /currentuser'
  StrLen $1 $0
  StrCpy $2 $4 "" -$1
  ${If} $2 != $0
    StrCpy $OldLeft $4
    Return
  ${EndIf}
  StrCpy $4 $4 -$1 1
  StrCpy $0 $4
  Call RealDir
  ${If} $0 != ""
  ${AndIf} $0 == $3
    StrCpy $4 $INSTDIR
  ${EndIf}
  Call OldUninstaller
  ${If} ${FileExists} "$4\marklore-setup-old-electron.tmp"
    StrCpy $ElectronDir $4 ; a setup that was stopped had begun with it
  ${ElseIf} ${FileExists} "$4\resources\app.asar"
  ${AndIf} $1 != ""
  ${AndIf} $1 < 7
    StrCpy $ElectronDir $4
  ${ElseIf} ${FileExists} "$4\resources\app.asar"
  ${OrIf} ${FileExists} "$4\resources.pak"
    ; Its uninstaller is gone, or a preview was installed over it.
    StrCpy $OldLeft $4
  ${EndIf}
FunctionEnd

; What tells a copy to keep its data beside its program: DATA_MARKER and
; OWN_DATA in crates/marklore-core/src/data_dir.rs. The fonts go with it.
!macro markloreOwnData ACTION
  !insertmacro ${ACTION} "marklore.data"
  !insertmacro ${ACTION} "marklore-gate.session"
  !insertmacro ${ACTION} "marklore-gate.settings"
  !insertmacro ${ACTION} "marklore-gate.recent"
  !insertmacro ${ACTION} "marklore-gate.image-dirs"
  !insertmacro ${ACTION} "marklore-gate.ai"
  !insertmacro ${ACTION} "marklore-gate.start-folds"
  !insertmacro ${ACTION} "marklore-gate.last-move"
  !insertmacro ${ACTION} "marklore-gate-backups"
!macroend

!macro markloreSeeData NAME
  ${If} ${FileExists} "$PreviewDir\${NAME}"
    ${If} ${FileExists} "$INSTDIR\${NAME}"
      StrCpy $R1 "both"
    ${ElseIf} $R1 == ""
      StrCpy $R1 "move"
    ${EndIf}
  ${EndIf}
!macroend

; Never over a file that is there, and never as a copy to another drive.
!macro markloreMoveData NAME
  ${If} ${FileExists} "$PreviewDir\${NAME}"
    System::Call 'kernel32::MoveFileExW(w "$PreviewDir\${NAME}", w "$INSTDIR\${NAME}", i 0) i .r0'
    ${If} $0 == 0
      StrCpy $R1 "failed"
    ${EndIf}
  ${EndIf}
!macroend

; $R1 is "move" when the preview keeps data beside its program and no name of
; it is taken in the new folder. Else both folders keep what they have.
Function OldData
  StrCpy $R1 ""
  ${If} $PreviewDir != ""
    !insertmacro markloreOwnData markloreSeeData
  ${EndIf}
FunctionEnd

; The probes and messages speak of $INSTDIR: let that be the old folder $4.
Function EnsureOldClosed
  Push $INSTDIR
  StrCpy $INSTDIR $4
  StrCpy $R4 60
  !insertmacro markloreEnsureNotRunning "old"
  !insertmacro markloreRestorePrograms
  Pop $INSTDIR
FunctionEnd

; All that can stop the removal, before anything changes.
Function CheckOld
  Call FindOld
  Call OldData
  ${If} $R1 == "move"
    System::Call 'kernel32::GetVolumePathNameW(w "$PreviewDir", w .r0, i ${NSIS_MAX_STRLEN}) i .r2'
    System::Call 'kernel32::GetVolumePathNameW(w "$INSTDIR", w .r1, i ${NSIS_MAX_STRLEN}) i .r2'
    ${If} $0 != $1
      SetErrorLevel 2
      MessageBox MB_OK|MB_ICONSTOP "$(MSG_OTHER_DRIVE)" /SD IDOK
      Abort
    ${EndIf}
  ${EndIf}
  ${If} $ElectronDir != ""
    StrCpy $4 $ElectronDir
    Call EnsureOldClosed
  ${EndIf}
  ${If} $PreviewDir != ""
    StrCpy $4 $PreviewDir
    Call EnsureOldClosed
  ${EndIf}
FunctionEnd

!macro markloreRetarget KEY VALUE
  ReadRegStr $R6 HKCU "${KEY}" "${VALUE}"
  StrCpy $R7 $R6 $R9
  ${If} $R7 == $R8
    StrCpy $R6 $R6 "" $R9
    WriteRegStr HKCU "${KEY}" "${VALUE}" '"$INSTDIR\Marklore.exe"$R6'
  ${EndIf}
!macroend

; File types and the start at sign-in that name the program in the folder $4
; name the new one. What is off stays off.
Function RetargetOld
  StrCpy $R8 '"$4\Marklore.exe"'
  StrLen $R9 $R8
  !insertmacro markloreRetarget "Software\Classes\Marklore.Markdown\shell\open\command" ""
  !insertmacro markloreRetarget "Software\Classes\Marklore.Markdown\DefaultIcon" ""
  !insertmacro markloreRetarget "Software\Classes\Marklore.Other\shell\open\command" ""
  !insertmacro markloreRetarget "Software\Classes\Marklore.Other\DefaultIcon" ""
  !insertmacro markloreRetarget "Software\Microsoft\Windows\CurrentVersion\Run" "Marklore"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
FunctionEnd

; Move the file $1 of the old version into the folder that its uninstaller
; deletes. A scanner may hold it for a moment. $3 is empty when one stayed.
Function SetAside
  ${IfNot} ${FileExists} "$ElectronDir\$1"
    Return
  ${EndIf}
  StrCpy $2 20
  ${Do}
    System::Call 'kernel32::MoveFileExW(w "$ElectronDir\$1", w "${ELECTRON_OLD}\$1", i 1) i .r0'
    ${If} $0 != 0
      Return
    ${EndIf}
    Sleep 250
    IntOp $2 $2 - 1
  ${LoopUntil} $2 == 0
  StrCpy $3 ""
FunctionEnd

!macro markloreSetAside NAME
  StrCpy $1 "${NAME}"
  Call SetAside
!macroend

Function RemoveElectron
  ${If} $ElectronDir == ""
    ${If} $OldLeft == ""
      ; None, or an entry whose program is gone.
      DeleteRegKey HKCU "${ELECTRON_KEY}"
      DeleteRegKey HKCU "${ELECTRON_APP_KEY}"
    ${EndIf}
    Return
  ${EndIf}
  StrCpy $4 $ElectronDir
  Call RetargetOld
  StrCpy $OldLeft $ElectronDir ; until all is done
  StrCpy $3 "all"
  ${If} $ElectronDir != $INSTDIR
    ; Fails when a stopped setup did this already.
    System::Call 'kernel32::MoveFileExW(w "$ElectronDir\${UNINST_EXE}", w "${ELECTRON_OLD}.tmp", i 0)'
  ${EndIf}
  ${IfNot} ${FileExists} "${ELECTRON_OLD}.tmp"
    Return
  ${EndIf}
  ; Only the names that its setup wrote (build in package.json of 0.6.8, and
  ; the files of Electron itself).
  CreateDirectory "${ELECTRON_OLD}\locales"
  CreateDirectory "${ELECTRON_OLD}\resources\app.asar.unpacked\native\index"
  ${If} $ElectronDir != $INSTDIR ; there these are the new ones
    !insertmacro markloreSetAside "Marklore.exe"
    !insertmacro markloreSetAside "LICENSE"
    !insertmacro markloreSetAside "THIRD-PARTY-NOTICES.txt"
    ; What a setup into that folder had put there before it was stopped.
    !insertmacro markloreSetAside "marklore-mcp.exe"
    !insertmacro markloreSetAside "${UNINST_EXE}"
  ${EndIf}
  !insertmacro markloreSetAside "README.md"
  !insertmacro markloreSetAside "README.zh-CN.md"
  !insertmacro markloreSetAside "LICENSE.electron.txt"
  !insertmacro markloreSetAside "LICENSES.chromium.html"
  !insertmacro markloreSetAside "uninstallerIcon.ico"
  !insertmacro markloreSetAside "chrome_100_percent.pak"
  !insertmacro markloreSetAside "chrome_200_percent.pak"
  !insertmacro markloreSetAside "resources.pak"
  !insertmacro markloreSetAside "icudtl.dat"
  !insertmacro markloreSetAside "snapshot_blob.bin"
  !insertmacro markloreSetAside "v8_context_snapshot.bin"
  !insertmacro markloreSetAside "d3dcompiler_47.dll"
  !insertmacro markloreSetAside "dxcompiler.dll"
  !insertmacro markloreSetAside "dxil.dll"
  !insertmacro markloreSetAside "ffmpeg.dll"
  !insertmacro markloreSetAside "libEGL.dll"
  !insertmacro markloreSetAside "libGLESv2.dll"
  !insertmacro markloreSetAside "vk_swiftshader.dll"
  !insertmacro markloreSetAside "vk_swiftshader_icd.json"
  !insertmacro markloreSetAside "vulkan-1.dll"
  !insertmacro markloreSetAside "locales\en-US.pak"
  !insertmacro markloreSetAside "locales\zh-CN.pak"
  !insertmacro markloreSetAside "resources\elevate.exe"
  !insertmacro markloreSetAside "resources\app-update.yml"
  !insertmacro markloreSetAside "resources\app.asar.unpacked\native\index\marklore-index.win32-x64.node"
  !insertmacro markloreSetAside "resources\app.asar"
  ${If} $3 == ""
    Return
  ${EndIf}

  ; The uninstaller takes its folder from this value, whatever _?= says, and
  ; deletes all of it. Without the right folder there it must not run.
  WriteRegStr HKCU "${ELECTRON_APP_KEY}" "InstallLocation" "${ELECTRON_OLD}"
  ReadRegStr $0 HKCU "${ELECTRON_APP_KEY}" "InstallLocation"
  ${If} $0 != "${ELECTRON_OLD}"
    Return
  ${EndIf}
  ; As electron-builder's own setup calls it; with _?= the call waits.
  System::Call 'kernel32::CopyFileW(w "${ELECTRON_OLD}.tmp", w "$PLUGINSDIR\old-electron.exe", i 0)'
  StrCpy $0 ""
  ExecWait '"$PLUGINSDIR\old-electron.exe" /S /KEEP_APP_DATA /currentuser --updated _?=${ELECTRON_OLD}' $0
  ReadRegStr $1 HKCU "${ELECTRON_KEY}" "UninstallString"
  ${If} $0 != 0
  ${OrIf} $1 != ""
  ${OrIf} ${FileExists} "${ELECTRON_OLD}\*.*"
    Return
  ${EndIf}
  Delete "${ELECTRON_OLD}.tmp"
  RMDir "$ElectronDir\resources\app.asar.unpacked\native\index"
  RMDir "$ElectronDir\resources\app.asar.unpacked\native"
  RMDir "$ElectronDir\resources\app.asar.unpacked"
  RMDir "$ElectronDir\resources"
  RMDir "$ElectronDir\locales"
  RMDir "$ElectronDir"
  StrCpy $OldLeft ""
FunctionEnd

Function RemovePreview
  ${If} $PreviewDir != ""
    StrCpy $4 $PreviewDir
    Call RetargetOld
    Call OldData
    ${If} $R1 == "move"
      !insertmacro markloreOwnData markloreMoveData
      ${IfNot} ${FileExists} "$INSTDIR\fonts"
        !insertmacro markloreMoveData "fonts"
      ${EndIf}
    ${EndIf}
    ${If} $R1 == "failed"
      StrCpy $OldLeft $PreviewDir
      Return
    ${EndIf}
    Call OldUninstaller
    ${If} $1 >= 7
      ; It deletes only the files that its setup wrote.
      System::Call 'kernel32::CopyFileW(w "$PreviewDir\${UNINST_EXE}", w "$PLUGINSDIR\old-preview.exe", i 0)'
      StrCpy $0 ""
      ExecWait '"$PLUGINSDIR\old-preview.exe" /S _?=$PreviewDir' $0
      ${If} $0 != 0
        StrCpy $OldLeft $PreviewDir
        Return
      ${EndIf}
      ; The first previews did not know this one, which an update brings.
      Delete "$PreviewDir\marklore-mcp.exe"
      RMDir "$PreviewDir"
    ${ElseIf} ${FileExists} "$PreviewDir\${UNINST_EXE}"
      StrCpy $OldLeft $PreviewDir
      Return
    ${EndIf}
  ${EndIf}
  Delete "$SMPROGRAMS\Marklore Preview.lnk"
  DeleteRegKey HKCU "${PREVIEW_KEY}"
FunctionEnd
