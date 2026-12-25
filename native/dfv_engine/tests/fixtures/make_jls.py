"""JPEG-LS files for tests/jls.rs (PHASE6_DESIGN F13), for make.py (`make`).

Most are made by CharLS, through imagecodecs. What it can't make (components by
row, five of them, steps of the file's own, tables, restart markers, HP's
colours by row) `Scan` makes, written for this from the standard (ITU-T T.87),
slowly; CharLS reads those of its files back that it can, and is asked to.

Into <out>:

  jls_*.jls    files to open, against what Python shows
  jls_own.bin  what those of them show whose pixels are known (the lengths of the
               name, width, height, 0; the name; RGB): Python need not agree
  jls_many.bin  files and their samples, one after the other: the lengths of
                the name and of the file, width, height, components and bits
                (six little-endian u32), the name, the file, the samples (u16,
                by row, the components of a pixel together)
"""
import os
import struct

RUNS = [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 9, 10, 11, 12, 13, 14, 15]
BY_PLANE, BY_ROW, BY_PIXEL = 0, 1, 2


def usual_steps(most, near):
    """T1 to T3 (C.2.4.1.1)."""
    def clamp(v, least):
        return least if v > most or v < least else v
    if most >= 128:
        f = (min(most, 4095) + 128) // 256
        t = [f + 2 + 3 * near, 4 * f + 3 + 5 * near, 17 * f + 4 + 7 * near]
    else:
        f = 256 // (most + 1)
        t = [max(2, 3 // f + 3 * near), max(3, 7 // f + 5 * near), max(4, 21 // f + 7 * near)]
    t[0] = clamp(t[0], near + 1)
    t[1] = clamp(t[1], t[0])
    t[2] = clamp(t[2], t[1])
    return t


class Scan:
    """Codes rows of samples (annex A), one bit after the other."""

    def __init__(self, most, near, steps, reset, mode, parts, width):
        self.most, self.near, self.steps, self.reset, self.mode = most, near, steps, reset, mode
        self.range = (most + 2 * near) // (2 * near + 1) + 1
        self.qbpp = (self.range - 1).bit_length()
        bpp = max(2, most.bit_length())
        self.limit = 2 * (bpp + max(8, bpp))
        start = max(2, (self.range + 32) // 64)
        self.a, self.b, self.c, self.n = [start] * 367, [0] * 365, [0] * 365, [1] * 367
        self.nn = {365: 0, 366: 0}
        self.runs = [0] * parts
        self.bits = []
        self.above = [[0] * (width + 2) for _ in range(parts)]
        self.width, self.parts = width, parts

    def put(self, value, n):
        self.bits += [value >> i & 1 for i in range(n - 1, -1, -1)]

    def golomb(self, value, k, limit):
        high = value >> k
        if high < limit - self.qbpp - 1:
            self.bits += [0] * high + [1]
            self.put(value & (1 << k) - 1, k)
        else:
            self.bits += [0] * (limit - self.qbpp - 1) + [1]
            self.put(value - 1, self.qbpp)

    def grade(self, d):
        t1, t2, t3 = self.steps
        for least, q in ((t3, 4), (t2, 3), (t1, 2), (self.near + 1, 1)):
            if d >= least:
                return q
            if d <= -least:
                return -q
        return 0

    def reduced(self, e):
        """The error in steps of 2 near + 1, and modulo RANGE."""
        step = 2 * self.near + 1
        e = (e + self.near) // step if e > 0 else -((self.near - e) // step)
        return e

    def wrapped(self, e):
        if e < 0:
            e += self.range
        return e - self.range if e >= (self.range + 1) // 2 else e

    def rebuilt(self, guess, e):
        return min(max(guess + e * (2 * self.near + 1), 0), self.most)

    def regular(self, q, x, ra, rb, rc):
        sign = 1
        if q[0] < 0 or q[0] == 0 and q[1] < 0 or q[0] == 0 == q[1] and q[2] < 0:
            sign, q = -1, [-v for v in q]
        i = 81 * q[0] + 9 * q[1] + q[2]
        guess = min(ra, rb) if rc >= max(ra, rb) else max(ra, rb) if rc <= min(ra, rb) else ra + rb - rc
        guess = min(max(guess + sign * self.c[i], 0), self.most)
        e = self.reduced(sign * (x - guess))
        there = self.rebuilt(guess, sign * e)
        e = self.wrapped(e)
        k = 0
        while self.n[i] << k < self.a[i]:
            k += 1
        if self.near == 0 and k == 0 and 2 * self.b[i] <= -self.n[i]:
            m = 2 * e + 1 if e >= 0 else -2 * (e + 1)
        else:
            m = 2 * e if e >= 0 else -2 * e - 1
        self.golomb(m, k, self.limit)
        self.b[i] += e * (2 * self.near + 1)
        self.a[i] += abs(e)
        if self.n[i] == self.reset:
            self.a[i], self.b[i], self.n[i] = self.a[i] >> 1, self.b[i] >> 1, self.n[i] >> 1
        self.n[i] += 1
        if self.b[i] <= -self.n[i]:
            self.b[i] = max(self.b[i] + self.n[i], 1 - self.n[i])
            self.c[i] = max(self.c[i] - 1, -128)
        elif self.b[i] > 0:
            self.b[i] = min(self.b[i] - self.n[i], 0)
            self.c[i] = min(self.c[i] + 1, 127)
        return there

    def after_run(self, x, ra, rb, part):
        equal = self.mode != BY_PIXEL and abs(ra - rb) <= self.near
        i = 365 + equal
        guess = ra if equal else rb
        sign = -1 if not equal and ra > rb else 1
        e = self.reduced(sign * (x - guess))
        there = self.rebuilt(guess, sign * e)
        e = self.wrapped(e)
        temp = self.a[i] + (self.n[i] >> 1 if equal else 0)
        k = 0
        while self.n[i] << k < temp:
            k += 1
        odd = (k == 0 and e > 0 and 2 * self.nn[i] < self.n[i] or e < 0 and 2 * self.nn[i] >= self.n[i] or e < 0 and k != 0)
        m = 2 * abs(e) - equal - odd
        self.golomb(m, k, self.limit - RUNS[self.runs[part]] - 1)
        if e < 0:
            self.nn[i] += 1
        self.a[i] += (m + 1 - equal) >> 1
        if self.n[i] == self.reset:
            self.a[i], self.n[i], self.nn[i] = self.a[i] >> 1, self.n[i] >> 1, self.nn[i] >> 1
        self.n[i] += 1
        return there

    def row(self, rows):
        """Code a row: the samples of each component."""
        above, w, near = self.above, self.width, self.near
        here = [[a[1]] + [0] * (w + 1) for a in above]
        for a in above:
            a[w + 1] = a[w]
        groups = [range(self.parts)] if self.mode == BY_PIXEL else [[p] for p in range(self.parts)]
        for group in groups:
            x, first = 1, group[0]
            while x <= w:
                q = {p: [self.grade(above[p][x + 1] - above[p][x]), self.grade(above[p][x] - above[p][x - 1]),
                         self.grade(above[p][x - 1] - here[p][x - 1])] for p in group}
                if any(any(v) for v in q.values()):
                    for p in group:
                        here[p][x] = self.regular(q[p], rows[p][x - 1], here[p][x - 1], above[p][x], above[p][x - 1])
                    x += 1
                    continue
                n = 0
                while x + n <= w and all(abs(rows[p][x + n - 1] - here[p][x - 1]) <= near for p in group):
                    n += 1
                for p in group:
                    here[p][x:x + n] = [here[p][x - 1]] * n
                x += n
                while n >= 1 << RUNS[self.runs[first]]:
                    self.bits.append(1)
                    n -= 1 << RUNS[self.runs[first]]
                    self.runs[first] = min(self.runs[first] + 1, 31)
                if x > w:
                    self.bits += [1] * (n > 0)
                    break
                self.bits.append(0)
                self.put(n, RUNS[self.runs[first]])
                for p in group:
                    here[p][x] = self.after_run(rows[p][x - 1], here[p][x - 1], above[p][x], first)
                self.runs[first] = max(self.runs[first] - 1, 0)
                x += 1
        self.above = here
        return [r[1:w + 1] for r in here]

    def end(self):
        """The bytes: after an 0xFF one bit less in the next."""
        out, i, bits = bytearray(), 0, self.bits
        while i < len(bits) or out and out[-1] == 0xFF:
            n = 7 if out and out[-1] == 0xFF else 8
            part = bits[i:i + n]
            out.append(int("".join(map(str, part + [0] * (n - len(part)))), 2))
            i += n
        return bytes(out)


def marker(code, body=b""):
    return bytes([0xFF, code]) + struct.pack(">H", len(body) + 2) + body


def file_of(np, samples, depth, near=0, mode=BY_PIXEL, own=None, restart=0, tables=None, before=b"", large=False,
            groups=None):
    """A file of `samples` (rows, columns, components), and what it holds of
    them. `own`: MAXVAL, T1, T2, T3 and RESET. `tables`: (bytes of an entry,
    entries) for each component. `groups`: the components of each scan."""
    h, w, parts = samples.shape
    most = (1 << depth) - 1
    out = b"\xff\xd8" + before
    side = (0, 0) if large else (h, w)
    out += marker(0xF7, struct.pack(">BHHB", depth, *side, parts) + b"".join(bytes([p + 1, 0x11, 0]) for p in range(parts)))
    if large:
        out += marker(0xF8, b"\x04\x04" + struct.pack(">II", h, w))
    steps, reset = usual_steps(most, near), 64
    if own:
        out += marker(0xF8, b"\x01" + struct.pack(">5H", *own))
        most = own[0] or most
        steps = [a or b for a, b in zip(own[1:4], usual_steps(most, near))]
        reset = own[4] or 64
    for i, (wide, entries) in enumerate(tables or []):
        out += marker(0xF8, bytes([2, i + 1, wide]) + entries)
    if restart:
        out += marker(0xDD, struct.pack(">H", restart))
    held = np.zeros_like(samples)
    for group in groups or ([[p] for p in range(parts)] if mode == BY_PLANE else [list(range(parts))]):
        names = b"".join(bytes([p + 1, p + 1 if tables else 0]) for p in group)
        out += marker(0xDA, bytes([len(group)]) + names + bytes([near, mode if len(group) > 1 else 0, 0]))
        for i, top in enumerate(range(0, h, restart or h)):
            if i:
                out += bytes([0xFF, 0xD0 + (i - 1) % 8])
            scan = Scan(most, near, steps, reset, mode if len(group) > 1 else BY_PLANE, len(group), w)
            for y in range(top, min(top + (restart or h), h)):
                rows = scan.row([[int(v) for v in samples[y, :, p]] for p in group])
                held[y][:, group] = np.array(rows).T
            out += scan.end()
    return out + b"\xff\xd9", held


def picture(np, kind, w, h, parts, depth, seed):
    """Samples of `depth` bits: noise, flat, photo or text."""
    rng, most = np.random.default_rng(seed), (1 << depth) - 1
    yy, xx = np.mgrid[:h, :w]
    if kind == "noise":
        v = rng.random((h, w, parts))
    elif kind == "flat":
        v = np.broadcast_to(rng.random(parts), (h, w, parts)).copy()
        v[h // 3:h // 3 + 2, w // 4:w // 2] = rng.random(parts)
    elif kind == "photo":
        v = 0.5 + 0.4 * np.sin(xx / 23.0 + yy / 57.0) * np.cos(yy / 19.0)
        v = np.dstack([v * (0.7 + 0.1 * p) for p in range(parts)]) + rng.normal(0, 0.012, (h, w, parts))
    else:
        marks = np.kron(rng.random((h // 3 + 1, w // 4 + 1)) < 0.25, np.ones((3, 4)))[:h, :w] * (yy % 12 < 8)
        v = np.dstack([1 - marks * (0.9 - 0.2 * p) for p in range(parts)])
    return (np.clip(v, 0, 1) * most + 0.5).astype(np.uint16)


def by_charls(np, imagecodecs):
    """At least 300 files: all depths, layouts, near 0 to 10, 1 to 5,000 wide."""
    sizes = [(1, 1), (2, 1), (1, 7), (3, 3), (5, 2), (8, 8), (17, 9), (31, 16), (64, 21), (100, 33), (257, 40), (613, 24),
             (2048, 6), (4999, 3), (5000, 2)]
    kinds = ["photo", "noise", "text", "flat"]
    i = 0
    for depth in range(2, 17):
        dtype = np.uint8 if depth <= 8 else np.uint16
        for name, parts, planar in (("grey", 1, False), ("rgb", 3, False), ("planes", 3, True), ("four", 4, False)):
            for near in (0, 1, 2, 3, 5, 10) if name != "four" else (0, 1, 3, 10):
                if near > (1 << depth) - 1 >> 1:
                    continue
                w, h = sizes[i * 7 % len(sizes)]
                w += planar and w == h == 1           # (imagecodecs refuses three planes of one pixel)
                kind = kinds[(i // 3 + i) % 4]
                a = picture(np, kind, w, h, parts, depth, i).astype(dtype)
                i += 1
                data = a[:, :, 0] if parts == 1 else np.moveaxis(a, 2, 0) if planar else a
                blob = imagecodecs.jpegls_encode(np.ascontiguousarray(data), level=near, bitspersample=depth, planar=planar)
                held = np.asarray(imagecodecs.jpegls_decode(blob)).reshape(h, w, parts)
                if near == 0 and not (held == a).all():
                    raise SystemExit(f"make_jls.py: CharLS changed {name} {depth}")
                yield f"{name} {depth} bit near {near} {w} x {h} {kind}", blob, held, depth


def by_hand(np, imagecodecs):
    """Files of the other layouts and with parameters of their own."""
    def one(name, a, depth, read=True, **how):
        blob, held = file_of(np, a, depth, **how)
        if not how.get("near") and not (held == a).all():
            raise SystemExit(f"make_jls.py: {name} is not without loss")
        if read:
            back = np.asarray(imagecodecs.jpegls_decode(blob)).reshape(a.shape)
            if not (back == held).all():
                raise SystemExit(f"make_jls.py: CharLS reads {name} otherwise")
        return name, blob, held, depth

    kinds = ["photo", "text", "noise", "flat"]
    for i, depth in enumerate((2, 5, 8, 8, 12, 16)):
        for mode, label in ((BY_PLANE, "by plane"), (BY_ROW, "by row"), (BY_PIXEL, "by pixel")):
            for near in (0, 2) if depth > 4 else (0, 1):
                for parts in (1, 2, 3, 4):
                    a = picture(np, kinds[(i + parts) % 4], 41 + i, 23, parts, depth, i * 10 + parts)
                    yield one(f"{label} {parts} of {depth} bit near {near}", a, depth, read=parts != 2, near=near, mode=mode)
    a = picture(np, "photo", 60, 40, 3, 8, 77)
    grey = a[:, :, :1]
    yield one("own steps", grey, 8, own=(0, 5, 9, 30, 0))
    yield one("own steps by pixel", a, 8, own=(255, 4, 12, 40, 0))
    # (CharLS 2.4.5 loses its way where RESET is the file's own and colours are mixed by pixel; by row, or grey, it doesn't.)
    yield one("own steps and reset by pixel", a, 8, own=(255, 4, 12, 40, 31), read=False)
    yield one("own steps and reset by row", a, 8, own=(255, 4, 12, 40, 31), mode=BY_ROW)
    yield one("reset of 3", grey, 8, own=(0, 0, 0, 0, 3))
    yield one("a long reset", a, 8, own=(0, 0, 0, 0, 1000), mode=BY_ROW, read=False)
    yield one("steps all alike", grey, 8, own=(0, 7, 7, 7, 64))
    # (Where MAXVAL is the file's own, CharLS 2.4.5 begins with what has been learnt for all values of the depth, not for
    # those: it reads the first of these. FFmpeg, which reads the powers of two, read 15 and 127 as they are here.)
    for most in (240, 1, 2, 9, 15, 127, 129, 200):
        yield one(f"up to {most}", np.minimum(grey, most), 8, own=(most, 0, 0, 0, 0), read=most == 240)
        yield one(f"up to {most} by row", np.minimum(a, most), 8, own=(most, 0, 0, 0, 0), mode=BY_ROW, read=False)
    yield one("up to 200 near 3", np.minimum(a, 200), 8, own=(200, 0, 0, 0, 0), near=3, read=False)
    yield one("up to 1000 of 12 bit", picture(np, "photo", 50, 30, 1, 12, 78) % 1001, 12, own=(1000, 0, 0, 0, 0), read=False)
    # Few errors, 16 bits: the longest codes there are, of 56 zeros, a 1 and 7 bits, where a sample is far off.
    rng = np.random.default_rng(81)
    far = 9000 + np.arange(200)[None, :, None] * 5 + rng.integers(0, 300, (150, 200, 1))
    far = np.where(rng.random(far.shape) < 0.05, rng.integers(0, 40001, far.shape), far).astype(np.uint16)
    yield one("up to 40000 near 250", far, 16, own=(40000, 0, 0, 0, 0), near=250, read=False)
    # The most RESET there is: more than 32,767 runs end with an error below 0 before anything is forgotten.
    dots = np.where(rng.random((400, 700, 1)) < 0.25, 39999, 40000).astype(np.uint16)
    yield one("reset of 65535", dots, 16, own=(0, 0, 0, 0, 65535), read=False)
    for parts, mode in ((1, BY_PLANE), (3, BY_PLANE), (3, BY_ROW), (3, BY_PIXEL)):
        for rows in (1, 7, 16):
            yield one(f"restart {rows} mode {mode} of {parts}", a[:, :, :parts], 8, mode=mode, restart=rows)
    yield one("restart 16 bit", picture(np, "photo", 50, 30, 3, 16, 79), 16, mode=BY_ROW, restart=4)
    five = picture(np, "photo", 37, 20, 5, 8, 80)
    yield one("five planes", five, 8, mode=BY_PLANE, read=False)
    yield one("three and two", five, 8, groups=[[0, 1, 2], [3, 4]], read=False)
    yield one("the last first", a, 8, mode=BY_PLANE, groups=[[2], [1], [0]], read=False)
    yield one("a large frame", a, 8, large=True, read=False)


def hp(np, a, number):
    """HP's change of the colours, of 8 bits."""
    r, g, b = (a[:, :, i].astype(int) for i in range(3))
    if number == 1:
        v = r - g + 128, g, b - g + 128
    elif number == 2:
        v = r - g + 128, g, b - (r + g >> 1) + 128
    else:
        v2, v3 = b - g + 128 & 255, r - g + 128 & 255
        v = g + (v2 + v3 >> 2) - 64, v2, v3
    return (np.dstack(v) & 255).astype(np.uint16)


def make(put, out, np, imagecodecs, grey, pic):
    """`pic`: a photo of 8-bit RGB; `grey`: the same in grey."""
    encode = imagecodecs.jpegls_encode
    small = pic[:60, :80].copy()
    wide = small.astype(np.uint16) * 257 + 3
    own = []

    def mine(name, blob, note, rgb):
        """A file whose picture is known, whatever Python shows."""
        put(name, blob, note)
        own.append((name, np.asarray(rgb, np.uint8)))

    put("jls_grey.jls", encode(grey), "8-bit grey")
    put("jls_rgb.jls", encode(pic), "8-bit RGB by pixel")
    put("jls_planes.jls", encode(np.ascontiguousarray(np.moveaxis(pic, 2, 0)), planar=True), "8-bit RGB in three scans")
    put("jls_near3.jls", encode(pic, level=3), "RGB, near 3")
    put("jls_named.jpg", encode(small), "JPEG-LS named .jpg")
    put("jls_spiff.jls", encode(small, spiff=True), "with a SPIFF header")
    mine("jls_spiff_named.jpg", encode(small, spiff=True), "with a SPIFF header, named .jpg", small)
    put("jls_rgba.jls", encode(np.dstack([small, small[:, :, 0]])), "four components by row")
    for depth in (2, 4, 7, 10, 12, 16):
        dtype = np.uint8 if depth < 8 else np.uint16
        deep = (wide >> 16 - depth).astype(dtype)
        put(f"jls_grey{depth}.jls", encode(np.ascontiguousarray(deep[:, :, 1]), bitspersample=depth), f"{depth}-bit grey")
        put(f"jls_rgb{depth}.jls", encode(deep, bitspersample=depth), f"{depth}-bit RGB")
    for number in (1, 2, 3):
        put(f"jls_hp{number}.jls", encode(small, transformation=number), f"HP's change {number} of the colours")
        coded = file_of(np, hp(np, small, number), 8, mode=BY_ROW, before=marker(0xE8, b"mrfx" + bytes([number])))[0]
        mine(f"jls_hp{number}_rows.jls", coded, f"HP's change {number}, by row", small)
    blob = encode(pic)
    put("jls_cut.jls", blob[:len(blob) // 2], "RGB cut in the middle")
    values = small.astype(np.uint16)
    mine("jls_dri.jls", file_of(np, values, 8, mode=BY_PLANE, restart=8)[0], "three scans with restart markers", small)
    index = (grey[:60, :80] >> 4).astype(np.uint16)[:, :, None]
    colours = np.random.default_rng(5).integers(0, 256, (16, 3), np.uint8)
    mine("jls_palette.jls", file_of(np, index, 4, tables=[(3, colours.tobytes())])[0], "a table of colours", colours[index[:, :, 0]])
    ramp = np.arange(255, -1, -1, dtype=np.uint8)
    mine("jls_table.jls", file_of(np, values, 8, mode=BY_ROW, tables=[(1, ramp.tobytes())] * 3)[0], "a table for each component",
         255 - small)
    two = np.dstack([values[:, :, 0], values[:, :, 1]])
    mine("jls_two.jls", file_of(np, two, 8, mode=BY_PLANE)[0], "two components: the first is shown", small[:, :, [0, 0, 0]])
    five = np.dstack([values, values[:, :, :2]])
    mine("jls_five.jls", file_of(np, five, 8, mode=BY_PLANE)[0], "five components: the first three are shown", small)
    # Every value of a depth, to be shown as other kinds show it.
    for depth in range(2, 17):
        n = min(1 << depth, 4096)
        ramp = (np.arange(n, dtype=np.uint32) * ((1 << depth) - 1) // (n - 1)).astype(np.uint16)
        shown = ramp * 255 // ((1 << depth) - 1) if depth < 8 else ramp >> depth - 8
        blob = encode(ramp.astype(np.uint8 if depth <= 8 else np.uint16)[None, :], bitspersample=depth)
        mine(f"jls_ramp{depth}.jls", blob, f"values of {depth} bits", np.dstack([shown] * 3))

    with open(os.path.join(out, "jls_own.bin"), "wb") as fh:
        for name, rgb in own:
            fh.write(struct.pack("<4I", len(name), rgb.shape[1], rgb.shape[0], 0) + name.encode() + rgb.tobytes())
    count = 0
    with open(os.path.join(out, "jls_many.bin"), "wb") as fh:
        for some in (by_charls, by_hand):
            for name, blob, held, depth in some(np, imagecodecs):
                h, w, parts = held.shape
                fh.write(struct.pack("<6I", len(name), len(blob), w, h, parts, depth) + name.encode() + blob)
                fh.write(held.astype("<u2").tobytes())
                count += 1
    print(f"jls_many.bin: {count} files")
