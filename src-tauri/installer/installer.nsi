; Chronos NSIS installer.
;
; UI: a single custom page drawn with nsDialogs. The stock 1018 inner dialog is
; about 300x190 device pixels, so the layout below is written for exactly that
; canvas - no scaling, no resizing, nothing to get out of sync.
;
; All user-visible text lives in strings.nsh: NSIS reads this script in the
; system code page, so any UTF-8 byte here breaks the parse.

Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 64

!include "MUI2.nsh"
!include "nsDialogs.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"

!define TAURIDIR "{{tauri_dir}}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define VERSIONWITHBUILD "{{version_with_build}}"
!define MAINBINARYNAME "{{main_binary_name}}"
!define MAINBINARYSRCPATH "{{main_binary_path}}"
!define BUNDLEID "{{bundle_identifier}}"
!define OUTFILE "{{out_file}}"
!define ARCH "{{arch}}"

!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define FONTNAME "Segoe UI"

Name "${PRODUCTNAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\${PRODUCTNAME}"
InstallDirRegKey HKCU "Software\${PRODUCTNAME}" "InstallDir"
BrandingText " "
ShowInstDetails nevershow
ShowUninstDetails nevershow
AutoCloseWindow true
XPStyle on

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${PRODUCTNAME}"

; Colours are 0xBBGGRR in NSIS.
!define CLR_INK 0x261B17
!define CLR_MUTED 0x7A6059
!define CLR_COBALT 0xB03700

Var Dialog
Var Head
Var Sub
Var DirField
Var BrowseBtn
Var Info
Var ActBtn
Var QuitBtn

!insertmacro MUI_LANGUAGE "SimpChinese"
!include "strings.nsh"

!macro SetFont HANDLE SIZE WEIGHT COLOR
  CreateFont $0 "${FONTNAME}" ${SIZE} ${WEIGHT}
  SendMessage ${HANDLE} ${WM_SETFONT} $0 1
  SetCtlColors ${HANDLE} ${COLOR} transparent
!macroend

Function .onInit
  System::Call 'kernel32::CreateMutex(p 0, i 0, t "chronos-installer") p .r1 ?e'
  Pop $R0
  StrCmp $R0 0 +3
    MessageBox MB_OK|MB_ICONEXCLAMATION $(CHR_0)
    Abort

  ; A previous install keeps its recorded location.
  ReadRegStr $0 HKCU "Software\${PRODUCTNAME}" "InstallDir"
  ${If} $0 != ""
    StrCpy $INSTDIR $0
    Return
  ${EndIf}

  ; Otherwise prefer a fixed drive that is not the system drive.
  StrCpy $1 "$SYSDIR" 2
  StrCpy $2 "D"
  ${Do}
    ${If} ${FileExists} "$2:\*.*"
      StrCmp "$2:" "$1" 0 found
    ${EndIf}
    IntOp $2 $2 + 1
    StrCpy $2 $2 1
    ${If} $2 == "Z"
      Goto giveup
    ${EndIf}
  ${Loop}
  found:
    StrCpy $INSTDIR "$2:\${PRODUCTNAME}"
    Return
  giveup:
    StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
FunctionEnd

