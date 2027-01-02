"""Imaginary's addresses of `dfv-server` against the real Imaginary (ENGINE_DESIGN 3.5
and 14): the same requests to both, and the same status, kind, size and picture back.

    python3 native/ci/server_imaginary.py PROGRAM [--image debian:13-slim] [--list]

Needs Docker (the real one is the container of Nextcloud AIO), Pillow and numpy.
`--image`: ours runs in a container of that system. `--list`: every request is told.
What is otherwise on purpose is in DIFFERENT and is only told. Ends with 1 when
anything else differs.
"""
import argparse
import io
import json
import sys

from PIL import Image, ImageCms, ImageFilter

from serving import Imaginary, Report, Server, ask, decibels, photo, saved

# What differs on purpose: which requests, and why. (The documentation lists the same.)
DIFFERENT = {
    "border": "resize with both sides: the real one fills the box with a border, ours leaves it out",
    "centre": "smartcrop: ours takes the middle",
    "turned": "ours always makes a picture upright first; the real one works out a box that isn't square for the "
              "picture as it lies in the file, and leaves it lying with norotation",
    "more": "ours reads and writes more kinds, and pictures of more than 222 megapixels",
    "steps": "several sizes in a pipeline are made in one step: a side may be a pixel longer or shorter",
    "left out": "501: not in version 1",
    "stricter": "ours refuses what makes no sense, the real one answers with something",
    "address": "404: an address that is nobody's is answered in our own words",
    "one side": "crop with force and one side: the real one makes the picture longer on that side, ours never does",
    "gives up": "ignore_failure: the real one answers 200 with nothing, ours with the error",
    "on white": "transparency is white in a JPEG of ours, black in one of the real one's",
    "as it comes out": "/info of CMYK and of grey with 16 bits: ours tells what it makes of it, the real one what the file holds",
}
# How near the pictures must be, a little blurred, as they aren't resized by the same filter;
# and how near in bytes: ours to its.
NEAR, BYTES = 27.0, (0.6, 1.3)


def pipeline(*operations):
    return {"operations": json.dumps(list(operations))}


def operation(name, **params):
    return {"operation": name, "params": params} if params else {"operation": name}


def nextcloud(width, height, kind, *before, name="fit", quality="80"):
    """The last operation as Nextcloud's provider writes it, with those before it."""
    return pipeline(*before, operation(name, width=width, height=height, stripmeta="true", type=kind, norotation="true", quality=quality))


