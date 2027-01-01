"""The kinds of `rare::more` (PHASE6_DESIGN F17) for tests/more.rs and tests_native/test_more_kinds.py, for make.py (`make`).

Made here by the formats' public descriptions, or by Pillow, from pictures that are known; that other programs
read them alike, and that theirs are read, is seen to by check_more.py. Into <out>/more:

  <name>        the file
  <name>.rgb    what must be shown of it, 8-bit RGB on white, worked out here from the picture it was made of
  <name>.full   what a save as PNG must hold where that is more: RGBA or 16 bits (big-endian, as in a PNG)
  more.json     for each: kind, size, bits, whether it is grey, how many pictures it has, the channels and bits of .full
"""
import io
import json
import os
import struct

W, H = 61, 42           # odd, and no multiple of 8


def on_white(np, rgba):
    a = rgba[..., 3:].astype(int)
    return ((rgba[..., :3].astype(int) * a + 255 * (255 - a) + 127) // 255).astype(np.uint8)


# -- the writers -----------------------------------------------------------------------------------------

def wbmp(np, Image, add, pic, alpha, deep):
    def number(v):
        out = [v & 0x7F]
        while v > 0x7F:
            v >>= 7
            out.insert(0, v & 0x7F | 0x80)
        return bytes(out)

    def one(name, white, note):
        h, w = white.shape
        blob = b"\0\0" + number(w) + number(h) + np.packbits(white, axis=1).tobytes()
        add(name, "wbmp", blob, np.where(white, 255, 0).astype(np.uint8), note, bits=1)

    white = pic[:, :, 1] > 127
    one("wbmp.wbmp", white, "61 wide")
    one("wbmp_wide.wbmp", np.tile(white, (1, 5)), "305 wide: a number of two bytes")
    one("wbmp_8.wbmp", white[:7, :8], "8 wide")
    one("wbmp_1.wbmp", white[:1, :1], "a single pixel")


def dpx(np, Image, add, pic, alpha, deep):
    def one(px, bits, packing=1, big=True, what=50, transfer=2, lies=0, pad=True, after=0):
        """`px`: rows of samples, numbers of `bits` bits."""
        h, w = px.shape[:2]
        flat = px.reshape(h, -1).astype(np.uint32)
        n = flat.shape[1]
        if bits == 8:
            rows = flat.astype(np.uint8)
        elif bits == 16 or bits == 12 and packing:
            rows = (flat << (4 if (bits, packing) == (12, 1) else 0)).astype(">u2" if big else "<u2").view(np.uint8)
        else:
            if packing:                                                 # three in a word, the first one highest; of grey lowest
                n3 = -(-n // 3) * 3
                three = np.pad(flat, ((0, 0), (0, n3 - n))).reshape(h, -1, 3)
                if what == 6:
                    three = three[..., ::-1]
                words = (three[..., 0] << 20 | three[..., 1] << 10 | three[..., 2]) << (2 if packing == 1 else 0)
            else:                                                       # one behind the other, from the lowest bit on
                bit = (flat[..., None] >> np.arange(bits) & 1).reshape(h, -1)
                bit = np.pad(bit, ((0, 0), (0, -bit.shape[1] % 32)))
                words = (bit.reshape(h, -1, 32).astype(np.uint64) << np.arange(32, dtype=np.uint64)).sum(-1)
            rows = words.astype(">u4" if big else "<u4").view(np.uint8).reshape(h, -1)
        rows = np.pad(rows, ((0, 0), (0, (-rows.shape[1] % 4 if pad else 0) + after)))
        e = ">" if big else "<"
        head = bytearray(b"\xFF" * 2048)
        head[0:4] = b"SDPX" if big else b"XPDS"
        struct.pack_into(e + "I8sIIIII", head, 4, 2048, b"V1.0\0\0\0\0", 2048 + rows.size, 1, 1664, 384, 0)
        head[36:660] = bytes(624)
        struct.pack_into(e + "HHII", head, 768, lies, 1, w, h)
        struct.pack_into(e + "IIfIfBBBBHHII", head, 780, 0, 0, 0.0, (1 << bits) - 1, 2.0, what, transfer, 2, bits, packing, 0, 2048, after)
        return bytes(head) + rows.tobytes()

    rgba = np.dstack([pic, alpha])
    ink = deep[..., :3]
    to16 = lambda v, bits: ((v.astype(np.uint64) * 65535 + ((1 << bits) - 1) // 2) // ((1 << bits) - 1)).astype(np.uint16)

    def deeper(name, bits, note, px=ink, **how):
        v = px >> (16 - bits)
        grey = v.shape[2] == 1
        shown = (v >> (bits - 8)).astype(np.uint8)
        shown = np.repeat(shown, 3, 2) if grey else on_white(np, shown) if v.shape[2] == 4 else shown
        full = to16(np.repeat(v, 3, 2) if grey else v, bits)
        add(name + ".dpx", "dpx", one(v, bits, what=how.pop("what", 6 if grey else 50), **how), shown, note, bits=bits, grey=grey, full=full)

    add("dpx_8.dpx", "dpx", one(pic, 8), pic, "8 bits")
    add("dpx_8_rows.dpx", "dpx", one(pic, 8, pad=False), pic, "8 bits, the rows not filled up")
    add("dpx_8_after.dpx", "dpx", one(pic, 8, big=False, after=12), pic, "8 bits, more bytes behind every row")
    add("dpx_8_grey.dpx", "dpx", one(pic[..., :1], 8, what=6), pic[..., 0], "8 bits of grey", grey=True)
    add("dpx_8_rgba.dpx", "dpx", one(rgba, 8, what=51), on_white(np, rgba), "8 bits with an opacity", full=rgba)
    add("dpx_8_abgr.dpx", "dpx", one(rgba[..., ::-1], 8, what=52, big=False), on_white(np, rgba), "the opacity first", full=rgba)
    # The picture as it is, what has to be done to lay it down so, and the number of that.
    for lies, turn in enumerate((lambda p: p, lambda p: p[:, ::-1], lambda p: p[::-1], lambda p: p[::-1, ::-1],
                                 lambda p: p.transpose(1, 0, 2), lambda p: p[:, ::-1].transpose(1, 0, 2),
                                 lambda p: p[::-1].transpose(1, 0, 2), lambda p: p[::-1, ::-1].transpose(1, 0, 2))):
        add(f"dpx_lies{lies}.dpx", "dpx", one(turn(pic), 8, lies=lies), pic, f"lying in the way {lies}")
    deeper("dpx_10", 10, "10 bits, three to a word")
    deeper("dpx_10_little", 10, "the same, the other byte order", big=False)
    deeper("dpx_10_b", 10, "10 bits, the empty ones on top", packing=2)
    deeper("dpx_10_dense", 10, "10 bits without a gap", packing=0)
    deeper("dpx_10_grey", 10, "10 bits of grey", px=ink[..., :1])
    deeper("dpx_12", 12, "12 bits in 16")
    deeper("dpx_12_b", 12, "12 bits in 16, the empty ones on top", packing=2, big=False)
    deeper("dpx_12_dense", 12, "12 bits without a gap", packing=0)
    deeper("dpx_16", 16, "16 bits")
    deeper("dpx_16_rgba", 16, "16 bits with an opacity", px=deep, what=51, big=False)
    # Densities, by Kodak's rule: 95 is black, 685 white, 0.002 of a density each on a film of gamma 0.6.
    v = ink >> 6
    light = lambda v: 10 ** ((v - 685.0) * 0.002 / 0.6)
    part = np.clip((light(v.astype(float)) - light(95.0)) / (1 - light(95.0)), 0, 1)
    full = np.floor(np.where(part <= 0.0031308, part * 12.92, 1.055 * part ** (1 / 2.4) - 0.055) * 65535 + 0.5).astype(np.uint16)
    add("dpx_log.dpx", "dpx", one(v, 10, transfer=3), ((full.astype(int) * 255 + 32767) // 65535).astype(np.uint8), "10 bits of densities", bits=10, full=full, exact=1)


def iff(np, Image, add, pic, alpha, deep):
    def packed(row):                                                    # ByteRun1
        out, i = bytearray(), 0
        while i < len(row):
            n = 1
            while i + n < len(row) and n < 128 and row[i + n] == row[i]:
                n += 1
            if n > 2:
                out += bytes([257 - n, row[i]])
            else:
                n = 1
                while i + n < len(row) and n < 128 and not (i + n + 2 < len(row) and row[i + n] == row[i + n + 1] == row[i + n + 2]):
                    n += 1
                out += bytes([n - 1]) + row[i:i + n]
            i += n
        return bytes(out)

    def one(numbers, planes, table=None, mode=None, mask=None, pack=True, form=b"ILBM", masking=0):
        h, w = numbers.shape
        rows = []
        for y in range(h):
            if form == b"PBM ":
                lines = [numbers[y].astype(np.uint8).tobytes() + bytes(w % 2)]
            else:
                bits = [(numbers[y] >> p & 1).astype(np.uint8) for p in range(planes)] + ([mask[y].astype(np.uint8)] if mask is not None else [])
                lines = [np.packbits(np.pad(b, (0, -w % 16))).tobytes() for b in bits]
            rows += [packed(line) if pack else line for line in lines]
        chunk = lambda name, body: name + struct.pack(">I", len(body)) + body + bytes(len(body) % 2)
        body = chunk(b"BMHD", struct.pack(">HHhhBBBBHBBhh", w, h, 0, 0, planes, 1 if mask is not None else masking, int(pack), 0, 0, 10, 11, w, h))
        body += chunk(b"ANNO", b"odd") + (chunk(b"CMAP", table.astype(np.uint8).tobytes()) if table is not None else b"")
        body += (chunk(b"CAMG", struct.pack(">I", mode)) if mode is not None else b"") + chunk(b"BODY", b"".join(rows))
        return b"FORM" + struct.pack(">I", 4 + len(body)) + form + body

    def coloured(n):
        """The picture in `n` colours: their numbers and the table."""
        img = Image.fromarray(pic).quantize(n, dither=0)
        table = np.array(img.getpalette()[:3 * n] + [0] * (3 * n - len(img.getpalette()[:3 * n]))).reshape(n, 3).astype(np.uint8)
        return np.asarray(img).astype(np.uint32), table

    for planes in (1, 2, 3, 4, 5, 7, 8):
        at, table = coloured(1 << planes)
        add(f"iff_{planes}.iff", "iff", one(at, planes, table, masking=2), table[at], f"{planes} planes")
    at, table = coloured(256)
    add("iff_plain.lbm", "iff", one(at, 8, table, pack=False), table[at], "8 planes, not packed")
    add("iff_pbm.lbm", "iff", one(at, 8, table, form=b"PBM "), table[at], "a byte a pixel")
    add("iff_pbm_plain.lbm", "iff", one(at, 8, table, form=b"PBM ", pack=False), table[at], "a byte a pixel, not packed")
    at, table = coloured(16)
    whole = alpha > 127
    rgba = np.dstack([table[at], np.where(whole, 255, 0).astype(np.uint8)])
    add("iff_mask.iff", "iff", one(at, 4, table, mask=whole), on_white(np, rgba), "a mask", full=rgba)
    add("iff_first.iff", "iff", one(at, 4, table & 0xF0), (table >> 4)[at] * 17, "colours of 4 bits, as the first Amigas had them")
    grey = pic[..., 0].astype(np.uint32)
    add("iff_grey.iff", "iff", one(grey, 8), pic[..., 0], "no table: grey")
    at, table = coloured(32)
    half = pic[..., 1] > 99
    add("iff_half.iff", "iff", one(at + 32 * half, 6, table, 0x80), np.where(half[..., None], table[at] >> 1, table[at]), "half-bright")
    # Hold and modify: any numbers, and what the Amiga makes of them.
    rng = np.random.default_rng(88)
    for bits, name in ((4, "ham6"), (6, "ham8")):
        at, table = coloured(1 << bits)
        what, by = rng.integers(0, 4, (H, W)), rng.integers(0, 1 << bits, (H, W))
        shown = np.zeros((H, W, 3), np.uint8)
        for y in range(H):
            last = table[0].copy()
            for x in range(W):
                v = int(by[y, x])
                if what[y, x] == 0:
                    last = table[v].copy()
                else:
                    v <<= 8 - bits
                    last[(0, 2, 0, 1)[what[y, x]]] = v | v >> bits
                shown[y, x] = last
        add(f"iff_{name}.iff", "iff", one((what << bits | by).astype(np.uint32), bits + 2, table, 0x800), shown, "hold and modify")
    r, g, b = (pic[..., i].astype(np.uint32) for i in range(3))
    add("iff_24.iff", "iff", one(r | g << 8 | b << 16, 24), pic, "24 planes")
    rgba = np.dstack([pic, alpha])
    add("iff_32.iff", "iff", one(r | g << 8 | b << 16 | alpha.astype(np.uint32) << 24, 32), on_white(np, rgba), "32 planes", full=rgba)


def xcf(np, Image, add, pic, alpha, deep):
    import zlib

    def rle(plane):
        """GIMP's way: 0-126 and a byte, 127 and a long run, 129-255 and bytes, 128 and many bytes."""
        out, i, n = bytearray(), 0, len(plane)
        while i < n:
            run = 1
            while i + run < n and plane[i + run] == plane[i]:
                run += 1
            if run > 2:
                out += (bytes([run - 1]) if run <= 127 else b"\x7f" + struct.pack(">H", run)) + plane[i:i + 1]
            else:
                run = 1
                while i + run < n and not (i + run + 2 < n and plane[i + run] == plane[i + run + 1] == plane[i + run + 2]):
                    run += 1
                out += (bytes([256 - run]) if run < 128 else b"\x80" + struct.pack(">H", run)) + plane[i:i + run]
            i += run
        return bytes(out)

    def one(w, h, layers, version=0, base=0, packed=1, precision=None, table=None, icc=None):
        """`layers`, the top one first: (kind, samples as they are in the file, properties, mask)."""
        place = (lambda v: struct.pack(">Q", v)) if version >= 11 else (lambda v: struct.pack(">I", v))
        size = len(place(0))
        prop = lambda n, body: struct.pack(">II", n, len(body)) + body
        out = bytearray(b"gimp xcf " + (b"file" if version == 0 else b"v%03d" % version) + b"\0" + struct.pack(">III", w, h, base))
        if version >= 4:
            out += struct.pack(">I", precision)
        if table is not None:
            out += prop(1, struct.pack(">I", len(table)) + table.astype(np.uint8).tobytes())
        out += prop(17, bytes([packed])) + prop(19, struct.pack(">ff", 72, 72))
        if icc:
            out += prop(21, struct.pack(">I", 12) + b"icc-profile\0" + struct.pack(">II", 1, len(icc)) + icc)
        out += prop(0, b"")
        at = len(out)
        out += bytes(size * (len(layers) + 2))

        def pixels(px):                                                 # a "hierarchy" and its "level"
            ph, pw, c = px.shape
            raw = px.view(np.uint8).reshape(ph, pw, -1)
            here = len(out)
            out.extend(struct.pack(">III", pw, ph, raw.shape[2]) + bytes(2 * size))
            out[here + 12:here + 12 + size] = place(len(out))
            tiles = [raw[y:y + 64, x:x + 64] for y in range(0, ph, 64) for x in range(0, pw, 64)]
            out.extend(struct.pack(">II", pw, ph))
            list_at = len(out)
            out.extend(bytes(size * (len(tiles) + 1)))
            for i, tile in enumerate(tiles):
                out[list_at + size * i:list_at + size * (i + 1)] = place(len(out))
                if packed == 1:
                    out.extend(b"".join(rle(tile[..., k].tobytes()) for k in range(tile.shape[2])))
                else:
                    out.extend(zlib.compress(tile.tobytes()) if packed == 2 else tile.tobytes())
            return here

        for i, (kind, px, props, mask) in enumerate(layers):
            out[at + size * i:at + size * (i + 1)] = place(len(out))
            ph, pw = px.shape[:2]
            out += struct.pack(">III", pw, ph, kind) + struct.pack(">I", 6) + b"Layer\0" + b"".join(prop(n, b) for n, b in props) + prop(0, b"")
            here = len(out)
            out += bytes(2 * size)
            out[here:here + size] = place(pixels(px))
            if mask is not None:
                out[here + size:here + 2 * size] = place(len(out))
                out += struct.pack(">II", pw, ph) + struct.pack(">I", 5) + b"Mask\0" + prop(8, struct.pack(">I", 1)) + prop(0, b"")
                there = len(out)
                out += bytes(size)
                out[there:there + size] = place(pixels(mask))
        return bytes(out)

    number = lambda v: struct.pack(">I", v & 0xFFFFFFFF)
    offset = lambda x, y: (15, struct.pack(">ii", x, y))
    seen, unseen = (8, number(1)), (8, number(0))

    # -- one layer
    rgba = np.dstack([pic, alpha])
    see = dict(shown=on_white(np, rgba), full=rgba)
    full = np.dstack([pic, np.full((H, W), 255, np.uint8)])
    for packed, name in enumerate(("plain", "rle", "zlib")):
        add(f"xcf_{name}.xcf", "xcf", one(W, H, [(1, rgba, [seen, offset(0, 0)], None)], version=8 if packed == 2 else 0, precision=150, packed=packed), note=f"packed: {name}", **see)
    add("xcf_v11.xcf", "xcf", one(W, H, [(1, rgba, [seen], None)], version=11, precision=150), note="places of 64 bits", **see)
    big = np.tile(pic, (4, 5, 1))                                       # 305 x 168: tiles of all shapes
    add("xcf_tiles.xcf", "xcf", one(W * 5, H * 4, [(0, big, [seen], None)]), big, "several tiles")
    grey = pic[..., :1]
    add("xcf_grey.xcf", "xcf", one(W, H, [(2, grey, [seen], None)], base=1), grey[..., 0], "grey", grey=True)
    ga = np.dstack([grey, alpha])
    of = np.dstack([grey, grey, grey, alpha])
    add("xcf_grey_alpha.xcf", "xcf", one(W, H, [(3, ga, [seen], None)], base=1), on_white(np, of), "grey with an opacity", grey=True, full=of)
    img = Image.fromarray(pic).quantize(100, dither=0)
    table = np.array(img.getpalette()[:300]).reshape(-1, 3).astype(np.uint8)
    at = np.asarray(img)
    add("xcf_table.xcf", "xcf", one(W, H, [(4, at[..., None], [seen], None)], base=2, table=table), table[at], "a table of colours")
    solid = np.where(alpha > 127, 255, 0).astype(np.uint8)
    of = np.dstack([table[at], solid])
    add("xcf_table_alpha.xcf", "xcf", one(W, H, [(5, np.dstack([at, alpha]), [seen], None)], base=2, table=table), on_white(np, of), "a table of colours and an opacity", full=of)

    # -- more bits, as light or as shown
    shown = lambda v: np.where(v <= 0.0031308, v * 12.92, 1.055 * np.maximum(v, 1e-9) ** (1 / 2.4) - 0.055)
    lit = lambda v: np.where(v <= 0.04045, v / 12.92, ((v + 0.055) / 1.055) ** 2.4)
    whole = lambda v, most: np.floor(np.clip(v, 0, 1) * most + 0.5)
    eight = lambda v: ((v.astype(np.uint32) * 255 + 32767) // 65535).astype(np.uint8)

    def deeper(name, version, code, stored, of, bits=16):
        of = np.dstack([of, np.full((H, W), 65535, np.uint16)]) if of.shape[2] == 3 else of
        kind = 1 if stored.shape[2] == 4 else 0
        add(name, "xcf", one(W, H, [(kind, stored, [seen], None)], version=version, precision=code, packed=2 if version > 7 else 1),
            on_white(np, eight(of)), f"precision {code}", bits=16, full=of if kind else of, exact=1)

    share = deep / 65535.0
    deeper("xcf_u16.xcf", 12, 250, deep.astype(">u2"), deep)
    deeper("xcf_u16_v4.xcf", 4, 1, deep.astype(">u2"), deep)
    of = np.dstack([whole(shown(share[..., :3]), 65535), deep[..., 3]]).astype(np.uint16)
    deeper("xcf_u16_light.xcf", 7, 200, deep.astype(">u2"), of)
    deeper("xcf_float.xcf", 12, 600, share.astype(">f4"), of)
    deeper("xcf_float_shown.xcf", 12, 650, share.astype(">f4"), deep)
    deeper("xcf_half.xcf", 12, 500, share.astype(">f2"), np.dstack([whole(shown(share.astype(">f2").astype(float)[..., :3]), 65535), whole(share.astype(">f2").astype(float)[..., 3], 65535)]).astype(np.uint16))
    deeper("xcf_u32.xcf", 12, 350, (deep.astype(np.uint32) * 65537).astype(">u4"), deep)

    # -- layers: the picture below, a smaller one with an opacity on it
    rng = np.random.default_rng(5)
    top = rng.integers(0, 256, (30, 40, 4), dtype=np.uint8)
    x, y = 25, -4

    def laid(mode, share, mask=None, below=full, old=True, mix_light=False, lay_light=False):
        """GIMP's arithmetic ("app/operations/layer-modes", as its documentation of the file gives it), in 64 bits."""
        page = below / 255.0
        ph, pw = top.shape[:2]
        t = np.zeros((H, W, 4))
        cover = np.zeros((H, W))
        ys, xs = max(0, y), x
        cut = top[ys - y:H - y, :W - x] / 255.0
        t[ys:ys + cut.shape[0], xs:xs + cut.shape[1]] = cut
        cover[ys:ys + cut.shape[0], xs:xs + cut.shape[1]] = share * (1 if mask is None else mask[ys - y:H - y, :W - x] / 255.0)
        b, l, ba, la = page[..., :3], t[..., :3], page[..., 3:], t[..., 3:]
        there = cover[..., None]
        f = {"normal": lambda b, l: l, "multiply": lambda b, l: b * l, "screen": lambda b, l: 1 - (1 - b) * (1 - l), "difference": lambda b, l: abs(b - l),
             "add": lambda b, l: np.minimum(b + l, 1), "subtract": lambda b, l: np.maximum(b - l, 0), "darken": np.minimum, "lighten": np.maximum}[mode]
        mixed = shown(f(lit(b), lit(l))) if mix_light else f(b, l)
        go, back = (lit, shown) if lay_light else (lambda v: v, lambda v: v)
        if mode == "normal":
            a = la * there
            whole_a = a + ba - a * ba
            colour = back((go(l) * a + go(b) * ba * (1 - a)) / np.maximum(whole_a, 1e-9))
        elif old:
            a = np.minimum(la, ba) * there
            whole_a = ba
            part = a / np.maximum(ba + (1 - ba) * a, 1e-9)
            colour = mixed * part + b * (1 - part)
        else:                                                           # clipped to what is below
            a = la * there
            whole_a = ba
            colour = back(go(mixed) * a + go(b) * (1 - a))
        out = np.dstack([colour, whole_a])
        out = np.where(whole_a > 0, out, 0)
        return whole(out, 255).astype(np.uint8)

    def two(name, note, got, props, mask=None, below=full, **how):
        kind = 1
        blob = one(W, H, [(1, top, [seen, offset(x, y)] + props, mask), (kind, below, [seen], None)], **how)
        add(name, "xcf", blob, on_white(np, got), note, full=got, exact=1)

    two("xcf_two.xcf", "a layer of half an opacity, partly outside", laid("normal", 128 / 255), [(6, number(128)), (7, number(0))])
    mask = np.linspace(0, 255, 30 * 40).astype(np.uint8).reshape(30, 40)
    two("xcf_mask.xcf", "a mask", laid("normal", 1, mask), [(11, number(1)), (7, number(0))], mask[..., None])
    two("xcf_mask_off.xcf", "a mask that isn't applied", laid("normal", 1), [(11, number(0)), (7, number(0))], mask[..., None])
    two("xcf_through.xcf", "both see-through", laid("normal", 0.5, below=rgba), [(33, struct.pack(">f", 0.5)), (7, number(0))], below=rgba)
    for n, mode in ((3, "multiply"), (4, "screen"), (6, "difference"), (7, "add"), (8, "subtract"), (9, "darken"), (10, "lighten")):
        two(f"xcf_{mode}.xcf", f"the old mode {n}", laid(mode, 200 / 255, below=rgba), [(6, number(200)), (7, number(n))], below=rgba)
        # As GIMP 2.10 writes them: each in the light that is its own.
        bright = mode in ("multiply", "add", "subtract")
        new = {3: 30, 4: 31, 6: 32, 7: 33, 8: 34, 9: 35, 10: 36}[n]
        two(f"xcf_{mode}_new.xcf", f"the mode {new}", laid(mode, 1, below=rgba, old=False, mix_light=bright, lay_light=True),
            [(7, number(new)), (35, number(-2)), (36, number(-1)), (37, number(-1 if bright else -2))], below=rgba, version=9, precision=150)
    two("xcf_normal_new.xcf", "the mode 28", laid("normal", 1, below=rgba, lay_light=True), [(7, number(28)), (35, number(-1)), (36, number(-1)), (37, number(-2))],
        below=rgba, version=9, precision=150)
    hidden = [(1, 255 - rgba, [unseen, offset(0, 0)], None), (1, rgba, [seen], None)]
    add("xcf_hidden.xcf", "xcf", one(W, H, hidden), note="a layer that is hidden", **see)
    # A group: its own pixels are its picture, the layer in it isn't laid down again.
    group = [(1, rgba, [seen, (29, b"")], None), (1, 255 - rgba, [seen, (30, struct.pack(">II", 0, 0))], None)]
    add("xcf_group.xcf", "xcf", one(W, H, group, version=3), note="a group", **see)


def dicom(np, Image, add, pic, alpha, deep):
    import zlib
    import imagecodecs

    UID = "1.2.840.10008.1.2"
    plain, bare = UID + ".1", UID

    def element(tag, kind, body, big=False, kinds=True):
        e = ">" if big else "<"
        body = body.encode() if isinstance(body, str) else body
        body += (b"\0" if kind in ("UI", "OB") else b" ") * (len(body) % 2)
        at = struct.pack(e + "HH", tag >> 16, tag & 0xFFFF)
        if not kinds:
            return at + struct.pack(e + "I", len(body)) + body
        if kind in ("OB", "OW", "SQ", "UN"):
            return at + kind.encode() + struct.pack(e + "HI", 0, len(body)) + body
        return at + kind.encode() + struct.pack(e + "H", len(body)) + body

    def one(pixels, w, h, syntax=plain, bits=16, stored=16, high=None, signed=0, samples=1, colours="MONOCHROME2", planar=None, frames=1, more=(), parts=None, head=True, words=None):
        big, kinds = syntax == UID + ".2", syntax != bare
        e = ">" if big else "<"
        short = lambda v: struct.pack(e + "H", v)
        put = lambda *a: element(*a, big=big, kinds=kinds)
        all_ = [(0x00080060, "CS", "OT"), (0x00280002, "US", short(samples)), (0x00280004, "CS", colours), (0x00280010, "US", short(h)), (0x00280011, "US", short(w)),
                (0x00280100, "US", short(bits)), (0x00280101, "US", short(stored)), (0x00280102, "US", short(stored - 1 if high is None else high)), (0x00280103, "US", short(signed))]
        all_ += [(0x00280006, "US", short(planar))] if planar is not None else []
        all_ += [(0x00280008, "IS", str(frames))] if frames > 1 else []
        all_ += more
        body = b"".join(put(*a) for a in sorted(all_, key=lambda a: a[0]))
        # A list in a list, both without their lengths, before the picture.
        mark = lambda tag, n: struct.pack(e + "HHI", tag >> 16, tag & 0xFFFF, n)
        inner = put(0x00080060, "CS", "XX") + put(0x00280010, "US", short(3))
        seq = lambda tag: struct.pack(e + "HH", tag >> 16, tag & 0xFFFF) + (b"SQ\0\0" if kinds else b"") + b"\xFF" * 4
        ends = mark(0xFFFEE00D, 0) + mark(0xFFFEE0DD, 0)
        lists = seq(0x00081140) + mark(0xFFFEE000, 0xFFFFFFFF) + inner + seq(0x00081150) + mark(0xFFFEE000, 0xFFFFFFFF) + inner + ends + ends
        first = put(0x00080005, "CS", "ISO_IR 100")
        if parts is None:
            body += put(0x7FE00010, "OW" if bits == 16 or words else "OB", pixels)
        else:
            body += struct.pack("<HH", 0x7FE0, 0x10) + b"OB\0\0" + b"\xFF" * 4
            for p in parts:
                p += b"\0" * (len(p) % 2)
                body += mark(0xFFFEE000, len(p)) + p
            body += mark(0xFFFEE0DD, 0)
        body = first + lists + body
        if not head:
            return body
        if syntax == UID + ".1.99":                                     # all behind the head in a bare stream
            pack = zlib.compressobj(9, zlib.DEFLATED, -15)
            body = pack.compress(body) + pack.flush()
            body += bytes(len(body) % 2)
        meta = element(0x00020010, "UI", syntax)
        return bytes(128) + b"DICM" + element(0x00020000, "UL", struct.pack("<I", len(meta))) + meta + body

    number = lambda v, e="<": v.astype(e + "u2").tobytes()
    grey = np.arange(H * W, dtype=np.int64).reshape(H, W)               # 0 to 2,561
    grey = grey[::-1]

    def window(v, c, w):
        return np.clip((v - (c - 0.5)) / (w - 1) + 0.5, 0, 1)

    def shown(name, blob, part, note, bits=16, pages=1, exact=0):
        full = np.floor(part * 65535 + 0.5).astype(np.uint16)
        add(name, "dicom", blob, ((full.astype(np.int64) * 255 + 32767) // 65535).astype(np.uint8), note, bits=bits, grey=True, pages=pages, full=np.dstack([full] * 3), exact=exact)

    def windowed(c, w, slope="1", base="0", function=None):
        return [(0x00281050, "DS", c), (0x00281051, "DS", w), (0x00281052, "DS", base), (0x00281053, "DS", slope)] + ([(0x00281056, "CS", function)] if function else [])

    stretch = lambda v: (v - v.min()) / (v.max() - v.min())
    lut = windowed("1000", "600")
    shown("dicom_window.dcm", one(number(grey), W, H, stored=12, more=lut), window(grey, 1000, 600), "12 bits through a window", bits=12)
    shown("dicom_bare.dcm", one(number(grey), W, H, bare, stored=12, more=lut), window(grey, 1000, 600), "the kinds not written", bits=12)
    shown("dicom_big.dcm", one(number(grey, ">"), W, H, UID + ".2", stored=12, more=lut), window(grey, 1000, 600), "the other byte order", bits=12)
    shown("dicom_headless.dcm", one(number(grey), W, H, bare, stored=12, more=lut, head=False), window(grey, 1000, 600), "without the head", bits=12)
    ct = grey - 1500
    shown("dicom_ct.dcm", one(number(grey), W, H, stored=12, more=windowed("40\\300", "400\\1500", "1", "-1500")), window(ct, 40, 400), "rescaled, two windows", bits=12)
    shown("dicom_signed.dcm", one(number(ct), W, H, signed=1, more=windowed("40", "400")), window(ct, 40, 400), "with a sign")
    shown("dicom_exact.dcm", one(number(grey), W, H, more=windowed("1000", "600", function="LINEAR_EXACT")), np.clip((grey - 1000) / 600 + 0.5, 0, 1), "LINEAR_EXACT", exact=1)
    shown("dicom_sigmoid.dcm", one(number(grey), W, H, more=windowed("1000", "600", function="SIGMOID")), 1 / (1 + np.exp(-4 * (grey - 1000) / 600)), "SIGMOID")
    shown("dicom_none.dcm", one(number(grey + 32768), W, H), stretch(grey), "no window")
    shown("dicom_white.dcm", one(number(grey), W, H, stored=12, colours="MONOCHROME1", more=lut), 1 - window(grey, 1000, 600), "MONOCHROME1", bits=12)
    shown("dicom_high.dcm", one(number(grey << 4 | 5), W, H, stored=12, high=15, more=lut), window(grey, 1000, 600), "the numbers in the upper bits", bits=12)

    eight = pic[..., 0]
    add("dicom_8.dcm", "dicom", one(eight.tobytes(), W, H, bits=8, stored=8), eight, "8 bits", grey=True)
    rgb = dict(bits=8, stored=8, samples=3, colours="RGB")
    add("dicom_rgb.dcm", "dicom", one(pic.tobytes(), W, H, planar=0, **rgb), pic, "RGB")
    add("dicom_planes.dcm", "dicom", one(pic.transpose(2, 0, 1).tobytes(), W, H, planar=1, **rgb), pic, "RGB in planes")
    # The other byte order: bytes are as they were, words of two pixels are turned round (PS3.5, annex A.3).
    turned = lambda v: np.frombuffer(v.tobytes(), ">u2").astype("<u2").tobytes()                 # noqa: E731
    big = UID + ".2"
    add("dicom_big8.dcm", "dicom", one(eight.tobytes(), W, H, big, bits=8, stored=8), eight, "8 bits, big-endian, OB", grey=True)
    add("dicom_big8_words.dcm", "dicom", one(turned(eight), W, H, big, bits=8, stored=8, words=True), eight, "8 bits, big-endian, OW", grey=True)
    add("dicom_big8_rgb.dcm", "dicom", one(pic.tobytes(), W, H, big, planar=0, **rgb), pic, "RGB, big-endian, OB")
    add("dicom_big8_rgb_words.dcm", "dicom", one(turned(pic), W, H, big, planar=0, words=True, **rgb), pic, "RGB, big-endian, OW")
    odd = [eight[:41], eight[1:]]                                       # (the second frame begins in the middle of a word)
    add("dicom_big8_frames.dcm", "dicom", one(turned(np.concatenate([o.ravel() for o in odd])), W, 41, big, bits=8, stored=8, frames=2, words=True), odd[0], "two frames of an odd size, OW", grey=True, pages=2)
    shown("dicom_deflated.dcm", one(number(grey), W, H, UID + ".1.99", stored=12, more=lut), window(grey, 1000, 600), "deflated", bits=12)
    ycc = np.asarray(Image.fromarray(pic).convert("YCbCr"))
    back = lambda v: np.asarray(Image.fromarray(v, "YCbCr").convert("RGB"))
    add("dicom_ybr.dcm", "dicom", one(ycc.tobytes(), W, H, planar=0, **dict(rgb, colours="YBR_FULL")), back(ycc), "YBR_FULL", exact=1)
    even = ycc[:, :60].copy()
    even[:, 1::2, 1:] = even[:, ::2, 1:]
    half = np.stack([even[:, ::2, 0], even[:, 1::2, 0], even[:, ::2, 1], even[:, ::2, 2]], -1)
    add("dicom_422.dcm", "dicom", one(half.tobytes(), 60, H, planar=0, **dict(rgb, colours="YBR_FULL_422")), back(even), "YBR_FULL_422", exact=1)
    img = Image.fromarray(pic).quantize(200, dither=0)
    colours, at = np.array(img.getpalette()[:600]).reshape(-1, 3), np.asarray(img)
    tables = [(0x00281101 + i, "US", struct.pack("<3H", 200, 10, 16)) for i in range(3)] + [(0x00281201 + i, "OW", number(colours[:, i] * 257)) for i in range(3)]
    add("dicom_palette.dcm", "dicom", one(number(at + np.uint16(10)), W, H, colours="PALETTE COLOR", more=tables), colours.astype(np.uint8)[at], "a table of colours that begins at 10", bits=8)

    # -- packed
    def rle(planes):
        out = []
        for p in planes:
            made = b""
            for row in p:                                               # (runs end with their rows)
                i, row = 0, row.tobytes()
                while i < len(row):
                    n = 1
                    while i + n < len(row) and n < 128 and row[i + n] == row[i]:
                        n += 1
                    if n > 1:
                        made += bytes([257 - n, row[i]])
                    else:
                        while i + n < len(row) and n < 128 and row[i + n] != row[i + n - 1]:
                            n += 1
                        made += bytes([n - 1]) + row[i:i + n]
                    i += n
            out.append(made + b"\0" * (len(made) % 2))
        places = [64]
        for p in out[:-1]:
            places.append(places[-1] + len(p))
        return struct.pack("<16I", len(out), *places, *[0] * (15 - len(out))) + b"".join(out)

    two = [(grey >> 8).astype(np.uint8), (grey & 255).astype(np.uint8)]
    shown("dicom_rle.dcm", one(None, W, H, UID + ".5", stored=12, more=lut, parts=[b"", rle(two)]), window(grey, 1000, 600), "RLE, 16 bits", bits=12)
    add("dicom_rle_rgb.dcm", "dicom", one(None, W, H, UID + ".5", planar=1, parts=[b"", rle([pic[..., i] for i in range(3)])], **rgb), pic, "RLE, RGB")
    u12 = grey.astype(np.uint16)
    lossless = imagecodecs.ljpeg_encode(u12, bitspersample=12)
    shown("dicom_lossless.dcm", one(None, W, H, UID + ".4.70", stored=12, more=lut, parts=[b"", lossless]), window(grey, 1000, 600), "a lossless JPEG, 12 bits", bits=12)
    j2k = imagecodecs.jpeg2k_encode(u12, level=0, codecformat="j2k", bitspersample=12, reversible=True)
    shown("dicom_j2k.dcm", one(None, W, H, UID + ".4.90", stored=12, more=lut, parts=[b"", j2k]), window(grey, 1000, 600), "JPEG 2000, 12 bits", bits=12)
    signed = imagecodecs.jpeg2k_encode((grey - 1500).astype(np.int16), level=0, codecformat="j2k", reversible=True)
    shown("dicom_j2k_signed.dcm", one(None, W, H, UID + ".4.90", signed=1, more=windowed("40", "400"), parts=[b"", signed]), window(ct, 40, 400), "JPEG 2000 with a sign")
    j2k = imagecodecs.jpeg2k_encode(pic, level=0, codecformat="j2k", reversible=True, mct=True)
    add("dicom_j2k_rgb.dcm", "dicom", one(None, W, H, UID + ".4.90", planar=0, parts=[b"", j2k], **dict(rgb, colours="YBR_RCT")), pic, "JPEG 2000, RGB")

    # JPEG-LS (CharLS); a near one is held against the numbers CharLS reads of it, and those are near enough.
    def ls(px, bits=8, near=0):
        blob = imagecodecs.jpegls_encode(px, level=near, bitspersample=bits)
        there = imagecodecs.jpegls_decode(blob)
        assert abs(there.astype(np.int64) - px).max() == near
        return blob, there
    exact, close = UID + ".4.80", UID + ".4.81"
    blob = ls(u12, 12)[0]
    cut = len(blob) // 6 * 2
    shown("dicom_jls.dcm", one(None, W, H, exact, stored=12, more=lut, parts=[b"", blob[:cut], blob[cut:2 * cut], blob[2 * cut:]]), window(grey, 1000, 600), "JPEG-LS, 12 bits, in three parts", bits=12)
    signed = (grey - 1500).astype("<i2").view("<u2")
    shown("dicom_jls_signed.dcm", one(None, W, H, exact, signed=1, more=windowed("40", "400"), parts=[b"", ls(signed, 16)[0]]), window(ct, 40, 400), "JPEG-LS with a sign")
    signed = ((grey - 1500) & 4095).astype(np.uint16)
    shown("dicom_jls_signed12.dcm", one(None, W, H, exact, stored=12, signed=1, more=windowed("40", "400"), parts=[b"", ls(signed, 12)[0]]), window(ct, 40, 400), "JPEG-LS of 12 bits with a sign", bits=12)
    shown("dicom_jls_16.dcm", one(None, W, H, exact, parts=[b"", ls((grey * 25).astype(np.uint16), 16)[0]]), stretch(grey), "JPEG-LS of 16 bits, no window")
    blob, there = ls(u12, 12, 5)
    shown("dicom_jls_near.dcm", one(None, W, H, close, stored=12, more=lut, parts=[b"", blob]), window(there.astype(np.int64), 1000, 600), "JPEG-LS, 12 bits, up to 5 off", bits=12)
    plain8 = np.ascontiguousarray(eight)
    add("dicom_jls_8.dcm", "dicom", one(None, W, H, exact, bits=8, stored=8, parts=[b"", ls(plain8)[0]]), eight, "JPEG-LS, 8 bits", grey=True)
    blob, there = ls(plain8, near=3)
    add("dicom_jls_near8.dcm", "dicom", one(None, W, H, close, bits=8, stored=8, parts=[b"", blob]), there, "JPEG-LS, 8 bits, up to 3 off", grey=True)
    add("dicom_jls_rgb.dcm", "dicom", one(None, W, H, exact, planar=0, parts=[b"", ls(pic)[0]], **rgb), pic, "JPEG-LS, RGB")
    blob, there = ls(pic, near=2)
    add("dicom_jls_near_rgb.dcm", "dicom", one(None, W, H, close, planar=0, parts=[b"", blob], **rgb), there, "JPEG-LS, RGB, up to 2 off")
    add("dicom_jls_ybr.dcm", "dicom", one(None, W, H, exact, planar=0, parts=[b"", ls(ycc)[0]], **dict(rgb, colours="YBR_FULL")), back(ycc), "JPEG-LS, YBR_FULL", exact=1)
    # Three samples of 16 bits, plain and in a JPEG-LS.
    wide = pic.astype(np.uint16) * 257 ^ np.uint16(0x5A)
    deep16 = dict(samples=3, colours="RGB", planar=0)
    for name, how, note in (("dicom_rgb16.dcm", dict(pixels=wide.tobytes()), "RGB of 16 bits"), ("dicom_rgb16_planes.dcm", dict(pixels=wide.transpose(2, 0, 1).tobytes(), planar=1), "RGB of 16 bits in planes"),
                            ("dicom_jls_rgb16.dcm", dict(pixels=None, syntax=exact, parts=[b"", ls(wide, 16)[0]]), "JPEG-LS, RGB of 16 bits")):
        add(name, "dicom", one(**dict(dict(w=W, h=H, **deep16), **how)), ((wide.astype(np.int64) * 255 + 32767) // 65535).astype(np.uint8), note, bits=16, full=wide)

    def jpeg(px):
        out = io.BytesIO()
        Image.fromarray(px).save(out, "JPEG", quality=95)
        return out.getvalue()
    blob = jpeg(pic)
    lossy = np.asarray(Image.open(io.BytesIO(blob)).convert("RGB"))
    cut = len(blob) // 4 * 2
    add("dicom_jpeg.dcm", "dicom", one(None, W, H, UID + ".4.50", planar=0, parts=[b"", blob[:cut], blob[cut:]], **dict(rgb, colours="YBR_FULL_422")), lossy, "a JPEG in two parts", exact=2)
    # Without JFIF's mark: that they are differences only DICOM says.
    add("dicom_jpeg_bare.dcm", "dicom", one(None, W, H, UID + ".4.50", planar=0, parts=[b"", blob[:2] + blob[20:]], **dict(rgb, colours="YBR_FULL_422")), lossy, "a JPEG without a mark", exact=2)

    # -- several frames: the first one is shown
    others = [grey, grey[::-1], grey[:, ::-1]]
    shown("dicom_frames.dcm", one(b"".join(number(g) for g in others), W, H, stored=12, frames=3, more=lut), window(grey, 1000, 600), "three frames", bits=12, pages=3)
    packed = [imagecodecs.ljpeg_encode(g.astype(np.uint16), bitspersample=12) for g in others]
    packed = [p + b"\0" * (len(p) % 2) for p in packed]
    where = struct.pack("<3I", 0, len(packed[0]) + 16, len(packed[0]) + len(packed[1]) + 24)
    half = len(packed[0]) // 4 * 2
    parts = [where, packed[0][:half], packed[0][half:], packed[1], packed[2]]
    shown("dicom_frames_jpeg.dcm", one(None, W, H, UID + ".4.70", stored=12, frames=3, more=lut, parts=parts), window(grey, 1000, 600), "three packed frames", bits=12, pages=3)
    packed = [ls(g.astype(np.uint16), 12)[0] for g in others]
    packed = [p + b"\0" * (len(p) % 2) for p in packed]
    half = len(packed[0]) // 4 * 2
    where = struct.pack("<3I", 0, len(packed[0]) + 16, len(packed[0]) + len(packed[1]) + 24)
    parts = [where, packed[0][:half], packed[0][half:], packed[1], packed[2]]
    shown("dicom_jls_frames.dcm", one(None, W, H, exact, stored=12, frames=3, more=lut, parts=parts), window(grey, 1000, 600), "three frames of JPEG-LS", bits=12, pages=3)


def ani(np, Image, add, pic, alpha, deep):
    def icon(px, cursor=True):
        """One picture of 32 bits, as in a .cur."""
        h, w = px.shape[:2]
        dib = struct.pack("<IiiHHIIiiII", 40, w, 2 * h, 1, 32, 0, 0, 0, 0, 0, 0) + px[::-1, :, [2, 1, 0, 3]].tobytes() + bytes((w + 31) // 32 * 4 * h)
        return struct.pack("<HHH", 0, 2 if cursor else 1, 1) + struct.pack("<BBBBHHII", w, h, 0, 0, 3, 4, len(dib), 22) + dib

    chunk = lambda name, body: name + struct.pack("<I", len(body)) + body + bytes(len(body) % 2)

    def one(icons, order=None, flags=1, name=b""):
        head = struct.pack("<9I", 36, len(icons), len(order or icons), 0, 0, 0, 0, 6, flags | (2 if order else 0))
        body = (chunk(b"LIST", b"INFO" + chunk(b"INAM", name)) if name else b"") + chunk(b"anih", head)
        body += chunk(b"rate", struct.pack("<I", 6) * len(order or icons)) + (chunk(b"seq ", struct.pack(f"<{len(order)}I", *order)) if order else b"")
        body += chunk(b"LIST", b"fram" + b"".join(chunk(b"icon", i) for i in icons))
        return b"RIFF" + struct.pack("<I", 4 + len(body)) + b"ACON" + body

    square = np.dstack([pic, alpha])[:32, 5:37]
    other = np.dstack([255 - pic, alpha])[:32, 5:37]
    see = dict(shown=on_white(np, square), full=square)
    add("ani.ani", "ani", one([icon(square), icon(other)], name=b"a name"), note="two pointers", **see)
    add("ani_order.ani", "ani", one([icon(other), icon(other), icon(square)], [2, 0, 1]), note="the third is shown first", **see)
    add("ani_icons.ani", "ani", one([icon(square, False)]), note="an icon", **see)


def pict(np, Image, add, pic, alpha, deep):
    def packed(row, size=1):                                            # as a Macintosh packs: runs of bytes, or of two
        units = [bytes(row[i:i + size]) for i in range(0, len(row), size)]
        out, i = bytearray(), 0
        while i < len(units):
            n = 1
            while i + n < len(units) and n < 128 and units[i + n] == units[i]:
                n += 1
            if n > 2:
                out += bytes([257 - n]) + units[i]
            else:
                n = 1
                while i + n < len(units) and n < 128 and not (i + n + 1 < len(units) and units[i + n] == units[i + n + 1]):
                    n += 1
                out += bytes([n - 1]) + b"".join(units[i:i + n])
            i += n
        return bytes(out)

    rect = lambda x, y, w, h: struct.pack(">4h", y, x, y + h, x + w)
    even = lambda b: b + bytes(len(b) % 2)

    def rows(lines, line, size=1):
        out = b""
        for row in lines:
            p = packed(row, size)
            out += (struct.pack(">H", len(p)) if line > 250 else bytes([len(p)])) + p
        return out

    def pixmap(line, w, h, depth, samples, packing, seed=0):
        return struct.pack(">H", line | 0x8000) + rect(0, 0, w, h) + struct.pack(">HHIIIHHHHIII", 0, packing, 0, 72 << 16, 72 << 16, 16 if depth > 8 else 0, depth, samples,
                                                                              8 if depth == 32 else 5 if depth == 16 else depth, 0, 0, seed)

    def table(colours):
        return struct.pack(">IHH", 0, 0, len(colours) - 1) + b"".join(struct.pack(">HHHH", i, *(int(v) * 257 for v in c)) for i, c in enumerate(colours))

    def numbers(at, colours, depth, place=(0, 0), pack=True, region=False):
        """Pictures with a table: 0x98 (0x90 where the rows are short or not packed)."""
        h, w = at.shape
        line = -(-w * depth // 16) * 2
        bits = (at[..., None] >> np.arange(depth - 1, -1, -1) & 1).reshape(h, -1).astype(np.uint8)
        lines = [np.packbits(np.pad(b, (0, line * 8 - len(b)))).tobytes() for b in bits]
        short = line < 8
        code = (0x90 if short else 0x98) + region
        body = pixmap(line, w, h, depth, 1, 0) + table(colours) + rect(0, 0, w, h) + rect(*place, w, h) + struct.pack(">H", 0)
        body += struct.pack(">H", 10) + rect(*place, w, h) if region else b""
        return struct.pack(">H", code) + even(body + (b"".join(lines) if short else rows(lines, line)))

    def direct(px, depth, packing, place=(0, 0), samples=3, to=None):
        h, w, c = px.shape
        if depth == 16:
            five = px.astype(np.uint16) >> 3
            line, lines, size = w * 2, [r.tobytes() for r in (five[..., 0] << 10 | five[..., 1] << 5 | five[..., 2]).astype(">u2")], 2
        elif packing == 4:
            order = px if c == 3 else px[..., [3, 0, 1, 2]]
            line, lines, size = w * 4, [r.T.tobytes() for r in order], 1
        elif packing == 2:
            line, lines, size = w * 4, [r.tobytes() for r in px], 1
        else:
            line, lines, size = w * 4, [np.insert(r, 0, 0, 1).astype(np.uint8).tobytes() for r in px], 1
        body = struct.pack(">I", 0xFF) + pixmap(line, w, h, depth, samples, packing) + rect(0, 0, w, h) + (to or rect(*place, w, h)) + struct.pack(">H", 0)
        return b"\0\x9A" + even(body + (b"".join(lines) if packing < 3 else rows(lines, line, size)))

    def one(drawn, w=W, h=H, head=True, fine=True):
        body = rect(0, 0, w, h) + b"\0\x11\x02\xFF\x0C\0" + (struct.pack(">hhii", -2, 0, 72 << 16, 72 << 16) + rect(0, 0, w, h) + bytes(4) if fine else struct.pack(">hhiiiiI", -1, -1, 0, 0, w << 16, h << 16, 0))
        body += b"\0\x1E" + b"\0\x01" + struct.pack(">H", 10) + rect(0, 0, w, h) + b"".join(drawn) + b"\0\xFF"
        return (bytes(512) if head else b"") + struct.pack(">H", len(body) + 2 & 0xFFFF) + body

    def version1(drawn, w=W, h=H):
        body = rect(0, 0, w, h) + b"\x11\x01" + b"\x01" + struct.pack(">H", 10) + rect(0, 0, w, h) + drawn + b"\xFF"
        return bytes(512) + struct.pack(">H", len(body) + 2) + body

    rgba = np.dstack([pic, alpha])
    wide = np.tile(pic, (1, 5, 1))
    add("pict_32.pict", "pict", one([direct(pic, 32, 4)], fine=False), pic, "32 bits, packed by planes")
    add("pict_32_wide.pict", "pict", one([direct(wide, 32, 4)], w=5 * W), wide, "rows that say their length in two bytes")
    add("pict_32_alpha.pict", "pict", one([direct(rgba, 32, 4, samples=4)]), on_white(np, rgba), "32 bits with an opacity", full=rgba)
    add("pict_32_plain.pict", "pict", one([direct(pic, 32, 1)]), pic, "32 bits, not packed")
    add("pict_24.pict", "pict", one([direct(pic, 32, 2)]), pic, "32 bits without the empty ones")
    five = pic >> 3
    add("pict_16.pict", "pict", one([direct(pic, 16, 3)]), five << 3 | five >> 2, "16 bits")
    add("pict_bare.pct", "pict", one([direct(pic, 32, 4)], head=False), pic, "without the 512 bytes in front")
    for depth in (1, 2, 4, 8):
        img = Image.fromarray(pic).quantize(1 << depth, dither=0)
        colours = np.array(img.getpalette()[:3 << depth]).reshape(-1, 3).astype(np.uint8)
        at = np.asarray(img)
        add(f"pict_{depth}.pict", "pict", one([numbers(at, colours, depth, region=depth == 4)]), colours[at], f"a table, {depth} bits")
        add(f"pict_{depth}_short.pict", "pict", one([numbers(at[:, :6], colours, depth)], w=6), colours[at[:, :6]], f"a table, {depth} bits, short rows")
    # In strips, as a drawing program sends them to a printer; twice as fine as the screen.
    strips = [direct(pic[y:y + 9], 32, 4, (0, y)) for y in range(0, H, 9)]
    add("pict_strips.pict", "pict", one(strips), pic, "in strips")
    double = pic[:, :60]
    add("pict_fine.pict", "pict", one([direct(double, 32, 4, to=rect(0, 0, 30, H // 2))], w=30, h=H // 2), double, "finer than the screen")
    # The first version: black and white without a table.
    white = pic[..., 1] > 127
    lines = [np.packbits(np.pad(~r, (0, 3))).tobytes() for r in white]
    body = struct.pack(">H", 8) + rect(0, 0, W, H) + rect(0, 0, W, H) + rect(0, 0, W, H) + struct.pack(">H", 0)
    add("pict_v1.pict", "pict", version1(b"\x98" + body + rows(lines, 8)), np.where(white, 255, 0).astype(np.uint8), "the first version, black and white")
    # A JPEG by QuickTime, and a line of text that isn't drawn.
    out = io.BytesIO()
    Image.fromarray(pic).save(out, "JPEG", quality=95, subsampling=0)
    jpeg = out.getvalue()
    about = struct.pack(">I4s8xHH4sIIHHIIIH32sHh", 86, b"jpeg", 0, 0, b"dfvt", 0, 512, W, H, 72 << 16, 72 << 16, len(jpeg), 1, b"\x04JPEG".ljust(32, b"\0"), 24, -1)
    body = struct.pack(">H9I", 0, 1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30) + struct.pack(">I8xH", 0, 0) + rect(0, 0, W, H) + struct.pack(">II", 0, 0)
    assert len(body) == 68
    quick = b"\x82\0" + struct.pack(">I", len(body + about + jpeg)) + body + about + jpeg
    lossy = np.asarray(Image.open(io.BytesIO(jpeg)).convert("RGB"))
    add("pict_jpeg.pict", "pict", one([even(quick)]), lossy, "a JPEG by QuickTime", exact=2)
    text = b"\0\x28" + struct.pack(">hh", 20, 5) + even(b"\x05hello")
    add("pict_text.pict", "pict", one([direct(pic, 32, 4), text]), pic, "a text on it, which isn't drawn", warned=True)
    add("pict_text_alpha.pict", "pict", one([direct(rgba, 32, 4, samples=4), text]), on_white(np, rgba), "the same, with an opacity", warned=True, full=rgba)


def eps(np, Image, add, pic, alpha, deep):
    def tiff(img, **how):
        out = io.BytesIO()
        img.save(out, "TIFF", **how)
        return out.getvalue()

    drawing = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 61 42\n%%EndComments\nshowpage\n%%EOF\n"

    def dos(blob, first=False):
        """The table of the DOS kind, the drawing and the TIFF in either order."""
        a, b = (30 + (0 if not first else len(blob)), 30 + (len(drawing) if not first else 0))
        return b"\xC5\xD0\xD3\xC6" + struct.pack("<6IH", a, len(drawing), 0, 0, b, len(blob), 0xFFFF) + (blob + drawing if first else drawing + blob)

    colour, white = Image.fromarray(pic), pic[..., 1] > 127
    index = colour.quantize(200, dither=0)
    add("eps_rgb.eps", "eps", dos(tiff(colour)), pic, "a TIFF of RGB")
    add("eps_packbits.eps", "eps", dos(tiff(colour, compression="packbits"), True), pic, "packed by PackBits, the TIFF first")
    add("eps_lzw.eps", "eps", dos(tiff(colour.convert("L"), compression="tiff_lzw")), np.asarray(colour.convert("L")), "grey, packed by LZW", grey=True)
    add("eps_table.eps", "eps", dos(tiff(index)), np.asarray(index.convert("RGB")), "a table of colours")
    add("eps_bits.eps", "eps", dos(tiff(Image.fromarray(white))), np.where(white, 255, 0).astype(np.uint8), "black and white", grey=True)

    def epsi(grey, bits):
        """`grey`: numbers of `bits` bits, all of them set being black."""
        h, w = grey.shape
        b = (grey[..., None] >> np.arange(bits - 1, -1, -1) & 1).reshape(h, -1).astype(np.uint8)
        lines = [np.packbits(r).tobytes().hex().upper() for r in b]
        lines = ["% " + r[i:i + 64] for r in lines for i in range(0, len(r), 64)]
        head = "%!PS-Adobe-2.0 EPSF-1.2\n%%BoundingBox: 0 0 61 42\n%%EndComments\n"
        return (head + f"%%BeginPreview: {w} {h} {bits} {len(lines)}\n" + "\n".join(lines) + "\n%%EndPreview\nshowpage\n%%EOF\n").encode()

    add("eps_i1.epsi", "eps", epsi((~white).astype(np.uint8), 1), np.where(white, 255, 0).astype(np.uint8), "an EPSI, black and white", grey=True)
    add("eps_i8.eps", "eps", epsi(255 - pic[..., 0], 8), pic[..., 0], "an EPSI of grey", grey=True)


KINDS = (wbmp, dpx, iff, xcf, dicom, ani, pict, eps,)

# -- the files -------------------------------------------------------------------------------------------

def pictures(np):
    """The pictures the files are made of: colours, an opacity, and 16 bits."""
    rng = np.random.default_rng(617)
    y, x = np.mgrid[:H, :W]
    smooth = np.dstack([x * 255 // (W - 1), y * 255 // (H - 1), (x + y) * 255 // (W + H - 2)]).astype(np.uint8)
    pic = smooth.copy()
    pic[5:15, 20:50] = (250, 60, 10)                                    # long runs,
    pic[20:30] = rng.integers(0, 256, (10, W, 3), dtype=np.uint8)       # and none
    alpha = np.where(x < 20, 255, np.where(x < 40, 0, y * 6)).astype(np.uint8)
    deep = rng.integers(0, 65536, (H, W, 4), dtype=np.uint16)
    deep[5:15, 20:50] = 0x1234
    return pic, alpha, deep


def make(out, np, Image):
    folder = os.path.join(out, "more")
    os.makedirs(folder)
    index = []

    def add(name, kind, blob, shown, note, bits=8, grey=False, pages=1, warned=False, full=None, exact=0):
        """`exact`: how many levels off the picture may be (a lossy one inside)."""
        warned = warned or kind == "eps"                                # (that it is only the preview)
        shown = np.asarray(shown)
        if shown.ndim == 2:
            shown = np.dstack([shown] * 3)
        assert shown.dtype == np.uint8, (name, shown.dtype)
        with open(os.path.join(folder, name), "wb") as fh:
            fh.write(blob)
        with open(os.path.join(folder, name + ".rgb"), "wb") as fh:
            fh.write(shown.tobytes())
        channels, depth = 3, 8
        if full is not None:
            channels, depth = full.shape[2], full.dtype.itemsize * 8
            with open(os.path.join(folder, name + ".full"), "wb") as fh:
                fh.write(full.astype(full.dtype.newbyteorder(">")).tobytes())
        index.append(dict(name=name, kind=kind, width=shown.shape[1], height=shown.shape[0], bits=bits, grey=bool(grey), pages=pages,
                          warned=warned, channels=channels, depth=depth, off=exact, note=note))

    pic, alpha, deep = pictures(np)
    for kind in KINDS:
        kind(np, Image, add, pic, alpha, deep)

    with open(os.path.join(folder, "more.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(index, fh, indent=1)
    print(f"{len(index)} files of the kinds of `rare::more` in {folder}")


if __name__ == "__main__":
    # (These files alone, into the folder that make.py made.)
    import shutil
    import numpy
    from PIL import Image
    target = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "target", "fixtures")
    shutil.rmtree(os.path.join(target, "more"), ignore_errors=True)
    make(target, numpy, Image)
