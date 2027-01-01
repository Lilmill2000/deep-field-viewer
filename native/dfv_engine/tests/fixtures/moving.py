"""GIF and WebP animations made by hand, for make.py (`make`, item P6-F8) and
tests_native/test_frames.py, which makes more of them with the same writers.

Pillow writes one kind of animation, the one it reads best. The files here say
what an encoder may say: every way to dispose of a frame, parts of the canvas,
tables of their own, rows in four passes, see-through places. `gif` and `webp`
take the frames as dicts and give the file.
"""
import io
import struct


def gif_lzw(size, values):
    """`values` as GIF LZW of code size `size`, as encoders write it: the
    table grows to 4,096 codes, then a clear code."""
    clear = 1 << size
    out, acc, n, width = bytearray(), 0, 0, size + 1
    known, following, word = {}, 0, None

    def put(code):
        nonlocal acc, n
        acc |= code << n
        n += width
        while n >= 8:
            out.append(acc & 255)
            acc >>= 8
            n -= 8

    def fresh():
        nonlocal known, following, width
        put(clear)
        known, following, width = {(None, v): v for v in range(clear)}, clear + 2, size + 1

    fresh()
    for v in values:
        longer = known.get((word, v))
        if longer is not None:
            word = longer
            continue
        put(word)
        if following < 4096:
            known[word, v] = following
            width += following == 1 << width
            following += 1
        else:
            fresh()
        word = v
    if word is not None:
        put(word)
        width += following == 1 << width and width < 12
    put(clear + 1)
    if n:
        out.append(acc & 255)
    return bytes(out)


def sub_blocks(data):
    return b"".join(bytes([len(data[i:i + 255])]) + data[i:i + 255] for i in range(0, len(data), 255)) + b"\0"


def colour_table(colours):
    """(its size as the file says it, the table filled up with black)."""
    k = max(1, (len(colours) - 1).bit_length())
    return k - 1, b"".join(bytes(c) for c in colours) + bytes(3 * ((1 << k) - len(colours)))


def gif_loop(n, app=b"NETSCAPE2.0"):
    return b"\x21\xff\x0b" + app + b"\x03\x01" + struct.pack("<H", n) + b"\0"


