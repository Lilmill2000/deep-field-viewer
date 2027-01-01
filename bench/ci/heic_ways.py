"""Where the time of a HEIC goes on a Mac, for a few ways of asking macOS for its pixels (P6-N3c).

    python heic_ways.py FILE [WAY]

Without WAY each of them runs three times, in turns and in a process of its own, and a line of JSON tells the medians in ms;
speed.py prints them as STAGES. Nothing here decides anything: it is there to see which way the engine should take.

    imageio     what DFV does where VideoToolbox can't (small/apple.rs), and did for all until P6-N3e: decoded when it is made, drawn in the picture's own layout and colours, and drawn once more
                (as long again: ImageIO has not kept what it decoded)
    rgbx        as DFV did before P6-N3c: drawn as red, green, blue and nothing, in sRGB
    lazy        nothing asked for when it is made: decoded as it is drawn
    copied      the same, its data copied instead of drawn
    thumbnail   as a thumbnail that is as large as the picture
    hevc        the coded pictures given to VideoToolbox, which lays them out as it likes (`gives`)
    asked       the same, their own NV12 asked for: what DFV does (small/videotoolbox.rs), but for the RGB it makes of them
"""
import ctypes
import json
import statistics
import struct
import subprocess
import sys
import time

WAYS = "imageio", "rgbx", "lazy", "copied", "thumbnail", "hevc", "asked"
P, S, I, U = ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int32, ctypes.c_uint32


def boxes(data, at, end):
    while at + 8 <= end:
        size, kind = struct.unpack(">I4s", data[at:at + 8])
        head = 8
        if size == 1:
            size, head = struct.unpack(">Q", data[at + 8:at + 16])[0], 16
        size = size or end - at
        if size < head or at + size > end:
            return
        yield kind.decode("latin-1"), at + head, at + size
        at += size


def coded_pictures(data):
    """(the parameter sets, the bytes of each coded picture) of a HEIC: its tiles, or its one picture."""
    top = {k: (a, b) for k, a, b in boxes(data, 0, len(data))}
    a, b = top["meta"]
    meta = {k: (a, b) for k, a, b in boxes(data, a + 4, b)}
    number = lambda at, n: int.from_bytes(data[at:at + n], "big")
    # What each item is.
    a, b = meta["iinf"]
    kinds = {}
    for k, a, b in boxes(data, a + (6 if data[a] == 0 else 8), b):
        wide = 2 if data[a] < 3 else 4
        kinds[number(a + 4, wide)] = data[a + 6 + wide:a + 10 + wide].decode("latin-1")
    # Its properties: the parameter sets are the first one's.
    a, b = meta["iprp"]
    parts = {k: (a, b) for k, a, b in boxes(data, a, b)}
    props = list(boxes(data, *parts["ipco"]))
    a, b = parts["ipma"]
    version, flags, at, sets = data[a], data[a + 3], a + 8, {}
    for _ in range(number(a + 4, 4)):
        wide = 2 if version < 1 else 4
        item, n, at = number(at, wide), data[at + wide], at + wide + 1
        step = 2 if flags & 1 else 1
        sets[item] = [number(at + i * step, step) & (0x7FFF if step == 2 else 0x7F) for i in range(n)]
        at += n * step
    a, b = meta["pitm"]
    main = number(a + 4, 2 if data[a] == 0 else 4)
    wanted = [main]
    if kinds[main] == "grid":
        a, b = meta["iref"]
        wide = 2 if data[a] == 0 else 4
        for k, a, b in boxes(data, a + 4, b):
            if k == "dimg" and number(a, wide) == main:
                wanted = [number(a + wide + 2 + i * wide, wide) for i in range(number(a + wide, 2))]
    _, a, b = next(props[i - 1] for i in sets[wanted[0]] if props[i - 1][0] == "hvcC")
    nal, found, at = (data[a + 21] & 3) + 1, [], a + 23
    for _ in range(data[a + 22]):
        n, at = number(at + 1, 2), at + 3
        for _ in range(n):
            size = number(at, 2)
            found.append(data[at + 2:at + 2 + size])
            at += 2 + size
    # Where the bytes are.
    a, b = meta["iloc"]
    version, sizes = data[a], number(a + 4, 2)
    of_offset, of_length, of_base, of_index = sizes >> 12, sizes >> 8 & 15, sizes >> 4 & 15, sizes & 15 if version else 0
    wide = 2 if version < 2 else 4
    at, where = a + 6 + wide, {}
    for _ in range(number(a + 6, wide)):
        item, at = number(at, wide), at + wide
        method = 0
        if version:
            method, at = number(at, 2) & 15, at + 2
        base, at = number(at + 2, of_base), at + 2 + of_base
        n, at = number(at, 2), at + 2
        start = base + (meta["idat"][0] if method == 1 else 0)
        where[item] = b""
        for _ in range(n):
            at += of_index
            offset, length, at = number(at, of_offset), number(at + of_offset, of_length), at + of_offset + of_length
            if item in wanted:
                where[item] += data[start + offset:start + offset + length]
    return nal, found, [where[i] for i in wanted]