def cases():
    """(what differs or "", path, query, name of the picture, headers)"""
    def one(path, query, picture="photo", differs="", **headers):
        return differs, path, query, picture, {k.replace("_", "-"): v for k, v in headers.items()}

    # As Nextcloud asks: 34 and 35, then what comes in 36.
    turn = operation("autorotate")
    for w, h in ((256, 256), (2048, 2048), (1024, 300), (64, 64), (4096, 4096)):
        yield one("/pipeline", nextcloud(w, h, "jpeg"))
        yield one("/pipeline", nextcloud(w, h, "webp"))
        for n in range(2, 9):
            yield one("/pipeline", nextcloud(w, h, "jpeg", turn), f"turned{n}")
        box = operation("fit", width=max(w, h), height=max(w, h), stripmeta="false", type="jpeg", norotation="true", quality="100")
        yield one("/pipeline", nextcloud(w, h, "jpeg", box, turn), "turned6")
        yield one("/pipeline", nextcloud(w, h, "png"), "see-through")
        yield one("/pipeline", nextcloud(w, h, "webp"), "see-through")
        yield one("/pipeline", nextcloud(w, h, "jpeg"), "tiff")
        yield one("/pipeline", nextcloud(w, h, "jpeg"), "webp")
        yield one("/pipeline", nextcloud(w, h, "png"), "gif")
        yield one("/pipeline", nextcloud(w, h, "jpeg"), "grey")
        yield one("/pipeline", nextcloud(w, h, "png", operation("convert", type="png")), "svg")
        yield one("/pipeline", nextcloud(w, h, "jpeg", turn, name="smartcrop"), differs="centre")
        yield one("/pipeline", nextcloud(w, h, "jpeg", turn, name="smartcrop"), "small", differs="centre")
    # Every size, one by one.
    sides = [(100, 0), (0, 100), (100, 100), (300, 100), (100, 300), (900, 900), (900, 100), (100, 900), (601, 401), (600, 900), (900, 400), (900, 0), (0, 900), (1, 1), (7, 0), (0, 0)]
    for path in ("/resize", "/fit", "/thumbnail", "/crop", "/smartcrop"):
        for w, h in sides:
            query = {k: n for k, n in (("width", w), ("height", h)) if n}
            both = bool(w and h)
            differs = "border" if path == "/resize" and both else "centre" if path == "/smartcrop" else ""
            yield one(path, query, "small", differs)
            longer = path in ("/crop", "/smartcrop") and not both and max(w, h) > 600
            yield one(path, {**query, "force": "true"}, "small", "one side" if longer else "")
            lying = "turned" if path == "/fit" and both else differs
            yield one(path, query, "small6", lying)
    for w, h in ((313, 0), (0, 211), (157, 157), (599, 399), (333, 222)):
        for path in ("/resize", "/fit", "/thumbnail", "/crop"):
            if path != "/fit" or w and h:
                yield one(path, {k: n for k, n in (("width", w), ("height", h)) if n}, "odd", "border" if path == "/resize" and w and h else "")
    # Values.
    for more in ({"width": "abc"}, {"width": "-5"}, {"width": "100.6"}, {"width": "100.4"}, {"width": ""}, {"width": "1e2"}, {"width": 40000},
                 {"quality": 200}, {"quality": 0}, {"quality": "abc"}, {"quality": 1}, {"quality": 30}, {"quality": 100}, {"stripmeta": "true"}, {"stripmeta": "maybe"}, {"stripmeta": "1"},
                 {"zzz": 1}, {"page": 2}, {"interlace": "true"}, {"compression": 9}, {"type": "foo"}, {"type": "jpg"}, {"type": "JPEG"}, {"type": "png"}, {"type": "webp"},
                 {"type": "tiff"}, {"type": "gif"}, {"type": "pdf"}, {"type": "svg"}, {"type": "avif"}, {"type": "auto"}, {"nocrop": "true"}, {"flip": "false"}, {"rotate": 0}):
        yield one("/resize", {"width": 100, **more}, "small")
    yield one("/resize", {"width": 300, "height": 100, "nocrop": "false"}, "small")
    for more in ({"flip": "true"}, {"flop": "true"}, {"rotate": 90}, {"sigma": 3}, {"colorspace": "bw"}, {"url": "http://example.invalid/a.jpg"}, {"file": "a.jpg"}, {"aspectratio": "16:9"}):
        yield one("/resize", {"width": 100, **more}, "small", "left out")
    for path in ("/extract", "/rotate", "/enlarge", "/zoom", "/blur", "/flip", "/flop", "/watermark", "/watermarkimage"):
        yield one(path, {}, "small", "left out")
    for query in ({}, {"type": "foo"}, {"type": "png"}, {"type": "webp"}, {"type": "jpeg", "width": 100}, {"type": "auto"}):
        yield one("/convert", query, "small")
    yield one("/convert", {"type": "auto"}, "small", accept="text/html,image/webp,*/*")
    yield one("/convert", {"type": "auto"}, "small", accept="image/png;q=0.9,image/webp")
    for picture in ("small", "small6", "small3"):
        yield one("/autorotate", {}, picture)
    # Pipelines.
    fit = {"width": 100, "height": 100}
    for text in ("", "[", "{}", "[]", "[{}]", "null", '[{"operation":"nope"}]', '[{"operation":"info"}]', '[{"operation":"fit"}]', '[{"operation":"fit","params":[1]}]',
                 '[{"operation":"autorotate","foo":1}]', '[{"operation":"fit","params":{"width":100,"height":true}}]', '[{"operation":"fit","params":{"width":null,"height":100}}]',
                 '[{"operation":"fit","params":{"width":100,"height":100,"stripmeta":1}}]', '[{"operation":"fit","params":{"width":100,"height":100,"type":3}}]',
                 '[{"Operation":"fit","PARAMS":{"width":"100","height":100.4,"foo":[{}]}}]'):
        yield one("/pipeline", {"operations": text}, "small")
    yield one("/pipeline", {}, "small")
    yield one("/pipeline", pipeline(*[operation("resize", width=50)] * 10), "small")
    yield one("/pipeline", pipeline(*[operation("resize", width=50)] * 11), "small")
    yield one("/pipeline", pipeline(operation("resize", width=100), operation("fit", width=400, height=400)), "small")
    yield one("/pipeline", pipeline(operation("fit", width=300, height=300), operation("resize", height=40)), "small")
    yield one("/pipeline", pipeline(operation("resize", width=100, type="png"), operation("resize", width=50)), "small", "steps")
    yield one("/pipeline", pipeline(operation("autorotate")), "small6")
    yield one("/pipeline", pipeline(operation("crop", width=100, height=100), operation("resize", width=50)), "small", "left out")
    yield one("/pipeline", pipeline({"operation": "fit", "ignore_failure": True}), "small", "gives up")
    yield one("/pipeline", pipeline(operation("fit", width=-100, height=100)), "small", "stricter")
    yield one("/fit", {"width": 256, "height": 256}, "photo", norotation="true")
    yield one("/fit", {**fit, "type": "jpeg"}, "see-through", "on white")
    for picture in ("cmyk", "grey16"):
        yield one("/info", {}, picture, "as it comes out")
    # Kinds.
    for picture in ("small", "small6", "grey", "see-through", "palette", "webp", "tiff", "gif", "empty", "words", "start", "half", "222 megapixels"):
        for path, query in (("/info", {}), ("/fit", fit)):
            differs = "more" if picture == "gif" and path == "/fit" or picture == "222 megapixels" else "turned" if (picture, path) == ("small6", "/fit") else ""
            yield one(path, query, picture, differs)
    for picture in ("bmp", "jp2", "tga"):
        for path, query in (("/info", {}), ("/fit", fit)):
            yield one(path, query, picture, "more")
    for path in ("/nope", "/Fit", "/fit/"):
        yield one(path, fit, "small", "address")
    yield one("/fit", fit, "small", content_type="text/plain")
    yield one("/fit", fit, "small", content_type="application/octet-stream")
    yield one("/fit", fit, "small", "left out", content_type="multipart/form-data; boundary=x")


