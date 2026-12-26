; Lipi PDF Editor Windows Installer (NSIS v3)
; Builds: installer/LipiPDFEditor-Setup-1.0.8.exe

Unicode true
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "FileFunc.nsh"

!define APP_NAME "Lipi PDF Editor"
!define APP_VERSION "1.0.8"
!define APP_PUBLISHER "Lipi PDF Editor"
!define APP_EXE "lipi_pdf_editor.exe"
!define APP_PROGID "LipiPDFEditor.pdf"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\LipiPDFEditor"
!define CAPABILITIES_KEY "Software\Lipi PDF Editor\Capabilities"
!define RELEASE_EXE "..\target\release\lipi_pdf_editor.exe"

Name "${APP_NAME} ${APP_VERSION}"
OutFile "LipiPDFEditor-Setup-${APP_VERSION}.exe"
InstallDir "$PROGRAMFILES64\${APP_NAME}"
InstallDirRegKey HKLM "${UNINSTALL_KEY}" "InstallLocation"
RequestExecutionLevel admin
ShowInstDetails show
ShowUninstDetails show

; Modern UI configuration
!define MUI_ABORTWARNING
!define MUI_ICON "..\assets\lipi_icon.ico"
!define MUI_UNICON "..\assets\lipi_icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch ${APP_NAME}"
!define MUI_FINISHPAGE_SHOWREADME ""
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Set ${APP_NAME} as default PDF viewer (opens Windows Default Apps)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION OpenDefaultAppsSettings

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Function OpenDefaultAppsSettings
    ExecShell "open" "ms-settings:defaultapps?registeredAppMachine=Lipi%20PDF%20Editor"
FunctionEnd

Function .onInit
    SetRegView 64
FunctionEnd

Function un.onInit
    SetRegView 64
FunctionEnd

Section "${APP_NAME} (Required)" SecCore
    SectionIn RO
    SetRegView 64
    SetOutPath "$INSTDIR"

    ; Close running instance gracefully if present before overwriting
    DetailPrint "Installing ${APP_NAME} executable..."
    File "${RELEASE_EXE}"
    File "..\assets\lipi_icon.ico"

    ; Create uninstaller
    WriteUninstaller "$INSTDIR\Uninstall.exe"

    ; Estimate installed size (KB) for Windows Installed Apps
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    IntFmt $0 "0x%08X" $0

    ; Detect upgrade over an existing installation BEFORE overwriting DisplayVersion so the
    ; relaunched app automatically opens the About ("?") window even when updating from v1.0.7
    ; or older (whose updater did not write just_updated.flag) or when installing manually.
    ReadRegStr $3 HKLM "${UNINSTALL_KEY}" "DisplayVersion"
    StrCmp $3 "" skip_updated_flag
        CreateDirectory "$TEMP\lipi_pdf_updates"
        FileOpen $4 "$TEMP\lipi_pdf_updates\just_updated.flag" w
        FileWrite $4 "$3->${APP_VERSION}"
        FileClose $4
    skip_updated_flag:

    ; Register in Windows Settings -> Apps -> Installed apps
    WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
    WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "${APP_PUBLISHER}"
    WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\lipi_icon.ico,0"
    WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" "$\"$INSTDIR\Uninstall.exe$\""
    WriteRegStr HKLM "${UNINSTALL_KEY}" "QuietUninstallString" "$\"$INSTDIR\Uninstall.exe$\" /S"
    WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
    WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
    WriteRegDWORD HKLM "${UNINSTALL_KEY}" "EstimatedSize" $0

    ; App Paths registration (enables running lipi_pdf_editor.exe from Run/CLI)
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\App Paths\${APP_EXE}" "" "$INSTDIR\${APP_EXE}"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\App Paths\${APP_EXE}" "Path" "$INSTDIR"
SectionEnd

Section "Start Menu Shortcut" SecStartMenu
    SetShellVarContext all
    CreateDirectory "$SMPROGRAMS\${APP_NAME}"
    CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
    CreateShortCut "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\Uninstall.exe" 0
SectionEnd

Section "Desktop Shortcut" SecDesktop
    SetShellVarContext all
    CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
SectionEnd

