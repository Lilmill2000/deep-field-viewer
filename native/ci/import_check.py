"""Which DLLs the native binaries need (docs/PHASE5_DESIGN.md 3.3): only Windows' own and msvcrt.dll, on Arm ucrtbase.dll.

    .venv\\Scripts\\python.exe native\\ci\\import_check.py [--for x64|arm64] [file ...]

Without a file: dfv_app.exe, engine_bench.exe and dfv_core.dll in native\\target\\release. A C or C++
library linked the wrong way shows here as libstdc++-6.dll, libgcc_s_seh-1.dll, libwinpthread-1.dll,
ucrtbase.dll or api-ms-win-crt-*: files no PC is sure to have, or a second C runtime with an
environment of its own (3.4). A program for Windows on Arm (PHASE6_DESIGN 7.5) is the other way round: its one C
runtime is the api-ms-win-crt-* that every Windows 10 and 11 has, and msvcrt.dll would be the second.
dfv_core.dll must import exactly what it did before Phase 5's libraries. (Linux and macOS: needs.py beside this.)

Reads the files only (no objdump, nothing is started). Exits 1 when one of them imports something else.
"""
import os, struct, sys

RELEASE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "target", "release")
DEFAULT = ("dfv_app.exe", "engine_bench.exe", "dfv_core.dll")

# In every Windows 10 and 11. A new name here is a decision: is it on every PC, and is it needed before a window shows?
# (combase.dll: what dfv_thumbs.dll's errors go through, a part of ole32.dll's own since Windows 8.)
WINDOWS = {"advapi32.dll", "bcryptprimitives.dll", "combase.dll", "comctl32.dll", "comdlg32.dll", "dwmapi.dll", "gdi32.dll", "kernel32.dll",
           "ntdll.dll", "ole32.dll", "oleaut32.dll", "shell32.dll", "shlwapi.dll", "user32.dll", "userenv.dll", "uxtheme.dll",
           "ws2_32.dll"}
X64, ARM64 = 0x8664, 0xAA64
# dfv_core.dll as built by build.ps1 (Rust's own linker), 2026-12-17, and the same on 2026-12-21.
CORE = {"api-ms-win-core-synch-l1-2-0.dll", "bcryptprimitives.dll", "kernel32.dll", "msvcrt.dll", "ntdll.dll", "userenv.dll",
        "ws2_32.dll"}


def allowed(name, machine=X64):
    # api-ms-win-core-*: names for parts of kernel32. The C runtime is one for each kind of PC.
    crt = name == "ucrtbase.dll" or name.startswith("api-ms-win-crt-") if machine == ARM64 else name == "msvcrt.dll"
    return crt or name in WINDOWS or name.startswith("api-ms-win-core-")


def machine(path):
    """What kind of PC a Windows program is for: X64, ARM64 or another number of its header."""
    with open(path, "rb") as f:
        head = f.read(4096)
    pe = struct.unpack_from("<I", head, 0x3C)[0] if len(head) >= 64 else len(head)
    if head[:2] != b"MZ" or head[pe:pe + 4] != b"PE\0\0":
        raise ValueError(f"{path} is not a Windows program")
    return struct.unpack_from("<H", head, pe + 4)[0]


def imports(path):
    """The DLL names (lower case) a 64-bit PE file imports, at start-up or on first use."""
    with open(path, "rb") as f:
        data = f.read()
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[:2] != b"MZ" or data[pe:pe + 4] != b"PE\0\0":
        raise ValueError(f"{path} is not a Windows program")
    sections, optional = struct.unpack_from("<H", data, pe + 6)[0], struct.unpack_from("<H", data, pe + 20)[0]
    head = pe + 24
    if struct.unpack_from("<H", data, head)[0] != 0x20B:
        raise ValueError(f"{path} is not a 64-bit program")
    table = [struct.unpack_from("<IIII", data, head + optional + 40 * i + 8) for i in range(sections)]

    def at(rva):
        for size, start, raw_size, raw in table:
            if start <= rva < start + max(size, raw_size):
                return raw + rva - start
        raise ValueError(f"{path}: address {rva:#x} is in no section")

    names = set()
    # Directory 1: 20 bytes an entry, the name at 12. Directory 13 (delay-loaded): 32 bytes, the name at 4.
    for directory, entry, name_at in ((1, 20, 12), (13, 32, 4)):
        rva = struct.unpack_from("<I", data, head + 112 + 8 * directory)[0]
        while rva:
            name = struct.unpack_from("<I", data, at(rva) + name_at)[0]
            if not name:
                break
            start = at(name)
            names.add(data[start:data.index(b"\0", start)].decode("ascii").lower())
            rva += entry
    return names


def check(path):
    """What is wrong with a file's imports, as a list of sentences."""
    got, kind = imports(path), machine(path)
    wrong = [] if kind in (X64, ARM64) else [f"it is for another processor ({kind:#x})"]
    wrong += [f"{n} is not one of Windows' own DLLs" + (" for a program on Arm" if kind == ARM64 else "") for n in sorted(got) if not allowed(n, kind)]
    if os.path.basename(path).lower() == "dfv_core.dll" and got != CORE:
        wrong.append(f"dfv_core.dll's imports changed: new {sorted(got - CORE)}, gone {sorted(CORE - got)}")
    return wrong


def main(files):
    bad, want = 0, None
    if files[:1] == ["--for"]:
        want, files = {"x64": X64, "arm64": ARM64}[files[1]], files[2:]
    for path in files or [os.path.join(RELEASE, n) for n in DEFAULT]:
        if not files and not os.path.exists(path):
            print(f"{os.path.basename(path)}: not built, skipped")
            continue
        wrong, its = check(path), machine(path)
        if want and its != want:
            wrong.append("it is not for the processor it was to be built for")
        bad += bool(wrong)
        print(f"{os.path.basename(path)} ({os.path.getsize(path):,} bytes, for { {X64: 'x86-64', ARM64: 'Arm'}.get(its, hex(its))}): {'; '.join(wrong) or 'ok'}\n    {' '.join(sorted(imports(path)))}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
