"""Every fixture through the real server with its sandbox on, against the command line
(ENGINE_DESIGN 10): the same facts, the same pixels, the same files refused.

    python3 native/ci/server_all.py PROGRAM DFV [--image debian:13-slim ...] [--quick N]

PROGRAM is `dfv-server`, DFV the command line program of the same build. Each `--image`
runs the server in a container of that system (the oldest and the newest glibc that it
is for); without one it runs as it is. A system call that is not in the list ends a
worker here (DFV_SERVER_STRICT), so that a gap in the list is seen. Needs Pillow.
DFV_FIXTURES: where the fixtures are, if not in native/target/fixtures.
"""
import argparse
import concurrent.futures
import io
import json
import os
import subprocess
import sys
import tempfile

from PIL import Image

from serving import Report, Server, decibels, photo, saved

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.abspath(os.environ.get("DFV_FIXTURES") or os.path.join(HERE, "..", "target", "fixtures"))
# Beside the fixtures: what was expected of them.
NOT_A_PICTURE = (".json", ".rgb", ".raw", ".txt", ".npy", ".bin")
# What a file is refused with.
REFUSED = (415, 422)
# More than the server makes unasked (`--max-out-pixels`).
MOST = 100_000_000

Image.MAX_IMAGE_PIXELS = None


def fixtures():
    for at, folders, names in os.walk(FIXTURES):
        folders.sort()
        for name in sorted(names):
            if not name.lower().endswith(NOT_A_PICTURE) and os.path.getsize(os.path.join(at, name)):
                yield os.path.join(at, name)


def dfv(program, *a):
    r = subprocess.run([program, *map(str, a)], capture_output=True, text=True, errors="replace")
    return r.returncode, r.stdout, r.stderr.strip()


def same_pixels(a, b):
    """None, or how they differ."""
    if a == b:
        return None
    a, b = (Image.open(io.BytesIO(x)) for x in (a, b))
    if a.size != b.size or a.mode != b.mode:
        return f"{a.mode} {a.size} and {b.mode} {b.size}"
    return None if a.tobytes() == b.tobytes() else f"{decibels(a, b):.1f} dB"


def heic_apart(said):
    """Whether it is a HEIC that this server can't open: `dfv info`'s words."""
    return not heic and '"kind":"heif"' in said


def one(server, program, path, folder):
    """What is wrong with one fixture, and how it was refused if it was."""
    name, out = os.path.relpath(path, FIXTURES), os.path.join(folder, f"{abs(hash(path)):x}.png")
    wrong = []
    with open(path, "rb") as f:
        body = f.read()
    ext = {"name": "a" + os.path.splitext(path)[1]}

    code, said, why = dfv(program, "info", path, "--json")
    r = server.ask("/v1/info", ext, body)
    if heic_apart(said):
        pass
    elif (code == 0) != (r.status == 200) or code and r.status not in (*REFUSED, 501):
        wrong.append(f"info: {r.words()}; the command line: {code} {why[:200]}")
    elif code == 0:
        ours, theirs = json.loads(r.body), json.loads(said)
        # (What each has for itself.)
        for facts, own in ((ours, ("type", "alpha", "moves")), (theirs, ("path",))):
            for key in own:
                facts.pop(key)
        if ours != theirs:
            wrong.append(f"info: {ours}, not {theirs}")
    facts = json.loads(said) if code == 0 else {}
    if heic_apart(said):
        r = server.ask("/v1/thumbnail", {**ext, "width": 99}, body)
        return name, [] if r.status == 415 else [f"HEIC without a decoder: {r.words()}"], 415
    refused = r.status if r.status != 200 else None

    def against(what, route, query, *options):
        code, _, why = dfv(program, "convert", path, out, *options)
        r = server.ask(route, {**ext, **query}, body)
        if (code == 0) != (r.status == 200) or code and r.status not in (*REFUSED, 501):
            wrong.append(f"{what}: {r.words()}; the command line: {code} {why[:200]}")
        elif code == 0:
            with open(out, "rb") as f:
                other = same_pixels(r.body, f.read())
            if other:
                wrong.append(f"{what}: other pixels, {other}")
        return r.status

    pixels = facts.get("width", 0) * facts.get("height", 0)
    if pixels <= MOST:
        status = against("convert", "/v1/convert", {"format": "png", "metadata": "none"}, "--remove-details")
        refused = refused or (status if status != 200 else None)
    else:
        r = server.ask("/v1/convert", {**ext, "format": "png"}, body)
        if r.status != 422:
            wrong.append(f"{pixels:,} pixels: {r.words()}")
    if has_fit:
        against("thumbnail", "/v1/thumbnail", {"width": 256, "height": 256, "format": "png"}, "--fit", "256x256", "--colour", "srgb", "--depth", "8", "--remove-details", "--page", "1")
    if os.path.exists(out):
        os.remove(out)
    return name, wrong, refused


