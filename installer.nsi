; peel NSIS installer (MUI2) — modern wizard, drive-letter adaptive install dir
Unicode true
!define APPNAME "peel"
!define COMPANY "peel"
; VERSION is injected: makensis -DVERSION=x.y.z installer.nsi (CI passes the git tag)
!ifndef VERSION
  !define VERSION "0.0.0-dev"
!endif
; EXE is the built binary to pack. Default targets the native Windows build;
; cross builds pass -DEXE=target\x86_64-pc-windows-gnu\release\peel.exe
!ifndef EXE
  !define EXE "target\release\peel.exe"
!endif
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\peel"

!include "MUI2.nsh"
!include "FileFunc.nsh"

Name "${APPNAME} ${VERSION}"
OutFile "peel-setup.exe"
RequestExecutionLevel admin
SetCompressor lzma

; ---- adaptive default install dir: 2nd fixed drive -> X:\app\peel, else Program Files ----
Var DriveCount
Var SecondDrive

Function .onInit
  StrCpy $DriveCount 0
  StrCpy $SecondDrive ""
  ${GetDrives} "HDD" GetDrivesCallback
  ${If} $SecondDrive != ""
    StrCpy $INSTDIR "$SecondDriveapp\peel"
  ${Else}
    StrCpy $INSTDIR "$PROGRAMFILES64\peel"
  ${EndIf}
FunctionEnd

; $9 = drive path (e.g. "D:\") for each fixed drive found
Function GetDrivesCallback
  IntOp $DriveCount $DriveCount + 1
  ${If} $DriveCount = 2
    StrCpy $SecondDrive $9
    Push "StopGetDrives"
  ${Else}
    Push "KeepSearching"
  ${EndIf}
FunctionEnd

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; Register right-click entries under HKCU\Software\Classes (merged into HKCR view).
; Files: .zip / .7z / .rar get "解压到同名文件夹".
; Folders get "压缩到同名zip" (recursive, never overwrites).
!macro REG_PEEL
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.zip\shell\peel-extract" "MUIVerb" "解压到同名文件夹"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.zip\shell\peel-extract" "Icon" "$INSTDIR\peel.exe"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.zip\shell\peel-extract\command" "" '"$INSTDIR\peel.exe" x "%1"'
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.7z\shell\peel-extract" "MUIVerb" "解压到同名文件夹"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.7z\shell\peel-extract" "Icon" "$INSTDIR\peel.exe"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.7z\shell\peel-extract\command" "" '"$INSTDIR\peel.exe" x "%1"'
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.rar\shell\peel-extract" "MUIVerb" "解压到同名文件夹"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.rar\shell\peel-extract" "Icon" "$INSTDIR\peel.exe"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.rar\shell\peel-extract\command" "" '"$INSTDIR\peel.exe" x "%1"'
  WriteRegStr HKCU "Software\Classes\Directory\shell\peel-zip" "MUIVerb" "压缩到同名zip"
  WriteRegStr HKCU "Software\Classes\Directory\shell\peel-zip" "Icon" "$INSTDIR\peel.exe"
  WriteRegStr HKCU "Software\Classes\Directory\shell\peel-zip\command" "" '"$INSTDIR\peel.exe" c "%1" -f zip'
!macroend

!macro UNREG_PEEL
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.zip\shell\peel-extract"
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.zip\shell\peel-here"
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.7z\shell\peel-extract"
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.7z\shell\peel-here"
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.rar\shell\peel-extract"
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.rar\shell\peel-here"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\peel-zip"
  ; cleanup from older versions
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.zip\shell\peel"
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.7z\shell\peel"
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.rar\shell\peel"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\peel"
  DeleteRegKey HKCU "Software\Classes\*\shell\peel"
!macroend

Section "Install"
  SetOutPath $INSTDIR
  File "${EXE}"
  ; Idempotent install: wipe every key any historical version may have written,
  ; then write the current set. Overwriting an old install can never leave ghosts.
  !insertmacro UNREG_PEEL
  !insertmacro REG_PEEL

  ; Uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayName" "peel"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINST_KEY}" "Publisher" "${COMPANY}"
SectionEnd

Section "Uninstall"
  !insertmacro UNREG_PEEL
  DeleteRegKey HKLM "${UNINST_KEY}"
  Delete "$INSTDIR\peel.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
