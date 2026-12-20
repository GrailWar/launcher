!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr SHCTX "${UNINSTKEY}" "QuietUninstallString" '$\"$INSTDIR\uninstall.exe$\" /S'
  CreateDirectory "$SMPROGRAMS\GrailWar"
  ${If} $LANGUAGE == 1049
    CreateShortcut "$SMPROGRAMS\GrailWar\Удалить ${PRODUCTNAME}.lnk" "$INSTDIR\uninstall.exe"
  ${Else}
    CreateShortcut "$SMPROGRAMS\GrailWar\Uninstall ${PRODUCTNAME}.lnk" "$INSTDIR\uninstall.exe"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; The Tauri updater sets /UPDATE. Do not detach game content, sign out,
  ; remove credentials or reset user choices during an update.
  ${If} $UpdateMode <> 1
    Push $0
    Push $1
    StrCpy $0 12
    StrCpy $1 "keep"
    ${If} $DeleteAppDataCheckboxState = 1
      StrCpy $1 "purge"
    ${EndIf}
    System::Call 'kernel32::SetEnvironmentVariableW(w "GW_NSIS_REMOVE", w r1) i.r0'
    ${If} $0 = 1
      ClearErrors
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --grailwar-uninstall' $0
      ${If} ${Errors}
        StrCpy $0 12
      ${EndIf}
    ${Else}
      StrCpy $0 12
    ${EndIf}
    System::Call 'kernel32::SetEnvironmentVariableW(w "GW_NSIS_REMOVE", p 0) i.r1'
    ${If} $0 <> 0
      ${If} $0 = 10
      ${OrIf} $0 = 11
        ${If} $LANGUAGE == 1049
          MessageBox MB_OK|MB_ICONEXCLAMATION "Закройте ${PRODUCTNAME} и Garry's Mod, затем повторите удаление." /SD IDOK
        ${Else}
          MessageBox MB_OK|MB_ICONEXCLAMATION "Close ${PRODUCTNAME} and Garry's Mod, then run the uninstaller again." /SD IDOK
        ${EndIf}
      ${Else}
        ${If} $LANGUAGE == 1049
          MessageBox MB_OK|MB_ICONSTOP "Не удалось безопасно удалить файлы ${PRODUCTNAME}. Проверьте права на папку, восстановите приложение и повторите удаление." /SD IDOK
        ${Else}
          MessageBox MB_OK|MB_ICONSTOP "Could not safely remove ${PRODUCTNAME} files. Check folder permissions, repair the installation, then retry." /SD IDOK
        ${EndIf}
      ${EndIf}
      SetErrorLevel $0
      Pop $1
      Pop $0
      Abort
    ${EndIf}
    Pop $1
    Pop $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Delete "$SMPROGRAMS\GrailWar\Удалить ${PRODUCTNAME}.lnk"
    Delete "$SMPROGRAMS\GrailWar\Uninstall ${PRODUCTNAME}.lnk"
    RMDir "$SMPROGRAMS\GrailWar"
  ${EndIf}
!macroend