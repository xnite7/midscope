; midscope setup wizard (Inno Setup). Installs for the current user only:
; no admin prompt, and midscope can keep updating itself in place.
#define Ver GetEnv("MIDSCOPE_VERSION")

[Setup]
AppId={{B6E2D4E0-6D1C-4E9A-9C55-6D1D5C0F7A11}
AppName=midscope
AppVersion={#Ver}
AppVerName=midscope {#Ver}
AppPublisher=midnite
AppPublisherURL=https://github.com/xnite7/midscope
DefaultDirName={localappdata}\Programs\midscope
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=midscope-setup
SetupIconFile=..\assets\midscope.ico
UninstallDisplayIcon={app}\midscope.exe
UninstallDisplayName=midscope
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64

[Tasks]
Name: "autostart"; Description: "Start midscope with Windows"
Name: "desktopicon"; Description: "Desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\midscope.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\midscope"; Filename: "{app}\midscope.exe"
Name: "{userdesktop}\midscope"; Filename: "{app}\midscope.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "midscope"; ValueData: """{app}\midscope.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\midscope.exe"; Description: "Start midscope now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Stop it, then put Windows settings back (boost and the match power plan).
Filename: "{sys}\taskkill.exe"; Parameters: "/im midscope.exe /f"; Flags: runhidden; RunOnceId: "stop"
Filename: "{app}\midscope.exe"; Parameters: "--unboost"; Flags: runhidden waituntilterminated; RunOnceId: "unboost"

[UninstallDelete]
Type: filesandordirs; Name: "{app}"

[Code]
// A running copy would lock the exe: close it before copying.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  R: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/im midscope.exe /f', '', SW_HIDE, ewWaitUntilTerminated, R);
  Sleep(400);
  Result := '';
end;