def framework(name, *functions):
    lib = ctypes.CDLL(f"/System/Library/Frameworks/{name}.framework/{name}")
    for f, back, *args in functions:
        f = getattr(lib, f)
        f.restype, f.argtypes = back, args
    return lib


class Rect(ctypes.Structure):
    _fields_ = [(n, ctypes.c_double) for n in "xywh"]


def one(file, way):
    """The ms of each step of `way`, once."""
    cf = framework("CoreFoundation", ("CFDataCreate", P, P, ctypes.c_char_p, ctypes.c_long), ("CFNumberCreate", P, P, ctypes.c_long, P),
                   ("CFDictionaryCreate", P, P, P, P, ctypes.c_long, P, P), ("CFRelease", None, P))
    data, took, clock = open(file, "rb").read(), {}, [time.perf_counter()]

    def step(name):
        now = time.perf_counter()
        took[name], clock[0] = (now - clock[0]) * 1000, now

    if way in ("hevc", "asked"):
        took["gives"] = hevc(cf, data, step, way == "asked")
        return took
    cg = framework("CoreGraphics", ("CGColorSpaceCreateWithName", P, P), ("CGImageGetWidth", S, P), ("CGImageGetHeight", S, P), ("CGImageGetColorSpace", P, P),
                   ("CGImageGetBitmapInfo", U, P), ("CGImageGetBitsPerPixel", S, P), ("CGImageGetDataProvider", P, P), ("CGDataProviderCopyData", P, P),
                   ("CGBitmapContextCreate", P, P, S, S, S, S, P, U), ("CGContextSetInterpolationQuality", None, P, I), ("CGContextDrawImage", None, P, Rect, P))
    io = framework("ImageIO", ("CGImageSourceCreateWithData", P, P, P), ("CGImageSourceCreateImageAtIndex", P, P, S, P),
                   ("CGImageSourceCreateThumbnailAtIndex", P, P, S, P), ("CGImageSourceGetPrimaryImageIndex", S, P))
    yes = P.in_dll(cf, "kCFBooleanTrue").value
    calls = [ctypes.addressof(ctypes.c_byte.in_dll(cf, f"kCFTypeDictionary{n}CallBacks")) for n in ("Key", "Value")]
    options = lambda **of: cf.CFDictionaryCreate(None, (P * len(of))(*(P.in_dll(io, "kCGImageSource" + k).value for k in of)), (P * len(of))(*of.values()), len(of), *calls)
    most = I(1 << 16)
    ask = {"imageio": dict(ShouldCacheImmediately=yes), "rgbx": dict(ShouldCacheImmediately=yes)}.get(way, {})
    if way == "thumbnail":
        ask = dict(CreateThumbnailFromImageAlways=yes, ShouldCacheImmediately=yes, ThumbnailMaxPixelSize=cf.CFNumberCreate(None, 3, ctypes.byref(most)))
    source = io.CGImageSourceCreateWithData(cf.CFDataCreate(None, data, len(data)), None)
    index = io.CGImageSourceGetPrimaryImageIndex(source)
    clock[0] = time.perf_counter()
    im = (io.CGImageSourceCreateThumbnailAtIndex if way == "thumbnail" else io.CGImageSourceCreateImageAtIndex)(source, index, options(**ask) if ask else None)
    assert im, "no picture"
    step("make")
    w, h, info, bits = cg.CGImageGetWidth(im), cg.CGImageGetHeight(im), cg.CGImageGetBitmapInfo(im), cg.CGImageGetBitsPerPixel(im)
    if way == "copied":
        assert cg.CGDataProviderCopyData(cg.CGImageGetDataProvider(im)), "no pixels"
        step("copy")
    else:
        srgb = cg.CGColorSpaceCreateWithName(P.in_dll(cg, "kCGColorSpaceSRGB"))
        layout = 5 if way == "rgbx" else info & 0xFFFF if (bits, info & 0xFFFF) in ((32, 5), (32, 6)) else 6 | 2 << 12
        context = cg.CGBitmapContextCreate(None, w, h, 8, 4 * w, srgb, layout)
        assert context, "no context"
        cg.CGContextSetInterpolationQuality(context, 1)
        for name in "draw", "again":
            cg.CGContextDrawImage(context, Rect(0, 0, w, h), im)
            step(name)
    took.update(info=info, bits=bits, width=w, height=h)
    return took


