#ifndef MyAppVersion
  #define MyAppVersion "0.1.1"
#endif

[Setup]
AppId={{8F3B5C1E-9A4D-4E2B-8C7A-1D2E3F4A5B6C}
AppName=darwinite
AppVersion={#MyAppVersion}
AppPublisher=JOJIN JOHN
AppPublisherURL=https://github.com/jojin1709/darwinite
AppSupportURL=https://github.com/jojin1709/darwinite/issues
DefaultDirName={localappdata}\Programs\darwinite
DefaultGroupName=darwinite
PrivilegesRequired=lowest
ChangesEnvironment=yes
LicenseFile=..\LICENSE
OutputDir=..\target
OutputBaseFilename=darwinite-Setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "..\target\x86_64-pc-windows-gnu\release\darwinite.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-gnu\release\darwinite-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-gnu\release\wsm-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Darwinite"; Filename: "{app}\darwinite-gui.exe"
Name: "{userdesktop}\Darwinite"; Filename: "{app}\darwinite-gui.exe"

[Tasks]
Name: "autoinit"; Description: "Download & initialize macOS Runtime Engine now"; GroupDescription: "Post-install setup:"

[Run]
Filename: "{app}\darwinite-gui.exe"; Parameters: "--auto-init"; Description: "Launch Darwinite and initialize macOS Runtime Engine"; Flags: nowait postinstall skipifsilent; Tasks: autoinit

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Check: NeedsAddPath(ExpandConstant('{app}'))

[Code]
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Param) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;
