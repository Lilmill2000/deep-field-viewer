"""APNG, AVIF and JPEG XL animations for make.py (`make`, item P6-F8b) and
tests_native/test_frames.py, which makes more of them with the same writers.

`apng` and `jxl` take the frames as dicts and give the file, as `moving.gif`
does: other programs write only the plainest kind. A JPEG XL frame's data are
libjxl's own (imagecodecs), what is said about it (time, place, blending) is
written here. AVIF sequences are Pillow's (libavif) as they are.
"""
import io
import struct
import zlib

SIG = b"\x89PNG\r\n\x1a\n"
PASSES = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]


def chunk(tag, body):
    return struct.pack(">I", len(body)) + tag + body + struct.pack(">I", zlib.crc32(tag + body))


def png_data(np, px, depth=8, interlaced=False):
    """A picture's IDAT, unpacked rows: `px` of shape (h, w) or (h, w, channels)."""
    out = b""
    for x, y, dx, dy in PASSES if interlaced else [(0, 0, 1, 1)]:
        part = px[y::dy, x::dx]
        if not part.size:
            continue
        rows = part.reshape(len(part), -1)
        if depth < 8:
            bits = (rows[..., None].astype(np.uint8) >> np.arange(depth - 1, -1, -1)) & 1
            rows = np.packbits(bits.reshape(len(part), -1), axis=1)
        elif depth == 16:
            rows = rows.astype(">u2").view(np.uint8)
        rows = rows.astype(np.uint8)
        up = np.vstack([np.zeros((1, rows.shape[1]), np.uint8), rows[:-1]])
        filtered = np.where(np.arange(len(rows))[:, None] % 2, rows - up, rows)
        kinds = (np.arange(len(rows)) % 2 * 2).astype(np.uint8)[:, None]
        out += np.hstack([kinds, filtered]).tobytes()
    return zlib.compress(out, 6)