def gif_control(ms=0, dispose=0, clear=None):
    """A graphic control extension."""
    return b"\x21\xf9\x04" + struct.pack("<BHBB", dispose << 2 | (clear is not None), ms // 10, clear or 0, 0)


def gif(w, h, palette, frames, loop=None, app=b"NETSCAPE2.0", background=0, end=b";"):
    """A GIF89a with a screen of `w` x `h`. A frame: `pixels` (rows of
    indices), `x`, `y`, `ms`, `dispose`, `clear` (the see-through index),
    `palette` (its own), `interlaced`, `size` (when it has no pixels), `lzw`
    (its data as they are), `code_size` (else what the colours need, 2 at
    least), `before` (blocks in front of its own). Without `ms`, `dispose` and
    `clear` it has no graphic control extension."""
    k, table = colour_table(palette) if palette else (0, b"")
    out = bytearray(b"GIF89a" + struct.pack("<HHBBB", w, h, (0x80 if palette else 0) | k, background, 0) + table)
    if loop is not None:
        out += gif_loop(loop, app)
    for f in frames:
        rows = f["pixels"]
        fw, fh = f.get("size") or (len(rows[0]), len(rows))
        own = f.get("palette")
        out += f.get("before", b"")
        if {"ms", "dispose", "clear"} & set(f):
            out += gif_control(f.get("ms", 0), f.get("dispose", 0), f.get("clear"))
        k, table = colour_table(own) if own else (0, b"")
        flags = (0x80 if own else 0) | (0x40 if f.get("interlaced") else 0) | k
        out += b"\x2c" + struct.pack("<HHHHB", f.get("x", 0), f.get("y", 0), fw, fh, flags) + table
        if f.get("interlaced"):
            rows = [rows[y] for start, step in ((0, 8), (4, 8), (2, 4), (1, 2)) for y in range(start, fh, step)]
        values = [int(v) for row in rows for v in row]
        size = f.get("code_size") or max(2, (len(own or palette or [0, 0]) - 1).bit_length(), max(values, default=0).bit_length())
        out += bytes([size]) + sub_blocks(f["lzw"] if "lzw" in f else gif_lzw(size, values))
    return bytes(out) + end


def riff_chunk(tag, data):
    return tag + struct.pack("<I", len(data)) + bytes(data) + b"\0" * (len(data) & 1)


def riff_chunks(blob):
    """[(tag, payload)] of a WebP file."""
    out, at = [], 12
    while at + 8 <= len(blob):
        n = struct.unpack("<I", blob[at + 4:at + 8])[0]
        out.append((blob[at:at + 4], blob[at + 8:at + 8 + n]))
        at += 8 + n + (n & 1)
    return out


def webp(w, h, frames, loop=0, background=(0, 0, 0, 0), alpha=True, icc=None, exif=None):
    """An animated WebP with a canvas of `w` x `h`; `frames`: `webp_frame`s."""
    u24 = lambda v: struct.pack("<I", v)[:3]                                        # noqa: E731
    flags = 2 | (0x10 if alpha else 0) | (0x20 if icc else 0) | (8 if exif else 0)
    body = riff_chunk(b"VP8X", bytes([flags, 0, 0, 0]) + u24(w - 1) + u24(h - 1))
    body += riff_chunk(b"ICCP", icc) if icc else b""
    r, g, b, a = background
    body += riff_chunk(b"ANIM", bytes([b, g, r, a]) + struct.pack("<H", loop))
    for f in frames:
        head = u24(f["x"] // 2) + u24(f["y"] // 2) + u24(f["w"] - 1) + u24(f["h"] - 1) + u24(f["ms"])
        head += bytes([(0 if f["blend"] else 2) | (1 if f["dispose"] else 0)])
        body += riff_chunk(b"ANMF", head + b"".join(riff_chunk(*c) for c in f["chunks"]))
    body += riff_chunk(b"EXIF", exif) if exif else b""
    return b"RIFF" + struct.pack("<I", 4 + len(body)) + b"WEBP" + body


def webp_frame(Image, pixels, x=0, y=0, ms=100, blend=True, dispose=False, **how):
    """A frame of these pixels (RGB or RGBA), coded by libwebp through Pillow
    as a still with `how`, which `still` keeps."""
    blob = io.BytesIO()
    Image.fromarray(pixels).save(blob, "WEBP", **how)
    chunks = [c for c in riff_chunks(blob.getvalue()) if c[0] in (b"ALPH", b"VP8 ", b"VP8L")]
    h, w = pixels.shape[:2]
    return dict(x=x, y=y, w=w, h=h, ms=ms, blend=blend, dispose=dispose, chunks=chunks, still=blob.getvalue())


def plain_alpha(np, plane, method):
    """An ALPH payload with the opacities `plane` not compressed, filtered by
    `method`: 0 not at all, 1 from the left, 2 from above, 3 from both."""
    a = np.pad(plane.astype(int), ((1, 0), (1, 0)))
    left, up, corner = a[1:, :-1], a[:-1, 1:], a[:-1, :-1]
    first = np.where(np.arange(plane.shape[1])[None, :] == 0, up, left)              # (the first row and column)
    first[1:, 1:] = {0: 0 * up, 1: left, 2: up, 3: np.clip(left + up - corner, 0, 255)}[method][1:, 1:]
    return bytes([method << 2]) + (a[1:, 1:] - (first if method else 0)).astype(np.uint8).tobytes()


def with_plain_alpha(np, frame, plane, method):
    """A lossy `webp_frame` with its opacities stored so."""
    assert any(tag == b"ALPH" for tag, _ in frame["chunks"])
    return dict(frame, chunks=[(tag, plain_alpha(np, plane, method) if tag == b"ALPH" else data) for tag, data in frame["chunks"]])


# What Pillow shows otherwise than browsers do, and why it is not followed
# (PHASE6_DESIGN 6.2, the note on F8). test_frames.py holds these to the rules
# themselves instead.
NOT_AS_PILLOW = {
    "moving_keeps_after_clear.gif": "Pillow takes a frame's disposal over to a later one that says 0",
    "moving_clear_opaque.gif": "Pillow clears to the background's colour when the frame it clears has no see-through index",
    "moving_first_back.gif": "a first frame that goes back to what was before it: Pillow leaves it there",
    "moving_dispose_5.gif": "disposals 5 to 7, which don't exist: Pillow goes back to the frame before",
    "moving_small_first.gif": "Pillow fills round a first frame smaller than the screen with the first colour",
    "moving_first_outside.gif": "the same; and the canvas grows to hold the first frame",
    "moving_late_outside.gif": "Pillow grows the canvas in the middle for a later frame that reaches out of it",
    "moving_late_loop.gif": "Pillow reads the loop count only before the first frame",
    "moving_animexts.gif": "Pillow doesn't know ANIMEXTS1.0",
    "moving_no_area.gif": "Pillow raises at a frame of 0 x 0 pixels",
    "moving_code_size_1.gif": "Pillow raises at an LZW code size of 1",
    "moving_two_controls.gif": "Pillow keeps the see-through index of the first of two graphic control extensions",
    "moving_no_flag.webp": "Pillow drops the opacity of a file whose alpha flag is off",
    "moving_opaque.webp": "the same: a cleared part comes out black",
}


def make(put, np, Image, icc):
    """The files `moving_*`; `put(name, blob, note)` writes one."""
    rng = np.random.default_rng(608)
    ramp = [(i * 17, 255 - i * 13, (i * 97) % 256) for i in range(16)]
    other = [(255 - i * 30, i * 36, 40 + i * 20) for i in range(8)]
    W, H = 61, 45
    yy, xx = np.mgrid[:H, :W]
    ground = (xx // 4 + yy // 5) % 15
    full = dict(pixels=ground, ms=100, clear=15)

    def spot(w, h, seed, n=15, holes=0.0):
        """`w` x `h` indices under `n`, some of them the see-through 15 (7 with fewer)."""
        r = np.random.default_rng(seed)
        px = (np.arange(w)[None, :] // 3 + np.arange(h)[:, None] // 2 + seed) % n
        return np.where(r.random((h, w)) < holes, 15 if n == 15 else 7, px)

    parts = [
        dict(pixels=ground, ms=100, clear=15),
        dict(pixels=spot(20, 14, 1, holes=.3), x=5, y=7, ms=70, clear=15, dispose=2),
        dict(pixels=spot(13, 21, 2, holes=.3), x=31, y=3, ms=30, clear=15, dispose=3),
        dict(pixels=spot(1, 1, 3), x=0, y=0, ms=20, dispose=1),
        dict(pixels=spot(1, 1, 4), x=W - 1, y=H - 1, ms=20, clear=15, dispose=3),
        dict(pixels=spot(24, 19, 5, n=7, holes=.2), x=20, y=20, ms=120, clear=7, palette=other, interlaced=True, dispose=3),
        dict(pixels=spot(W, H, 6, holes=.5), ms=90, clear=15, interlaced=True, dispose=1),
        dict(pixels=np.full((9, 9), 15), x=8, y=8, ms=50, clear=15, dispose=2),
        dict(pixels=spot(30, 5, 7, n=7), x=11, y=40, ms=40, palette=other, dispose=1),
        dict(pixels=spot(W, H, 8), ms=200, clear=15, dispose=2),
        dict(pixels=spot(33, 7, 9, holes=.2), x=2, y=30, ms=60, clear=15, interlaced=True, dispose=1),
        dict(pixels=spot(3, 3, 10), x=29, y=21, ms=10, clear=15, dispose=3)]
    put("moving_parts.gif", gif(W, H, ramp, parts, loop=0),
        "GIF animation: disposals 0 to 3, offsets, 1 x 1 frames, tables of their own, four passes, see-through places")
    noise = [dict(pixels=rng.integers(0, 256, (H, W)), ms=40, palette=rng.integers(0, 256, (256, 3)).tolist(), dispose=k % 2)
             for k in range(3)]
    put("moving_noise.gif", gif(W, H, None, noise, loop=2), "GIF animation of noise: a full LZW table, no global colour table")
    put("moving_1.gif", gif(W, H, ramp, [full], loop=0), "GIF that says it moves, with one frame")
    put("moving_2.gif", gif(W, H, ramp, [full, dict(pixels=spot(9, 9, 1), x=3, y=3, ms=250, dispose=1)], loop=1),
        "GIF animation of two frames that plays twice")
    many = [dict(pixels=spot(5, 5, k), x=k * 7 % (W - 5), y=k * 11 % (H - 5), ms=10 * (k % 7), clear=15, dispose=1 + k % 3)
            for k in range(1, 200)]
    put("moving_200.gif", gif(W, H, ramp, [full] + many, loop=0), "GIF animation of 200 frames")
    put("moving_no_time.gif", gif(W, H, ramp, [dict(f, ms=0) for f in parts[:4]]),
        "GIF animation whose times are 0, without a loop entry")
    put("moving_no_control.gif", gif(W, H, ramp, [dict(pixels=ground), dict(pixels=spot(9, 9, 1), x=3, y=3)], end=b""),
        "GIF animation without graphic control extensions, loop entry or trailer")
    put("moving_past_table.gif",
        gif(W, H, ramp[:4], [dict(pixels=ground % 4, ms=100), dict(pixels=spot(9, 9, 1, n=7), x=3, y=3, ms=100)], loop=0),
        "GIF animation with indices past its colour table (black)")
    two = gif(W, H, ramp, [full, parts[1], parts[2]], loop=0)
    put("moving_cut.gif", two[:-60], "GIF animation cut in its third frame")
    put("moving_bad_code.gif", gif(W, H, ramp, [full, dict(parts[1], lzw=b"\x10\xff\xff\xff" + bytes(20)), parts[2]], loop=0),
        "GIF animation whose second frame has a code past the LZW table")

    plain = dict(pixels=ground, ms=100)
    put("moving_keeps_after_clear.gif",
        gif(W, H, ramp, [full, parts[1], dict(parts[2], dispose=0), dict(parts[3], dispose=0), parts[4]], loop=0),
        "GIF animation: a disposal of 0 after others")
    put("moving_clear_opaque.gif",
        gif(W, H, ramp, [plain, dict(pixels=spot(20, 14, 1), x=5, y=7, ms=70, dispose=2), dict(pixels=spot(9, 9, 2), x=40, y=30, ms=70)],
            background=3, loop=0), "GIF animation: a part cleared where no frame has a see-through index")
    put("moving_first_back.gif", gif(W, H, ramp, [dict(plain, dispose=3), dict(parts[1], dispose=1)], loop=0),
        "GIF animation whose first frame goes back to what was before it")
    put("moving_dispose_5.gif",
        gif(W, H, ramp, [full] + [dict(pixels=spot(9, 9, k), x=k * 6, y=k * 4, ms=50, dispose=k) for k in (4, 5, 6, 7)], loop=0),
        "GIF animation: disposals 4 to 7")
    put("moving_small_first.gif", gif(W, H, ramp, [dict(parts[1], clear=None, dispose=1), dict(pixels=spot(9, 9, 2), x=40, y=30, ms=70)], loop=0),
        "GIF animation whose first frame is smaller than the screen")
    put("moving_first_outside.gif",
        gif(W, H, ramp, [dict(plain, x=9, y=6), dict(pixels=spot(30, 30, 2), x=50, y=30, ms=70, interlaced=True, dispose=3),
                         dict(pixels=spot(4, 4, 2), x=200, y=100, ms=70)], loop=0),
        "GIF animation whose first frame reaches out of the screen, a later one out of the canvas, one is beside it")
    put("moving_late_outside.gif",
        gif(W, H, ramp, [full, dict(pixels=spot(30, 30, 2, holes=.2), x=50, y=30, ms=70, clear=15, dispose=2),
                         dict(pixels=spot(30, 30, 3), x=40, y=20, ms=70, interlaced=True, dispose=3), parts[3]], loop=0),
        "GIF animation whose later frames reach out of the canvas")
    late = gif(W, H, ramp, [full, parts[3]], end=b"") + gif_loop(6) + b";"
    put("moving_late_loop.gif", late, "GIF animation whose loop entry comes last")
    put("moving_animexts.gif", gif(W, H, ramp, [full, parts[3]], loop=4, app=b"ANIMEXTS1.0"),
        "GIF animation whose loop entry is ANIMEXTS1.0's")
    put("moving_no_area.gif", gif(W, H, ramp, [full, dict(pixels=[], size=(0, 0), ms=300), parts[3]], loop=0),
        "GIF animation with a frame of 0 x 0 pixels")

    put("moving_code_size_1.gif",
        gif(W, H, [(0, 0, 0), (255, 255, 255)],
            [dict(pixels=ground % 2, ms=100), dict(pixels=rng.integers(0, 2, (30, 40)), x=9, y=7, ms=70, code_size=1),
             dict(pixels=spot(9, 9, 2, n=2), x=40, y=30, ms=70, clear=1, code_size=1)], loop=0),
        "GIF animation with the LZW code size 1, which the specification has written as 2")
    put("moving_two_controls.gif",
        gif(W, H, ramp, [full, dict(pixels=spot(20, 14, 1), x=5, y=7, ms=70, dispose=1, before=gif_control(500, 2, clear=3)),
                         dict(pixels=spot(9, 9, 2), x=40, y=30, ms=70, dispose=2, clear=4, before=gif_control(500, 3)), parts[3]], loop=0),
        "GIF animation with two graphic control extensions before an image (the later one counts, all of it)")

    # -- WebP -----------------------------------------------------------------------------------
    def cells(w, h, seed, alpha=None):
        """`w` x `h` pixels: a wave, and opacities (None: RGB; "all": all of them, else 0 or 255)."""
        v, u = np.mgrid[:h, :w]
        px = np.dstack([128 + 120 * np.sin((u + seed * 5) / 6.0), 128 + 120 * np.cos((v - seed * 3) / 5.0), (u * 3 + v * 5 + seed * 40) % 256])
        if alpha:
            a = (u * 7 + v * 3 + seed * 31) % 256
            px = np.dstack([px, a if alpha == "all" else np.where(a < 128, 0, 255)])
        return px.astype(np.uint8)

    def by_pillow(frames, **how):
        blob = io.BytesIO()
        first, *rest = [Image.fromarray(f) for f in frames]
        first.save(blob, "WEBP", save_all=True, append_images=rest, **how)
        return blob.getvalue()

    F = lambda *a, **k: webp_frame(Image, *a, **k)                                   # noqa: E731
    line = [cells(W, H, k) for k in range(4)]
    put("moving_lossy.webp", by_pillow(line, duration=[40, 0, 1000, 77], loop=0, quality=80), "lossy WebP animation (Pillow)")
    put("moving_lossless.webp", by_pillow([cells(W, H, k, "all") for k in range(3)], duration=50, loop=3, lossless=True),
        "lossless WebP animation with alpha (Pillow)")
    placed = [
        F(cells(W, H, 1, "all"), lossless=True),
        F(cells(20, 14, 2, "all"), x=6, y=8, ms=70, dispose=True, lossless=True),
        F(cells(13, 21, 3, "some"), x=10, y=4, ms=30, blend=False, lossless=True),
        F(cells(33, 17, 4, "all"), x=4, y=12, ms=20, dispose=True, quality=80),
        F(cells(33, 23, 5, "all"), x=20, y=6, ms=11, quality=60, method=2),
        F(cells(1, 1, 6), x=60, y=44, ms=10, quality=60),
        F(cells(30, 30, 7), x=2, y=2, ms=9, dispose=True, lossless=True),
        F(cells(W, H, 8, "some"), ms=100, dispose=True, quality=70),
        F(cells(27, 40, 9, "all"), x=30, y=2, ms=0, blend=False, dispose=True, quality=80),
        F(cells(W, H, 10, "all"), ms=16777215, lossless=True)]
    put("moving_mixed.webp", webp(W, H, placed, loop=5),
        "WebP animation: lossy frames with and without alpha and lossless ones, offsets, laid over or not, cleared or not")
    plain = [(W, H, 0), (20, 14, 1), (33, 23, 2), (51, 31, 3)]
    plain = [with_plain_alpha(np, F(px, x=2 * m, y=4 * m, ms=70, quality=80, dispose=m == 2), px[:, :, 3], m)
             for m, px in ((m, cells(w, h, m, "all")) for w, h, m in plain)]
    put("moving_plain_alpha.webp", webp(W, H, plain + placed[1:2] + plain[1:2]),
        "WebP animation: lossy frames whose opacities are not compressed, filtered in each way")
    put("moving_background.webp", webp(W, H, [placed[1], placed[3], placed[5]], background=(200, 10, 30, 255)),
        "WebP animation with a background colour and a first frame smaller than its canvas")
    put("moving_opaque.webp", webp(W, H, [F(line[0], quality=80), F(line[1], ms=30, lossless=True), placed[6], placed[5]], alpha=False),
        "WebP animation without alpha, lossy and lossless, whose last but one is cleared")
    put("moving_no_flag.webp", webp(W, H, placed[:5], alpha=False), "WebP animation with see-through frames and no alpha flag")
    exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0"
    put("moving_turned.webp", webp(W, H, placed[:2], icc=icc, exif=exif), "WebP animation with a profile and EXIF Orientation 6")
    put("moving_1.webp", webp(W, H, placed[:1]), "WebP that says it moves, with one frame")
    small = [F(cells(4 + k % 5, 3 + k % 4, k, "all"), x=k * 6 % 50, y=k * 10 % 38, ms=k, dispose=k % 3 == 0, blend=k % 5 > 0,
               lossless=k % 2 == 0, quality=50) for k in range(1, 200)]
    put("moving_200.webp", webp(W, H, placed[:1] + small), "WebP animation of 200 frames")
    put("moving_no_time.webp", webp(W, H, [dict(f, ms=0) for f in placed[:3]], loop=1), "WebP animation whose times are 0, played once")
    whole = webp(W, H, placed[:4])
    put("moving_cut.webp", whole[:-300], "WebP animation cut in its fourth frame")
    broken = [dict(f) for f in placed[:4]]
    tag, data = broken[2]["chunks"][0]
    broken[2]["chunks"] = [(tag, data[:12] + b"\xff" * (len(data) - 12))]
    put("moving_bad.webp", webp(W, H, broken), "WebP animation whose third frame's data are damaged")
    big = photo_like(np, 400, 520)
    put("moving_big.webp", webp(520, 400, [F(big, quality=80), F(np.dstack([big[::-1], big[:, :, 0]]), quality=80, dispose=True),
                                           F(np.dstack([big[:, ::-1], big[:, :, 1]])[:300, :400], x=100, y=60, quality=80),
                                           F(np.dstack([big, big[:, :, 2]]), lossless=True)]),
        "WebP animation of 520 x 400 pixels: several rows of macroblocks at once")


def photo_like(np, h, w):
    v, u = np.mgrid[:h, :w]
    px = np.dstack([110 + 90 * np.sin(u / 31.0 + v / 57.0), 128 + 100 * np.cos(v / 23.0), 90 + 70 * np.sin(u * v / 9000.0)])
    return np.clip(px + np.random.default_rng(5).normal(0, 6, px.shape), 0, 255).astype(np.uint8)
