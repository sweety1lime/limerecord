; The installer, made by scripts/installer.ps1. It works without administrator rights and puts
; everything into the user's own folders. A newer version is installed over an older one.

Unicode true
ManifestDPIAware true
RequestExecutionLevel user

!include MUI2.nsh
!include LogicLib.nsh
!include WinVer.nsh
!include x64.nsh
!include FileFunc.nsh

!define APP "LimeRecord"
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP}"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"

Name "${APP}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${APP}"
InstallDirRegKey HKCU "${KEY}" "InstallLocation"
BrandingText "${APP} ${VERSION}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "FileDescription" "Установка ${APP}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "GPL-3.0-or-later"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_WELCOMEFINISHPAGE_BITMAP "side.bmp"
!define MUI_WELCOMEPAGE_TITLE "Установка LimeRecord"
!define MUI_FINISHPAGE_TITLE "LimeRecord установлен"
!define MUI_WELCOMEPAGE_TEXT "LimeRecord записывает игры и сохраняет последние минуты по горячей клавише.$\r$\n$\r$\nПрава администратора не нужны."
!define MUI_FINISHPAGE_TEXT "Значок программы появится рядом с часами.$\r$\n$\r$\nCtrl+Shift+F10 сохраняет откат, Ctrl+Shift+F9 начинает и останавливает запись. Клавиши меняются в настройках."
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "Запустить LimeRecord и держать откат наготове"
!define MUI_FINISHPAGE_RUN_FUNCTION Start

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Russian"

; Whether the recorder ran before. A silent update starts it again.
Var WasRunning

; Sets $0 to 1 if this file of the program is there and in use.
!macro InUse un
Function ${un}InUse
  Exch $1
  StrCpy $0 0
  ${If} ${FileExists} "$INSTDIR\$1"
    ClearErrors
    FileOpen $2 "$INSTDIR\$1" a
    ${If} ${Errors}
      StrCpy $0 1
    ${Else}
      FileClose $2
    ${EndIf}
  ${EndIf}
  Pop $1
FunctionEnd
!macroend
!insertmacro InUse ""
!insertmacro InUse "un."

; Closes both programs. The recorder finishes its files first.
!macro Close un
Function ${un}Close
  StrCpy $WasRunning 0
  FindWindow $3 "LimeRecord"
  FindWindow $4 "Tauri Window" "LimeRecord"
  ${If} $3 != 0
    StrCpy $WasRunning 1
  ${EndIf}
  ${If} $3 != 0
  ${OrIf} $4 != 0
    MessageBox MB_OKCANCEL|MB_ICONQUESTION "LimeRecord сейчас работает. Закрыть его и продолжить?$\r$\n$\r$\nИдущая запись сохранится, несохранённый откат пропадёт." /SD IDOK IDOK close
    Abort
    close:
  ${EndIf}
  again:
  ${If} $3 != 0
    System::Call 'user32::PostMessageW(p $3, i ${WM_CLOSE}, p 0, p 0)'
  ${EndIf}
  ${If} $4 != 0
    System::Call 'user32::PostMessageW(p $4, i ${WM_CLOSE}, p 0, p 0)'
  ${EndIf}
  ; Half a minute: a long recording takes a while to finish on a slow disk.
  ${For} $5 1 120
    StrCpy $6 0
    Push "limerecord.exe"
    Call ${un}InUse
    IntOp $6 $6 + $0
    Push "limerecord-window.exe"
    Call ${un}InUse
    IntOp $6 $6 + $0
    Push "ffmpeg.exe"
    Call ${un}InUse
    IntOp $6 $6 + $0
    FindWindow $3 "LimeRecord"
    FindWindow $4 "Tauri Window" "LimeRecord"
    ${If} $6 = 0
    ${AndIf} $3 = 0
    ${AndIf} $4 = 0
      Return
    ${EndIf}
    Sleep 250
  ${Next}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "LimeRecord не закрывается. Закрой его через значок рядом с часами и нажми «Повторить»." /SD IDCANCEL IDRETRY again
  SetErrorLevel 2
  Abort
FunctionEnd
!macroend
!insertmacro Close ""
!insertmacro Close "un."

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastBuild} 19041
    MessageBox MB_OK|MB_ICONSTOP "LimeRecord работает на 64-разрядной Windows 10 версии 2004 или новее." /SD IDOK
    SetErrorLevel 3
    Abort
  ${EndIf}
FunctionEnd

; The window is drawn by WebView2. Windows 11 has it, and Windows 10 nearly always.
Function NeedWebView
  !define WEBVIEW "Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\${WEBVIEW}" "pv"
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    ReadRegStr $0 HKCU "Software\${WEBVIEW}" "pv"
  ${EndIf}
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    DetailPrint "Устанавливаю WebView2 от Microsoft"
    InitPluginsDir
    File "/oname=$PLUGINSDIR\webview2.exe" "${WEBVIEW2}"
    ExecWait '"$PLUGINSDIR\webview2.exe" /silent /install' $0
    ${If} $0 != 0
      MessageBox MB_OK|MB_ICONEXCLAMATION "WebView2 не установился (код $0). Запись будет работать, а окно откроется, когда поставишь WebView2 с сайта Microsoft." /SD IDOK
    ${EndIf}
  ${EndIf}
FunctionEnd

Section
  Call Close
  SetOutPath "$INSTDIR"
  ; Libraries of an older version may have other numbers in their names.
  Delete "$INSTDIR\av*-*.dll"
  Delete "$INSTDIR\sw*-*.dll"
  File /r "${FILES}\*.*"
  Call NeedWebView

  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\limerecord-window.exe"
  WriteRegStr HKCU "${KEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\limerecord-window.exe"
  WriteRegStr HKCU "${KEY}" "Publisher" "${APP}"
  WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${KEY}" "EstimatedSize" $0

  ${If} ${Silent}
  ${AndIf} $WasRunning = 1
    Exec '"$INSTDIR\limerecord.exe"'
  ${EndIf}
  ; The window asks for this when it renews the program and has been closed for that.
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/WINDOW" $1
  ${IfNot} ${Errors}
    Exec '"$INSTDIR\limerecord-window.exe"'
  ${EndIf}
SectionEnd

Function Start
  Exec '"$INSTDIR\limerecord.exe"'
  Exec '"$INSTDIR\limerecord-window.exe"'
FunctionEnd

Section "Uninstall"
  Call un.Close
  ; Only the files that were installed: the folder may have been chosen by the user.
  !include "${REMOVE}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"
  DeleteRegKey HKCU "${KEY}"
  ; Starting with Windows, unless another copy has set that up for itself.
  ReadRegStr $0 HKCU "${RUN}" "${APP}"
  ${If} $0 == '"$INSTDIR\limerecord.exe"'
    DeleteRegValue HKCU "${RUN}" "${APP}"
  ${EndIf}

  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "Удалить и настройки LimeRecord?$\r$\n$\r$\nКлипы останутся в любом случае." /SD IDNO IDNO keep
  RMDir /r "$APPDATA\${APP}"
  RMDir /r "$LOCALAPPDATA\${APP}"
  RMDir /r "$LOCALAPPDATA\limerecord.window"
  keep:
SectionEnd
