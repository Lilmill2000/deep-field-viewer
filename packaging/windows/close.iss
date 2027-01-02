{ Part of the [Code] of packaging\installer.iss: Deep Field Viewer itself is closed before its files are replaced, and
  nobody else.

  Inno Setup's own way (CloseApplications) closes everybody who has one of the files open, in a silent install without a
  word. That needn't be us: whatever looks at programs as they start, or copies or checks files, has ours open for a
  moment. And to a program on a console Windows' Restart Manager sends Ctrl+C, which all others on that console get, too.
  So an update over an installed program ended the agent of GitHub's machines, and with it the machine (2027-01-02).

  Here the Restart Manager is asked who has our programs open, and is then given only those of them that are our programs. }

type
  TNumbers = array of Longword;

const
  { RM_PROCESS_INFO in numbers of 32 bits: the process and when it began (3), two names (256 and 64 letters), what it is,
    and three more. }
  InfoSize = 167;
  InfoKind = 163;
  MainWindow = 1;
  OtherWindow = 2;

function RmStartSession(var Session: Longword; Flags: Longword; Key: String): Longword;
  external 'RmStartSession@rstrtmgr.dll stdcall';
function RmEndSession(Session: Longword): Longword;
  external 'RmEndSession@rstrtmgr.dll stdcall';
function RmRegisterFiles(Session, Count: Longword; Files: TArrayOfString; NoProcesses, None, NoServices, None2: Longword): Longword;
  external 'RmRegisterResources@rstrtmgr.dll stdcall';
function RmRegisterProcesses(Session, NoFiles, None, Count: Longword; Processes: TNumbers; NoServices, None2: Longword): Longword;
  external 'RmRegisterResources@rstrtmgr.dll stdcall';
function RmGetList(Session: Longword; var Needed, Count: Longword; Infos: TNumbers; var Why: Longword): Longword;
  external 'RmGetList@rstrtmgr.dll stdcall';
function RmShutdown(Session, Flags, Progress: Longword): Longword;
  external 'RmShutdown@rstrtmgr.dll stdcall';
function OpenProcess(Access, Inherit, Id: Longword): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function QueryFullProcessImageName(Process: THandle; Flags: Longword; Name: String; var Size: Longword): Longword;
  external 'QueryFullProcessImageNameW@kernel32.dll stdcall';
function TerminateProcess(Process: THandle; Code: Longword): Longword;
  external 'TerminateProcess@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): Longword;
  external 'CloseHandle@kernel32.dll stdcall';

function NewSession(var Session: Longword): Boolean;
var
  Key: String;
begin
  SetLength(Key, 64);
  Result := RmStartSession(Session, 0, Key) = 0;
end;

{ The name of the process's program, without its folder; with Ends the process is ended if that is its name. }
function ProgramOf(Id: Longword; Ends: String): String;
var
  Process: THandle;
  Size: Longword;
begin
  Result := '';
  { PROCESS_QUERY_LIMITED_INFORMATION, and PROCESS_TERMINATE }
  if Ends = '' then Process := OpenProcess($1000, 0, Id) else Process := OpenProcess($1001, 0, Id);
  if Process = 0 then exit;
  Size := 1024;
  SetLength(Result, Size);
  if QueryFullProcessImageName(Process, 0, Result, Size) = 0 then Size := 0;
  Result := ExtractFileName(Copy(Result, 1, Size));
  if (Ends <> '') and (CompareText(Result, Ends) = 0) then TerminateProcess(Process, 1);
  CloseHandle(Process);
end;

{ How many of our programs run from this folder: those with a window, as the Restart Manager wants them named, and the
  numbers of the console helpers. }
function Ours(var Windows, Helpers: TNumbers): Integer;
var
  Session, Needed, Count, Why: Longword;
  Files: TArrayOfString;
  Infos: TNumbers;
  Name: String;
  I, N: Integer;
begin
  Result := 0;
  SetArrayLength(Windows, 0);
  SetArrayLength(Helpers, 0);
  if not NewSession(Session) then exit;
  Files := [ExpandConstant('{app}\{#AppExe}'), ExpandConstant('{app}\{#AppCom}')];
  Count := 100;
  SetArrayLength(Infos, Count * InfoSize);
  if (RmRegisterFiles(Session, 2, Files, 0, 0, 0, 0) <> 0) or (RmGetList(Session, Needed, Count, Infos, Why) <> 0) then Count := 0;
  RmEndSession(Session);
  for I := 0 to Count - 1 do begin
    Name := ProgramOf(Infos[I * InfoSize], '');
    if (CompareText(Name, '{#AppExe}') <> 0) and (CompareText(Name, '{#AppCom}') <> 0) then begin
      Log('Has our program open, and is left alone: ' + Name);
      continue;
    end;
    Result := Result + 1;
    if CompareText(Name, '{#AppCom}') = 0 then begin
      N := GetArrayLength(Helpers);
      SetArrayLength(Helpers, N + 1);
      Helpers[N] := Infos[I * InfoSize];
    end else if (Infos[I * InfoSize + InfoKind] = MainWindow) or (Infos[I * InfoSize + InfoKind] = OtherWindow) then begin
      N := GetArrayLength(Windows);
      SetArrayLength(Windows, N + 3);
      Windows[N] := Infos[I * InfoSize];
      Windows[N + 1] := Infos[I * InfoSize + 1];
      Windows[N + 2] := Infos[I * InfoSize + 2];
    end;
  end;
end;

{ A window is closed as when Windows shuts down. A conversion stops by itself, and takes away what it has half written, when
  the helper that it was started by is gone. What goes on all the same Setup finds in use, and says so. }
procedure CloseOurs(Windows, Helpers: TNumbers);
var
  Session: Longword;
  I: Integer;
begin
  for I := 0 to GetArrayLength(Helpers) - 1 do ProgramOf(Helpers[I], '{#AppCom}');
  if (GetArrayLength(Windows) > 0) and NewSession(Session) then begin
    if RmRegisterProcesses(Session, 0, 0, GetArrayLength(Windows) div 3, Windows, 0, 0) = 0 then
      Log(Format('Our windows are closed: %d', [RmShutdown(Session, 0, 0)]));
    RmEndSession(Session);
  end;
  for I := 1 to 50 do begin
    if Ours(Windows, Helpers) = 0 then exit;
    Sleep(100);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Windows, Helpers: TNumbers;
begin
  Result := '';
  if Ours(Windows, Helpers) = 0 then exit;
  if not WizardSilent and (MsgBox('{#AppName} is open. Setup will close it now.', mbInformation, MB_OKCANCEL) <> IDOK) then
    Result := '{#AppName} is still open. Please close it, and then go on.'
  else
    CloseOurs(Windows, Helpers);
end;