has_fit = False
# The server's system has a decoder for HEIC.
heic = False


def each_format(server, program, report, folder):
    """Every format that is written, from four kinds of picture."""
    small = photo(700, 500)
    alpha = small.convert("RGBA")
    alpha.putalpha(Image.linear_gradient("L").resize(small.size))
    deep = Image.new("I;16", (300, 200))
    deep.putdata([x * 218 for x in range(300)] * 200)
    pages = io.BytesIO()
    small.resize((120, 90)).save(pages, "TIFF", save_all=True, append_images=[small.resize((90, 120))] * 2)
    formats, theirs = json.loads(server.ask("/v1/formats").body), json.loads(dfv(program, "formats", "--json")[1])
    global heic
    heic = any(kind["kind"] == "heif" and kind["opens"] for kind in formats["kinds"])
    # (The server leaves PAM out; HEIC is opened where the system can.)
    for kind in theirs["kinds"]:
        kind["saves"] = [s for s in kind["saves"] if s["format"] != "pam"]
    for side in (formats, theirs):
        for kind in side["kinds"]:
            if kind["kind"] == "heif":
                kind["opens"] = None
    report.check(formats == theirs, "/v1/formats isn't the command line's")
    keys = [s["format"] for kind in formats["kinds"] for s in kind["saves"] if s["written"]]
    report.check(len(keys) > 5, f"formats written: {keys}")
    for what, body, ext in (("RGB", saved(small), ".jpg"), ("RGBA", saved(alpha, "PNG"), ".png"), ("16 bits", saved(deep, "PNG"), ".png"), ("three pages", pages.getvalue(), ".tif")):
        path = os.path.join(folder, "in" + ext)
        with open(path, "wb") as f:
            f.write(body)
        for key in keys:
            out = os.path.join(folder, "out." + key)
            code, _, why = dfv(program, "convert", path, out, "--format", key)
            r = server.ask("/v1/convert", {"format": key, "name": "a" + ext}, body)
            if not report.check((code == 0) == (r.status == 200), f"{what} as {key}: {r.words()}; the command line: {code} {why[:200]}") or code:
                continue
            with open(out, "rb") as f:
                theirs = f.read()
            # (Some write the time or the file's name into it.)
            report.check(abs(len(theirs) - len(r.body)) <= max(64, len(theirs) // 1000), f"{what} as {key}: {len(r.body)} bytes, not {len(theirs)}")
            again = server.ask("/v1/info", {"name": "a." + key}, r.body)
            report.check(again.status == 200, f"{what} as {key} isn't read again: {again.words()}")
            os.remove(out)


def main():
    global has_fit
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("program")
    p.add_argument("dfv")
    p.add_argument("--image", action="append", help="run the server in a container of this system (several: one after the other)")
    p.add_argument("--quick", type=int, default=1, help="only every Nth fixture")
    p.add_argument("--at-once", type=int, default=4)
    a = p.parse_args()
    has_fit = "--fit" in "".join(dfv(a.dfv, "convert", "--help")[1:])
    if not has_fit:
        print("(The command line has no --fit: no thumbnails are compared.)")
    files = list(fixtures())[::a.quick]
    if not files:
        raise SystemExit(f"No fixtures in {FIXTURES}")
    report = Report()
    for image in a.image or [None]:
        print(f"== {image or 'this system'}, {len(files)} files", flush=True)
        with Server(a.program, image=image, env={"DFV_SERVER_STRICT": "1"}) as server, tempfile.TemporaryDirectory() as folder:
            status = server.status()
            report.check(status["sandbox"] == "full", f"sandbox: {status['sandbox']}")
            each_format(server, a.dfv, report, folder)
            refused = {}
            with concurrent.futures.ThreadPoolExecutor(a.at_once) as pool:
                for name, wrong, how in pool.map(lambda path: one(server, a.dfv, path, folder), files):
                    report.check(not wrong, f"{name}: " + "; ".join(wrong))
                    if how:
                        refused[how] = refused.get(how, 0) + 1
            print(f"refused by both: {refused}")
            report.check(server.alive(), "the server has ended")
            report.check(server.quiet(), "somebody is still at work")
            report.check(not server.left(), f"left in the work folder: {server.left()[:5]}")
    return report.end()


if __name__ == "__main__":
    sys.exit(main())
