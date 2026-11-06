; Atoma for Windows: the app, the daemon and the MCP shim. Contract: docs/DESKTOP.md
; ("Installer"). Build it with scripts\build-installer.ps1, which passes the workspace version.

#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z, or build with scripts\build-installer.ps1
#endif
; Release builds of the workspace (atomad, atoma-mcp, atoma) and of the app.
#ifndef Bin
  #define Bin "..\target\release"
#endif
#ifndef AppBin
  #define AppBin "..\apps\desktop\src-tauri\target\release"
#endif
; The Visual C++ runtime folder: VC\Redist\MSVC\<version>\x64\Microsoft.VC14x.CRT.
#ifndef Crt
  #error Pass /DCrt=<VC\Redist\MSVC\<version>\x64\Microsoft.VC14x.CRT>, or build with scripts\build-installer.ps1
#endif

#define WizardImages "images\wizard-202.png,images\wizard-336.png,images\wizard-430.png,images\wizard-534.png"
#define WizardSmallImages "images\wizard-small-58.png,images\wizard-small-97.png,images\wizard-small-124.png,images\wizard-small-159.png"

[Setup]
AppId={{0B923C6E-232C-45FF-94E0-E4CB179EA2B1}
AppName=Atoma
AppVersion={#AppVersion}
AppPublisher=inspectsoftware
AppPublisherURL=https://github.com/inspectsoftware/Atoma
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\Atoma
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; 1903, the first Windows with DirectML.dll, which atomad imports.
MinVersion=10.0.18362
WizardStyle=modern dynamic windows11
; The same images in dark mode (the DynamicDark ones default to Inno Setup's own).
WizardImageFile={#WizardImages}
WizardImageFileDynamicDark={#WizardImages}
WizardSmallImageFile={#WizardSmallImages}
WizardSmallImageFileDynamicDark={#WizardSmallImages}
SetupIconFile=..\apps\desktop\src-tauri\icons\icon.ico
UninstallDisplayIcon={app}\Atoma.exe
UninstallDisplayName=Atoma
OutputDir=..\dist
OutputBaseFilename=Atoma-Setup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: addtopath; Description: "Add atomad, atoma-mcp and the atoma CLI to PATH, for terminals"; GroupDescription: "Command line:"
; Per-user installs only: an all-users Setup runs elevated and must not run the user's claude or
; write their files as admin (the app's Settings connects them instead). checkedonce unticks them
; on upgrades, so Setup never re-adds what Settings removed; unticked, nothing is removed.
Name: claudedesktop; Description: "Claude Desktop (restart it afterwards)"; GroupDescription: "Connect Atoma to:"; Flags: checkedonce; Check: not IsAdminInstallMode
Name: claudecode; Description: "Claude Code"; GroupDescription: "Connect Atoma to:"; Flags: checkedonce; Check: ClaudeCodeFound and not IsAdminInstallMode
Name: autostart; Description: "Start the Atoma daemon when I sign in"; GroupDescription: "Background:"; Flags: unchecked

[Files]
Source: "{#AppBin}\Atoma.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\atomad.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\atoma-mcp.exe"; DestDir: "{app}"; Flags: ignoreversion
; The CLI has a folder of its own: atoma.exe and the app's Atoma.exe are one file name
; on Windows. On PATH it comes before {app}, so "atoma" in a terminal is the CLI.
Source: "{#Bin}\atoma.exe"; DestDir: "{app}\cli"; Flags: ignoreversion
; The VC++ runtime atomad and atoma-mcp import (Atoma.exe links it statically).
; Next to them it is found first and needs no admin rights or vc_redist.
Source: "{#Crt}\vcruntime140.dll"; DestDir: "{app}"
Source: "{#Crt}\vcruntime140_1.dll"; DestDir: "{app}"
Source: "{#Crt}\msvcp140.dll"; DestDir: "{app}"
Source: "{#Crt}\msvcp140_1.dll"; DestDir: "{app}"
Source: "{#Crt}\vcruntime140.dll"; DestDir: "{app}\cli"
Source: "{#Crt}\vcruntime140_1.dll"; DestDir: "{app}\cli"
Source: "{#Crt}\msvcp140.dll"; DestDir: "{app}\cli"
Source: "{#Crt}\msvcp140_1.dll"; DestDir: "{app}\cli"
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
; The example plugins and the WIT they implement: the daemon needs neither (both are built in),
; but without the repo they are how "node plugins\examples\install.mjs" installs an example.
Source: "..\plugins\examples\*"; DestDir: "{app}\plugins\examples"; Flags: ignoreversion recursesubdirs
Source: "..\wit\atoma-plugin.wit"; DestDir: "{app}\wit"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Atoma"; Filename: "{app}\Atoma.exe"
Name: "{autodesktop}\Atoma"; Filename: "{app}\Atoma.exe"; Tasks: desktopicon

[Registry]
; The value the app's "Start with Windows" switch writes, so either one can turn it off.
Root: HKCU; Subkey: "{code:RunKey}"; ValueType: string; ValueName: "Atoma"; ValueData: """{app}\Atoma.exe"" --start-daemon"; Tasks: autostart

[Run]
Filename: "{app}\Atoma.exe"; Description: "{cm:LaunchProgram,Atoma}"; Flags: nowait postinstall skipifsilent; Check: WebView2Installed

[Code]
#include "path.iss"

const
  WebView2Key = 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2Page = 'https://developer.microsoft.com/microsoft-edge/webview2/';

{ The brain's folder, found as the app and the daemon find it. }
function DataDir: String;
begin
  Result := GetEnv('ATOMA_HOME');
  if Result = '' then
    Result := ExpandConstant('{userappdata}\Atoma');
end;

{ HKCU Run key; ATOMA_RUN_KEY (another HKCU subkey) keeps tests off the real one, as in the app. }
function RunKey(Param: String): String;
begin
  Result := GetEnv('ATOMA_RUN_KEY');
  if Result = '' then
    Result := 'Software\Microsoft\Windows\CurrentVersion\Run';
end;

function HasWebView2(Root: Integer): Boolean;
var
  Version: String;
begin
  Result := RegQueryStringValue(Root, WebView2Key, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0');
end;

function WebView2Installed: Boolean;
begin
  Result := HasWebView2(HKLM32) or HasWebView2(HKCU);
end;

{ claude on PATH in a form Windows runs, as the app looks for it. }
function ClaudeCodeFound: Boolean;
var
  Dirs: TArrayOfString;
  I: Integer;
begin
  Dirs := StringSplit(GetEnv('PATH'), [';'], stExcludeEmpty);
  for I := 0 to GetArrayLength(Dirs) - 1 do
    if FileExists(AddBackslash(Dirs[I]) + 'claude.exe') or FileExists(AddBackslash(Dirs[I]) + 'claude.cmd') or FileExists(AddBackslash(Dirs[I]) + 'claude.bat') then begin
      Result := True;
      exit;
    end;
  Result := False;
end;

function InitializeSetup: Boolean;
var
  Code: Integer;
begin
  if not WebView2Installed and (SuppressibleMsgBox(
      'Atoma draws its window with the Microsoft Edge WebView2 Runtime, which is not installed.' #13#10#13#10 +
      'Setup will continue: the daemon and your AI apps'' connection work without it. To open the Atoma app, ' +
      'install the Evergreen Bootstrapper from Microsoft''s WebView2 page.' #13#10#13#10 + 'Open that page now?',
      mbConfirmation, MB_YESNO, IDNO) = IDYES) then
    ShellExecAsOriginalUser('open', WebView2Page, '', '', SW_SHOWNORMAL, ewNoWait, Code);
  Result := True;
end;

{ Ends the processes with these names that run from the install folder. }
procedure EndFromApp(Names: TArrayOfString);
var
  Locator, Wmi, Procs, P: Variant;
  Where, Exe: String;
  I: Integer;
begin
  for I := 0 to GetArrayLength(Names) - 1 do begin
    if Where <> '' then
      Where := Where + ' OR ';
    Where := Where + 'Name = ''' + Names[I] + '''';
  end;
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Wmi := Locator.ConnectServer('.', 'root\CIMV2');
    Procs := Wmi.ExecQuery('SELECT ExecutablePath FROM Win32_Process WHERE ' + Where);
    for I := 0 to Procs.Count - 1 do begin
      P := Procs.ItemIndex(I);
      if not VarIsNull(P.ExecutablePath) then begin
        Exe := P.ExecutablePath;
        if SameDir(ExtractFileDir(Exe), ExpandConstant('{app}')) then begin
          Log('Ending ' + Exe);
          P.Terminate();
        end;
      end;
    end;
  except
    Log('Could not list Atoma processes: ' + GetExceptionMessage);
  end;
end;

{ Closes the app and the shims MCP clients run from here (so none restarts the daemon), then
  stops the daemon cleanly (open sessions get their digest), then ends anything left. }
procedure StopAtoma;
var
  Daemon: String;
  Code: Integer;
begin
  EndFromApp(['Atoma.exe', 'atoma-mcp.exe']);
  Daemon := ExpandConstant('{app}\atomad.exe');
  { No daemon.addr means no daemon runs, and "stop" would create the data folder. }
  if FileExists(Daemon) and FileExists(DataDir + '\daemon.addr') then
    ExecAndLogOutput(Daemon, 'stop', '', SW_HIDE, ewWaitUntilTerminated, Code, nil);
  EndFromApp(['atomad.exe']);
  { TerminateProcess returns before the exe files are released. }
  Sleep(500);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopAtoma;
  Result := '';
end;

{ Atoma.exe <Flag>, telling the user what failed and how to fix it. }
procedure Connect(Flag, Client: String);
var
  Output: TExecOutput;
  Code: Integer;
  Why: String;
begin
  WizardForm.StatusLabel.Caption := 'Connecting ' + Client + '...';
  if ExecAndCaptureOutput(ExpandConstant('{app}\Atoma.exe'), Flag, '', SW_HIDE, ewWaitUntilTerminated, Code, Output) then begin
    if Code = 0 then begin
      Log(Client + ': ' + StringJoin(' ', Output.StdOut));
      exit;
    end;
    Why := StringJoin(#13#10, Output.StdErr);
  end else
    Why := SysErrorMessage(Code);
  Log(Client + ' failed: ' + Why);
  SuppressibleMsgBox('Could not connect ' + Client + '.' #13#10#13#10 + Why + #13#10#13#10 +
    'You can connect it later in Atoma, under Settings.', mbError, MB_OK, IDOK);
end;

var
  TasksShown: Boolean;

{ Upgrades start from the last install's ticks, but Settings may have turned autostart off since:
  untick it when its Run value is gone, unless /TASKS or /MERGETASKS names it. Only on the first
  visit (silent runs pass through too), so a tick the user sets survives Back. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID <> wpSelectTasks) or TasksShown then
    exit;
  TasksShown := True;
  if not RegValueExists(HKCU, RunKey(''), 'Atoma') and
      (Pos('autostart', Lowercase(ExpandConstant('{param:tasks|}{param:mergetasks|}'))) = 0) then
    WizardSelectTasks('!autostart');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep <> ssPostInstall then
    exit;
  { The cli folder first, then the app folder (re-added after it, also on upgrades from builds
    without the CLI), so "atoma" in a terminal finds the CLI before Atoma.exe. }
  RemoveFromUserPath(ExpandConstant('{app}\cli'));
  RemoveFromUserPath(ExpandConstant('{app}'));
  if WizardIsTaskSelected('addtopath') then begin
    AddToUserPath(ExpandConstant('{app}\cli'));
    AddToUserPath(ExpandConstant('{app}'));
  end;
  if WizardIsTaskSelected('claudedesktop') then
    Connect('--connect-claude-desktop', 'Claude Desktop');
  if WizardIsTaskSelected('claudecode') then
    Connect('--connect-claude-code', 'Claude Code');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  App, Run, WebView: String;
  Code: Integer;
begin
  App := ExpandConstant('{app}');
  if CurUninstallStep = usUninstall then begin
    { Unregister this install's shim, or Claude keeps starting the deleted exe. Before stopping:
      claude's health check starts the shim, which may start the daemon. Skipped when elevated,
      which must not run the user's claude; Setup connects only per-user installs. }
    if not IsAdminInstallMode and not ExecAndLogOutput(App + '\Atoma.exe',
        '--disconnect-claude-desktop --disconnect-claude-code', '', SW_HIDE, ewWaitUntilTerminated, Code, nil) then
      Log('Could not disconnect Claude: ' + SysErrorMessage(Code));
    StopAtoma;
    RemoveFromUserPath(App + '\cli');
    RemoveFromUserPath(App);
    { Only this install's value: the app may have set it for another copy. }
    if RegQueryStringValue(HKCU, RunKey(''), 'Atoma', Run) and (Pos(Lowercase(App) + '\', Lowercase(Run)) > 0) then
      RegDeleteValue(HKCU, RunKey(''), 'Atoma');
  end;
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent and DirExists(DataDir) then begin
    WebView := ExpandConstant('{localappdata}\com.inspectsoftware.atoma');
    if TaskDialogMsgBox('Also delete your Atoma brain?',
        'It holds everything your agents remembered: memories, sessions, snapshots and settings, in' #13#10 + DataDir,
        { Yes, the first and default button, keeps it. }
        mbConfirmation, MB_YESNO, ['&Keep it' #10 'Pick up where you left off if you install Atoma again.',
        '&Delete it' #10 'This cannot be undone.'], 0) = IDNO then begin
      DelTree(DataDir, True, True, True);
      DelTree(WebView, True, True, True);
    end;
  end;
end;
