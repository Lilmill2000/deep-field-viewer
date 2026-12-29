; Inno Setup script for DeepFieldViewer-Setup.exe. Built by packaging\build.ps1,
; which passes /DAppVersion=x.y.z (the version of native\dfv_app\Cargo.toml).
; It holds two programs, for x86-64 and for Arm, and installs the one of the PC it
; runs on (P6-N3f): whoever downloads it needn't know which that is, and an x86-64
; program that an Arm PC has from before is replaced by Arm's own. X64Only leaves
; Arm's out, for a try.
; Installs for the current user only: no admin. The AppId and the names are those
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
DefaultDirName={localappdata}\Programs\{#AppName}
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
CloseApplications=yes
CloseApplicationsFilter=*.exe,*.com

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked
Name: "openwith"; Description: "Add to the ""Open with"" menu for image files (TIFF, PNG, JPEG, FITS, RAW and the rest)"; GroupDescription: "Explorer:"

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
; (Arm's come last: all is packed in one piece, and who needs only the first files needn't unpack the rest.)
#ifndef X64Only
Source: "{#DistArm}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#DistArm}\{#AppCom}"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#DistArm}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#DistArm}\licences.txt"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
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

[Run]
Filename: "{app}\{#AppExe}"; Description: "Start {#AppName} now"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; the window's place and last choices, cached previews, 1.1.0's error log
Type: filesandordirs; Name: "{localappdata}\DeepFieldViewer"

#ifdef Preprocessed
  #expr SaveToFile(Preprocessed)
#endif