def pictures():
    large, small = photo(3000, 2000), photo(600, 400, 2)
    alpha = small.convert("RGBA")
    alpha.putalpha(Image.linear_gradient("L").resize(small.size))
    all = {"photo": saved(large), "small": saved(small), "small3": saved(small, turn=3), "small6": saved(small, turn=6), "odd": saved(photo(601, 397, 3)),
           "grey": saved(small.convert("L")), "see-through": saved(alpha, "PNG"), "palette": saved(small.quantize(200), "PNG"),
           "webp": saved(small, "WEBP", quality=90), "tiff": saved(small, "TIFF"), "gif": saved(small.quantize(200), "GIF"), "bmp": saved(small, "BMP"),
           "cmyk": saved(small.convert("CMYK")), "grey16": saved(small.convert("L").convert("I;16"), "PNG"),
           "jp2": saved(small, "JPEG2000"), "tga": saved(small, "TGA"), "empty": b"", "words": b"this is no picture at all\n" * 20,
           "222 megapixels": saved(Image.new("L", (16000, 14000)), "PNG"),
           "svg": b'<svg xmlns="http://www.w3.org/2000/svg" width="5000" height="3000"><rect width="5000" height="3000" fill="#27c"/><circle cx="2500" cy="1500" r="1200" fill="#fc3"/></svg>'}
    all |= {f"turned{n}": saved(large, turn=n) for n in range(2, 9)}
    all |= {"start": all["small"][:200], "half": all["small"][:len(all["small"]) // 2]}
    return all


def compare(report, one, real, ours, tell):
    differs, path, query, picture, headers = one
    what = f"{path} {json.dumps(query)} of {picture}" + (f" {headers}" if headers else "")
    wrong = []
    if real.status != ours.status:
        wrong.append("status")
    elif real.status != 200:
        want = {"message", "status"}
        try:
            said = json.loads(ours.body)
            if set(said) != want or said["status"] != ours.status or not said["message"]:
                wrong.append("words of the error")
        except ValueError:
            wrong.append("words of the error")
    elif path == "/info":
        if json.loads(real.body) != json.loads(ours.body):
            wrong.append("info")
    else:
        try:
            a, b = (Image.open(io.BytesIO(x.body)) for x in (real, ours))
        except OSError as e:
            a = b = None
            wrong.append(str(e))
        if b:
            if b.size != ours.size:
                wrong.append("size in the headers")
            if real.kind != ours.kind or a.format != b.format:
                wrong.append("kind")
            if a.size != b.size:
                wrong.append("size")
            elif min(a.size) > 8 and (near := decibels(*(whole(x).filter(ImageFilter.GaussianBlur(1)) for x in (a, b)))) < NEAR:
                wrong.append(f"picture ({near:.1f} dB)")
            if a.size == b.size and not BYTES[0] <= len(ours.body) / len(real.body) <= BYTES[1] and a.format != "PNG" and max(a.size) > 200:
                wrong.append("bytes")
            if bool(a.info.get("exif")) and query.get("stripmeta") == "true":
                wrong.append("details kept")
    line = f"{what}\n    real {real.words()}\n    ours {ours.words()}"
    if differs:
        known[differs] = known.get(differs, 0) + bool(wrong)
        # (Also such a one is an answer, and not a server that fails.)
        report.check(ours.status < 500 or (ours.status, differs) == (501, "left out"), f"{line}\n    should only differ: {differs}")
        if tell:
            print(f"{'differs' if wrong else 'same   '} [{differs}] {', '.join(wrong)}: {line}")
    elif report.check(not wrong, f"{', '.join(wrong)}: {line}") and tell:
        print("same   ", line)


def whole(picture):
    """On grey, if it can be seen through."""
    if "A" not in picture.getbands() and "transparency" not in picture.info:
        return picture.convert("RGB")
    picture = picture.convert("RGBA")
    return Image.alpha_composite(Image.new("RGBA", picture.size, (128, 128, 128, 255)), picture).convert("RGB")


known = {}


def alone(report, ours):
    """What ours does by itself: the key, the methods, colours, turns."""
    body = saved(photo(300, 200))
    fit = {"width": 50, "height": 50}
    without = ask(ours.port, "/fit", fit, body)
    report.check(without.status == 401 and json.loads(without.body)["status"] == 401, f"no key: {without.words()}")
    for query, headers, status in (({"key": ours.token}, {}, 200), ({}, {"API-Key": ours.token}, 200), ({"key": "x"}, {}, 401), ({}, {"API-Key": "x"}, 401)):
        r = ask(ours.port, "/fit", {**fit, **query}, body, headers)
        report.check(r.status == status, f"key {query} {headers}: {r.words()}")
    for method in ("GET", "PUT", "DELETE"):
        r = ours.ask("/fit", fit, method=method)
        report.check(r.status == 405, f"{method}: {r.words()}")
    # Display P3: a full red of its own is more than sRGB can show, a soft one isn't.
    profile = display_p3()
    for colour in ((200, 90, 60), (60, 150, 90), (90, 90, 180), (128, 128, 128)):
        flat = Image.new("RGB", (400, 300), colour)
        right = ImageCms.profileToProfile(flat, ImageCms.ImageCmsProfile(io.BytesIO(profile)), ImageCms.createProfile("sRGB"), renderingIntent=1).getpixel((9, 9))
        r = ours.ask("/fit", {**fit, "stripmeta": "true", "type": "png"}, saved(flat, quality=98, subsampling=0, icc_profile=profile))
        got = Image.open(io.BytesIO(r.body)).convert("RGB").getpixel((25, 18)) if r.status == 200 else None
        report.check(got and max(abs(a - b) for a, b in zip(got, right)) <= 2, f"Display P3 {colour}: {got}, not {right}")
    # Eight turns, each stored so that it is upright as the first.
    upright = photo(400, 240, 7)
    upright.paste((255, 0, 0), (0, 0, 60, 60))
    back = {2: Image.Transpose.FLIP_LEFT_RIGHT, 3: Image.Transpose.ROTATE_180, 4: Image.Transpose.FLIP_TOP_BOTTOM, 5: Image.Transpose.TRANSPOSE,
            6: Image.Transpose.ROTATE_90, 7: Image.Transpose.TRANSVERSE, 8: Image.Transpose.ROTATE_270}
    soft = ImageFilter.GaussianBlur(1)
    want = upright.resize((200, 120), Image.LANCZOS).filter(soft)
    for turn in range(1, 9):
        r = ours.ask("/fit", {"width": 200, "height": 200, "norotation": "true", "quality": 95}, saved(upright.transpose(back[turn]) if turn > 1 else upright, turn=turn))
        near = decibels(Image.open(io.BytesIO(r.body)).filter(soft), want) if r.size == want.size else 0
        report.check(near > 30, f"turn {turn}: {r.words()}, {near:.1f} dB")


def display_p3():
    """Its profile, written here: Apple's primaries for D50, and sRGB's curve."""
    import struct
    def s15(*n):
        return struct.pack(f">{len(n)}i", *(round(x * 65536) for x in n))
    def xyz(*n):
        return b"XYZ \0\0\0\0" + s15(*n)
    curve = b"para\0\0\0\0\0\x03\0\0" + s15(2.4, 1 / 1.055, 0.055 / 1.055, 1 / 12.92, 0.04045)
    name = b"desc" + bytes(4) + struct.pack(">I", 11) + b"Display P3\0" + bytes(78)
    tags = {b"desc": name, b"cprt": b"text\0\0\0\0none\0", b"wtpt": xyz(0.9642, 1, 0.8249), b"rXYZ": xyz(0.51512, 0.2412, -0.00105), b"gXYZ": xyz(0.29198, 0.69225, 0.04189),
            b"bXYZ": xyz(0.1571, 0.06657, 0.78407), b"rTRC": curve, b"gTRC": curve, b"bTRC": curve}
    table, data = b"", b""
    start = 128 + 4 + 12 * len(tags)
    for key, value in tags.items():
        value += bytes(-len(value) % 4)
        table += key + struct.pack(">II", start + len(data), len(value))
        data += value
    head = struct.pack(">I4sI4s4s4s", start + len(data), b"none", 0x02400000, b"mntr", b"RGB ", b"XYZ ") + struct.pack(">6H", 2027, 1, 1, 0, 0, 0) + b"acsp" + bytes(28) + s15(0.9642, 1, 0.8249)
    return head + bytes(128 - len(head)) + struct.pack(">I", len(tags)) + table + data


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("program")
    p.add_argument("--image", help="run ours in a container of this system")
    p.add_argument("--list", action="store_true", help="tell every request")
    a = p.parse_args()
    report, body = Report(), pictures()
    with Imaginary() as real, Server(a.program, image=a.image) as ours:
        for one in cases():
            _, path, query, picture, headers = one
            compare(report, one, *(s.ask(path, query, body[picture], headers) for s in (real, ours)), a.list)
        alone(report, ours)
        report.check(ours.alive(), "the server has ended")
    print("\nWhat differs on purpose:")
    for name, why in DIFFERENT.items():
        print(f"  {known.get(name, 0):3} x {why}")
    return report.end()


if __name__ == "__main__":
    sys.exit(main())
