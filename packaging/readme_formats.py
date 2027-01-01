"""The README's format list, made from the program's own table (P6-R6).

    python packaging/readme_formats.py [--app PROGRAM]           write it into README.md
    python packaging/readme_formats.py [--app PROGRAM] --check   say whether it is out of date (exit code 1)

What `formats --json` says goes between the two marker comments of README.md, and nothing else of the README is
touched: which kinds are opened and saved, under which names, and what a saved file keeps. Run it after a kind was
added or changed, and commit the README. HEIC counts as opened on every system, as in filetypes.py: on Linux that
hangs on the system's libheif, which the PC that runs this needn't have; the README says so in words.
PROGRAM is native/target/release/dfv_app unless another is named. Python 3.11's standard library alone.
"""
import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import filetypes  # noqa: E402

README = filetypes.REPO / "README.md"
BEGIN = "<!-- formats: made by packaging/readme_formats.py from the program's own list; don't edit it by hand -->"
END = "<!-- formats: end -->"
LOSS = {"always": "never", "asked": "your choice", "never": "yes"}
COLOURS = {"all": "all", "256": "256", "grey": "grey only", "black and white": "black and white only"}
SEVERAL = {"first": "the first", "animation": "animation", "pages": "all pages"}
DETAILS = {"exif": "EXIF", "xmp": "XMP", "iptc": "IPTC"}


def table(head, rows):
    return "\n".join("| " + " | ".join(r) + " |" for r in [head, ["---"] * len(head), *rows])


def saves(kinds):
    """The formats that are written, each once: (PNG and APNG are saved the same way.)"""
    return list({s["format"]: s for k in kinds for s in k["saves"] if s["written"]}.values())


def bits(save):
    return "32 (floating point)" if save["bits"] == 32 else str(save["bits"])


def loss(save):
    """(test_packages.py saves a picture in every format, reads it again and holds this to it.)"""
    if save["icon"]:
        return f"yes, shrunk to {save['icon']:,} px"
    return LOSS[save["lossless"]]


def make(kinds):
    """What stands between the markers."""
    opened = [k for k in kinds if k["opens"] or k["kind"] == "heif"]
    written = saves(kinds)
    endings = sum(len(k["extensions"]) for k in opened)
    first = table(["Format", "Extensions", "Open", "Save as"], [
        [filetypes.called(k).rsplit(" ", 1)[0], " ".join(k["extensions"]), "yes" if k in opened else "no",
         " ".join(e for s in k["saves"] if s["written"] for e in s["extensions"]) or "no"] for k in kinds])
    second = table(["Format", "`KEY`", "Loss", "Transparency", "Bits per channel", "Colours", "Colour profile", "Photo details", "Of several pictures"], [
        [s["name"].split(" (")[0], f"`{s['format']}`", loss(s), s["transparency"], bits(s), COLOURS[s["colours"]],
         "kept" if s["profile"] else "made sRGB", ", ".join(DETAILS[d] for d in s["details"]) or "no", SEVERAL[s["several"]]] for s in written])
    return (f"It opens {len(opened)} kinds of picture, by {endings} file extensions, and saves in {len(written)} formats.\n\n{first}\n\n"
            f"What a saved file keeps:\n\n{second}\n")


def put(readme, text):
    """The README with `text` between its markers."""
    if readme.count(BEGIN) != 1 or readme.count(END) != 1 or readme.index(END) < readme.index(BEGIN):
        raise SystemExit("README.md must hold the two marker comments of packaging/readme_formats.py, once each and in their order")
    return readme[:readme.index(BEGIN)] + f"{BEGIN}\n{text}{END}" + readme[readme.index(END) + len(END):]


def main():
    ap = argparse.ArgumentParser(description="The README's format list, from the program's own table.")
    ap.add_argument("--app", default=filetypes.APP)
    ap.add_argument("--check", action="store_true")
    a = ap.parse_args()
    # (Git may have given it Windows' line ends.)
    old = README.read_text(encoding="utf-8")
    new = put(old, make(filetypes.told(a.app)))
    if a.check:
        if new != old:
            sys.exit("README.md's format list is out of date. Run python packaging/readme_formats.py and commit it.")
        print("The README's format list is the program's.")
        return
    if new != old:
        README.write_bytes(new.encode("utf-8"))
        print(f"wrote {README.name}")


if __name__ == "__main__":
    main()
