"""The library as a program in C has it (docs/ENGINE_DESIGN.md, 3.6).

    python check.py LIBRARY [--threads 8] [--rounds 2] [--tool "valgrind ..."] PICTURE...

LIBRARY: deepfield.dll, libdeepfield.so or libdeepfield.dylib. Its exports are dfe_* and
all that deepfield.h names; the example runs; tests/border.c finds nothing wrong, on many
threads at once. (A JPEG that is read at half its size by one thread alone, such as one of
419 x 301 pixels for 100, has another answer there: EMBED.md. --tool: valgrind, with tests/valgrind.supp.) Needs a C compiler (CC, else gcc or cc), on Windows also objdump.
"""

import argparse
import os
import re
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def run(*command, **more):
    return subprocess.run([str(c) for c in command], check=True, text=True, encoding="utf-8", errors="replace", **more)


def exports(library):
    """The names that the library gives to others."""
    if sys.platform == "win32":
        table = run("objdump", "-p", library, stdout=subprocess.PIPE).stdout
        table = table[table.index("[Ordinal/Name Pointer] Table"):].split("\n\n")[0]
        return {line.split()[-1] for line in table.splitlines()[1:] if "]" in line}
    which = ["nm", "-gU"] if sys.platform == "darwin" else ["nm", "-D", "--defined-only"]
    names = {line.split()[-1].split("@")[0] for line in run(*which, library, stdout=subprocess.PIPE).stdout.splitlines()}
    return {name.removeprefix("_") for name in names} if sys.platform == "darwin" else names


def float_tiff(path, side=64):
    """RGBA in 32-bit floats: of all kinds its reader takes the most stack."""
    what = [(256, 3, 1, side), (257, 3, 1, side), (258, 3, 4, 146), (259, 3, 1, 1), (262, 3, 1, 2), (273, 4, 1, 162),
            (277, 3, 1, 4), (278, 3, 1, side), (279, 4, 1, side * side * 16), (338, 3, 1, 2), (339, 3, 4, 154)]
    assert 8 + 2 + 12 * len(what) + 4 <= 146
    head = b"II*\0" + struct.pack("<IH", 8, len(what)) + b"".join(struct.pack("<HHII", *row) for row in what) + bytes(4)
    pixels = b"".join(struct.pack("<4f", x / side, y / side, 0.5, 0.25 + x / side / 2) for y in range(side) for x in range(side))
    path.write_bytes(head.ljust(146, b"\0") + struct.pack("<4H", *[32] * 4) + struct.pack("<4H", *[3] * 4) + pixels)
    return path


def main():
    say = argparse.ArgumentParser()
    say.add_argument("library", type=Path)
    say.add_argument("pictures", nargs="+", type=Path)
    say.add_argument("--threads", default="8")
    say.add_argument("--rounds", default="2")
    say.add_argument("--tool", default="", help="what border is started with")
    a = say.parse_args()
    library = a.library.resolve()
    pictures = [p.resolve() for p in a.pictures]

    header = (HERE / "deepfield.h").read_text(encoding="utf-8")
    named = set(re.findall(r"\b(dfe_\w+)\(", re.sub(r"/\*.*?\*/", "", header, flags=re.S)))
    given = exports(library)
    if given != named:
        sys.exit(f"The exports differ from deepfield.h: {sorted(given ^ named)}")
    print(f"exports: the {len(named)} functions of deepfield.h and no other", flush=True)

    cc = os.environ.get("CC") or shutil.which("gcc") or "cc"
    with tempfile.TemporaryDirectory(prefix="deepfield-check-") as folder:
        folder = Path(folder)
        windows = sys.platform == "win32"
        # (By the name that programs look for.)
        name = "deepfield.dll" if windows else "libdeepfield.1.dylib" if sys.platform == "darwin" else "libdeepfield.so.1"
        shutil.copy(library, folder / name)
        link = [folder / name] + ([] if windows else [f"-Wl,-rpath,{folder}"])
        flags = ["-std=c99", "-Wall", "-Wextra", "-Werror", "-pedantic", "-O1", "-g", f"-I{HERE}"]
        example, border = folder / "thumbnail.exe", folder / "border.exe"
        run(cc, *flags, HERE / "examples/thumbnail.c", *link, "-o", example)
        posix = [] if windows else ["-D_POSIX_C_SOURCE=200809L"]
        run(cc, *flags, *posix, HERE / "tests/border.c", *link, "-pthread", "-o", border)
        temp = folder / "temp"
        temp.mkdir()
        environment = dict(os.environ, TMPDIR=str(temp), TEMP=str(temp), TMP=str(temp))
        small = folder / "small.jpg"
        run(example, pictures[0], small, "width=100&height=100&format=jpeg", env=environment)
        if small.read_bytes()[:3] != b"\xff\xd8\xff":
            sys.exit("The example made no JPEG")
        pictures.append(float_tiff(folder / "float.tif"))
        if subprocess.run([*shlex.split(a.tool), str(border), a.threads, a.rounds, *map(str, pictures)], env=environment).returncode:
            sys.exit("border found something wrong (see above)")
        left = [p.name for p in temp.iterdir()]
        if left:
            sys.exit(f"Left in the folder for temporary files: {left}")
    print("all well")


if __name__ == "__main__":
    main()