Function ShowMainPage
  !insertmacro MUI_HEADER_TEXT "" ""

  nsDialogs::Create 1018
  Pop $Dialog
  ${If} $Dialog == error
    Abort
  ${EndIf}
  SetCtlColors $Dialog ${CLR_INK} 0xFFFFFF

  ${NSD_CreateLabel} 0 0 300u 30u "${PRODUCTNAME}"
  Pop $Head
  !insertmacro SetFont $Head 16 700 ${CLR_INK}

  ${NSD_CreateLabel} 0 30u 300u 24u $(CHR_1)
  Pop $Sub
  !insertmacro SetFont $Sub 8 400 ${CLR_MUTED}

  ${NSD_CreateLabel} 0 62u 300u 12u $(CHR_2)
  Pop $0
  !insertmacro SetFont $0 8 600 ${CLR_INK}

  ${NSD_CreateText} 0 76u 230u 20u "$INSTDIR"
  Pop $DirField
  !insertmacro SetFont $DirField 8 400 ${CLR_INK}

  ${NSD_CreateButton} 236u 76u 64u 20u $(CHR_3)
  Pop $BrowseBtn
  !insertmacro SetFont $BrowseBtn 8 400 ${CLR_INK}
  ${NSD_OnClick} $BrowseBtn OnBrowse

  ${NSD_CreateLabel} 0 102u 300u 26u ""
  Pop $Info
  !insertmacro SetFont $Info 7 400 ${CLR_MUTED}

  ${NSD_CreateButton} 172u 140u 60u 24u $(CHR_4)
  Pop $QuitBtn
  !insertmacro SetFont $QuitBtn 8 400 ${CLR_INK}
  ${NSD_OnClick} $QuitBtn OnQuit

  ${NSD_CreateButton} 238u 140u 62u 24u $(CHR_5)
  Pop $ActBtn
  !insertmacro SetFont $ActBtn 8 700 0xFFFFFF
  SetCtlColors $ActBtn 0xFFFFFF ${CLR_COBALT}
  ${NSD_OnClick} $ActBtn OnInstall

  Call UpdateInfo
  nsDialogs::Show
FunctionEnd

Function UpdateInfo
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ${NSD_SetText} $Info $(CHR_6)
  ${Else}
    ${NSD_SetText} $Info $(CHR_7)
  ${EndIf}
FunctionEnd

Function OnBrowse
  ${NSD_GetText} $DirField $INSTDIR
  nsDialogs::SelectFolderDialog $(CHR_8) "$INSTDIR"
  Pop $0
  ${If} $0 != error
    StrCpy $INSTDIR $0
    ${NSD_SetText} $DirField "$INSTDIR"
    Call UpdateInfo
  ${EndIf}
FunctionEnd

Function OnQuit
  Quit
FunctionEnd

Function OnInstall
  ${NSD_GetText} $DirField $INSTDIR
  ${If} $INSTDIR == ""
    MessageBox MB_OK|MB_ICONEXCLAMATION $(CHR_9)
    Abort
  ${EndIf}

  nsExec::Exec 'taskkill /F /IM ${MAINBINARYNAME}.exe'
  Pop $0
  Sleep 400

  ${NSD_SetText} $Head $(CHR_10)
  ${NSD_SetText} $Sub $(CHR_11)
  ${NSD_SetText} $ActBtn $(CHR_12)
  EnableWindow $ActBtn 0
  EnableWindow $BrowseBtn 0
  EnableWindow $DirField 0

  SetOutPath "$INSTDIR"
  File /oname=${MAINBINARYNAME}.exe "${MAINBINARYSRCPATH}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$INSTDIR\${MAINBINARYNAME}.exe"
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  WriteRegStr HKCU "Software\${PRODUCTNAME}" "InstallDir" "$INSTDIR"

  ; The shortcut takes its icon from the exe, which already embeds it.
  CreateDirectory "$SMPROGRAMS\${PRODUCTNAME}"
  CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0

  ${NSD_SetText} $Head $(CHR_13)
  ${NSD_SetText} $Sub $(CHR_14)
  ${NSD_SetText} $Info "$INSTDIR"
  ${NSD_SetText} $ActBtn $(CHR_15)
  ${NSD_OnClick} $ActBtn OnFinish
  EnableWindow $ActBtn 1
  EnableWindow $QuitBtn 0
FunctionEnd

Function OnFinish
  Exec '"$INSTDIR\${MAINBINARYNAME}.exe"'
  Quit
FunctionEnd

Page custom ShowMainPage

Section "Install"
  ${If} ${Silent}
    nsExec::Exec 'taskkill /F /IM ${MAINBINARYNAME}.exe'
    Pop $0
    Sleep 400
    SetOutPath "$INSTDIR"
    File /oname=${MAINBINARYNAME}.exe "${MAINBINARYSRCPATH}"
    WriteUninstaller "$INSTDIR\uninstall.exe"
    WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
    WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
    CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
  ${EndIf}
SectionEnd