def apng(np, w, h, frames, loop=0, colour=6, depth=8, extra=(), default=None, interlaced=False, told=None, end=True, parts=1):
    """Frames: `pixels`, `x`, `y`, `time` (numerator, denominator), `dispose`, `over`; `data`: in place of the
    compressed pixels. `default`: the pixels of a still picture that is no part of the film."""
    n = 0

    def number():
        nonlocal n
        n += 1
        return struct.pack(">I", n - 1)

    out = SIG + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, depth, colour, 0, 0, interlaced))
    out += b"".join(chunk(tag, body) for tag, body in extra)
    out += chunk(b"acTL", struct.pack(">II", len(frames) if told is None else told, loop))
    if default is not None:
        out += chunk(b"IDAT", png_data(np, default, depth, interlaced))
    for i, f in enumerate(frames):
        px = f["pixels"]
        fh, fw = px.shape[:2]
        num, den = f.get("time", (100, 1000))
        out += chunk(b"fcTL", number() + struct.pack(">IIIIHHBB", fw, fh, f.get("x", 0), f.get("y", 0), num, den,
                                                    f.get("dispose", 0), f.get("over", 0)))
        data = f.get("data") or png_data(np, px, depth, interlaced)
        size = -(-len(data) // parts)
        for k in range(0, len(data), size):
            piece = data[k:k + size]
            out += chunk(b"IDAT", piece) if i == 0 and default is None else chunk(b"fdAT", number() + piece)
    return out + (chunk(b"IEND", b"") if end else b"")


# -- JPEG XL ----------------------------------------------------------------------------------------

class Bits:
    """JPEG XL's header fields: read from `data`, or written."""

    def __init__(self, data=b"", at=0):
        self.data, self.at, self.acc, self.n = data, at * 8, 0, 0

    def take(self, n):
        v = sum((self.data[(self.at + i) >> 3] >> ((self.at + i) & 7) & 1) << i for i in range(n))
        self.at += n
        return v

    def u32(self, *kinds):
        """`kinds`: (offset, bits) each."""
        offset, bits = kinds[self.take(2)]
        return offset + self.take(bits)

    def put(self, v, n):
        self.acc |= v << self.n
        self.n += n

    def put_u32(self, v, *kinds):
        for i, (offset, bits) in enumerate(kinds):
            if offset <= v < offset + (1 << bits):
                self.put(i, 2)
                return self.put(v - offset, bits)
        raise ValueError(v)

    def bytes(self):
        return self.acc.to_bytes((self.n + 7) // 8, "little")


SIZE = (1, 9), (1, 13), (1, 18), (1, 30)
CROP = (0, 8), (256, 11), (2304, 14), (18688, 30)
TICKS = (0, 0), (1, 0), (0, 8), (0, 32)
UP = (1, 0), (2, 0), (4, 0), (8, 0)
SMALL = (0, 0), (1, 0), (2, 0), (3, 2)
REPLACE, ADD, BLEND, _, MUL = range(5)


def jxl_still(blob):
    """(xyb, alpha, where its frame starts) of a still picture as imagecodecs writes it."""
    b = Bits(blob, 2)
    assert blob[:2] == b"\xff\x0a"
    if b.take(1):
        b.take(5)
        if not b.take(3):
            b.take(5)
    else:
        b.u32(*SIZE)
        if not b.take(3):
            b.u32(*SIZE)
    xyb, alpha = True, 0
    if not b.take(1):
        assert not b.take(1) and not b.take(1) and b.take(2) == 0, "not 8 bits, or more is said"
        b.take(1)
        alpha = b.u32((0, 0), (1, 0), (2, 4), (1, 12))
        assert alpha < 2 and (not alpha or b.take(1)), "not plain alpha"
        xyb = bool(b.take(1))
        assert b.take(1), "not sRGB"
        assert b.take(2) == 0
    assert b.take(1), "a transform of its own"
    return xyb, alpha, (b.at + 7) // 8


def jxl_frame(blob, w, h, ticks, x, y, how, slot, source, last):
    """The still `blob` as a frame of a canvas of `w` x `h`."""
    import imagecodecs
    fh, fw = imagecodecs.jpegxl_decode(blob).shape[:2]
    xyb, alpha, at = jxl_still(blob)
    b, out = Bits(blob, at), Bits()
    out.put(0, 1)
    whole = b.take(1)
    if whole:
        modular = 0
        out.put(0, 2 + 1 + 2)
        out.put(0, 2)
        assert xyb and not alpha
        out.put(3 | 2 << 3, 6)
    else:
        out.put(b.take(2), 2)
        modular = b.take(1)
        out.put(modular, 1)
        kind = b.take(2)                    # flags (U64)
        out.put(kind, 2)
        assert kind < 3
        many = (0, 4, 8)[kind]
        out.put(b.take(many), many)
        for n in ([] if xyb else [1]) + [2] * (1 + alpha) + ([2] if modular else [6] if xyb else []):
            out.put(b.take(n), n)           # YCbCr, upsampling, size of the groups or quantisers' scales
        assert b.take(2) == 0 and not b.take(1), "several passes, or a crop"
        for _ in range(1 + alpha):
            assert b.take(2) == 0, "blended"
        assert b.take(1), "not the last"
        assert b.take(2) == 0, "it has a name"
    out.put(0, 2)                           # one pass
    part = (fw, fh, x, y) != (w, h, 0, 0)
    out.put(part, 1)
    if part:
        for v in (x * 2 if x >= 0 else -2 * x - 1, y * 2 if y >= 0 else -2 * y - 1, fw, fh):
            out.put_u32(v, *CROP)
    covers = x <= 0 and y <= 0 and x + fw >= w and y + fh >= h
    for _ in range(1 + alpha):
        out.put_u32(how, *SMALL)
        if alpha and how == BLEND:
            out.put(0, 2)                   # the first extra channel is the alpha
            out.put(1, 1)                   # clamped
        elif how == MUL:
            out.put(1, 1)
        if how != REPLACE or not covers:
            out.put(source, 2)
    out.put_u32(ticks, *TICKS)
    out.put(last, 1)
    if not last:
        out.put(slot, 2)
        if (ticks == 0 or slot) and how == REPLACE and covers:
            out.put(0, 1)
    out.put(0, 2)                           # no name
    if whole:
        out.put(1, 1)
        out.put(0, 2)
    else:
        plain = b.take(1)                   # the loop filter
        out.put(plain, 1)
        if not plain:
            smooth = b.take(1)
            out.put(smooth, 1)
            assert not smooth or not b.take(1)
            out.put(0, smooth)
            steps = b.take(2)
            out.put(steps, 2)
            if steps:
                assert not modular and b.take(3) == 0
                out.put(0, 3)
            assert b.take(2) == 0
            out.put(0, 2)
        assert b.take(2) == 0
        out.put(0, 2)
    # The table of contents: whether it is in another order, then whole bytes to the end.
    assert b.take(1) == 0, "permuted"
    out.put(0, 1)
    return out.bytes() + blob[(b.at + 7) // 8:]


def jxl(w, h, frames, loop=0, second=(1000, 1), box=False):
    """Frames: `still` (a JPEG XL of imagecodecs'), `ticks`, `x`, `y`, `how`, `slot` it is kept in, `source`
    it is laid over. `second`: ticks a second, as a fraction."""
    xyb, alpha, _ = jxl_still(frames[0]["still"])
    b = Bits()
    b.put(0, 1)
    b.put_u32(h, *SIZE)
    b.put(0, 3)
    b.put_u32(w, *SIZE)
    b.put(0, 1)
    b.put(1, 1)                             # more is said: upright, no size of its own, no preview, moving
    b.put(0, 3 + 1 + 1)
    b.put(1, 1)
    b.put_u32(second[0], (100, 0), (1000, 0), (1, 10), (1, 30))
    b.put_u32(second[1], (1, 0), (1001, 0), (1, 8), (1, 10))
    b.put_u32(loop, (0, 0), (0, 3), (0, 16), (0, 32))
    b.put(0, 1)
    b.put(0, 1 + 2)                         # 8 bits
    b.put(1, 1)
    b.put(alpha, 2)
    b.put(alpha, alpha)
    b.put(xyb, 1)
    b.put(1 | 1 << 1 | 1 << 4, 5)           # sRGB, plain light, no extension, plain transform
    out = b"\xff\x0a" + b.bytes()
    for i, f in enumerate(frames):
        assert jxl_still(f["still"])[:2] == (xyb, alpha)
        out += jxl_frame(f["still"], w, h, f.get("ticks", 100), f.get("x", 0), f.get("y", 0), f.get("how", REPLACE),
                         f.get("slot", 1), f.get("source", 1), i == len(frames) - 1)
    if box:
        out = b"\0\0\0\x0cJXL \r\n\x87\n" + b"\0\0\0\x14ftypjxl \0\0\0\0jxl " + struct.pack(">I", 8 + len(out)) + b"jxlc" + out
    return out


# -- The files --------------------------------------------------------------------------------------

def cells(np, w, h, seed, alpha=None):
    """`w` x `h` pixels: a wave, and opacities (None: RGB; "all": all of them, else 0 or 255)."""
    v, u = np.mgrid[:h, :w]
    px = np.dstack([128 + 120 * np.sin((u + seed * 5) / 6.0), 128 + 120 * np.cos((v - seed * 3) / 5.0), (u * 3 + v * 5 + seed * 40) % 256])
    if alpha:
        a = (u * 7 + v * 3 + seed * 31) % 256
        px = np.dstack([px, a if alpha == "all" else np.where(a < 128, 0, 255)])
    return px.astype(np.uint8)


def avif(Image, frames, **how):
    """Pillow's; `duration`: one time or each frame's."""
    blob = io.BytesIO()
    first, *rest = [Image.fromarray(f) for f in frames]
    first.save(blob, "AVIF", save_all=True, append_images=rest, **dict(dict(speed=8, max_threads=1), **how))
    out = bytearray(blob.getvalue())

    def undated(at, end):
        """No times of making in it, so that it is the same file each time."""
        while at < end:
            size, = struct.unpack(">I", out[at:at + 4])
            tag = bytes(out[at + 4:at + 8])
            if tag in (b"moov", b"trak", b"mdia"):
                undated(at + 8, at + size)
            elif tag in (b"mvhd", b"tkhd", b"mdhd"):
                n = 16 if out[at + 8] else 8
                out[at + 12:at + 12 + n] = bytes(n)
            at += size
    undated(0, len(out))
    return bytes(out)


def box_at(blob, *path):
    """Where the box at the end of `path` starts."""
    at, end = 0, len(blob)
    for i, tag in enumerate(path):
        while True:
            assert at < end, path
            size, = struct.unpack(">I", blob[at:at + 4])
            if blob[at + 4:at + 8] == tag:
                break
            at += size
        if i + 1 < len(path):
            at, end = at + 8, at + size
    return at


def turned(blob):
    """The sequence with an `irot` box in its sample entry. (Pillow's writer crashes at EXIF in a sequence.)"""
    path = b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"
    out = bytearray(blob)
    entry = box_at(blob, *path) + 16
    size, = struct.unpack(">I", blob[entry:entry + 4])
    assert blob[entry + 4:entry + 8] == b"av01"
    for at in [entry] + [box_at(blob, *path[:k + 1]) for k in range(len(path))]:
        out[at:at + 4] = struct.pack(">I", struct.unpack(">I", blob[at:at + 4])[0] + 9)
    if box_at(blob, b"moov") < box_at(blob, b"mdat"):
        at = box_at(blob, *path[:5], b"stco") + 12
        n, = struct.unpack(">I", blob[at:at + 4])
        for k in range(at + 4, at + 4 + 4 * n, 4):
            out[k:k + 4] = struct.pack(">I", struct.unpack(">I", blob[k:k + 4])[0] + 9)
    out[entry + size:entry + size] = b"\0\0\0\x09irot\x01"
    return bytes(out)


def make(put, np, Image, icc, exif):
    """The files `moving_*` of these kinds; `put(name, blob, note)` writes one."""
    from functools import partial

    import heif_edit as he
    import imagecodecs
    W, H = 61, 45
    P = partial(apng, np)
    C = partial(cells, np)
    parts = [
        dict(pixels=C(W, H, 1, "all"), time=(100, 1000)),
        dict(pixels=C(20, 14, 2, "all"), x=5, y=7, time=(7, 100), dispose=1, over=1),
        dict(pixels=C(13, 21, 3, "some"), x=31, y=3, time=(1, 30), dispose=2, over=1),
        dict(pixels=C(1, 1, 4), x=0, y=0, time=(1, 30)),
        dict(pixels=C(33, 23, 5, "all"), x=20, y=20, time=(1, 30), dispose=2),
        dict(pixels=C(W, H, 6, "all"), time=(3, 0), over=1, dispose=2),
        dict(pixels=C(9, 9, 7, "all"), x=8, y=8, time=(0, 7), over=1, dispose=1),
        dict(pixels=C(30, 5, 8, "some"), x=11, y=40, time=(65535, 1), over=1),
        dict(pixels=C(W, H, 9, "all"), time=(5, 1000), dispose=1),
        dict(pixels=C(33, 7, 10, "all"), x=2, y=30, time=(11, 1000), over=1)]
    for f in parts:
        if f["pixels"].shape[2] == 3:
            f["pixels"] = np.dstack([f["pixels"], np.full(f["pixels"].shape[:2], 255, np.uint8)])
    put("moving_parts.apng", P(W, H, parts, loop=5), "APNG: every disposal, laid over or not, offsets, RGBA")
    put("moving_parts.png", P(W, H, parts[:4], parts=3), "the same named .png, its data in several chunks")
    put("moving_rgb.png", P(W, H, [dict(pixels=C(W, H, 1)), dict(pixels=C(20, 14, 2), x=5, y=7, dispose=1), dict(pixels=C(13, 21, 3), x=31, y=3, over=1)],
                            colour=2), "APNG of RGB whose second frame is cleared")
    put("moving_opaque.apng", P(W, H, [dict(pixels=C(W, H, 1)), dict(pixels=C(20, 14, 2), x=5, y=7, dispose=2), dict(pixels=C(13, 21, 3), x=31, y=3, over=1)],
                                colour=2, loop=1), "APNG of RGB, opaque throughout, played once")
    grey = lambda px: px[..., 2:].astype(np.uint16)                                              # noqa: E731
    put("moving_grey.apng", P(W, H, [dict(pixels=grey(C(W, H, k))[..., 0], over=1) for k in range(3)], colour=0), "APNG of grey")
    put("moving_grey_alpha.apng", P(W, H, [dict(pixels=grey(C(W, H, k, "all")), over=1) for k in range(3)], colour=4), "APNG of grey and alpha")
    deep = lambda px: px.astype(np.uint16) * 256 + px[..., ::-1]                                  # noqa: E731
    put("moving_16.apng", P(W, H, [dict(pixels=deep(C(W, H, 1, "all"))), dict(pixels=deep(C(20, 14, 2, "all")), x=9, y=9, over=1)], depth=16),
        "APNG of 16-bit RGBA")
    put("moving_16.png", P(W, H, [dict(pixels=deep(C(W, H, 1))), dict(pixels=deep(C(20, 14, 2)), x=9, y=9)], depth=16, colour=2), "APNG of 16-bit RGB")
    table = np.random.default_rng(9).integers(0, 256, (16, 3)).astype(np.uint8).tobytes()
    clear = bytes([0, 60, 200, 255, 255, 90])
    index = lambda w, h, k: (np.arange(w)[None, :] // 3 + np.arange(h)[:, None] // 2 + k) % 16   # noqa: E731
    film = [dict(pixels=index(W, H, 0)), dict(pixels=index(21, 15, 1), x=3, y=4, over=1, dispose=2), dict(pixels=index(9, 30, 2), x=40, y=4, over=1)]
    put("moving_table.png", P(W, H, film, colour=3, depth=4, extra=[(b"PLTE", table), (b"tRNS", clear)]), "APNG with a colour table and see-through entries")
    put("moving_table.apng", P(W, H, film, colour=3, depth=4, extra=[(b"PLTE", table)]), "APNG with a colour table")
    put("moving_passes.png", P(W, H, parts[:6], interlaced=True), "APNG whose frames are interlaced")
    put("moving_default.png", P(W, H, parts[:3], default=C(W, H, 40, "all")), "APNG whose still picture is no part of the film")
    first_back = [dict(parts[0], dispose=2), dict(parts[1], dispose=0)]
    put("moving_first_back.apng", P(W, H, first_back, loop=2), "APNG whose first frame goes back to what was before it")
    zipped = zlib.compress(icc, 9)
    put("moving_turned.png", P(W, H, [dict(pixels=C(W, H, k)) for k in range(2)], colour=2,
                               extra=[(b"iCCP", b"a\0\0" + zipped), (b"eXIf", exif)]), "APNG with a profile and Orientation 6")
    small = [dict(pixels=C(4 + k % 5, 3 + k % 4, k, "all"), x=k * 6 % 50, y=k * 10 % 38, time=(k, 1000), dispose=k % 3, over=k % 5 > 0) for k in range(1, 200)]
    put("moving_200.png", P(W, H, parts[:1] + small), "APNG of 200 frames")
    put("moving_1.png", P(W, H, parts[:1]), "APNG of one frame")
    put("moving_1.apng", P(W, H, parts[:1], default=C(W, H, 40, "all")), "APNG of one frame beside its still picture")
    whole = P(W, H, parts[:4])
    put("moving_cut.apng", whole[:whole.rindex(b"fdAT") + 9], "APNG cut in its fourth frame")
    put("moving_bad.png", P(W, H, parts[:2] + [dict(parts[2], data=b"\x78\x9c" + b"\xff" * 200)] + parts[3:4]), "APNG whose third frame's data are damaged")
    put("moving_too_far.png", P(W, H, parts[:2] + [dict(parts[2], x=W - 5)]), "APNG whose third frame reaches out of the canvas")
    put("moving_more_told.apng", P(W, H, parts[:3], told=9), "APNG with fewer frames than it says")
    put("moving_fewer_told.apng", P(W, H, parts[:4], told=2), "APNG with more frames than it says")
    big = np.dstack([C(700, 520, 3), C(700, 520, 4)[..., 1]])
    put("moving_big.apng", P(700, 520, [dict(pixels=big), dict(pixels=big[::-1], over=1), dict(pixels=big[:300, :400], x=77, y=90, over=1, dispose=1)]),
        "APNG of 700 x 520 pixels")

    # -- AVIF -----------------------------------------------------------------------------------
    # (Of even sizes: of an odd one with halved chroma libyuv takes the last sample alone for the last column
    # and row, where the engine's stills go between two as everywhere; up to 14 levels here.)
    A, w, h = partial(avif, Image), W + 1, H + 1
    line = [C(w, h, k) for k in range(6)]
    holes = [C(w, h, k, "all") for k in range(5)]
    timed = A(line[:5], duration=[40, 33, 100, 7, 250], quality=80)
    put("moving_lossy.avif", timed, "AVIF sequence with a time for each frame (Pillow)")
    put("moving_alpha.avif", A(holes, duration=50, quality=75), "AVIF sequence with alpha")
    put("moving_444.avif", A(line, duration=33, quality=90, subsampling="4:4:4"), "AVIF sequence, 4:4:4")
    put("moving_200.avif", A([C(w, h, k) for k in range(200)], duration=20, quality=60, speed=10), "AVIF sequence of 200 frames")
    put("moving_turned.avif", turned(A(line[:3], duration=60, quality=80, icc_profile=icc)), "AVIF sequence with a profile, turned by 90 degrees")
    big = [np.roll(np.dstack([C(700, 520, 3), C(700, 520, 4)[..., 1]]), 9 * k, 1) for k in range(4)]
    put("moving_big.avif", A(big, duration=40, quality=70), "AVIF sequence of 700 x 520 pixels with alpha")
    once = bytearray(timed)
    once[box_at(timed, b"moov", b"trak", b"edts", b"elst") + 11] = 0
    put("moving_once.avif", bytes(once), "AVIF sequence whose edit list does not repeat")
    thrice = bytearray(timed)
    head = box_at(timed, b"moov", b"trak", b"tkhd")
    edit = box_at(timed, b"moov", b"trak", b"edts", b"elst")
    long = timed[head + 8]
    for at, n in ((head + 8 + 4 + (24 if long else 16), 8 if long else 4), (edit + 16, 8 if timed[edit + 8] else 4)):
        thrice[at:at + n] = (430 * 3 if at < edit else 430).to_bytes(n, "big")
    put("moving_thrice.avif", bytes(thrice), "AVIF sequence that plays three times")
    # One that says it is a still picture, with the film beside it; and a film beside a still picture of its own.
    put("moving_beside.avif", timed[:8] + b"avif" + timed[12:], "AVIF of a still picture with a track beside it: the still one")
    still = A([C(w, h, 40)], quality=80)
    put("moving_still.avif", he.with_data(timed, he.item_data(still, he.primary(still))), "AVIF sequence whose still picture is none of its frames")
    data = box_at(timed, b"mdat")
    put("moving_cut.avif", timed[:data + (len(timed) - data) * 2 // 3] if data > box_at(timed, b"moov") else timed, "AVIF sequence cut in its data")
    sizes = box_at(timed, b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsz")
    lens = struct.unpack(">5I", timed[sizes + 20:sizes + 40])
    offs = box_at(timed, b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stco")
    third, = struct.unpack(">I", timed[offs + 16:offs + 20])
    third += sum(lens[:2])
    bad = bytearray(timed)
    bad[third:third + lens[2]] = b"\xff" * lens[2]
    put("moving_bad.avif", bytes(bad), "AVIF sequence whose third frame's data are damaged")

    # -- JPEG XL --------------------------------------------------------------------------------
    line = [C(W, H, k) for k in range(6)]
    holes = [C(W, H, k, "all") for k in range(5)]
    keep = partial(imagecodecs.jpegxl_encode, lossless=True)
    lossy = partial(imagecodecs.jpegxl_encode, distance=1.0)
    put("moving_plain.jxl", imagecodecs.jpegxl_encode(np.stack(line), lossless=True), "JPEG XL animation (imagecodecs)")
    put("moving_lossy.jxl", imagecodecs.jpegxl_encode(np.stack(line), distance=1.0), "lossy JPEG XL animation (imagecodecs)")
    put("moving_alpha.jxl", imagecodecs.jpegxl_encode(np.stack(holes), lossless=True), "JPEG XL animation with alpha (imagecodecs)")
    deep = np.stack(line).astype(np.uint16) * 257
    put("moving_16.jxl", imagecodecs.jpegxl_encode(deep, lossless=True, transfer="SRGB"), "JPEG XL animation of 16 bits (imagecodecs)")
    F = lambda px, enc=keep, **how: dict(how, still=enc(px))                                      # noqa: E731
    put("moving_parts.jxl", jxl(W, H, [
        F(holes[0]), F(C(20, 14, 2, "all"), x=5, y=7, how=BLEND, ticks=70), F(C(13, 21, 3, "some"), x=31, y=3, how=BLEND, ticks=33, slot=2),
        F(C(30, 30, 4, "all"), x=-9, y=-7, how=REPLACE, source=1, ticks=20), F(C(9, 9, 5, "all"), x=55, y=40, how=ADD, source=2, ticks=0),
        F(C(W, H, 6, "all"), how=MUL, ticks=400), F(C(W, H, 7, "all"), ticks=1), F(C(33, 23, 8, "all"), x=20, y=20, how=BLEND, ticks=100000)], loop=4),
        "JPEG XL animation of parts laid over in each way, one of them not shown by itself")
    put("moving_rate.jxl", jxl(W, H, [F(p, lossy, ticks=1) for p in line], second=(30000, 1001), loop=1), "lossy JPEG XL animation of 29.97 frames a second")
    put("moving_box.jxl", jxl(W, H, [F(p, ticks=9, x=0) for p in line[:3]], second=(100, 1), box=True), "JPEG XL animation in boxes")
    put("moving_1.jxl", jxl(W, H, [F(line[0])]), "JPEG XL that says it moves, with one frame")
    put("moving_200.jxl", jxl(W, H, [F(line[0])] + [F(C(6 + k % 5, 5, k), x=k * 7 % 50, y=k * 11 % 40, how=k % 2, ticks=k % 40 + 1) for k in range(1, 200)]),
        "JPEG XL animation of 200 frames")
    big = [np.roll(big[0], 9 * k, 1) for k in range(3)]
    put("moving_big.jxl", jxl(700, 520, [F(big[0], ticks=40), F(big[1][:300, :400], x=77, y=90, how=BLEND, ticks=40), F(big[2], ticks=40)]), "JPEG XL animation of 700 x 520 pixels")
    whole = jxl(W, H, [F(p) for p in line[:4]])
    put("moving_cut.jxl", whole[:-200], "JPEG XL animation cut in its fourth frame")
    put("moving_bad.jxl", bad_jxl(W, H, [F(p) for p in line[:4]]), "JPEG XL animation whose third frame's data are damaged")


def bad_jxl(w, h, frames):
    two, three = len(jxl(w, h, frames[:2])), len(jxl(w, h, frames[:3]))
    blob = bytearray(jxl(w, h, frames))
    blob[two + 60:three - 20] = b"\xff" * (three - two - 80)
    return bytes(blob)