def hevc(cf, data, step, asked):
    """The layouts of the pictures; `asked`: the one that is asked for is NV12 of limited range, or of full range where they are so."""
    nal, sets, pictures = coded_pictures(data)
    cm = framework("CoreMedia", ("CMVideoFormatDescriptionCreateFromHEVCParameterSets", I, P, S, P, P, I, P, P), ("CMBlockBufferCreateWithMemoryBlock", I, P, P, S, P, P, S, S, U, P),
                   ("CMSampleBufferCreateReady", I, P, P, P, ctypes.c_long, ctypes.c_long, P, ctypes.c_long, P, P))
    vt = framework("VideoToolbox", ("VTDecompressionSessionCreate", I, P, P, P, P, P, P), ("VTDecompressionSessionDecodeFrame", I, P, P, U, P, P),
                   ("VTDecompressionSessionWaitForAsynchronousFrames", I, P), ("VTDecompressionSessionInvalidate", None, P))
    cv = framework("CoreVideo", ("CVPixelBufferGetPixelFormatType", U, P))
    done, gives = [], set()
    # (Two times come behind these five, which a callback in C may leave alone.)
    kind = ctypes.CFUNCTYPE(None, P, P, I, U, P)

    @kind
    def told(_, frame, status, flags, picture):
        done.append((status, bool(picture)))
        if picture:
            gives.add(cv.CVPixelBufferGetPixelFormatType(picture))
    right = lambda code, what: code and sys.exit(f"{what}: {code}")
    step("read")
    form, session = P(), P()
    held = [ctypes.create_string_buffer(s, len(s)) for s in sets]
    right(cm.CMVideoFormatDescriptionCreateFromHEVCParameterSets(None, len(held), (P * len(held))(*map(ctypes.addressof, held)), (S * len(held))(*map(len, sets)), nal, None,
                                                               ctypes.byref(form)), "the parameter sets")
    record, ask = (P * 2)(ctypes.cast(told, P), None), None
    if asked:
        cm.CMFormatDescriptionGetExtension.restype, cm.CMFormatDescriptionGetExtension.argtypes = P, (P, P)
        full = cm.CMFormatDescriptionGetExtension(form, P.in_dll(cm, "kCMFormatDescriptionExtension_FullRangeVideo"))
        layout = U(int.from_bytes(b"420f" if full == P.in_dll(cf, "kCFBooleanTrue").value else b"420v", "big"))
        calls = [ctypes.addressof(ctypes.c_byte.in_dll(cf, f"kCFTypeDictionary{n}CallBacks")) for n in ("Key", "Value")]
        ask = cf.CFDictionaryCreate(None, (P * 1)(P.in_dll(cv, "kCVPixelBufferPixelFormatTypeKey")), (P * 1)(cf.CFNumberCreate(None, 3, ctypes.byref(layout))), 1, *calls)
    right(vt.VTDecompressionSessionCreate(None, form, None, ask, record, ctypes.byref(session)), "the decoder")
    step("start")
    nobody = P.in_dll(cf, "kCFAllocatorNull")
    keep = [ctypes.create_string_buffer(p, len(p)) for p in pictures]
    for p in keep:
        block, sample, size = P(), P(), S(len(p))
        right(cm.CMBlockBufferCreateWithMemoryBlock(None, ctypes.addressof(p), len(p), nobody, None, 0, len(p), 0, ctypes.byref(block)), "a block")
        right(cm.CMSampleBufferCreateReady(None, block, form, 1, 0, None, 1, ctypes.byref(size), ctypes.byref(sample)), "a sample")
        right(vt.VTDecompressionSessionDecodeFrame(session, sample, 1, None, None), "a picture")        # 1: it need not wait for it
    right(vt.VTDecompressionSessionWaitForAsynchronousFrames(session), "the pictures")
    step("decode")
    vt.VTDecompressionSessionInvalidate(session)
    bad = [d for d in done if d != (0, True)]
    assert len(done) == len(keep) and not bad, f"{len(done)} of {len(keep)} pictures, wrong: {bad[:3]}"
    return " and ".join(sorted(g.to_bytes(4, "big").decode("latin-1") for g in gives))


def main():
    if len(sys.argv) == 3:
        print(json.dumps(one(*sys.argv[1:])))
        return
    all_, wrong = {w: [] for w in WAYS}, {}
    for _ in range(3):
        for way in WAYS:
            if way not in wrong:
                try:
                    r = subprocess.run([sys.executable, __file__, sys.argv[1], way], capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
                    all_[way].append(json.loads(r.stdout)) if r.returncode == 0 else wrong.update({way: (r.stderr.strip() or f"exit {r.returncode}").splitlines()[-1]})
                except subprocess.TimeoutExpired:
                    wrong[way] = "over 60 s"
    for way in WAYS:
        steps = {k: statistics.median_low(r[k] for r in all_[way]) for k in (all_[way][0] if all_[way] else ())}
        print(json.dumps(dict(way=way, wrong=wrong.get(way), **{k: round(v, 1) if isinstance(v, float) else v for k, v in steps.items()})))


if __name__ == "__main__":
    main()