Var UnDialog
Var UnHead
Var UnSub
Var UnNote
Var UnActBtn
Var UnQuitBtn

Function un.ShowUninstallPage
  nsDialogs::Create 1018
  Pop $UnDialog
  ${If} $UnDialog == error
    Abort
  ${EndIf}
  SetCtlColors $UnDialog ${CLR_INK} 0xFFFFFF

  ${NSD_CreateLabel} 0 0 300u 30u $(CHR_16)
  Pop $UnHead
  !insertmacro SetFont $UnHead 16 700 ${CLR_INK}

  ${NSD_CreateLabel} 0 30u 300u 26u $(CHR_17)
  Pop $UnSub
  !insertmacro SetFont $UnSub 8 400 ${CLR_MUTED}

  ${NSD_CreateLabel} 0 62u 300u 12u $(CHR_18)
  Pop $0
  !insertmacro SetFont $0 8 600 ${CLR_INK}

  ${NSD_CreateLabel} 0 76u 300u 14u "$INSTDIR"
  Pop $0
  !insertmacro SetFont $0 7 400 ${CLR_MUTED}

  ${NSD_CreateLabel} 0 98u 300u 34u $(CHR_19)
  Pop $UnNote
  !insertmacro SetFont $UnNote 7 400 ${CLR_MUTED}

  ${NSD_CreateButton} 172u 140u 60u 24u $(CHR_20)
  Pop $UnQuitBtn
  !insertmacro SetFont $UnQuitBtn 8 400 ${CLR_INK}
  ${NSD_OnClick} $UnQuitBtn un.OnQuit

  ${NSD_CreateButton} 238u 140u 62u 24u $(CHR_21)
  Pop $UnActBtn
  !insertmacro SetFont $UnActBtn 8 700 0xFFFFFF
  SetCtlColors $UnActBtn 0xFFFFFF ${CLR_COBALT}
  ${NSD_OnClick} $UnActBtn un.OnRemove

  nsDialogs::Show
FunctionEnd

Function un.OnQuit
  Quit
FunctionEnd

Function un.OnRemove
  ${NSD_SetText} $UnHead $(CHR_22)
  ${NSD_SetText} $UnSub $(CHR_23)
  ${NSD_SetText} $UnActBtn $(CHR_24)
  EnableWindow $UnActBtn 0
  EnableWindow $UnQuitBtn 0

  nsExec::Exec 'taskkill /F /IM ${MAINBINARYNAME}.exe'
  Pop $0
  Sleep 400

  Delete "$INSTDIR\${MAINBINARYNAME}.exe"
  Delete "$SMPROGRAMS\${PRODUCTNAME}\${PRODUCTNAME}.lnk"
  RMDir "$SMPROGRAMS\${PRODUCTNAME}"
  Delete "$DESKTOP\${PRODUCTNAME}.lnk"
  DeleteRegKey HKCU "${UNINSTKEY}"
  DeleteRegKey HKCU "Software\${PRODUCTNAME}"

  ${NSD_SetText} $UnHead $(CHR_25)
  ${NSD_SetText} $UnSub $(CHR_26)
  ${NSD_SetText} $UnActBtn $(CHR_27)
  ${NSD_OnClick} $UnActBtn un.OnFinish
  EnableWindow $UnActBtn 1
FunctionEnd

Function un.OnFinish
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Quit
FunctionEnd

UninstPage custom un.ShowUninstallPage

Section "Uninstall"
  ${If} ${Silent}
    nsExec::Exec 'taskkill /F /IM ${MAINBINARYNAME}.exe'
    Pop $0
    Sleep 400
    Delete "$INSTDIR\${MAINBINARYNAME}.exe"
    Delete "$SMPROGRAMS\${PRODUCTNAME}\${PRODUCTNAME}.lnk"
    RMDir "$SMPROGRAMS\${PRODUCTNAME}"
    Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    DeleteRegKey HKCU "${UNINSTKEY}"
    DeleteRegKey HKCU "Software\${PRODUCTNAME}"
    Delete "$INSTDIR\uninstall.exe"
    RMDir "$INSTDIR"
  ${EndIf}
SectionEnd
