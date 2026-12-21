; Inno Setup script for the App Manager installer (app-manager-<version>-setup.exe).
; Built by package.ps1, which passes the defines below:
;   ISCC /DAppVersion=0.1.0 /DAppVersionNumeric=0.1.0.0 /DSourceExe=... /DOutputDir=... app-manager.iss
;
; Installs for the current user by default (no admin prompt, into
; %LOCALAPPDATA%\Programs\App Manager); the first page offers "all users".
; Silent install: app-manager-<version>-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART

#ifndef AppVersion
  #error AppVersion is not defined
#endif
#ifndef AppVersionNumeric
  #define AppVersionNumeric "0.0.0.0"
#endif
#define RepoRoot AddBackslash(SourcePath) + "..\.."
#ifndef SourceExe
  #define SourceExe RepoRoot + "\target\release\app-manager.exe"
#endif
#ifndef OutputDir
  #define OutputDir RepoRoot + "\dist"
#endif
#define AppUrl "https://github.com/j-loewen/app-manager"

[Setup]
; Never change AppId: it ties installs, updates and the uninstaller together.
AppId={{59E33F93-055A-4EB9-8DD1-71E3F823AE1D}
AppName=App Manager
AppVersion={#AppVersion}
AppVerName=App Manager {#AppVersion}
AppPublisher=j-loewen
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}/issues
AppUpdatesURL={#AppUrl}/releases
VersionInfoVersion={#AppVersionNumeric}
VersionInfoProductName=App Manager
DefaultDirName={autopf}\App Manager
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
SetupIconFile={#RepoRoot}\crates\app\app-icon.ico
UninstallDisplayIcon={app}\app-manager.exe
UninstallDisplayName=App Manager
OutputDir={#OutputDir}
OutputBaseFilename=app-manager-{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Closes a running App Manager before files are replaced. App Manager hides
; to the tray when asked to close, so PrepareToInstall and UninstallRun ask
; it to exit with --quit first.
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\App Manager"; Filename: "{app}\app-manager.exe"
Name: "{autodesktop}\App Manager"; Filename: "{app}\app-manager.exe"; Tasks: desktopicon

[Registry]
; Created by "Start with Windows" in the app's settings; removed on uninstall.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "AppManager"; Flags: uninsdeletevalue dontcreatekey

[UninstallRun]
Filename: "{app}\app-manager.exe"; Parameters: "--quit"; Flags: runhidden waituntilterminated; RunOnceId: "QuitAppManager"

[Run]
Filename: "{app}\app-manager.exe"; Description: "{cm:LaunchProgram,App Manager}"; Flags: nowait postinstall skipifsilent
; App Manager's self-update runs Setup silently with /RELAUNCH=1: start it again.
Filename: "{app}\app-manager.exe"; Flags: nowait runasoriginaluser; Check: ShouldRelaunch

; Settings, database and corrections in %LOCALAPPDATA%\AppManager are kept on
; uninstall, so a reinstall picks them up again.

[Code]
// Asks a running App Manager to exit before its files are replaced. Only
// versions that write the instance file know --quit; an older one would
// open a window instead, so it is left to CloseApplications.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Exe: String;
  Code: Integer;
begin
  Exe := ExpandConstant('{app}\app-manager.exe');
  if FileExists(Exe) and FileExists(ExpandConstant('{localappdata}\AppManager\data\instance')) then
    Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;

function ShouldRelaunch: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;
