#ifndef MyAppVersion
  #define MyAppVersion "0.3.19"
#endif

[Setup]
AppId={{8F5E3A21-6B4C-4D79-9E2A-4C1F8B7D6E10}
AppName=Deskflow RS
AppVersion={#MyAppVersion}
AppPublisher=MojtabaZanganeh
AppPublisherURL=https://github.com/MojtabaZanganeh/deskflow-rs
AppSupportURL=https://github.com/MojtabaZanganeh/deskflow-rs/releases
AppUpdatesURL=https://github.com/MojtabaZanganeh/deskflow-rs/releases
DefaultDirName={autopf}\DeskflowRS
DefaultGroupName=Deskflow RS
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=DeskflowRS-Setup-x64
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=yes
SetupIconFile=..\assets\deskflow-rs.ico
UninstallDisplayIcon={app}\deskflow-rs.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked
Name: "startupicon"; Description: "Launch Deskflow RS tray UI automatically after Windows login"; GroupDescription: "Startup:"

[Files]
Source: "..\target\release\deskflow-rs.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\deskflow-rs-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Deskflow RS"; Filename: "{app}\deskflow-rs.exe"
Name: "{autodesktop}\Deskflow RS"; Filename: "{app}\deskflow-rs.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "DeskflowRS"; ValueData: """{app}\deskflow-rs.exe"" --minimized"; Flags: uninsdeletevalue; Tasks: startupicon

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Result := '';
  // Always stop and terminate running Deskflow RS processes BEFORE [Files] overwrites them
  Exec(ExpandConstant('{sys}\sc.exe'), 'stop DeskflowRSService', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(600);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM deskflow-rs-service.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM deskflow-rs.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(600);
  // Clean up any leftover pre-v0.3.0 per-user installation folder if present
  DelTree(ExpandConstant('{localappdata}\Programs\DeskflowRS'), True, True, True);
end;

[Run]
; Allow TCP port 24810 through Windows Firewall
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Deskflow RS"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Deskflow RS"" dir=in action=allow protocol=TCP localport=24810"; Flags: runhidden
; Always install and start LocalSystem background service (built-in, pre-login + Lock Screen + UAC)
Filename: "{sys}\sc.exe"; Parameters: "stop DeskflowRSService"; Flags: runhidden
Filename: "{sys}\sc.exe"; Parameters: "delete DeskflowRSService"; Flags: runhidden
Filename: "{sys}\sc.exe"; Parameters: "create DeskflowRSService binPath= ""{app}\deskflow-rs-service.exe"" start= auto DisplayName= ""Deskflow RS Service"""; Flags: runhidden
Filename: "{sys}\sc.exe"; Parameters: "description DeskflowRSService ""Deskflow RS background sharing and bidirectional language sync service"""; Flags: runhidden
Filename: "{sys}\sc.exe"; Parameters: "failure DeskflowRSService reset= 60 actions= restart/2000/restart/2000/restart/5000"; Flags: runhidden
Filename: "{sys}\sc.exe"; Parameters: "start DeskflowRSService"; Flags: runhidden
; Launch GUI after install (normal or silent auto-update)
Filename: "{app}\deskflow-rs.exe"; Description: "Launch Deskflow RS"; Flags: nowait postinstall skipifsilent
Filename: "{app}\deskflow-rs.exe"; Flags: nowait; Check: WizardSilent

[UninstallRun]
Filename: "{sys}\sc.exe"; Parameters: "stop DeskflowRSService"; Flags: runhidden
Filename: "{sys}\sc.exe"; Parameters: "delete DeskflowRSService"; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Deskflow RS"""; Flags: runhidden

[UninstallDelete]
Type: filesandordirs; Name: "{autopf}\DeskflowRS"
