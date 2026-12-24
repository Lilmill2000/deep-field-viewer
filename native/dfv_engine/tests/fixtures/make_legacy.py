"""The ten old kinds (PHASE6_DESIGN F1 and F2) for tests/legacy.rs, for make.py (`make`).

SGI, Sun raster, MSP, DCX, XBM, XPM, ICNS, BLP, IM and Photo CD in every variety that is read: what Pillow writes, and
the rest by the formats' descriptions, from pictures that are known. Into <out>/old:

  <name>       the file, in some cases with an ending of another kind
  <name>.rgb   what must be shown of it, 8-bit RGB on white, worked out here from the picture it was made of
  old.json     for each: kind, size, bits, whether it is grey, how many pictures it has, and what 1.1.0 makes of it
               (through Pillow): "same", or "other" with its number in GATE1 1.4, or "refused" (`item` "new")

make.py ends when 1.1.0 makes anything else of one of them than is said here.
"""
import io
import json
import os
import struct

W, H = 61, 42           # odd, and more than a run of 127 numbers is long, in three channels


def on_white(np, rgba):
    a = rgba[..., 3:].astype(int)
    return ((rgba[..., :3].astype(int) * a + 255 * (255 - a) + 127) // 255).astype(np.uint8)


def pack_bits_like(row, unit, most, run, literal):
    """`row` (numbers) as runs and literals of at most `most`: run(n, value) and literal(numbers) give the bytes."""
    out, i, n = bytearray(), 0, len(row)
    while i < n:
        j = i
        while j < n and j - i < most and row[j] == row[i]:
            j += 1
        if j - i >= unit:
            out += run(j - i, row[i])
            i = j
            continue
        j = i + 1
        while j < n and j - i < most and not (j + unit <= n and len(set(row[j:j + unit])) == 1):
            j += 1
        out += literal(row[i:j])
        i = j
    return bytes(out)


# -- the writers -----------------------------------------------------------------------------------------

def sgi(np, planes, rle=False, dim=None, colormap=0):
    """`planes`: (channels, rows, columns) of uint8 or uint16."""
    z, h, w = planes.shape
    size = planes.dtype.itemsize
    head = struct.pack(">HBBHHHHII4x80sI", 474, rle, size, dim or (3 if z > 1 else 2), w, h, z, 0, 255, b"a name", colormap)
    rows = [planes[c, h - 1 - y].tolist() for c in range(z) for y in range(h)]
    form = ">%dH" if size == 2 else "%dB"
    if not rle:
        return head.ljust(512, b"\0") + b"".join(struct.pack(form % w, *r) for r in rows)
    packed = [pack_bits_like(r, 3, 127, lambda n, v: struct.pack(form % 2, n, v),
                             lambda v: struct.pack(form % (len(v) + 1), 0x80 | len(v), *v)) + bytes(size) for r in rows]
    at, starts = 512 + 8 * len(rows), []
    for p in packed:
        starts.append(at)
        at += len(p)
    return (head.ljust(512, b"\0") + struct.pack(">%dI" % len(rows), *starts)
            + struct.pack(">%dI" % len(rows), *map(len, packed)) + b"".join(packed))


def sun(w, h, depth, layout, rows, table=b"", table_kind=None):
    """`rows`: the packed rows without their filling."""
    line = (w * depth + 15) // 16 * 2
    body = b"".join(r.ljust(line, b"\0") for r in rows)
    if layout == 2:
        body = pack_bits_like(body, 3, 256, lambda n, v: bytes([0x80, n - 1, v]),
                              lambda v: b"".join(b"\x80\0" if b == 0x80 else bytes([b]) for b in v))
    kind = table_kind if table_kind is not None else int(bool(table))
    return struct.pack(">8I", 0x59A66A95, w, h, depth, len(body), layout, kind, len(table)) + table + body


def msp(w, h, rows, packed):
    """Of 1-bit rows (1 is white), packed or not."""
    head = [0x694C, 0x536E] if packed else [0x6144, 0x4D6E]
    head += [w, h, 1, 1, 1, 1, w, h, 0, 0, 0, 0, 0, 0]
    for v in head[:12]:
        head[12] ^= v
    out = struct.pack("<16H", *head)
    if not packed:
        return out + b"".join(rows)
    rows = [b"" if set(r) == {0xFF} else pack_bits_like(r, 3, 255, lambda n, v: bytes([0, n, v]), lambda v: bytes([len(v)]) + v)
            for r in rows]
    return out + struct.pack("<%dH" % h, *map(len, rows)) + b"".join(rows)


def dcx(pages, ended=True):
    at, places = 4 + 4 * (len(pages) + ended), []
    for p in pages:
        places.append(at)
        at += len(p)
    return struct.pack("<%dI" % (1 + len(pages) + ended), 0x3ADE68B1, *places, *([0] if ended else [])) + b"".join(pages)


def xbm(np, black, name="pic", x10=False, head="", brace=" = {\n", kind="static unsigned char", after="", number="0x%02X", before="", behind=""):
    h, w = black.shape
    bits = np.packbits(np.pad(black, ((0, 0), (0, -w % (16 if x10 else 8)))), axis=1, bitorder="little").tobytes()
    numbers = [f"0x{v:04x}" for v in struct.unpack("<%dH" % (len(bits) // 2), bits)] if x10 else [number % b for b in bits]
    lines = [before + ", ".join(numbers[i:i + 12]) for i in range(0, len(numbers), 12)]
    return (f"{head}#define {name}_width {w}\n#define {name}_height {h}\n{after}{'static short' if x10 else kind} "
            f"{name}_bits[]{brace}{(','+behind+chr(10)).join(lines)}}};\n").encode()


def xpm(names, rows, letters, head="/* XPM */\nstatic char *pic[] = {\n", quote='"%s",\n', tail="};\n", more=""):
    """`names`: what a line says behind the letters of each colour; `rows`: colour numbers."""
    out = head + quote % f"{len(rows[0])} {len(rows)} {len(names)} {len(letters[0])}{more}"
    out += "".join(quote % (letters[i] + n) for i, n in enumerate(names))
    return (out + "".join(quote % "".join(letters[i] for i in r) for r in rows) + tail).encode("latin-1")


def icns(parts):
    body = b"".join(name + struct.pack(">I", len(data) + 8) + data for name, data in parts)
    return b"icns" + struct.pack(">I", len(body) + 8) + body


def icns_packed(planes):
    return b"".join(pack_bits_like(p.ravel().tolist(), 3, 128, lambda n, v: bytes([n + 125, v]),
                                   lambda v: bytes([len(v) - 1]) + bytes(v)) for p in planes)


def blp(version, w, h, pixels, compression=1, encoding=1, bits=0, blocks=0, table=None, between=b"", length=None):
    """`between`: a JPEG's shared head; `table`: 256 colours as BGRA."""
    head = struct.pack("<4sI", b"BLP%d" % version, compression)
    head += struct.pack("<IIIII", bits, w, h, 5, 0) if version == 1 else struct.pack("<BBBBII", encoding, bits, blocks, 0, w, h)
    middle = table if table is not None else struct.pack("<I", len(between)) + between if compression == 0 else bytes(1024)
    at = len(head) + 128 + len(middle)
    size = len(pixels) if length is None else length
    return head + struct.pack("<16I", at, *[0] * 15) + struct.pack("<16I", size, *[0] * 15) + middle + pixels


def im(kind, w, h, pixels, lut=None, frames=1, ends="\r\n", more="", size=None):
    head = "".join(f"{line}{ends}" for line in (f"Image type: {kind}", f"Name: a name{more}", size or f"Image size (x*y): {w}*{h}",
                                                f"File size (no of images): {frames}", *(["Lut: 1"] if lut else []))).encode()
    return head.ljust(511, b"\0") + b"\x1a" + (lut or b"") + pixels


def pcd(np, y, c1, c2, turn):
    """`y`: 512 x 768; `c1`, `c2`: 256 x 384."""
    head = bytearray(96 * 2048)
    head[:7], head[2048:2055] = b"PCD_OPA", b"PCD_IPI"
    head[2048 + 1538] = turn
    rows = b"".join(y[2 * r].tobytes() + y[2 * r + 1].tobytes() + c1[r].tobytes() + c2[r].tobytes() for r in range(256))
    return bytes(head) + rows


# -- the files -------------------------------------------------------------------------------------------

def make(out, np, Image, formats):
    import imagecodecs
    folder = os.path.join(out, "old")
    os.makedirs(folder)
    index, wrong = [], []

    def v110(path):
        """What 1.1.0 shows of the file, as RGB; or why Pillow refuses it."""
        try:
            got = formats._read_pillow(path, os.path.splitext(path)[1].lower(), 1, 16 << 30)
        except Exception as exc:
            return repr(exc)
        pixels, _bits = formats.to_rgb8(got.pixels, depth=got.depth, premultiplied=got.premultiplied, linear=got.linear)
        return np.asarray(pixels)

    def add(name, kind, blob, shown, note, item=None, bits=8, grey=False, pages=1, warned=False):
        shown = np.asarray(shown)
        if shown.ndim == 2:
            shown = np.dstack([shown] * 3)
        assert shown.dtype == np.uint8, (name, shown.dtype)
        path = os.path.join(folder, name)
        with open(path, "wb") as fh:
            fh.write(blob)
        with open(path + ".rgb", "wb") as fh:
            fh.write(shown.tobytes())
        old = v110(path)
        said = "refused" if isinstance(old, str) else "same" if old.shape == shown.shape and (old == shown).all() else "other"
        if said != {None: "same", "new": "refused"}.get(item, "other"):
            differs = old if isinstance(old, str) else np.abs(old.astype(int) - shown).max() if old.shape == shown.shape else old.shape
            wrong.append(f"{name}: 1.1.0: {said} ({differs}), and not what `item` says: {item}")
        index.append(dict(name=name, kind=kind, width=shown.shape[1], height=shown.shape[0], bits=bits, grey=bool(grey),
                          pages=pages, warned=warned, v110=said, item=item, note=note))

    def saved(image, fmt, **how):
        blob = io.BytesIO()
        image.save(blob, fmt, **how)
        return blob.getvalue()

    rng = np.random.default_rng(612)
    y, x = np.mgrid[:H, :W]
    smooth = np.dstack([x * 255 // (W - 1), y * 255 // (H - 1), (x + y) * 255 // (W + H - 2)]).astype(np.uint8)
    pic = smooth.copy()
    pic[5:15, 20:50] = (250, 60, 10)                                    # long runs,
    pic[20:30] = rng.integers(0, 256, (10, W, 3), dtype=np.uint8)       # and none
    grey = pic[:, :, 0]
    alpha = np.where(x < 20, 255, np.where(x < 40, 0, y * 6)).astype(np.uint8)
    rgba, la = np.dstack([pic, alpha]), np.dstack([grey, alpha])
    white = pic[:, :, 1] > 127
    bw = np.where(white, 255, 0).astype(np.uint8)
    seen, grey_seen = on_white(np, rgba), on_white(np, np.dstack([grey] * 3 + [alpha]))
    deep = rng.integers(0, 65536, (4, H, W), dtype=np.uint16)
    deep[:, 5:15, 20:50] = 0x1234
    few = Image.fromarray(pic).quantize(200)
    numbers, colours = np.asarray(few), np.array(few.getpalette()[:768], np.uint8).reshape(-1, 3)
    colours = np.vstack([colours, np.zeros((256 - len(colours), 3), np.uint8)])
    wide = np.tile(smooth, (1, 5, 1))                                   # 305 wide: longer than one run
    line = (W + 7) // 8

    # -- SGI
    chan = pic.transpose(2, 0, 1)
    for label, image, shown, g in (("grey", Image.fromarray(grey), grey, True), ("rgb", Image.fromarray(pic), pic, False),
                                   ("rgba", Image.fromarray(rgba), seen, False)):
        add(f"sgi_{label}.sgi", "sgi", saved(image, "SGI"), shown, f"{label}, by Pillow", grey=g)
        add(f"sgi_{label}_16.sgi", "sgi", saved(image, "SGI", bpc=2), shown, f"{label}, 16 bits, by Pillow", grey=g, bits=16)
    add("sgi_grey_rle.bw", "sgi", sgi(np, grey[None], True), grey, "grey, packed", grey=True)
    add("sgi_rgb_rle.rgb", "sgi", sgi(np, chan, True), pic, "RGB, packed")
    add("sgi_rgb_rle_wide.sgi", "sgi", sgi(np, wide.transpose(2, 0, 1), True), wide, "RGB, packed, 305 wide")
    add("sgi_rgba_rle.sgi", "sgi", sgi(np, rgba.transpose(2, 0, 1), True), seen, "RGB with an opacity, packed")
    high = (deep >> 8).astype(np.uint8)
    add("sgi_rgb_16_deep.sgi", "sgi", sgi(np, deep[:3]), high[:3].transpose(1, 2, 0), "RGB of 16 bits", bits=16)
    add("sgi_rgb_16_rle.sgi", "sgi", sgi(np, deep[:3], True), high[:3].transpose(1, 2, 0), "RGB of 16 bits, packed", bits=16)
    add("sgi_grey_16_rle.sgi", "sgi", sgi(np, deep[:1], True), high[0], "grey of 16 bits, packed", bits=16, grey=True)
    add("sgi_la.sgi", "sgi", sgi(np, la.transpose(2, 0, 1)), grey_seen, "grey with an opacity", item="new", grey=True)
    add("sgi_la_rle.sgi", "sgi", sgi(np, la.transpose(2, 0, 1), True), grey_seen, "grey with an opacity, packed", item="new", grey=True)
    add("sgi_row.sgi", "sgi", sgi(np, grey[None, :1], dim=1), grey[:1], "one row (1 dimension)", grey=True)
    add("sgi_named.jpg", "sgi", sgi(np, chan, True), pic, "RGB, packed, named .jpg")

    # -- Sun raster
    index_table = colours.T.tobytes()
    greys = np.repeat(np.arange(0, 256, 17, dtype=np.uint8)[:, None], 3, 1)
    nibbles = lambda a: [bytes((r[0::2] << 4) | r[1::2]) for r in np.pad(a, ((0, 0), (0, W % 2)))]
    small = numbers & 15
    sixteen = colours[:16]
    bits = [np.packbits(~r).tobytes() for r in white]
    bgr, rgb_rows = [r.tobytes() for r in pic[:, :, ::-1]], [r.tobytes() for r in pic]
    pad = np.full((H, W, 1), 99, np.uint8)
    for layout in (0, 1, 2, 3, 4, 5):
        how, first = ("packed", 42 if layout == 2 else None) if layout == 2 else (f"layout {layout}", None)
        three = rgb_rows if layout == 3 else bgr
        order = pic if layout == 3 else pic[:, :, ::-1]
        # (The rows of 61 x 3 and of 61 bytes are filled up: a packed one of Pillow's isn't.)
        add(f"sun_24_{layout}.ras", "sun", sun(W, H, 24, layout, three), pic, f"24 bits, {how}", item=first)
        add(f"sun_32_{layout}.ras", "sun", sun(W, H, 32, layout, [r.tobytes() for r in np.dstack([pad, order])]), pic,
            f"32 bits, {how}", item=43)
        add(f"sun_8_{layout}.ras", "sun", sun(W, H, 8, layout, [r.tobytes() for r in grey]), grey, f"8 bits, {how}", item=first, grey=True)
        add(f"sun_8_table_{layout}.ras", "sun", sun(W, H, 8, layout, [r.tobytes() for r in numbers], index_table), colours[numbers],
            f"8 bits with a table, {how}", item=first)
        add(f"sun_1_{layout}.ras", "sun", sun(W, H, 1, layout, bits), bw, f"1 bit, {how}")
    even = pic[:, :60]
    add("sun_24_packed_even.ras", "sun", sun(60, H, 24, 2, [r.tobytes() for r in even[:, :, ::-1]]), even, "24 bits, packed, rows of an even length")
    add("sun_8_packed_even.ras", "sun", sun(60, H, 8, 2, [r.tobytes() for r in numbers[:, :60]], index_table), colours[numbers[:, :60]],
        "8 bits with a table, packed, rows of an even length")
    add("sun_4.ras", "sun", sun(W, H, 4, 1, nibbles(small)), small * 17, "4 bits", grey=True)
    add("sun_4_table.ras", "sun", sun(W, H, 4, 1, nibbles(small), sixteen.T.tobytes()), sixteen[small], "4 bits with a table")
    add("sun_4_packed.ras", "sun", sun(W, H, 4, 2, nibbles(small), sixteen.T.tobytes()), sixteen[small], "4 bits with a table, packed", item=43)
    two = np.array([[200, 30, 40], [10, 220, 90]], np.uint8)
    add("sun_1_table.ras", "sun", sun(W, H, 1, 1, bits, two.T.tobytes()), two[(~white).astype(int)], "1 bit with two colours", item="new")
    add("sun_8_short_table.ras", "sun", sun(W, H, 8, 1, [r.tobytes() for r in small], sixteen.T.tobytes()), sixteen[small],
        "8 bits with a table of 16 colours")
    add("sun_8_raw_table.ras", "sun", sun(W, H, 8, 1, [r.tobytes() for r in grey], bytes(30), 2), grey, "8 bits with a table of an unknown kind",
        item="new", grey=True)
    add("sun_named.png", "sun", sun(W, H, 24, 1, bgr), pic, "24 bits, named .png")

    # -- MSP
    ones = [np.packbits(r).tobytes() for r in white]
    add("msp_1.msp", "msp", saved(Image.fromarray(bw).convert("1"), "MSP"), bw, "version 1, by Pillow")
    add("msp_1_own.msp", "msp", msp(W, H, ones, False), bw, "version 1")
    # (What fills the last byte of a row: 1, as in a row that is white.)
    filled = np.pad(white, ((0, 0), (0, -W % 8)), constant_values=True)
    blank = white.copy()
    blank[3:6] = True
    filled[3:6] = True
    add("msp_2.msp", "msp", msp(W, H, [np.packbits(r).tobytes() for r in filled], True), np.where(blank, 255, 0).astype(np.uint8), "version 2, packed, with white rows of no bytes")
    add("msp_named.bin", "msp", msp(W, H, ones, False), bw, "version 1, named .bin")

    # -- DCX
    pcx = lambda a, **how: saved(Image.fromarray(a), "PCX", **how)
    other = 255 - pic
    add("dcx_1.dcx", "dcx", dcx([pcx(pic)]), pic, "one page")
    add("dcx_3.dcx", "dcx", dcx([pcx(pic), pcx(other), pcx(grey)]), pic, "three pages, the first shown", pages=3)
    add("dcx_table.dcx", "dcx", dcx([saved(few, "PCX")]), colours[numbers], "one page of 256 colours")
    add("dcx_table_2.dcx", "dcx", dcx([saved(few, "PCX"), pcx(other)]), colours[numbers], "two pages, the first of 256 colours", item=44, pages=2)
    add("dcx_bw.dcx", "dcx", dcx([saved(Image.fromarray(bw).convert("1"), "PCX")] * 2), bw, "two pages of a fax", pages=2)
    add("dcx_named.tif", "dcx", dcx([pcx(pic)]), pic, "one page, named .tif")

    # -- XBM: a bit that is set is black, where Pillow shows it white (GATE1 1.4 item 42)
    black = ~white
    add("xbm_pillow.xbm", "xbm", saved(Image.fromarray(bw).convert("1"), "XBM"), 255 - bw, "by Pillow, which writes white as black", item=42)
    add("xbm_hot.xbm", "xbm", saved(Image.fromarray(bw).convert("1"), "XBM", hotspot=(3, 4)), 255 - bw, "by Pillow, with a hot spot", item=42)
    add("xbm_x11.xbm", "xbm", xbm(np, black), bw, "X11", item=42)
    add("xbm_x10.xbm", "xbm", xbm(np, black, x10=True), bw, "X10", item="new")
    add("xbm_gimp.xbm", "xbm", xbm(np, black, head="/* Created with GIMP */\n"), bw, "with a comment first", item=42)
    add("xbm_long.xbm", "xbm", xbm(np, black, head="/* " + "a word or two " * 60 + "*/\n\n", brace="\n =\n{ ", kind="static const char",
                                   after="#define pic_x_hot 1\n#define pic_y_hot 2\n/* bits */\n"), bw, "with long comments, and the brace on its own line", item="new")
    add("xbm_shortcut.xbm", "xbm", xbm(np, black, name="shortcut", kind="static char"), bw, "a name with \"short\" in it", item=42)
    for label, kind in (("plain", "unsigned char"), ("const", "const unsigned char"), ("const_char", "const char"), ("uint8", "static const uint8_t")):
        add(f"xbm_{label}.xbm", "xbm", xbm(np, black, kind=kind), bw, f"of the type {kind}", item=42)
    add("xbm_progmem.h", "xbm", xbm(np, black, head="#ifndef PIC_H\n#define PIC_H\n// a sign\n", kind="const unsigned char", brace=" PROGMEM = {\n"), bw,
        "a header for a small computer", item="new")
    add("xbm_comments.xbm", "xbm", xbm(np, black, before="/* row */ ", behind=" /* its end */"), bw, "comments between the numbers", item=42)
    add("xbm_slashes.xbm", "xbm", xbm(np, black, behind=" // a row, 0"), bw, "comments to the end of the line", item=42)
    add("xbm_casts.xbm", "xbm", xbm(np, black, number="(char)0x%02x"), bw, "casts", item=42)
    add("xbm_decimal.xbm", "xbm", xbm(np, black, number="%d"), bw, "decimal numbers", item="new")
    add("xbm_named.txt", "xbm", xbm(np, black, name="a_width_b"), bw, "named .txt", item=42)

    # -- XPM
    letters1 = [chr(c) for c in range(35, 127) if c != 92]
    letters2 = [a + b for a in letters1 for b in letters1[::7]]
    tens = numbers % 60
    hexed = ["\tc #%02X%02X%02X" % tuple(c) for c in colours]
    add("xpm_1.xpm", "xpm", xpm(hexed[:60], tens.tolist(), letters1), colours[:60][tens], "a letter for a pixel")
    add("xpm_2.xpm", "xpm", xpm(hexed[:200], numbers.tolist(), letters2), colours[numbers], "two letters for a pixel")
    none = np.where(alpha == 0, 0, 1 + numbers % 50)
    add("xpm_none.xpm", "xpm", xpm(["\tc None"] + hexed[:50], none.tolist(), letters1),
        np.where((none == 0)[..., None], 255, colours[none - 1]).astype(np.uint8), "with None")
    every = np.arange(W * H).reshape(H, W)
    many = ["\tc #%06X" % (i * 6007 % (1 << 24)) for i in range(W * H)]
    all_colours = np.array([[i * 6007 >> 16 & 255, i * 6007 >> 8 & 255, i * 6007 & 255] for i in range(W * H)], np.uint8)[every]
    four = ["%04d" % i for i in range(W * H)]
    add("xpm_4.xpm", "xpm", xpm(many, every.tolist(), four), all_colours, f"four letters for a pixel, {W * H} colours")
    add("xpm_3.xpm", "xpm", xpm(many, every.tolist(), [f[0] + a + b for f in "abcdefghijk" for a in letters1[:16] for b in letters1[:16]]), all_colours,
        "three letters for a pixel")
    say = ["\tc red", " c light goldenrod  m black", "\ts none c None", " m white g4 gray50 g #888", "\ts bg\tc #f80 m black", " c #ffff80800000",
           " C DarkSlateGray4", " c gray77", " m black", " c #FFF800000", " c Gainsboro s x", " c grey", " c green", " c #000000000000"]
    is_ = [(255, 0, 0), (238, 221, 130), (255, 255, 255), (136, 136, 136), (255, 136, 0), (255, 128, 0), (82, 139, 139), (196,) * 3, (0, 0, 0),
           (255, 128, 0), (220,) * 3, (190,) * 3, (0, 255, 0), (0, 0, 0)]
    looks = (x // 5 + y // 7 * 3) % len(say)
    named = np.array(is_, np.uint8)[looks]
    signs = [" ", ".", "X", "o", "O", "+", "@", "#", "$", "%", "&", "*", "=", "/"]
    add("xpm_names.xpm", "xpm", xpm(say, looks.tolist(), signs, more=" 3 4 XPMEXT",
        head='/* XPM */\n/* a "comment" */\nstatic const char * const pic[] = {\n/* columns rows colors chars-per-pixel */\n'), named, "colours by name and for other screens", item="new")
    digits = ["\tc #f80", " c #FFF800000", " c #ffff80800000", "\tc #0a5"]
    add("xpm_digits.xpm", "xpm", xpm(digits, (looks % 4).tolist(), signs), np.array([(255, 136, 0), (255, 128, 0), (255, 128, 0), (0, 170, 85)], np.uint8)[looks % 4],
        "colours of 3, 9 and 12 digits", item=46)
    add("xpm_one_line.xpm", "xpm", xpm(say, looks.tolist(), signs, quote='"%s",').replace(b"\n", b" "), named, "all in one line", item="new")
    add("xpm2.xpm", "xpm", xpm(say, looks.tolist(), signs, head="! XPM2\n", quote="%s\n", tail=""), named, "XPM 2", item="new")
    add("xpm_named.c", "xpm", xpm(hexed[:60], tens.tolist(), letters1), colours[:60][tens], "named .c")

    # -- ICNS
    def icon(side, seed=1):
        yy, xx = np.mgrid[:side, :side] * 255 // (side - 1)
        a = np.where((xx - 128) ** 2 + (yy - 128) ** 2 < 100 ** 2, 255, np.where(xx > yy, 90, 0))
        return np.dstack([xx, yy, (xx * seed + yy) % 256, a]).astype(np.uint8)
    png = lambda a, **how: saved(Image.fromarray(a), "PNG", **how)
    colour_planes = lambda a: icns_packed([a[:, :, c] for c in range(3)])
    argb = lambda a: b"ARGB" + icns_packed([a[:, :, c] for c in (3, 0, 1, 2)])
    i16, i32, i48, i64, i128 = icon(16), icon(32), icon(48), icon(64), icon(128)
    opaque = lambda a: a[:, :, :3]
    big = saved(Image.fromarray(i32), "ICNS")
    with Image.open(io.BytesIO(big)) as back:
        back.load()
        big_seen = on_white(np, np.asarray(back.convert("RGBA")))
    add("icns_pillow.icns", "icns", big, big_seen, "by Pillow, up to 1024 pixels a side")
    add("icns_is32.icns", "icns", icns([(b"is32", colour_planes(i16)), (b"s8mk", i16[:, :, 3].tobytes())]), on_white(np, i16), "16 pixels, packed, with a mask")
    add("icns_il32.icns", "icns", icns([(b"is32", colour_planes(i16)), (b"il32", colour_planes(i32)), (b"l8mk", i32[:, :, 3].tobytes())]),
        on_white(np, i32), "32 pixels, packed, with a mask")
    add("icns_il32_plain.icns", "icns", icns([(b"il32", opaque(i32).tobytes())]), opaque(i32), "32 pixels as they are, no mask")
    add("icns_ih32.icns", "icns", icns([(b"ih32", colour_planes(i48)), (b"h8mk", i48[:, :, 3].tobytes())]), on_white(np, i48), "48 pixels, packed, with a mask")
    add("icns_it32.icns", "icns", icns([(b"it32", bytes(4) + colour_planes(i128)), (b"t8mk", i128[:, :, 3].tobytes()), (b"il32", colour_planes(i32))]),
        on_white(np, i128), "128 pixels, packed, with a mask")
    add("icns_png.icns", "icns", icns([(b"TOC ", bytes(8)), (b"ic11", png(i32)), (b"ic07", png(i128))]), on_white(np, i128), "PNGs, the largest shown")
    lossless = imagecodecs.jpeg2k_encode(i128, level=0, codecformat="jp2")
    add("icns_jp2.icns", "icns", icns([(b"ic07", lossless), (b"il32", colour_planes(i32))]), on_white(np, i128), "a JPEG 2000 of 128 pixels")
    stream = imagecodecs.jpeg2k_encode(opaque(i128), level=0, codecformat="j2k")
    add("icns_j2k.icns", "icns", icns([(b"ic07", stream)]), opaque(i128), "a bare JPEG 2000 stream")
    add("icns_retina.icns", "icns", icns([(b"ih32", colour_planes(i48)), (b"ic12", png(i64))]), on_white(np, i64),
        "48 pixels, and 32 for a fine screen: 64", item=47)
    add("icns_argb.icns", "icns", icns([(b"ic04", argb(i16)), (b"ic05", argb(i32))]), on_white(np, i32), "ARGB of 32 pixels", item="new")
    add("icns_damaged_one.icns", "icns", icns([(b"ic07", b"no picture"), (b"il32", colour_planes(i32))]), opaque(i32), "the largest is no picture: the next", item="new", warned=True)
    add("icns_cut_one.icns", "icns", icns([(b"ic07", png(i128)[:-300]), (b"il32", colour_planes(i32))]), opaque(i32), "the largest is cut short: the next", item="new", warned=True)
    few128 = Image.fromarray(opaque(i128)).quantize(100)
    add("icns_palette.icns", "icns", icns([(b"ic07", saved(few128, "PNG"))]), np.asarray(few128.convert("RGB")), "a PNG with a colour table", item=47)
    add("icns_named.ico", "icns", icns([(b"ic11", png(i32))]), on_white(np, i32), "named .ico")

    # -- BLP
    table = np.dstack([colours[:, ::-1][None], np.zeros((1, 256, 1), np.uint8)])[0]
    see = few.copy()
    faint = np.dstack([colours[None, :200], (np.arange(200)[None, :, None] * 7 % 256).astype(np.uint8)])[0]
    see.putpalette(faint.tobytes(), "RGBA")
    flat = numbers.tobytes()
    behind = {8: alpha.tobytes(), 4: None, 1: np.packbits(alpha.ravel() > 0, bitorder="little").tobytes()}
    four_bits = np.pad(alpha.ravel() >> 4, (0, W * H % 2))
    behind[4] = (four_bits[0::2] | four_bits[1::2] << 4).tobytes()
    opacity = {8: alpha, 4: (alpha >> 4) * 17, 1: np.where(alpha > 0, 255, 0).astype(np.uint8)}
    for v in (1, 2):
        add(f"blp{v}_pillow.blp", "blp", saved(few, "BLP", blp_version=f"BLP{v}"), colours[numbers], f"BLP{v}, by Pillow")
        add(f"blp{v}_pillow_alpha.blp", "blp", saved(see, "BLP", blp_version=f"BLP{v}"), on_white(np, faint[numbers]), f"BLP{v} with opacities in its table, by Pillow")
        for n in (1, 4, 8):
            add(f"blp{v}_table_{n}.blp", "blp", blp(v, W, H, flat + behind[n], bits=n, table=table.tobytes()), on_white(np, np.dstack([colours[numbers], opacity[n]])),
                f"BLP{v}, a table, and opacities of {n} bits behind", item=48)
    inks = np.dstack([pic[:, :, ::-1], alpha])
    jpeg4 = imagecodecs.jpeg8_encode(inks, level=95, colorspace="CMYK", outcolorspace="CMYK", subsampling="444")
    back = imagecodecs.jpeg8_decode(jpeg4, outcolorspace="CMYK")
    cut = jpeg4.index(b"\xff\xda")
    add("blp1_jpeg.blp", "blp", blp(1, W, H, jpeg4[cut:], compression=0, bits=8, between=jpeg4[:cut]), on_white(np, np.dstack([back[:, :, 2::-1], back[:, :, 3]])),
        "BLP1, a JPEG of blue, green, red and opacity", item=48)
    add("blp1_jpeg_opaque.blp", "blp", blp(1, W, H, jpeg4[cut:], compression=0, bits=0, between=jpeg4[:cut]), back[:, :, 2::-1], "BLP1, the same, opaque", item=48)
    jpeg3 = saved(Image.fromarray(pic), "JPEG", quality=95, subsampling=0)
    with Image.open(io.BytesIO(jpeg3)) as three:
        add("blp1_jpeg_3.blp", "blp", blp(1, W, H, jpeg3[623:], compression=0, between=jpeg3[:623]), np.asarray(three)[:, :, ::-1], "BLP1, a JPEG of three colours, blue first")
    c0, c1 = 0xF81F, 0x07E0                                 # magenta, green
    blocks = [struct.pack("<HHI", *((c0, c1) if i % 3 else (c1, c0)), int(rng.integers(0, 1 << 32))) for i in range(((W + 3) // 4) * ((H + 3) // 4))]
    opaque_, see_, half_ = np.zeros((44, 64, 3), np.uint8), np.zeros((44, 64, 4), np.uint8), np.zeros((44, 64, 4), np.uint8)
    sharp, two_ends, smooth_ = [], [], np.zeros((44, 64), np.uint8)
    for i, b in enumerate(blocks):
        a0, a1, which = struct.unpack("<HHI", b)
        full = {0xF81F: (255, 0, 255), 0x07E0: (0, 255, 0)}
        p, q = np.array(full[a0]), np.array(full[a1])
        thirds = [p, q, (2 * p + q) / 3, (p + 2 * q) / 3]
        look = [p, q, (2 * p + q) / 3, (p + 2 * q) / 3] if a0 > a1 else [p, q, (p + q) / 2, None]
        by, bx = i // ((W + 3) // 4) * 4, i % ((W + 3) // 4) * 4
        levels = rng.integers(0, 16, 16)
        sharp.append(sum(int(v) << 4 * k for k, v in enumerate(levels)).to_bytes(8, "little"))
        eighth = rng.integers(0, 8, 16)
        ends = [240, 16, *[((7 - k) * 240 + k * 16) // 7 for k in range(1, 7)]]
        two_ends.append(bytes([240, 16]) + sum(int(v) << 3 * k for k, v in enumerate(eighth)).to_bytes(6, "little"))
        for k in range(16):
            at, n = (by + k // 4, bx + k % 4), which >> 2 * k & 3
            c = look[n]
            see_[at] = (0, 0, 0, 0) if c is None else (*np.round(c).astype(int), 255)
            half_[at] = (*np.round(thirds[n]).astype(int), levels[k] * 17)
            smooth_[at] = ends[eighth[k]]
            opaque_[at] = see_[at][:3]
    fit = lambda a: a[:H, :W]
    add("blp2_dxt1.blp", "blp", blp(2, W, H, b"".join(blocks), encoding=2), fit(opaque_), "BLP2, DXT1, opaque", item=48)
    add("blp2_dxt1_alpha.blp", "blp", blp(2, W, H, b"".join(blocks), encoding=2, bits=1), on_white(np, fit(see_)), "BLP2, DXT1 with holes", item=48)
    add("blp2_dxt3.blp", "blp", blp(2, W, H, b"".join(a + b for a, b in zip(sharp, blocks)), encoding=2, bits=8, blocks=1), on_white(np, fit(half_)), "BLP2, DXT3", item=48)
    add("blp2_dxt5.blp", "blp", blp(2, W, H, b"".join(a + b for a, b in zip(two_ends, blocks)), encoding=2, bits=8, blocks=7),
        on_white(np, np.dstack([fit(half_)[:, :, :3], fit(smooth_)])), "BLP2, DXT5", item=48)
    add("blp2_plain.blp", "blp", blp(2, W, H, np.dstack([pic[:, :, ::-1], alpha]).tobytes(), encoding=3, bits=8), seen, "BLP2, plain BGRA", item="new")
    add("blp_named.dds", "blp", saved(few, "BLP"), colours[numbers], "BLP2, named .dds")

    # -- IM
    up = lambda a: a[::-1].tobytes()
    lines = lambda planes: b"".join(planes[r].T.tobytes() for r in range(H - 1, -1, -1))
    cmyk = np.dstack([255 - pic, alpha // 2])
    k = 255 - cmyk[:, :, 3].astype(int)
    t = cmyk[:, :, :3].astype(int) * k[..., None] + 128
    inked = (k[..., None] - ((t >> 8) + t >> 8)).clip(0, 255).astype(np.uint8)
    ycc = np.dstack([grey, pic[:, :, 1:]])
    for mode, image, shown, g in (
            ("1", Image.fromarray(bw).convert("1"), bw, False), ("L", Image.fromarray(grey), grey, True), ("LA", Image.fromarray(la, "LA"), grey_seen, True),
            ("P", few, colours[numbers], False), ("RGB", Image.fromarray(pic), pic, False), ("RGBA", Image.fromarray(rgba), seen, False),
            ("RGBX", Image.frombytes("RGBX", (W, H), rgba.tobytes()), pic, False), ("CMYK", Image.frombytes("CMYK", (W, H), cmyk.tobytes()), inked, False),
            ("YCbCr", Image.frombytes("YCbCr", (W, H), ycc.tobytes()), np.asarray(Image.frombytes("YCbCr", (W, H), ycc.tobytes()).convert("RGB")), False)):
        add(f"im_{mode}.im", "im", saved(image, "IM"), shown, f"{mode}, by Pillow", grey=g)
    pa = few.convert("PA")
    add("im_PA.im", "im", saved(pa, "IM"), colours[numbers], "PA, by Pillow")
    stretch = lambda a, one: ((a - float(a.min())) * one(65535.0 / (float(a.max()) - float(a.min())))).astype(np.uint16)
    whole, wild = deep[0].astype(np.int32), deep[0].astype(np.int32) * 40000 - 900000000
    floats = (deep[0].astype(np.float32) - 9000) * np.float32(0.0137)
    high8 = lambda a: (a >> 8).astype(np.uint8)
    for mode, a, shown in (("I;16", deep[0], deep[0]), ("I;16B", deep[0].astype(">u2"), deep[0]), ("I", whole, whole), ("F", floats, stretch(floats, np.float32))):
        add(f"im_{mode.replace(';', '')}.im", "im", saved(Image.frombytes(mode, (W, H), a.tobytes()), "IM"), high8(shown), f"{mode}, by Pillow", grey=True, bits=16)
    add("im_I_wild.im", "im", saved(Image.fromarray(wild), "IM"), high8(stretch(wild, float)), "I, beyond 16 bits, by Pillow", grey=True, bits=16)
    add("im_L16L.im", "im", im("L 16L image", W, H, up(deep[0])), high8(deep[0]), "L 16L", grey=True, bits=16)
    signed = deep[0].astype(np.int32) - 32768
    add("im_L16S.im", "im", im("L*16S image", W, H, up(signed.astype("<i2"))), high8(stretch(signed.astype(np.float32), np.float32)), "L*16S", grey=True, bits=16)
    add("im_L32.im", "im", im("L 32 image", W, H, up(deep[0].astype("<u4"))), high8(deep[0]), "L 32", item=49, grey=True, bits=16)
    add("im_L32F_old.im", "im", im("L 32 F image", W, H, up(floats)), high8(stretch(floats, np.float32)), "L 32 F", item=49, grey=True, bits=16)
    dark = grey // 3
    add("im_L8.im", "im", im("L 8 image", W, H, up(dark)), dark, "L 8", item=49, grey=True)
    add("im_L8_star.im", "im", im("L*8 image", W, H, up(dark)), dark, "L*8", item=49, grey=True)
    add("im_X24.im", "im", im("X 24 image", W, H, up(pic)), pic, "X 24")
    add("im_RGB3.im", "im", im("RGB3 image", W, H, up(pic[:, :, 1]) + up(pic[:, :, 0]) + up(pic[:, :, 2])), pic, "RGB3")
    pairs = lambda a: b"".join(np.packbits(np.unpackbits(np.pad(r, (0, -W % 4))[:, None], axis=1)[:, 6:].ravel()).tobytes() for r in a[::-1])
    add("im_B4_table.im", "im", im("B4 image", W, H, b"".join(nibbles(small)[::-1]), index_table), colours[small], "B4 with a table", item="new")
    add("im_B4.im", "im", im("B4 image", W, H, b"".join(nibbles(small)[::-1])), greys[small], "B4 without a table", item=49)
    add("im_B2_table.im", "im", im("B2 image", W, H, pairs(small & 3), index_table), colours[small & 3], "B2 with a table", item="new")
    ramp = (np.arange(256) * np.arange(256) // 255).astype(np.uint8)
    add("im_L_lut.im", "im", im("Greyscale image", W, H, up(grey), np.tile(ramp, 3).tobytes()), ramp[grey], "grey with a table of greys", item=49, grey=True)
    add("im_LA_lut.im", "im", im("LA image", W, H, lines(la), index_table), on_white(np, np.dstack([colours[grey], alpha])), "LA with a table of colours")
    add("im_RGB_lut.im", "im", im("RGB image", W, H, lines(pic), np.concatenate([ramp, 255 - ramp, ramp]).tobytes()),
        np.dstack([ramp[pic[:, :, 0]], (255 - ramp)[pic[:, :, 1]], ramp[pic[:, :, 2]]]), "RGB with a table", item=49)
    add("im_frames.im", "im", im("RGB image", W, H, lines(pic) + lines(other), frames=2), pic, "two pictures, the first shown", pages=2)
    add("im_ends.im", "im", im("RGB image", W, H, lines(pic), ends="\n\r", size=f"Image size (x*y): {W}, {H}"), pic, "lines that end the other way round")

    # -- Photo CD
    yy, xx = np.mgrid[:512, :768]
    luma = (40 + xx // 6 + yy // 16 + rng.integers(0, 3, (512, 768))).astype(np.uint8)
    c1, c2 = (100 + xx[::2, ::2] // 8).astype(np.uint8), (90 + yy[::2, ::2] // 6).astype(np.uint8)
    straight = None
    for turn, item, note in ((0, None, "upright"), (1, None, "a quarter to the left"), (3, None, "a quarter to the right"), (2, 50, "upside down")):
        blob = pcd(np, luma, c1, c2, turn)
        if straight is None:
            step = lambda k, zero: np.trunc(k * (np.arange(256) - zero) + 0.5).astype(int)
            l, b, r = step(1.3584, 0)[luma], c1.repeat(2, 0).repeat(2, 1), c2.repeat(2, 0).repeat(2, 1)
            straight = np.dstack([l + step(1.8215, 137)[r], l + step(-0.194 * 2.2179, 156)[b] + step(-0.509 * 1.8215, 137)[r],
                                  l + step(2.2179, 156)[b]]).clip(0, 255).astype(np.uint8)
        add(f"pcd_{turn}.pcd", "pcd", blob, np.rot90(straight, turn), f"the base picture, {note}", item=item)
    add("pcd_named.dat", "pcd", pcd(np, luma, c1, c2, 0), straight, "named .dat")

    if wrong:
        raise SystemExit("make_legacy.py:\n" + "\n".join(wrong))
    with open(os.path.join(folder, "old.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(index, fh, indent=1)
    print(f"{len(index)} files of the ten old kinds in {folder}")
