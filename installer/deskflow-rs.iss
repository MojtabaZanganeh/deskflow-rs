#ifndef MyAppVersion
  #define MyAppVersion "0.2.0"
#endif

[Setup]
AppId={{8F5E3A21-6B4C-4D79-9E2A-4C1F8B7D6E10}
AppName=Deskflow RS
AppVersion={#MyAppVersion}
AppPublisher=MojtabaZanganeh
AppPublisherURL=https://github.com/MojtabaZanganeh/deskflow-rs
AppSupportURL=https://github.com/MojtabaZanganeh/deskflow-rs/releases
AppUpdatesURL=https://github.com/MojtabaZanganeh/deskflow-rs/releases
DefaultDirName={localappdata}\Programs\DeskflowRS
DefaultGroupName=Deskflow RS
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=DeskflowRS-Setup-x64
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=yes
UninstallDisplayIcon={app}\deskflow-rs.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked
Name: "startupicon"; Description: "Launch Deskflow RS automatically when Windows starts"; GroupDescription: "Startup:"

[Files]
Source: "..\target\release\deskflow-rs.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Deskflow RS"; Filename: "{app}\deskflow-rs.exe"
Name: "{autodesktop}\Deskflow RS"; Filename: "{app}\deskflow-rs.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "DeskflowRS"; ValueData: """{app}\deskflow-rs.exe"" --minimized"; Flags: uninsdeletevalue; Tasks: startupicon

[Run]
Filename: "{app}\deskflow-rs.exe"; Description: "Launch Deskflow RS"; Flags: nowait postinstall skipifsilent
Filename: "{app}\deskflow-rs.exe"; Parameters: "--minimized"; Flags: nowait; Check: WizardSilent

[UninstallDelete]
Type: filesandordirs; Name: "{localappdata}\Programs\DeskflowRS"
