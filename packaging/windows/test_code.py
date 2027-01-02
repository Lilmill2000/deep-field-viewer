"""The setup's code for the thumbnails (thumbnails.iss), run as Inno Setup compiles it, without an install.

    python packaging/windows/test_code.py PROGRAM.exe [--iscc ISCC.exe]

PROGRAM.exe: dfv_app.exe, or the installed program. It switches its thumbnails on in a registry of this
test's own, a file (`--test-hive`); then, as if the program were gone, a small setup that only runs that
code and then gives up gives all back in that same file. This PC's registry isn't written to, and nothing
is installed.
"""
import argparse
import ctypes
import os
import shutil
import subprocess
import sys
import tempfile
import winreg
from ctypes import wintypes as W
from pathlib import Path

HERE = Path(__file__).resolve().parent
OURS = "{409607BC-907D-4FB2-89CB-37ADFFFEF8F7}"
WINDOWS = "{C7657C4A-9F68-40fa-A4DF-96BC08EB3551}"
ANOTHER = "{AAAAAAAA-0000-0000-0000-000000000001}"
MAKER = r"ShellEx\{e357fccd-a995-4576-b01f-234630154e96}"
RECORDS = r"user\Software\DeepFieldViewer.Thumbnails"

SCRIPT = r'''
[Setup]
AppName=A test of thumbnails.iss
AppVersion=1
DefaultDirName={tmp}\none
PrivilegesRequired=lowest
ArchitecturesInstallIn64BitMode=x64compatible
Uninstallable=no
OutputDir=.
OutputBaseFilename=code
Compression=none

[Code]
#include "%s"

function RegLoadAppKey(Name: String; var Key: Longword; Access, Options, None: Longword): Longint;
  external 'RegLoadAppKeyW@advapi32.dll stdcall';
function RegOpenKeyEx(Root: Longword; Name: String; Options, Access: Longword; var Key: Longword): Longint;
  external 'RegOpenKeyExW@advapi32.dll stdcall';
function RegOverridePredefKey(Root, Instead: Longword): Longint;
  external 'RegOverridePredefKey@advapi32.dll stdcall';

function InitializeSetup: Boolean;
var
  Hive, User: Longword;
  Was: TArrayOfString;
  Said: String;
  I, Ticked, Asked: Integer;
begin
  Result := False;
  if RegLoadAppKey(ExpandConstant('{param:hive}'), Hive, $F003F, 0, 0) <> 0 then exit;
  if RegOpenKeyEx(Hive, 'user', 0, $F003F, User) <> 0 then exit;
  if RegOverridePredefKey($80000001, User) <> 0 then exit;
  SetArrayLength(Was, 4);
  Was[0] := ''; Was[1] := 'off'; Was[2] := 'missing'; Was[3] := 'all';
  for I := 0 to 3 do for Asked := 0 to 1 do for Ticked := 0 to 1 do
    Said := Said + Choice(Ticked = 1, Asked = 1, Was[I]) + ' ';
  GiveAllBack(HKEY_CURRENT_USER);
  SaveStringToFile(ExpandConstant('{param:said}'), Said, False);
end;
'''


