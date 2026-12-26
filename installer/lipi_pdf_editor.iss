; Lipi PDF Editor Windows Installer (Inno Setup 6)
; Builds: installer\LipiPDFEditor-Setup-1.0.8.exe

#define AppName "Lipi PDF Editor"
#define AppVersion "1.0.8"
#define AppPublisher "Lipi PDF Editor"
#define AppExeName "lipi_pdf_editor.exe"
#define AppProgId "LipiPDFEditor.pdf"
#define CapabilitiesKey "Software\Lipi PDF Editor\Capabilities"

[Setup]
AppId={{8D6B9E5C-4D9A-4B21-9D1C-6A3F1B8E2026}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
VersionInfoVersion={#AppVersion}
VersionInfoProductVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
OutputDir=.
OutputBaseFilename=LipiPDFEditor-Setup-{#AppVersion}
SetupIconFile=..\assets\lipi_icon.ico
UninstallDisplayIcon={app}\lipi_icon.ico
UninstallDisplayName={#AppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &Desktop shortcut"; GroupDescription: "Shortcuts:"
Name: "contextmenu"; Description: "Add 'Open with {#AppName}' to PDF right-click menu"; GroupDescription: "PDF Integration:"
Name: "defaultapps"; Description: "Register {#AppName} in Open With and Windows Default Apps (.pdf)"; GroupDescription: "PDF Integration:"

[Files]
Source: "..\target\release\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\lipi_icon.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}\{#AppName}"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\lipi_icon.ico"
Name: "{autoprograms}\{#AppName}\Uninstall {#AppName}"; Filename: "{uninstallexe}"; IconFilename: "{app}\lipi_icon.ico"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\lipi_icon.ico"; Tasks: desktopicon

[Registry]
; App Paths (enables running lipi_pdf_editor.exe from Run/CLI)
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\{#AppExeName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExeName}"; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\{#AppExeName}"; ValueType: string; ValueName: "Path"; ValueData: "{app}"

; Right-click "Open with Lipi PDF Editor" menu on all .pdf files (even when Adobe Reader is default)
Root: HKLM; Subkey: "Software\Classes\SystemFileAssociations\.pdf\shell\LipiPDFEditor"; ValueType: string; ValueName: ""; ValueData: "Open with {#AppName}"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Classes\SystemFileAssociations\.pdf\shell\LipiPDFEditor"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\lipi_icon.ico"",0"; Tasks: contextmenu
Root: HKLM; Subkey: "Software\Classes\SystemFileAssociations\.pdf\shell\LipiPDFEditor\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""; Tasks: contextmenu

; ProgID + Open With + Default Apps registration (.pdf)
Root: HKLM; Subkey: "Software\Classes\{#AppProgId}"; ValueType: string; ValueName: ""; ValueData: "PDF Document ({#AppName})"; Tasks: defaultapps; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Classes\{#AppProgId}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\lipi_icon.ico"",0"; Tasks: defaultapps
Root: HKLM; Subkey: "Software\Classes\{#AppProgId}\shell\open"; ValueType: string; ValueName: ""; ValueData: "Open with {#AppName}"; Tasks: defaultapps
Root: HKLM; Subkey: "Software\Classes\{#AppProgId}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""; Tasks: defaultapps

; Applications entry for Windows "Open with" -> "Choose another app"
Root: HKLM; Subkey: "Software\Classes\Applications\{#AppExeName}"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#AppName}"; Tasks: defaultapps; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Classes\Applications\{#AppExeName}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\lipi_icon.ico"",0"; Tasks: defaultapps
Root: HKLM; Subkey: "Software\Classes\Applications\{#AppExeName}\SupportedTypes"; ValueType: string; ValueName: ".pdf"; ValueData: ""; Tasks: defaultapps
Root: HKLM; Subkey: "Software\Classes\Applications\{#AppExeName}\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#AppName}"; Tasks: defaultapps
Root: HKLM; Subkey: "Software\Classes\Applications\{#AppExeName}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""; Tasks: defaultapps

; Register in .pdf OpenWithProgids so Lipi PDF Editor appears in Open With & Default Apps
Root: HKLM; Subkey: "Software\Classes\.pdf\OpenWithProgids"; ValueType: string; ValueName: "{#AppProgId}"; ValueData: ""; Tasks: defaultapps; Flags: uninsdeletevalue

; Capabilities + RegisteredApplications (Windows Settings -> Apps -> Default Apps)
Root: HKLM; Subkey: "{#CapabilitiesKey}"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#AppName}"; Tasks: defaultapps; Flags: uninsdeletekey
Root: HKLM; Subkey: "{#CapabilitiesKey}"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: """{app}\lipi_icon.ico"",0"; Tasks: defaultapps
Root: HKLM; Subkey: "{#CapabilitiesKey}"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Fast PDF viewer and editor with image adjustments, brush/clone/eraser tools, and signature verification."; Tasks: defaultapps
Root: HKLM; Subkey: "{#CapabilitiesKey}\FileAssociations"; ValueType: string; ValueName: ".pdf"; ValueData: "{#AppProgId}"; Tasks: defaultapps
Root: HKLM; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "{#AppName}"; ValueData: "{#CapabilitiesKey}"; Tasks: defaultapps; Flags: uninsdeletevalue

[Run]
Filename: "{sys}\ie4uinit.exe"; Parameters: "-show"; Flags: runhidden
Filename: "{cmd}"; Parameters: "/C start """" ""ms-settings:defaultapps?registeredAppMachine=Lipi%20PDF%20Editor"""; Description: "Set {#AppName} as default PDF viewer (opens Windows Default Apps)"; Flags: nowait postinstall runhidden skipifsilent; Tasks: defaultapps
Filename: "{app}\{#AppExeName}"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurStepChanged(CurStep: TSetupStep);
var
  PrevVer, FlagDir: String;
begin
  if CurStep = ssInstall then
  begin
    if RegQueryStringValue(HKLM, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\LipiPDFEditor_is1', 'DisplayVersion', PrevVer)
       or RegQueryStringValue(HKLM, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\LipiPDFEditor', 'DisplayVersion', PrevVer) then
    begin
      FlagDir := ExpandConstant('{tmp}\..\lipi_pdf_updates');
      ForceDirectories(FlagDir);
      SaveStringToFile(FlagDir + '\just_updated.flag', PrevVer + '->{#AppVersion}', False);
    end;
  end;
end;
