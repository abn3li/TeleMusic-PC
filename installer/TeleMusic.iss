; Builds the installer: iscc installer\TeleMusic.iss (after cargo build --release and a copy of
; the exe in dist\). It installs for this Windows user only, so it never asks for an administrator.
; A test copy gets another id: iscc /DId=... /DName=...
#define Version GetVersionNumbersString("..\dist\TeleMusic.exe")
#define Short GetStringFileInfo("..\dist\TeleMusic.exe", "ProductVersion")
#ifndef Id
  #define Id "7C1C2E9B-6B0B-4B57-9A3C-5D0C6F1E8A42"
#endif
#ifndef Name
  #define Name "TeleMusic"
#endif

[Setup]
AppId={{{#Id}}
AppName={#Name}
AppVersion={#Short}
VersionInfoVersion={#Version}
AppPublisher=abn3li
AppPublisherURL=https://github.com/abn3li/TeleMusic-PC
DefaultDirName={localappdata}\Programs\{#Name}
DefaultGroupName={#Name}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile=..\LICENSE
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\TeleMusic.exe
OutputDir=..\dist
OutputBaseFilename=TeleMusic-Setup-{#Short}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "ar"; MessagesFile: "compiler:Languages\Arabic.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\dist\TeleMusic.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\assets\webview2\LICENSE.txt"; DestDir: "{app}"; DestName: "WebView2Loader-LICENSE.txt"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion

[Icons]
Name: "{group}\{#Name}"; Filename: "{app}\TeleMusic.exe"
Name: "{autodesktop}\{#Name}"; Filename: "{app}\TeleMusic.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\TeleMusic.exe"; Description: "{cm:LaunchProgram,TeleMusic}"; Flags: nowait postinstall skipifsilent
; An update the user asked for in the app opens it again.
Filename: "{app}\TeleMusic.exe"; Flags: nowait; Check: Updating
; The library, playlists and downloads stay when TeleMusic is uninstalled.

[Code]
function Updating: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:UPDATE|0}') = '1');
end;
