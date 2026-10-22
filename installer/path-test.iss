; Checks the PATH helpers in path.iss without touching the registry. It installs nothing:
;   ISCC installer\path-test.iss
;   dist\path-test.exe /VERYSILENT /SUPPRESSMSGBOXES /LOG=path-test.log
; Exit code 0 means every check passed; 1 means one failed, and the log names it.

[Setup]
AppName=AgentSuite PATH test
AppVersion=0
CreateAppDir=no
Uninstallable=no
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=path-test

[Code]
#include "path.iss"

var
  Failed: Boolean;

procedure Expect(Got, Want: String);
begin
  if Got <> Want then begin
    Log('FAIL: got "' + Got + '", want "' + Want + '"');
    Failed := True;
  end;
end;

function InitializeSetup: Boolean;
begin
  Expect(PathWithDir('', 'C:\A'), 'C:\A');
  Expect(PathWithDir('C:\X', 'C:\A'), 'C:\X;C:\A');
  Expect(PathWithDir('C:\X;', 'C:\A'), 'C:\X;C:\A');
  Expect(PathWithDir('C:\X;c:\a\;D', 'C:\A'), 'C:\X;c:\a\;D');
  Expect(PathWithDir('C:\AB;C:\A\B', 'C:\A'), 'C:\AB;C:\A\B;C:\A');
  Expect(PathWithoutDir('C:\X;C:\A;D', 'C:\A'), 'C:\X;D');
  Expect(PathWithoutDir('C:\A', 'C:\A\'), '');
  Expect(PathWithoutDir('C:\X;%USERPROFILE%\bin;;c:\a\;D;', 'C:\A'), 'C:\X;%USERPROFILE%\bin;;D;');
  Expect(PathWithoutDir('C:\A;C:\X;C:\A', 'C:\A'), 'C:\X');
  Expect(PathWithoutDir('C:\AB;C:\A\B', 'C:\A'), 'C:\AB;C:\A\B');
  Expect(PathWithoutDir(PathWithDir('C:\X;D', 'C:\A'), 'C:\A'), 'C:\X;D');
  BroadcastEnvironment; { the user32 import must work }
  if Failed then
    Log('PATH checks failed')
  else
    Log('PATH checks passed');
  Result := not Failed;
end;
