{ The user PATH (HKCU\Environment, value Path): entries compare case-insensitively and ignore a
  trailing backslash; other entries keep their text and order. Included by AgentSuite.iss and
  path-test.iss. }

const
  EnvKey = 'Environment';
  WM_SETTINGCHANGE = $1A;
  SMTO_ABORTIFHUNG = 2;

function SendTextMessageTimeout(Wnd: HWND; Msg: UINT; WParam: UINT_PTR; LParam: String; Flags, Timeout: UINT; var Res: UINT_PTR): UINT_PTR;
  external 'SendMessageTimeoutW@user32.dll stdcall';

function SameDir(A, B: String): Boolean;
begin
  Result := CompareText(RemoveBackslashUnlessRoot(Trim(A)), RemoveBackslashUnlessRoot(Trim(B))) = 0;
end;

function PathHasDir(Path, Dir: String): Boolean;
var
  Entries: TArrayOfString;
  I: Integer;
begin
  Entries := StringSplit(Path, [';'], stExcludeEmpty);
  for I := 0 to GetArrayLength(Entries) - 1 do
    if SameDir(Entries[I], Dir) then begin
      Result := True;
      exit;
    end;
  Result := False;
end;

{ Path with Dir appended, unless it already has it. }
function PathWithDir(Path, Dir: String): String;
begin
  Result := Path;
  if PathHasDir(Path, Dir) then
    exit;
  if (Result <> '') and (Result[Length(Result)] <> ';') then
    Result := Result + ';';
  Result := Result + Dir;
end;

{ Path without the entries equal to Dir. }
function PathWithoutDir(Path, Dir: String): String;
var
  Entries, Kept: TArrayOfString;
  I, N: Integer;
begin
  Entries := StringSplit(Path, [';'], stAll);
  SetArrayLength(Kept, GetArrayLength(Entries));
  N := 0;
  for I := 0 to GetArrayLength(Entries) - 1 do
    if not SameDir(Entries[I], Dir) then begin
      Kept[N] := Entries[I];
      N := N + 1;
    end;
  SetArrayLength(Kept, N);
  Result := StringJoin(';', Kept);
end;

{ Tells Explorer (and so new terminals) that the environment changed. }
procedure BroadcastEnvironment;
var
  Res: UINT_PTR;
begin
  SendTextMessageTimeout(HWND_BROADCAST, WM_SETTINGCHANGE, 0, 'Environment', SMTO_ABORTIFHUNG, 5000, Res);
end;

procedure AddToUserPath(Dir: String);
var
  Path: String;
begin
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', Path) then
    Path := '';
  if PathHasDir(Path, Dir) then
    exit;
  if RegWriteExpandStringValue(HKCU, EnvKey, 'Path', PathWithDir(Path, Dir)) then begin
    Log('Added ' + Dir + ' to the user PATH');
    BroadcastEnvironment;
  end;
end;

procedure RemoveFromUserPath(Dir: String);
var
  Path, Rest: String;
begin
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', Path) or not PathHasDir(Path, Dir) then
    exit;
  Rest := PathWithoutDir(Path, Dir);
  if Rest = '' then
    RegDeleteValue(HKCU, EnvKey, 'Path')
  else
    RegWriteExpandStringValue(HKCU, EnvKey, 'Path', Rest);
  Log('Removed ' + Dir + ' from the user PATH');
  BroadcastEnvironment;
end;
