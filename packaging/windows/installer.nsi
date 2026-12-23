; MTD 2.2 per-user installer. Build with packaging\windows\build.ps1.
; Paths to the built executable and output installer are passed in as /D defines.

Unicode true
ManifestDPIAware true

!include "MUI2.nsh"
!include "LogicLib.nsh"

!ifndef APP_EXE
  !error "APP_EXE must point to the built mtd-desktop.exe"
!endif
!ifndef BRIDGE_EXE
  !error "BRIDGE_EXE must point to the built mtd-bridge.exe"
!endif
!ifndef EXTENSION_DIR
  !error "EXTENSION_DIR must point to the browser extension directory"
!endif
!ifndef OUTFILE
  !define OUTFILE "..\..\dist\MTD-Setup-2.2.0-x64.exe"
!endif
!ifndef APP_ICON
  !define APP_ICON "..\..\src-tauri\icons\icon.ico"
!endif

!define APP_NAME "MTD 多线程下载器"
!define APP_VERSION "2.2.0"
!define APP_EXE_NAME "MTD.exe"
!define APP_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\MTD"
!define APP_SOFTWARE_KEY "Software\MTD"
!define APP_START_MENU "MTD"

Name "${APP_NAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\MTD"
InstallDirRegKey HKCU "${APP_SOFTWARE_KEY}" "InstallDir"
RequestExecutionLevel user
BrandingText "MTD 2.2 · 独立桌面下载器"
ShowInstDetails show
ShowUninstDetails show
SetCompressor /SOLID lzma

!define MUI_ABORTWARNING
!define MUI_ICON "${APP_ICON}"
!define MUI_UNICON "${APP_ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE_NAME}"
!define MUI_FINISHPAGE_RUN_TEXT "启动 MTD"
!define MUI_FINISHPAGE_TITLE "${APP_NAME} 已安装"
!define MUI_FINISHPAGE_TEXT "下载、暂停和续传都在独立桌面窗口里完成，不会打开浏览器。$\r$\n关闭窗口时默认留在系统托盘，下载会继续。$\r$\n$\r$\n浏览器接管扩展位于 $INSTDIR\extension；在 Edge 或 Chrome 的扩展页开启开发人员模式后，加载该文件夹即可启用。"
!define MUI_UNCONFIRMPAGE_TEXT_TOP "卸载不会删除已经下载完成的文件，也不会删除本机的任务记录和设置。"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

Section "MTD 主程序" SecMain
  SectionIn RO
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File /oname=${APP_EXE_NAME} "${APP_EXE}"
  File /oname=mtd-bridge.exe "${BRIDGE_EXE}"
  SetOutPath "$INSTDIR\extension"
  File /r "${EXTENSION_DIR}\*.*"
  SetOutPath "$INSTDIR"
  ExecWait '"$INSTDIR\mtd-bridge.exe" register' $0
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  WriteRegStr HKCU "${APP_SOFTWARE_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${APP_REG_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${APP_REG_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${APP_REG_KEY}" "Publisher" "MTD"
  WriteRegStr HKCU "${APP_REG_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${APP_REG_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE_NAME}"
  WriteRegStr HKCU "${APP_REG_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${APP_REG_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${APP_REG_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${APP_REG_KEY}" "NoRepair" 1

  CreateDirectory "$SMPROGRAMS\${APP_START_MENU}"
  CreateShortcut "$SMPROGRAMS\${APP_START_MENU}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_START_MENU}\卸载 MTD.lnk" "$INSTDIR\Uninstall.exe"
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE_NAME}"
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  ExecWait '"$INSTDIR\mtd-bridge.exe" unregister'
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_START_MENU}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_START_MENU}\卸载 MTD.lnk"
  RMDir "$SMPROGRAMS\${APP_START_MENU}"
  RMDir /r "$INSTDIR\extension"
  Delete "$INSTDIR\mtd-bridge.exe"
  Delete "$INSTDIR\${APP_EXE_NAME}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${APP_REG_KEY}"
  DeleteRegKey HKCU "${APP_SOFTWARE_KEY}"
SectionEnd
