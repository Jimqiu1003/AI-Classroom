!macro ClassroomRequireClosed path
  !define ClassroomGuardId ${__LINE__}
  IfFileExists "${path}" 0 guard_done_${ClassroomGuardId}
  !insertmacro RestartManager_StartSession $R7
  StrCmp $R7 "" guard_check_failed_${ClassroomGuardId}
  !insertmacro RestartManager_RegisterFile $R7 "${path}"
  ${If} $0 != 0
    !insertmacro RestartManager_EndSession $R7
    Goto guard_check_failed_${ClassroomGuardId}
  ${EndIf}
  System::Call 'RSTRTMGR::RmGetList(p R7, *i .r1, *i .r2, p 0, *i .r3) i .r4'
  !insertmacro RestartManager_EndSession $R7
  StrCmp $4 "0" guard_done_${ClassroomGuardId}
  StrCmp $4 "234" 0 guard_check_failed_${ClassroomGuardId}
  MessageBox MB_ICONEXCLAMATION|MB_OK "Finish classroom processing and close AI Classroom Companion before continuing." /SD IDOK
  SetErrorLevel 23
  Abort
  guard_check_failed_${ClassroomGuardId}:
  MessageBox MB_ICONSTOP|MB_OK "Setup could not verify that the current program is closed." /SD IDOK
  SetErrorLevel 24
  Abort
  guard_done_${ClassroomGuardId}:
  !undef ClassroomGuardId
!macroend

!macro ClassroomDetectInstall
  ReadRegStr $R8 SHCTX "${UNINSTKEY}" "InstallLocation"
  ${If} $R8 == ""
    ReadRegStr $R8 SHCTX "${MANUPRODUCTKEY}" ""
    ${IfNot} ${FileExists} "$R8\${MAINBINARYNAME}.exe"
      StrCpy $R8 ""
    ${EndIf}
  ${EndIf}
  ${If} $R8 != ""
    ; Tauri's uninstall record surrounds InstallLocation with quotes.
    StrCpy $R9 $R8 1
    ${If} $R9 == '$\"'
      StrCpy $R8 $R8 -1 1
    ${EndIf}
    ${IfNot} ${FileExists} "$R8\${MAINBINARYNAME}.exe"
      MessageBox MB_ICONSTOP|MB_OK "Setup found a previous installation record, but its program could not be located. Repair the existing installation before updating." /SD IDOK
      SetErrorLevel 25
      Abort
    ${EndIf}
    StrCpy $INSTDIR $R8
    !insertmacro ClassroomRequireClosed "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $UpdateMode 1
    StrCpy $PassiveMode 1
  ${EndIf}
!macroend
