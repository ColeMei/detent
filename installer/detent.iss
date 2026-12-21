; Detent per-user installer (Phase 4 A4, docs/phase-4-plan.md "Packaging decision").
; Build with tools\build-installer.ps1, which passes AppVersion and builds the release binaries.
; Installs to %LOCALAPPDATA%\Programs\Detent without admin rights. Settings stay in
; %LOCALAPPDATA%\detent (also kept on uninstall). Never touches Bluetooth pairings.

#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z (tools\build-installer.ps1 does)
#endif
#define Bin "..\target\release"

[Setup]
AppId={{F3303B2C-7CC9-4D8E-88E8-E8A99D43D6E4}
AppName=Detent
AppVersion={#AppVersion}
AppVerName=Detent {#AppVersion}
; Publisher: the author's handle (Phase 5 R5).
AppPublisher=ColeMei
AppCopyright=Copyright (c) 2026 ColeMei. MIT OR Apache-2.0.
AppComments=Hardware volume and input for Marshall speakers, from the tray.
VersionInfoDescription=Detent setup
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=
DefaultDirName={userpf}\Detent
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\target\installer
OutputBaseFilename=Detent-Setup-{#AppVersion}
SetupIconFile=..\design\icons\app\detent.ico
UninstallDisplayIcon={app}\detent.ico
UninstallDisplayName=Detent
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; The agent is stopped with `detent quit` before files are replaced (see [Code]).
CloseApplications=no
RestartApplications=no

[Files]
Source: "{#Bin}\detent-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\detent-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\detent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\design\icons\app\detent.ico"; DestDir: "{app}"; Flags: ignoreversion
; Licences: Detent's own and every shipped third-party crate's (tools\third-party.ps1).
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; `--start` starts the agent without a console window; `--show` then opens the panel
; (or setup when no speaker is added yet).
Name: "{userprograms}\Detent"; Filename: "{app}\detent-gui.exe"; Parameters: "--start --show"; \
  IconFilename: "{app}\detent.ico"; Comment: "Hardware volume and input for Marshall speakers"

[Run]
Filename: "{app}\detent-gui.exe"; Parameters: "--start --show"; Description: "Start Detent"; \
  Flags: nowait postinstall

[UninstallRun]
Filename: "{app}\detent.exe"; Parameters: "quit"; Flags: runhidden waituntilterminated; \
  RunOnceId: "QuitDetent"

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  RunValue = 'Detent';

{ Stops a running agent (from an older install or a development build) so its files can be
  replaced and the new one can take the per-user pipe. `detent quit` never starts one. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  ExtractTemporaryFile('detent.exe');
  if Exec(ExpandConstant('{tmp}\detent.exe'), 'quit', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Sleep(1500);
end;

{ Autostart was on (for another copy, or the older command): point it at this install. Never
  turns it on by itself; Settings does that. }
procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and RegValueExists(HKCU, RunKey, RunValue) then
    RegWriteStringValue(HKCU, RunKey, RunValue, '"' + ExpandConstant('{app}') + '\detent-gui.exe" --start');
end;

{ Removes the sign-in entry if it starts this install; leaves one for another copy alone. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Command: String;
begin
  if (CurUninstallStep = usPostUninstall) and RegQueryStringValue(HKCU, RunKey, RunValue, Command) then
    if Pos(Lowercase(ExpandConstant('{app}')), Lowercase(Command)) > 0 then
      RegDeleteValue(HKCU, RunKey, RunValue);
end;