Section "Add 'Open with Lipi PDF Editor' to PDF right-click menu" SecContextMenu
    SetRegView 64
    ; SystemFileAssociations ensures this entry appears on ALL .pdf files even if another viewer is default.
    WriteRegStr HKLM "Software\Classes\SystemFileAssociations\.pdf\shell\LipiPDFEditor" "" "Open with ${APP_NAME}"
    WriteRegStr HKLM "Software\Classes\SystemFileAssociations\.pdf\shell\LipiPDFEditor" "Icon" "$\"$INSTDIR\${APP_EXE}$\",0"
    WriteRegStr HKLM "Software\Classes\SystemFileAssociations\.pdf\shell\LipiPDFEditor\command" "" "$\"$INSTDIR\${APP_EXE}$\" $\"%1$\""
    System::Call 'Shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Section "Register in Default Apps & Open With (.pdf)" SecDefaultApps
    SetRegView 64
    ; ProgID for .pdf files opened with Lipi PDF Editor
    WriteRegStr HKLM "Software\Classes\${APP_PROGID}" "" "PDF Document (${APP_NAME})"
    WriteRegStr HKLM "Software\Classes\${APP_PROGID}\DefaultIcon" "" "$\"$INSTDIR\${APP_EXE}$\",0"
    WriteRegStr HKLM "Software\Classes\${APP_PROGID}\shell\open" "" "Open with ${APP_NAME}"
    WriteRegStr HKLM "Software\Classes\${APP_PROGID}\shell\open\command" "" "$\"$INSTDIR\${APP_EXE}$\" $\"%1$\""

    ; Applications entry for Windows 'Open with' dialog
    WriteRegStr HKLM "Software\Classes\Applications\${APP_EXE}" "FriendlyAppName" "${APP_NAME}"
    WriteRegStr HKLM "Software\Classes\Applications\${APP_EXE}\DefaultIcon" "" "$\"$INSTDIR\${APP_EXE}$\",0"
    WriteRegStr HKLM "Software\Classes\Applications\${APP_EXE}\SupportedTypes" ".pdf" ""
    WriteRegStr HKLM "Software\Classes\Applications\${APP_EXE}\shell\open" "FriendlyAppName" "${APP_NAME}"
    WriteRegStr HKLM "Software\Classes\Applications\${APP_EXE}\shell\open\command" "" "$\"$INSTDIR\${APP_EXE}$\" $\"%1$\""

    ; Add to .pdf OpenWithProgids so Windows lists Lipi PDF Editor under Choose default app
    WriteRegStr HKLM "Software\Classes\.pdf\OpenWithProgids" "${APP_PROGID}" ""

    ; RegisteredApplications + Capabilities so Lipi PDF Editor appears in Settings -> Default Apps
    WriteRegStr HKLM "${CAPABILITIES_KEY}" "ApplicationName" "${APP_NAME}"
    WriteRegStr HKLM "${CAPABILITIES_KEY}" "ApplicationIcon" "$INSTDIR\lipi_icon.ico,0"
    WriteRegStr HKLM "${CAPABILITIES_KEY}" "ApplicationDescription" "Fast, lightweight PDF viewer, editor, brush/clone/eraser, image adjustments, and digital signature verifier."
    WriteRegStr HKLM "${CAPABILITIES_KEY}\FileAssociations" ".pdf" "${APP_PROGID}"
    WriteRegStr HKLM "Software\RegisteredApplications" "${APP_NAME}" "${CAPABILITIES_KEY}"

    System::Call 'Shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

; Component descriptions
!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
    !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "Installs the optimized ${APP_NAME} binary, uninstaller, and registers it in Windows Apps."
    !insertmacro MUI_DESCRIPTION_TEXT ${SecStartMenu} "Creates ${APP_NAME} and Uninstall shortcuts in the Start Menu."
    !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "Creates a ${APP_NAME} shortcut on the Desktop."
    !insertmacro MUI_DESCRIPTION_TEXT ${SecContextMenu} "Adds 'Open with ${APP_NAME}' to the right-click context menu of all .pdf files."
    !insertmacro MUI_DESCRIPTION_TEXT ${SecDefaultApps} "Registers ${APP_NAME} as a .pdf handler in Open With and Windows Settings -> Default apps."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
    SetRegView 64
    SetShellVarContext all

    ; Remove shortcuts
    Delete "$DESKTOP\${APP_NAME}.lnk"
    RMDir /r "$SMPROGRAMS\${APP_NAME}"

    ; Remove registry registrations
    DeleteRegValue HKLM "Software\RegisteredApplications" "${APP_NAME}"
    DeleteRegKey HKLM "Software\Lipi PDF Editor"
    DeleteRegValue HKLM "Software\Classes\.pdf\OpenWithProgids" "${APP_PROGID}"
    DeleteRegKey HKLM "Software\Classes\${APP_PROGID}"
    DeleteRegKey HKLM "Software\Classes\Applications\${APP_EXE}"
    DeleteRegKey HKLM "Software\Classes\SystemFileAssociations\.pdf\shell\LipiPDFEditor"
    DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\App Paths\${APP_EXE}"
    DeleteRegKey HKLM "${UNINSTALL_KEY}"

    ; Remove files and install directory
    Delete "$INSTDIR\${APP_EXE}"
    Delete "$INSTDIR\lipi_icon.ico"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"

    System::Call 'Shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd
