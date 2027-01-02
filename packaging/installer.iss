; Inno Setup script for DeepFieldViewer-Setup.exe. Built by packaging\build.ps1,
; which passes /DAppVersion=x.y.z (the version of native\dfv_app\Cargo.toml).
; It holds two programs, for x86-64 and for Arm, and installs the one of the PC it
; runs on (P6-N3f): whoever downloads it needn't know which that is, and an x86-64
; program that an Arm PC has from before is replaced by Arm's own. X64Only leaves
; Arm's out, for a try.
; Installs for the current user, without an admin, or for everybody who asks for that. The AppId and the names are those
; of 1.1.0, the last version in Python, so that this one takes its place.

#ifndef AppVersion
  #error packaging\build.ps1 gives the version
#endif
#define AppName "Deep Field Viewer"
#define AppExe "Deep Field Viewer.exe"
#define AppCom "Deep Field Viewer.com"
#ifndef Dist
  #define Dist "..\build\dist\Deep Field Viewer"
#endif
#ifndef DistArm
  #define DistArm "..\build\dist\arm64\Deep Field Viewer"
#endif
#define AppKey "Software\Classes\Applications\Deep Field Viewer.exe"
#define ProgId "DeepFieldViewer"
; the kinds of picture that open, and their extensions (packaging\filetypes.py)
#include AddBackslash(SourcePath) + "windows\filetypes.iss"

[Setup]
AppId={{6F1C2B9E-4D7A-4E3B-9C8F-2A5D1E7B3C40}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
VersionInfoVersion={#AppVersion}
VersionInfoTextVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoCompany=Lilmill2000
VersionInfoDescription={#AppName} Setup
VersionInfoCopyright=MIT License
AppPublisher=Lilmill2000
AppPublisherURL=https://github.com/Lilmill2000/deep-field-viewer
AppSupportURL=https://github.com/Lilmill2000/deep-field-viewer/issues
AppUpdatesURL=https://github.com/Lilmill2000/deep-field-viewer/releases
; (For one user {localappdata}\Programs, as ever; for everybody Program Files.)
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
; (An Arm PC is one of these from Windows 11 on.)
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\build\release
OutputBaseFilename=DeepFieldViewer-{#AppVersion}-Setup
SetupIconFile=..\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
LicenseFile=..\LICENSE
#ifdef Plain
; nothing packed, so that packaging\check_package.py can look into it
Compression=none
InternalCompressLevel=none
#else
Compression=lzma2/ultra64
SolidCompression=yes
#endif
LZMAUseSeparateProcess=yes
WizardStyle=modern
ChangesAssociations=yes
; (Our own programs are closed by windows\close.iss. This would close whoever has one of the files open.)
CloseApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked
Name: "openwith"; Description: "Add to the ""Open with"" menu for image files (TIFF, PNG, JPEG, FITS, RAW and the rest)"; GroupDescription: "Explorer:"
Name: "thumbnails"; Description: "Show &thumbnails for files that Windows has none for (PSD, EXR, FITS, PDF and others)"; GroupDescription: "Explorer:"

[Files]
; each by its name: nothing else gets in
#ifdef X64Only
  #define OnX64 ""
#else
  #define OnX64 "; Check: not IsArm64"
#endif
Source: "{#Dist}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion{#OnX64}
Source: "{#Dist}\{#AppCom}"; DestDir: "{app}"; Flags: ignoreversion{#OnX64}
Source: "{#Dist}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion{#OnX64}
Source: "{#Dist}\licences.txt"; DestDir: "{app}"; Flags: ignoreversion{#OnX64}
; What makes the Explorer's thumbnails (docs\EXPLORER_THUMBNAILS.md). It has the version in its name, as the one
; of before may still be open when this one comes. It lies beside the app folder: the zip doesn't have it.
#define Thumbs "dfv_thumbs-" + AppVersion + ".dll"
Source: "{#Dist}\..\dfv_thumbs.dll"; DestDir: "{app}"; DestName: "{#Thumbs}"; Flags: ignoreversion; BeforeInstall: SetAside{#OnX64}
; (Arm's come last: all is packed in one piece, and who needs only the first files needn't unpack the rest.)
#ifndef X64Only
Source: "{#DistArm}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#DistArm}\{#AppCom}"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#DistArm}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#DistArm}\licences.txt"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#DistArm}\..\dfv_thumbs.dll"; DestDir: "{app}"; DestName: "{#Thumbs}"; Flags: ignoreversion; BeforeInstall: SetAside; Check: IsArm64
#endif

[InstallDelete]
; Python and its libraries, from 1.1.0 and before
Type: filesandordirs; Name: "{app}\_internal"

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; AppUserModelID: "DeepFieldViewer.Viewer"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon; AppUserModelID: "DeepFieldViewer.Viewer"

[Registry]
; (Uninstalling goes from the last line to the first: what is empty then goes, too.)
Root: HKA; Subkey: "Software\Classes\Applications"; Flags: uninsdeletekeyifempty; Tasks: openwith
Root: HKA; Subkey: "Software\RegisteredApplications"; Flags: uninsdeletekeyifempty; Tasks: openwith
; "Open with". These are 1.1.0's keys: who made that one the program for a kind of
; picture finds this one behind the same entry.
Root: HKA; Subkey: "{#AppKey}"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#AppName}"; Flags: uninsdeletekey; Tasks: openwith
Root: HKA; Subkey: "{#AppKey}\DefaultIcon"; ValueType: string; ValueData: """{app}\{#AppExe}"",0"; Tasks: openwith
Root: HKA; Subkey: "{#AppKey}\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExe}"" ""%1"""; Tasks: openwith
; Windows' settings, "Default apps": there the user can choose it. It never chooses itself.
Root: HKA; Subkey: "{#AppKey}\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#AppName}"; Tasks: openwith
Root: HKA; Subkey: "{#AppKey}\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Opens and converts pictures of every kind, very large ones too"; Tasks: openwith
Root: HKA; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "{#AppName}"; ValueData: "{#AppKey}\Capabilities"; Flags: uninsdeletevalue; Tasks: openwith
#define I
#sub OfKind
Root: HKA; Subkey: "Software\Classes\{#ProgId}.{#Kind[I]}"; ValueType: string; ValueData: "{#KindName[I]}"; Flags: uninsdeletekey; Tasks: openwith
; (no badge with the program's icon on the thumbnails)
Root: HKA; Subkey: "Software\Classes\{#ProgId}.{#Kind[I]}"; ValueType: string; ValueName: "TypeOverlay"; ValueData: ""; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\{#ProgId}.{#Kind[I]}\DefaultIcon"; ValueType: string; ValueData: """{app}\{#AppExe}"",0"; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\{#ProgId}.{#Kind[I]}\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExe}"" ""%1"""; Tasks: openwith
#endsub
#for {I = 0; I < Kinds; I++} OfKind
#sub OfExt
Root: HKA; Subkey: "Software\Classes\{#Ext[I]}"; Flags: uninsdeletekeyifempty; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\{#Ext[I]}\OpenWithList"; Flags: uninsdeletekeyifempty; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\{#Ext[I]}\OpenWithList\{#AppExe}"; Flags: uninsdeletekey; Tasks: openwith
Root: HKA; Subkey: "{#AppKey}\SupportedTypes"; ValueType: string; ValueName: "{#Ext[I]}"; ValueData: ""; Tasks: openwith
Root: HKA; Subkey: "{#AppKey}\Capabilities\FileAssociations"; ValueType: string; ValueName: "{#Ext[I]}"; ValueData: "{#ProgId}.{#Kind[ExtKind[I]]}"; Tasks: openwith
#endsub
#for {I = 0; I < Exts; I++} OfExt
; the window size and position that 1.1.0 remembered
Root: HKCU; Subkey: "Software\DeepFieldViewer"; Flags: uninsdeletekey dontcreatekey
; (What `thumbnails` has written down goes in [Code], and only once all is given back.)

[Run]
; All that is written for the thumbnails the program writes itself, here and for its setting: so it is
; given back the same way. (An uninstall runs this before it removes anything.)
Filename: "{app}\{#AppExe}"; Parameters: "thumbnails {code:Thumbnails}"; StatusMsg: "Setting up the thumbnails..."; Flags: runhidden
Filename: "{app}\{#AppExe}"; Description: "Start {#AppName} now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\{#AppExe}"; Parameters: "thumbnails off{code:ForEverybody}"; Flags: runhidden skipifdoesntexist; RunOnceId: "thumbnails"

[UninstallDelete]
; the window's place and last choices, cached previews, 1.1.0's error log
Type: filesandordirs; Name: "{localappdata}\DeepFieldViewer"
; what an update from 1.1.0 couldn't remove
Type: filesandordirs; Name: "{app}\_internal"
; where the thumbnails' DLL puts large files while it reads them; one may be there still if Windows ended it then
Type: filesandordirs; Name: "{%TEMP}\Deep Field Viewer thumbnails"

[Code]
#include AddBackslash(SourcePath) + "windows\thumbnails.iss"
#include AddBackslash(SourcePath) + "windows\close.iss"

function ForEverybody(Param: String): String;
begin
  if IsAdminInstallMode then Result := ' --all-users' else Result := '';
end;

{ What is switched on now: missing, all, off; empty before the first install that knows thumbnails. }
function Before: String;
begin
  Result := '';
  RegQueryStringValue(HKA, Records, 'Mode', Result);
end;

{ The box shows what the program's own setting says, which may be another than at the last install. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpSelectTasks) and not WizardSilent then begin
    if Before = 'off' then WizardSelectTasks('!thumbnails')
    else if Before <> '' then WizardSelectTasks('thumbnails');
  end;
end;

{ For `thumbnails`. Who has chosen "all" in the program keeps it, and an update that asks nothing changes nothing. }
function Thumbnails(Param: String): String;
var
  Asked: Boolean;
begin
  Asked := not WizardSilent or (ExpandConstant('{param:TASKS|?}') <> '?') or (ExpandConstant('{param:MERGETASKS|?}') <> '?');
  Result := Choice(WizardIsTaskSelected('thumbnails'), Asked, Before) + ForEverybody('');
end;

{ The same version again, while Windows still has its DLL open: that can't be replaced, but it can be
  renamed. `thumbnails` deletes it later. }
procedure SetAside;
var
  Old: String;
begin
  Old := ExpandConstant('{app}\{#Thumbs}');
  if FileExists(Old) and not DeleteFile(Old) then
    RenameFile(Old, ExpandConstant('{app}\dfv_thumbs-') + GetDateTimeString('yyyymmddhhnnss', #0, #0) + '.old.dll');
end;

{ [InstallDelete] tries once. 1.1.0 is a program for x86-64: an Arm PC's Windows, which translates those, has its libraries
  open for a while after it has been closed. }
procedure CurStepChanged(Step: TSetupStep);
var
  Old: String;
  Tries: Integer;
begin
  Old := ExpandConstant('{app}\_internal');
  if (Step <> ssPostInstall) or not DirExists(Old) then exit;
  for Tries := 1 to 120 do begin
    if DelTree(Old, True, True, True) then break;
    Sleep(250);
  end;
  Log(Format('_internal: tried %d times, is there: %d', [Tries, Ord(DirExists(Old))]));
end;

{ The DLL of before: Windows lets go of it a few seconds after the last thumbnail. }
procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Found: TFindRec;
  Folder: String;
  Tries: Integer;
  Left: Boolean;
begin
  if Step <> usPostUninstall then exit;
  { (HKA: of an install for everybody never the user's own, who may have the program for himself, too.) }
  GiveAllBack(HKA);
  Folder := ExpandConstant('{app}\');
  for Tries := 1 to 40 do begin
    Left := False;
    if FindFirst(Folder + 'dfv_thumbs-*.dll', Found) then begin
      repeat
        if not DeleteFile(Folder + Found.Name) then Left := True;
      until not FindNext(Found);
      FindClose(Found);
    end;
    if not Left then break;
    Sleep(250);
  end;
  RemoveDir(ExpandConstant('{app}'));
end;

#ifdef Preprocessed
  #expr SaveToFile(Preprocessed)
#endif