class Hive:
    """A registry in a file, open: one process at a time has it."""

    def __init__(self, file):
        key = W.HKEY()
        error = ctypes.WinDLL("advapi32").RegLoadAppKeyW(str(file), ctypes.byref(key), 0xF003F, 0, 0)
        assert error == 0, error
        self.key = winreg.OpenKey(key.value, "", 0, winreg.KEY_ALL_ACCESS)
        ctypes.WinDLL("advapi32").RegCloseKey(key)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.key.Close()

    def set(self, path, value, name="", kind=winreg.REG_SZ):
        with winreg.CreateKeyEx(self.key, path, 0, winreg.KEY_ALL_ACCESS) as k:
            winreg.SetValueEx(k, name, 0, kind, value)

    def make(self, path):
        winreg.CreateKeyEx(self.key, path, 0, winreg.KEY_ALL_ACCESS).Close()

    def all(self, path=""):
        """{key: its values}, without what Windows itself writes down when it is asked."""
        with winreg.OpenKey(self.key, path) as k:
            n, values, _ = winreg.QueryInfoKey(k)
            found = {path: sorted((v[0], str(v[1])) for v in (winreg.EnumValue(k, i) for i in range(values)))}
            under = [winreg.EnumKey(k, i) for i in range(n)]
        for name in under:
            if name != "Microsoft":
                found |= self.all(f"{path}\\{name}".lstrip("\\"))
        return found

    def delete(self, path):
        assert ctypes.WinDLL("advapi32").RegDeleteTreeW(W.HKEY(int(self.key)), path) == 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("program", type=Path)
    ap.add_argument("--iscc", type=Path)
    a = ap.parse_args()
    places = [Path(os.environ.get(v, ""), *p, "Inno Setup 6", "ISCC.exe") for v, p in
              (("LOCALAPPDATA", ["Programs"]), ("ProgramFiles(x86)", []), ("ProgramFiles", []))]
    iscc = a.iscc or next((p for p in places if p.is_file()), None)
    if iscc is None:
        sys.exit("Inno Setup isn't here")
    quiet = {"creationflags": subprocess.CREATE_NO_WINDOW}
    with tempfile.TemporaryDirectory(prefix="dfv setup code ") as folder:
        tmp = Path(folder)
        (tmp / "code.iss").write_text(SCRIPT % (HERE / "thumbnails.iss"), encoding="utf-8-sig")
        r = subprocess.run([iscc, "/Q", tmp / "code.iss"], capture_output=True, text=True, errors="replace", timeout=120, **quiet)
        assert r.returncode == 0, r.stdout + r.stderr
        program, hive = tmp / "program.exe", tmp / "registry"
        shutil.copyfile(a.program, program)

        def switch(word):
            r = subprocess.run([program, "thumbnails", word, "--test-hive", hive], capture_output=True, text=True, timeout=60, **quiet)
            assert r.returncode == 0, r.stdout + r.stderr

        def code():
            """What the setup's code says and does, where the program can't."""
            said = tmp / "said"
            said.unlink(missing_ok=True)
            subprocess.run([tmp / "code.exe", "/VERYSILENT", "/SUPPRESSMSGBOXES", f"/hive={hive}", f"/said={said}"], timeout=120, **quiet)
            return said.read_text().split()

        classes = r"user\Software\Classes"
        with Hive(hive) as h:
            h.make(r"machine\Software\Classes")
            h.set(rf"{classes}\.png\{MAKER}", WINDOWS)
            h.set(rf"{classes}\.jpg", "jpegfile")
            h.set(rf"{classes}\jpegfile\{MAKER}", WINDOWS)
            h.set(rf"{classes}\.svg\{MAKER}", ANOTHER)
            h.set(rf"{classes}\.exr", "image", "PerceivedType")
            first = h.all()
        # (The DLL has the program's version in its name.)
        version = subprocess.run([program, "--version"], capture_output=True, text=True, timeout=60, **quiet).stdout.split()[1]
        (tmp / f"dfv_thumbs-{version}.dll").write_bytes(b"")
        for word in ("missing", "all", "off"):
            switch(word)
            with Hive(hive) as h:
                psd = h.all().get(rf"{classes}\.psd\{MAKER}")
                assert psd == (None if word == "off" else [("", OURS)]), (word, psd)
            said = code()
            with Hive(hive) as h:
                left = h.all()
            assert left == first, (word, {k: v for k, v in left.items() if first.get(k) != v}, set(first) - set(left))
            #                 (Was: never, off, missing, all; of each not asked and asked; of each not ticked and ticked.)
            assert said == "off missing off missing off off off missing missing missing off missing all all off all".split(), said
        # Without the records, too: what the user had then shows nowhere, but nobody is left with a class that isn't there.
        switch("missing")
        with Hive(hive) as h:
            h.delete(RECORDS)
        code()
        with Hive(hive) as h:
            left = h.all()
        assert not any(OURS in str(v) or OURS in k for k, v in left.items()), left
    print("the setup's code: every answer for the program, and all is given back without it")


if __name__ == "__main__":
    main()
