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
; Closes a running App Manager before files are replaced.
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

[Run]
Filename: "{app}\app-manager.exe"; Description: "{cm:LaunchProgram,App Manager}"; Flags: nowait postinstall skipifsilent

; Settings, database and corrections in %LOCALAPPDATA%\AppManager are kept on
; uninstall, so a reinstall picks them up again.
