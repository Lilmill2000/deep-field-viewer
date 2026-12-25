"""Write dfv_engine's test fixtures, with what the Python engine makes of each.

Run with the repository's own environment (PHASE1_DESIGN.md §9, task T8):

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py [--out DIR]

The files go into native/target/fixtures/ (or DIR). For every fixture
`<name>` there is:

  <name>              the file itself
  <name>.expect.json  what imaging.ImageStore made of it: Python's kind
                      (formats.identify), how, warning, the error text (and
                      where it came: "open" or "load"), width, height, bits,
                      grey, ppi, the profile's sha256, turn (the plan's EXIF
                      orientation after open()'s rules), band_h, and for a
                      file that starts like a JPEG what
                      jpeg_parallel.read_plan says of it (None = refused)
  <name>.rgb          levels[0], width*height*3 bytes of 8-bit RGB, when the
                      load ended without an error

plus index.json, which lists them with the budget every store was opened with
(other indexes: fax.json of make_fax.py, old/old.json of make_legacy.py, more/more.json of
make_more.py).

Everything is made from fixed seeds and fixed settings, so running the script
twice gives identical files. It refuses to run while a benchmark is running
(the same check as PHASE1_DESIGN.md §0.1): CPU-heavy work runs alone.
"""
import argparse
import ast
import base64
import gc
import hashlib
import io
import json
import math
import os
import re
import shutil
import struct
import subprocess
import sys
import zlib

import films
import make_fax
import make_jls
import make_legacy
import make_more
import make_pdf
import moving

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
DEFAULT_OUT = os.path.join(REPO, "native", "target", "fixtures")

# The benchmark check of PHASE1_DESIGN.md §0.1, word for word.
BENCH_QUERY = ("Get-CimInstance Win32_Process -Filter \"Name='python.exe' or Name='pythonw.exe'\" | "
               "Where-Object CommandLine -match 'open_bench|export_bench|jobrun|analyse' | "
               "ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }")
REFUSED = 3     # exit code when a benchmark is running

WORKERS = 8                 # every store is opened with this budget, so the answers
RAM = 16 << 30              # don't depend on the PC's free memory at the time
LOAD_TIMEOUT = 300


def benchmark_processes():
    """(pid, command line) of every benchmark process running now, this one excepted."""
    out = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", BENCH_QUERY],
                         capture_output=True, text=True, timeout=120)
    if out.returncode != 0:
        raise SystemExit(f"make.py: the benchmark check failed: {out.stderr.strip()}")
    mine = {os.getpid(), os.getppid()}
    found = []
    for line in out.stdout.splitlines():
        pid, _, command = line.strip().partition("\t")
        if pid.isdigit() and int(pid) not in mine:
            found.append((int(pid), command))
    return found


# --------------------------------------------------------------------------------------
# Small builders (bytes only)
# --------------------------------------------------------------------------------------

def photo(np, h, w, seed=1):
    """tests/_util.photo: a smooth colourful picture with a little noise."""
    rng = np.random.default_rng(seed)
    yy, xx = np.mgrid[:h, :w]
    base = np.dstack([xx * 255 // max(1, w - 1), yy * 255 // max(1, h - 1), (xx + yy) * 255 // max(1, w + h - 2)])
    return np.clip(base + rng.integers(-6, 7, (h, w, 3)), 0, 255).astype(np.uint8)


def png_chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(data, zlib.crc32(tag)))


def png_lines(np, rows, depth, channels):
    """Rows of samples (h, w[, c]) as PNG scanlines with filter 0, packed for depth < 8."""
    rows = np.asarray(rows)
    h = rows.shape[0]
    if depth == 16:
        flat = rows.astype(">u2").reshape(h, -1).view(np.uint8)
    elif depth == 8:
        flat = rows.astype(np.uint8).reshape(h, -1)
    else:
        per = 8 // depth
        w = rows.shape[1]
        padded = np.zeros((h, -(-w // per) * per), np.uint16)
        padded[:, :w] = rows
        groups = padded.reshape(h, -1, per)
        shifts = np.array([8 - depth * (k + 1) for k in range(per)], np.uint16)
        flat = (groups << shifts).sum(axis=2).astype(np.uint8)
    return b"".join(b"\0" + flat[y].tobytes() for y in range(h))


ADAM7 = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]


def png_file(np, samples, depth, ctype, chunks=(), interlace=False):
    """A PNG of `samples` ((h, w) or (h, w, c)) with `chunks` before the pixel data."""
    h, w = samples.shape[:2]
    channels = 1 if samples.ndim == 2 else samples.shape[2]
    if interlace:
        raw = b"".join(png_lines(np, samples[ys::dy, xs::dx], depth, channels)
                       for xs, ys, dx, dy in ADAM7 if samples[ys::dy, xs::dx].size)
    else:
        raw = png_lines(np, samples, depth, channels)
    return (b"\x89PNG\r\n\x1a\n"
            + png_chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, depth, ctype, 0, 0, 1 if interlace else 0))
            + b"".join(chunks) + png_chunk(b"IDAT", zlib.compress(raw, 9)) + png_chunk(b"IEND", b""))


def png_phys(ppi):
    per_metre = round(ppi / 0.0254)
    return png_chunk(b"pHYs", struct.pack(">IIB", per_metre, per_metre, 1))


def png_iccp(icc, keyword=b"ICC Profile", method=0):
    return png_chunk(b"iCCP", keyword + b"\0" + bytes([method]) + zlib.compress(icc, 9))


def jpeg_segment(marker, payload):
    return bytes([0xFF, marker]) + struct.pack(">H", len(payload) + 2) + payload


def jpeg_splice(blob, segments):
    """Put `segments` after SOI and the JFIF APP0 segment, if there is one."""
    at = 2
    if blob[2:4] == b"\xff\xe0":
        at = 4 + struct.unpack(">H", blob[4:6])[0]
    return blob[:at] + b"".join(segments) + blob[at:]


def icc_segments(icc, order, count):
    """APP2 ICC_PROFILE segments: the profile cut into `count` parts, written in
    `order` (sequence numbers from 1, any of them may be left out)."""
    size = -(-len(icc) // count)
    parts = {n + 1: icc[n * size:(n + 1) * size] for n in range(count)}
    return [jpeg_segment(0xE2, b"ICC_PROFILE\0" + bytes([n, count]) + parts[n]) for n in order]


def restart_markers(blob):
    scan = blob.index(b"\xff\xda")
    return [i for i in range(scan, len(blob) - 1) if blob[i] == 0xFF and 0xD0 <= blob[i + 1] <= 0xD7]


def tiff_by_hand(width, height, spp, strips, rows_per_strip, compression, photometric, extra=(), tile=None,
                 bits=8, unsorted=False):
    """A little-endian classic TIFF: header, strips, values, one IFD. `extra` is
    a list of (tag, type, values) entries; type 2 ASCII, 3 SHORT, 4 LONG, 5 RATIONAL,
    7 UNDEFINED (bytes). With `tile` = (length, width) the pieces are tiles.
    `bits`: BitsPerSample; `unsorted`: the IFD's first two entries swapped."""
    out = bytearray(b"II*\0\0\0\0\0")
    offsets = []
    for strip in strips:
        offsets.append(len(out))
        out += strip
        if len(out) % 2:
            out += b"\0"
    entries = [(256, 4, [width]), (257, 4, [height]), (258, 3, [bits] * spp), (259, 3, [compression]),
               (262, 3, [photometric]), (273, 4, offsets), (277, 3, [spp]), (278, 4, [rows_per_strip]),
               (279, 4, [len(s) for s in strips]), (284, 3, [1])] + list(extra)
    if tile is not None:
        entries = [e for e in entries if e[0] not in (273, 278, 279)]
        entries += [(322, 4, [tile[1]]), (323, 4, [tile[0]]), (324, 4, offsets), (325, 4, [len(s) for s in strips])]
    entries.sort(key=lambda e: e[0])
    if unsorted:
        entries[0], entries[1] = entries[1], entries[0]
    packed = []
    for tag, kind, values in entries:
        if kind == 2:
            data = values + b"\0"
            count = len(data)
        elif kind == 7:
            data, count = bytes(values), len(values)
        elif kind == 3:
            data, count = struct.pack(f"<{len(values)}H", *values), len(values)
        elif kind == 4:
            data, count = struct.pack(f"<{len(values)}I", *values), len(values)
        else:
            data, count = b"".join(struct.pack("<II", *v) for v in values), len(values)
        if len(data) <= 4:
            field = data.ljust(4, b"\0")
        else:
            field = struct.pack("<I", len(out))
            out += data
            if len(out) % 2:
                out += b"\0"
        packed.append(struct.pack("<HHI", tag, kind, count) + field)
    ifd = len(out)
    out += struct.pack("<H", len(packed)) + b"".join(packed) + struct.pack("<I", 0)
    out[4:8] = struct.pack("<I", ifd)
    return bytes(out)


def lzw_old_style(data, limit=500):
    """TIFF LZW as written before TIFF 6 ("old-style"): codes packed LSB-first.
    With the default `limit` a clear code is sent long before the table
    outgrows 9-bit codes, so no width change ever happens and any reader's
    timing for one is moot. With `limit` 4094 the codes widen up to 12 bits:
    the writer widens once the table holds one entry past what the width
    can name (a code later than new-style LZW's "early change"), the timing
    imagecodecs' decoder takes (found by trying each)."""
    clear, eoi = 256, 257
    out, acc, nacc = bytearray(), 0, 0

    def emit(code):
        nonlocal acc, nacc
        acc |= code << nacc
        nacc += width
        while nacc >= 8:
            out.append(acc & 0xFF)
            acc >>= 8
            nacc -= 8

    table, nxt, width = {}, 258, 9
    emit(clear)
    w = b""
    for byte in data:
        c = bytes([byte])
        wc = w + c
        if len(wc) == 1 or wc in table:
            w = wc
            continue
        emit(table[w] if len(w) > 1 else w[0])
        table[wc] = nxt
        nxt += 1
        w = c
        if nxt >= limit:
            emit(clear)
            table, nxt, width = {}, 258, 9
        elif nxt == (1 << width) + 1 and width < 12:
            width += 1
    if w:
        emit(table[w] if len(w) > 1 else w[0])
    emit(eoi)
    if nacc:
        out.append(acc & 0xFF)
    return bytes(out)


# --------------------------------------------------------------------------------------
# VP8 key frames rewritten (P5-5 review): the loop filter's settings and the token
# partitions, which libwebp's encoder (all Pillow can reach) never varies
# --------------------------------------------------------------------------------------

def vp8_tables():
    """RFC 6386's key-frame tables (11.5 sub-block mode probabilities, 13.4
    coefficient update probabilities, 13.5 default token probabilities), as the
    vendored image-webp holds them. They only take a frame apart and put it back
    together; what the frame must decode to is libwebp's answer, in Python."""
    path = os.path.join(REPO, "native", "dfv_engine", "vendor", "image-webp", "src", "lossy", "common.rs")
    with open(path, encoding="utf-8") as fh:
        text = fh.read()

    def table(name):
        found = re.search(r"\bconst " + name + r"\b[^=]*=\s*(\[.*?\]);\s*\n", text, re.S)
        return ast.literal_eval(re.sub(r"//[^\n]*", "", found.group(1)))

    return table("KEYFRAME_BPRED_MODE_PROBS"), table("COEFF_UPDATE_PROBS"), table("COEFF_PROBS")


class Vp8BoolReader:
    """RFC 6386 7.3's bool_decoder, keeping every (probability, bit) it reads."""

    def __init__(self, data):
        self.data, self.pos = data, 0
        self.value = (self.byte() << 8) | self.byte()
        self.range, self.count, self.log = 255, 0, []

    def byte(self):
        b = self.data[self.pos] if self.pos < len(self.data) else 0
        self.pos += 1
        return b

    def bit(self, prob):
        split = 1 + (((self.range - 1) * prob) >> 8)
        if self.value >= split << 8:
            bit, self.range, self.value = 1, self.range - split, self.value - (split << 8)
        else:
            bit, self.range = 0, split
        while self.range < 128:
            self.value, self.range, self.count = self.value << 1, self.range << 1, self.count + 1
            if self.count == 8:
                self.count = 0
                self.value |= self.byte()
        self.log.append((prob, bit))
        return bit

    def literal(self, n):
        v = 0
        for _ in range(n):
            v = (v << 1) | self.bit(128)
        return v


def vp8_bool_encode(log):
    """RFC 6386 7.3's bool_encoder on [(probability, bit)], flushed."""
    out, rng, bottom, count = bytearray(), 255, 0, 24

    def carry():
        i = len(out) - 1
        while out[i] == 255:
            out[i] = 0
            i -= 1
        out[i] += 1

    for prob, bit in log:
        split = 1 + (((rng - 1) * prob) >> 8)
        if bit:
            bottom, rng = bottom + split, rng - split
        else:
            rng = split
        while rng < 128:
            rng <<= 1
            if bottom & (1 << 31):
                carry()
            bottom = (bottom << 1) & 0xFFFFFFFF
            count -= 1
            if count == 0:
                out.append(bottom >> 24)
                bottom &= (1 << 24) - 1
                count = 8
    if bottom & (1 << (32 - count)):
        carry()
    v = (bottom << (count & 7)) & 0xFFFFFFFF
    for _ in range(count >> 3):
        v = (v << 8) & 0xFFFFFFFF
    for _ in range(4):
        out.append(v >> 24)
        v = (v << 8) & 0xFFFFFFFF
    return bytes(out)


_VP8_BANDS = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0]
_VP8_CAT_PROBS = [[173, 148, 140], [176, 155, 140, 135], [180, 157, 141, 134, 130],
                  [254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]]


def _vp8_coeffs(br, prob, ctx, n):
    """libwebp's GetCoeffs, reading (not keeping) one block's tokens."""
    p = prob[_VP8_BANDS[n]][ctx]
    while n < 16:
        if not br.bit(p[0]):
            return n
        while not br.bit(p[1]):
            n += 1
            if n == 16:
                return 16
            p = prob[_VP8_BANDS[n]][0]
        after = prob[_VP8_BANDS[n + 1]]
        if not br.bit(p[2]):
            p = after[1]
        else:
            if not br.bit(p[3]):
                if br.bit(p[4]):
                    br.bit(p[5])
            elif not br.bit(p[6]):
                if not br.bit(p[7]):
                    br.bit(159)
                else:
                    br.bit(165)
                    br.bit(145)
            else:
                b1 = br.bit(p[8])
                b0 = br.bit(p[9 + b1])
                for t in _VP8_CAT_PROBS[2 * b1 + b0]:
                    br.bit(t)
            p = after[2]
        br.bit(128)     # the sign
        n += 1
    return 16


def _vp8_residuals(br, proba, i4, top, left):
    """libwebp's ParseResiduals for one macroblock: its non-zero contexts updated."""
    if not i4:
        nz = _vp8_coeffs(br, proba[1], top[1] + left[1], 0)
        top[1] = left[1] = int(nz > 0)
        first, ac = 1, proba[0]
    else:
        first, ac = 0, proba[3]
    tnz, lnz = top[0] & 0x0F, left[0] & 0x0F
    for _ in range(4):
        l = lnz & 1
        for _ in range(4):
            nz = _vp8_coeffs(br, ac, l + (tnz & 1), first)
            l = int(nz > first)
            tnz = (tnz >> 1) | (l << 7)
        tnz >>= 4
        lnz = (lnz >> 1) | (l << 7)
    out_t, out_l = tnz, lnz >> 4
    for ch in (0, 2):
        tnz, lnz = top[0] >> (4 + ch), left[0] >> (4 + ch)
        for _ in range(2):
            l = lnz & 1
            for _ in range(2):
                nz = _vp8_coeffs(br, proba[2], l + (tnz & 1), 0)
                l = int(nz > 0)
                tnz = (tnz >> 1) | (l << 3)
            tnz >>= 2
            lnz = (lnz >> 1) | (l << 5)
        out_t |= (tnz << 4) << ch
        out_l |= (lnz & 0xF0) << ch
    top[0], left[0] = out_t & 0xFF, out_l & 0xFF


def vp8_rewrite(payload, tables, simple=None, level=None, sharp=None, deltas=None, parts=None, seg_relative=False):
    """A `VP8 ` payload (a key frame libwebp wrote: one token partition, no
    loop-filter deltas) with its frame header changed (RFC 6386 9.3-9.6):
    the filter type (`simple` 1 or 0), level (0-63), sharpness (0-7),
    loop-filter deltas (`deltas`: 4 reference then 4 mode deltas, None for
    one left out), the segments' values taken as deltas from the frame's
    (`seg_relative`; libwebp writes them absolute), and the tokens dealt into
    `parts` partitions (macroblock row y into partition y % parts, 9.5).
    Every mode and token stays as it was, coded with the same probabilities."""
    bpred, update, default = tables
    d = payload
    first = (d[0] | d[1] << 8 | d[2] << 16) >> 5
    w, h = (d[6] | d[7] << 8) & 0x3FFF, (d[8] | d[9] << 8) & 0x3FFF
    br, at = Vp8BoolReader(d[10:10 + first]), {}
    br.literal(2)                       # colour space, clamping
    upd_map, seg_p = 0, [255, 255, 255]
    if br.literal(1):                   # segmentation
        upd_map = br.literal(1)
        if br.literal(1):
            at["seg_mode"] = len(br.log)
            br.literal(1)
            for bits in (7, 7, 7, 7, 6, 6, 6, 6):
                if br.literal(1):
                    br.literal(bits)
                    br.literal(1)
        if upd_map:
            for k in range(3):
                if br.literal(1):
                    seg_p[k] = br.literal(8)
    at["simple"] = len(br.log)
    br.literal(1)
    at["level"] = len(br.log)
    br.literal(6)
    at["sharp"] = len(br.log)
    br.literal(3)
    at["adj"] = len(br.log)
    assert not br.literal(1), "the frame already has loop-filter deltas"
    at["after_adj"] = at["parts"] = len(br.log)
    assert br.literal(2) == 0, "the frame already has more than one token partition"
    br.literal(7)
    for _ in range(5):
        if br.literal(1):
            br.literal(4)
            br.literal(1)
    br.literal(1)                       # refresh_entropy_probs
    proba = [[[[0] * 11 for _ in range(3)] for _ in range(8)] for _ in range(4)]
    for t in range(4):
        for b in range(8):
            for c in range(3):
                for p in range(11):
                    proba[t][b][c][p] = br.literal(8) if br.bit(update[t][b][c][p]) else default[t][b][c][p]
    use_skip = br.literal(1)
    skip_p = br.literal(8) if use_skip else 0
    mb_w, mb_h = (w + 15) // 16, (h + 15) // 16
    top_modes, mbs = [0] * (4 * mb_w), []
    for _ in range(mb_h):
        left, row = [0] * 4, []
        for x in range(mb_w):
            if upd_map:
                if not br.bit(seg_p[0]):
                    br.bit(seg_p[1])
                else:
                    br.bit(seg_p[2])
            skip = br.bit(skip_p) if use_skip else 0
            i4 = not br.bit(145)
            t = top_modes[4 * x:4 * x + 4]
            if not i4:
                ym = (1 if br.bit(128) else 3) if br.bit(156) else (2 if br.bit(163) else 0)
                t, left = [ym] * 4, [ym] * 4
            else:
                for yy in range(4):
                    ym = left[yy]
                    for xx in range(4):
                        p = bpred[t[xx]][ym]
                        if not br.bit(p[0]):
                            ym = 0
                        elif not br.bit(p[1]):
                            ym = 1
                        elif not br.bit(p[2]):
                            ym = 2
                        elif not br.bit(p[3]):
                            ym = 3 if not br.bit(p[4]) else (5 if not br.bit(p[5]) else 6)
                        elif not br.bit(p[6]):
                            ym = 4
                        elif not br.bit(p[7]):
                            ym = 7
                        elif not br.bit(p[8]):
                            ym = 8
                        else:
                            ym = 9
                        t[xx] = ym
                    left[yy] = ym
            top_modes[4 * x:4 * x + 4] = t
            if br.bit(142) and br.bit(114):
                br.bit(183)
            row.append((skip, i4))
        mbs.append(row)
    assert br.pos <= first + 2, ("the first partition was not read as written", br.pos, first)

    def literal(v, n):
        return [(128, (v >> (n - 1 - k)) & 1) for k in range(n)]

    log = list(br.log)
    # (Fixed widths first, then the deltas, which move everything after them.)
    if parts is not None:
        log[at["parts"]:at["parts"] + 2] = literal({1: 0, 2: 1, 4: 2, 8: 3}[parts], 2)
    if sharp is not None:
        log[at["sharp"]:at["sharp"] + 3] = literal(sharp, 3)
    if level is not None:
        log[at["level"]:at["level"] + 6] = literal(level, 6)
    if simple is not None:
        log[at["simple"]] = (128, simple)
    if seg_relative:
        assert "seg_mode" in at, "the frame has no segment values"
        log[at["seg_mode"]] = (128, 0)
    if deltas is not None:
        ins = [(128, 1), (128, 1)]      # loop_filter_adj_enable, mode_ref_lf_delta_update
        for v in deltas:
            ins += [(128, 0)] if v is None else [(128, 1)] + literal(abs(v), 6) + [(128, int(v < 0))]
        log = log[:at["adj"]] + ins + log[at["after_adj"]:]
    part0 = vp8_bool_encode(log)
    tokens = d[10 + first:]
    if parts is not None:
        tok, rows = Vp8BoolReader(tokens), []
        top = [[0, 0] for _ in range(mb_w)]
        for row in mbs:
            left, start = [0, 0], len(tok.log)
            for x, (skip, i4) in enumerate(row):
                if skip:
                    top[x][0] = left[0] = 0
                    if not i4:
                        top[x][1] = left[1] = 0
                else:
                    _vp8_residuals(tok, proba, i4, top[x], left)
            rows.append(tok.log[start:])
        assert tok.pos <= len(tokens) + 2, ("the tokens were not read as written", tok.pos, len(tokens))
        dealt = [vp8_bool_encode([bit for y in range(k, mb_h, parts) for bit in rows[y]]) for k in range(parts)]
        tokens = b"".join(struct.pack("<I", len(p))[:3] for p in dealt[:-1]) + b"".join(dealt)
    tag = (d[0] | d[1] << 8 | d[2] << 16) & 0x1F | (len(part0) << 5)
    return bytes([tag & 0xFF, (tag >> 8) & 0xFF, tag >> 16]) + d[3:10] + part0 + tokens


def webp_chunks(blob):
    """[(fourcc, payload)] of a WebP file's top-level chunks."""
    out, i = [], 12
    while i + 8 <= len(blob):
        (n,) = struct.unpack("<I", blob[i + 4:i + 8])
        out.append((blob[i:i + 4], blob[i + 8:i + 8 + n]))
        i += 8 + n + (n & 1)
    return out


def webp_file(chunks):
    """A RIFF/WEBP file of [(fourcc, payload)]."""
    body = b"".join(tag + struct.pack("<I", len(data)) + data + b"\0" * (len(data) & 1) for tag, data in chunks)
    return b"RIFF" + struct.pack("<I", 4 + len(body)) + b"WEBP" + body


# Windows' own JPEG XR encoder (WIC, through WPF's WmpBitmapEncoder), lossless, or
# where the name says "_brightness_" lossy and without the colour, which the file's
# directory doesn't say: one file per (name, WPF PixelFormats name, width, height,
# stride, bytes).
WPF_JXR = r"""
param([string]$Dir)
Add-Type -AssemblyName PresentationCore
Add-Type -AssemblyName WindowsBase
foreach ($line in Get-Content (Join-Path $Dir 'list.txt')) {
  $name, $fmt, $w, $h, $stride = $line.Split(',')
  $bytes = [System.IO.File]::ReadAllBytes((Join-Path $Dir ($name + '.bin')))
  $pf = [System.Windows.Media.PixelFormats]::$fmt
  $bmp = [System.Windows.Media.Imaging.BitmapSource]::Create([int]$w, [int]$h, 96, 96, $pf, $null, $bytes, [int]$stride)
  $enc = New-Object System.Windows.Media.Imaging.WmpBitmapEncoder
  if ($name -like '*_brightness_*') {
    $enc.UseCodecOptions = $true
    $enc.QualityLevel = 40
    $enc.SubsamplingLevel = 0
  } else {
    $enc.Lossless = $true
  }
  $enc.Frames.Add([System.Windows.Media.Imaging.BitmapFrame]::Create($bmp))
  $fs = [System.IO.File]::Create((Join-Path $Dir ($name + '.jxr')))
  $enc.Save($fs)
  $fs.Close()
}
"""


def wpf_jpeg_xr(pictures):
    """{name: JPEG XR bytes} for [(name, WPF format, width, height, stride, bytes)], written by
    Windows' encoder (no window: WPF's imaging classes only)."""
    import tempfile
    with tempfile.TemporaryDirectory(prefix="dfv-wpf-") as tmp:
        with open(os.path.join(tmp, "list.txt"), "w", encoding="ascii", newline="\r\n") as fh:
            for name, fmt, w, h, stride, data in pictures:
                fh.write(f"{name},{fmt},{w},{h},{stride}\n")
                with open(os.path.join(tmp, name + ".bin"), "wb") as b:
                    b.write(data)
        script = os.path.join(tmp, "wpf.ps1")
        with open(script, "w", encoding="utf-8") as fh:
            fh.write(WPF_JXR)
        out = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                              "-File", script, "-Dir", tmp], capture_output=True, text=True, timeout=300,
                             creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if out.returncode != 0:
            raise SystemExit(f"make.py: Windows' JPEG XR encoder failed: {out.stderr.strip()}")
        found = {}
        for name, *_ in pictures:
            with open(os.path.join(tmp, name + ".jxr"), "rb") as fh:
                found[name] = fh.read()
        return found


def wpf_pattern(np, fmt, w, h):
    """The rows of a WPF picture of the packed formats whose every sample
    says where it is (tests/rare.rs works them out the same way), 4-byte rows."""
    y, x = np.mgrid[:h, :w].astype(np.uint32)
    if fmt == "Bgr555":
        words = ((x % 32) | (((x + y) % 32) << 5) | ((y % 32) << 10)).astype("<u2")
    elif fmt == "Bgr565":
        words = ((x % 32) | (((2 * x + y) % 64) << 5) | ((y % 32) << 11)).astype("<u2")
    else:   # Bgr101010
        words = ((x * 27 % 1024) | (((x + y) * 13 % 1024) << 10) | ((y * 40 % 1024) << 20)).astype("<u4")
    row = words.dtype.itemsize * w
    stride = row + (-row) % 4
    out = np.zeros((h, stride), np.uint8)
    out[:, :row] = words.view(np.uint8).reshape(h, row)
    return stride, out.tobytes()


# --------------------------------------------------------------------------------------
# The fixtures
# --------------------------------------------------------------------------------------

def make_all(out, np, Image, tifffile, imagecodecs, jpeg_parallel, formats, adobe):
    """Write every fixture into `out`. Returns [(name, note)] in the order written."""
    made = []

    def put(name, blob, note):
        with open(os.path.join(out, name), "wb") as fh:
            fh.write(bytes(blob))
        made.append((name, note))

    def pillow(picture, fmt="JPEG", **kw):
        blob = io.BytesIO()
        Image.fromarray(picture).save(blob, fmt, **kw)
        return blob.getvalue()

    def exif(**tags):
        e = Image.Exif()
        for tag, value in tags.items():
            e[int(tag[1:], 16)] = value
        return e.tobytes()

    # -- JPEG -------------------------------------------------------------------------
    pic = photo(np, 301, 419, seed=11)          # not a whole number of MCUs either way
    grey = (pic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8)
    for label, sub in (("444", 0), ("422", 1), ("420", 2)):
        put(f"jpeg_{label}.jpg", pillow(pic, quality=90, subsampling=sub), f"baseline {label}, no DRI (Pillow)")
    put("jpeg_grey.jpg", pillow(grey, quality=90), "baseline grey, no DRI (Pillow)")
    put("jpeg_progressive.jpg", pillow(pic, quality=90, progressive=True), "progressive 4:2:0 (Pillow)")
    # Even sizes that are not a whole number of 16-pixel MCUs: the chroma
    # planes end part-way into their padding, where libjpeg repeats the last
    # real sample when upsampling (zune's own decode read the padding).
    # Busy colour, so that the padding's samples are far from the edge's.
    yy, xx = np.mgrid[:130, :200]
    even = np.dstack([128 + 100 * np.sin(xx / 7.0) + 20 * np.cos(yy / 5.0),
                      128 + 100 * np.cos(yy / 9.0 + xx / 13.0), (xx * 3 + yy * 5) % 256])
    even = np.clip(even + np.random.default_rng(12).integers(-20, 21, even.shape), 0, 255).astype(np.uint8)
    for label, sub in (("422", 1), ("420", 2)):
        put(f"jpeg_progressive_{label}_even.jpg", pillow(even, quality=90, progressive=True, subsampling=sub),
            f"progressive {label}, 200 x 130 (Pillow)")
    # Random noise, progressive with subsampled colour: the worst case for
    # chroma upsampling everywhere in the frame, not just at its edges
    # (zune's own progressive upsampling put these up to 46 levels off).
    # Pillow needs a larger buffer (ImageFile.MAXBLOCK, for these saves
    # only) to write noise progressively.
    from PIL import ImageFile
    noise = np.random.default_rng(13).integers(0, 256, (203, 301, 3), dtype=np.uint8)
    maxblock, ImageFile.MAXBLOCK = ImageFile.MAXBLOCK, 1 << 24
    try:
        for label, sub in (("420", 2), ("422", 1)):
            put(f"jpeg_progressive_noise_{label}.jpg", pillow(noise, quality=90, progressive=True, subsampling=sub),
                f"progressive {label}, random noise, 301 x 203 (Pillow)")
        blob = pillow(noise, quality=90, progressive=True, subsampling=2)
    finally:
        ImageFile.MAXBLOCK = maxblock
    put("jpeg_progressive_noise_420_no_eoi.jpg", blob[:-2],
        "progressive 4:2:0, random noise, the end marker taken off")
    # The same noise, 300 wide (even, not a whole number of MCUs), baseline
    # 4:2:0 (no DRI), damaged in the middle: 200 bytes zeroed, or 40 bytes
    # of 0x55. libjpeg reads on without a warning. The two stages refuse the
    # scan, so zune draws it alone (before 0f10a77 its last column was up to
    # 34 levels off in every row, far above the damage).
    blob = pillow(np.ascontiguousarray(noise[:, :300]), quality=90, subsampling=2)
    mid = len(blob) // 2
    put("jpeg_noise_420.jpg", blob, "baseline 4:2:0, random noise, 300 x 203, no DRI")
    put("jpeg_noise_420_zeroed.jpg", blob[:mid] + bytes(200) + blob[mid + 200:],
        "jpeg_noise_420, 200 bytes zeroed at the middle of the file")
    put("jpeg_noise_420_garbage.jpg", blob[:mid] + b"\x55" * 40 + blob[mid + 40:],
        "jpeg_noise_420, 40 bytes of 0x55 at the middle of the file")
    blob = pillow(even, quality=90, subsampling=2)
    put("jpeg_420_even_cut60.jpg", blob[:int(len(blob) * 0.6)], "baseline 4:2:0, 200 x 130, cut at 60%")
    put("jpeg_dpi240.jpg", pillow(pic, quality=90, dpi=(240, 240)), "JFIF unit 1, 240 dpi, no DRI")
    put("jpeg_adobe_icc.jpg", pillow(pic, quality=90, icc_profile=adobe), "Adobe RGB profile, no DRI")
    for turn in (2, 3, 4, 5, 6, 7, 8):
        put(f"jpeg_turn{turn}.jpg", pillow(pic, quality=92, exif=exif(x0112=turn)),
            f"EXIF orientation {turn}, no DRI")
    # Headers with something between their segments, which libjpeg steps over (P5-9).
    for src in ("turn8", "dpi240"):
        with open(os.path.join(out, f"jpeg_{src}.jpg"), "rb") as fh:
            blob = fh.read()
        first = 4 + struct.unpack(">H", blob[4:6])[0]
        for key, at, more, what in (
                ("zero", first, b"\0", "one 0 after the first segment"),
                ("junk", first, bytes(range(1, 25)), "24 bytes of junk after the first segment"),
                ("dht", blob.rindex(b"\xff\xc4", 0, blob.index(b"\xff\xda")), b"\0\0", "two 0 before the last DHT"),
                ("sos", blob.index(b"\xff\xda"), b"\0\0", "two 0 before the scan's header"),
                ("empty", first, b"\xff\xe5\0\0", "an APP5 segment of length 0")):
            put(f"jpeg_between_{key}_{src}.jpg", blob[:at] + more + blob[at:], f"jpeg_{src} with {what}")
    for turn in (1, 3, 6, 8):
        blob = pillow(pic, quality=92, exif=exif(x0112=turn)) if turn != 1 else pillow(pic, quality=92)
        put(f"jpeg_turn{turn}_cut60.jpg", blob[:int(len(blob) * 0.6)],
            f"EXIF orientation {turn}, cut at 60% (tests/test_warnings.py:71-81)")
    put("jpeg_cmyk.jpg", _cmyk(Image, pic), "CMYK (Pillow, Adobe APP14)")
    try:
        pillow(np.zeros((8, 8), np.uint16))
        raise AssertionError("Pillow wrote a 16-bit JPEG: use it for the 12-bit fixture")
    except OSError:
        pass        # Pillow can't: imagecodecs' libjpeg-turbo can
    twelve = imagecodecs.jpeg8_encode((pic.astype(np.uint16) * 16 + 7), level=90, bitspersample=12)
    put("jpeg_12bit.jpg", twelve, "12-bit baseline (imagecodecs; Pillow can't write one)")
    rng = np.random.default_rng(5)
    put("garbage.jpg", b"\xff\xd8\xff" + rng.integers(0, 256, 4000, np.uint8).tobytes(),
        "JPEG signature then 4000 random bytes")

    # With restart markers (tests/test_png_jpeg_wiring.py:223-285).
    jh, jw = 550, 1450                         # 91 MCUs a row, as the wiring test's 1450
    jpic = photo(np, jh, jw, seed=8)

    def jpeg_bytes(arr, orientation=1, **kw):
        if orientation != 1:
            kw["exif"] = exif(x0112=orientation)
        return pillow(arr, quality=90, **kw)

    for turn in range(1, 9):
        put(f"dri_turn{turn}.jpg",
            jpeg_bytes(jpic, turn, dpi=(240, 240), icc_profile=adobe if turn % 2 else None,
                       subsampling=0, restart_marker_rows=3),
            f"DRI every 3 MCU rows, 4:4:4, EXIF orientation {turn}, 240 dpi"
            + (", Adobe RGB" if turn % 2 else ""))
    put("dri_420_r5.jpg", jpeg_bytes(jpic, subsampling=2, restart_marker_rows=5), "DRI every 5 MCU rows, 4:2:0")
    put("dri_420_r33.jpg", jpeg_bytes(jpic, subsampling=2, restart_marker_rows=33),
        "DRI every 33 MCU rows, 4:2:0: seg_h 528, band_h over 4096 (by_rows)")
    put("dri_midrow_b7.jpg", jpeg_bytes(jpic, restart_marker_blocks=7), "DRI every 7 MCUs (mid-row), 4:2:0")
    put("dri_grey_r4.jpg", pillow((jpic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8), quality=90,
                                  restart_marker_rows=4), "grey, DRI every 4 MCU rows")
    good = jpeg_bytes(jpic, subsampling=2, restart_marker_rows=5)
    rst = restart_markers(good)
    hit = bytearray(good)
    middle = (rst[3] + rst[4]) // 2
    del hit[middle:middle + 40]
    put("dri_hit40.jpg", hit, "dri_420_r5 with 40 bytes deleted between restart markers 4 and 5")
    lost = bytearray(good)
    lost[rst[4] + 1] = 0x00
    put("dri_lost_rst.jpg", lost, "dri_420_r5 with its 5th of 6 restart markers turned into FF 00")
    put("dri_cut60.jpg", good[:int(len(good) * 0.6)], "dri_420_r5 cut at 60%")

    # DFV's own writer (jpeg_parallel.encode): restart markers every MCU row, ppi in Exif.
    path = os.path.join(out, "dfv_444.jpg")
    jpeg_parallel.encode(jpic, path, quality=90, subsampling="444", icc=adobe, ppi=300, threads=4)
    made.append(("dfv_444.jpg", "DFV's JPEG writer: 4:4:4, Adobe RGB, 300 ppi in Exif"))
    path = os.path.join(out, "dfv_420.jpg")
    jpeg_parallel.encode(jpic, path, quality=90, subsampling="420", threads=4)
    made.append(("dfv_420.jpg", "DFV's JPEG writer: 4:2:0, no profile, no ppi"))
    dh, dw = 1200, 1500
    path = os.path.join(out, "dfv_big.jpg")
    jpeg_parallel.encode(photo(np, dh, dw, seed=4), path, quality=95, subsampling="444", threads=4)
    made.append(("dfv_big.jpg", "DFV's JPEG writer, 1500 x 1200 at quality 95 (source of dfv_random4000)"))
    with open(path, "rb") as fh:
        data = fh.read()
    middle = len(data) // 2
    put("dfv_random4000.jpg", data[:middle] + np.random.default_rng(1).integers(0, 256, 4000, np.uint8).tobytes()
        + data[middle + 4000:], "dfv_big with 4000 random bytes in the middle (tests/test_engine_repairs.py:124-143)")

    # Header facts (PHASE1_DESIGN.md §5.1), all with restart markers so read_plan gives its facts.
    base = jpeg_bytes(jpic, subsampling=2, restart_marker_rows=5)
    put("hdr_icc_out_of_order.jpg", jpeg_splice(base, icc_segments(adobe, [2, 1, 3], 3)),
        "ICC profile in 3 APP2 chunks written 2, 1, 3")
    put("hdr_icc_gap.jpg", jpeg_splice(base, icc_segments(adobe, [1, 3], 3)),
        "ICC profile chunks 1 and 3 of 3 (2 missing)")
    put("hdr_icc_bad_count.jpg",
        jpeg_splice(base, [jpeg_segment(0xE2, b"ICC_PROFILE\0" + bytes([n, 3]) + part)
                           for n, part in ((1, adobe[:len(adobe) // 2]), (2, adobe[len(adobe) // 2:]))]),
        "ICC profile in chunks 1 and 2 whose count byte says 3")
    from PIL.TiffImagePlugin import IFDRational
    first = exif(x0112=6)
    second_e = Image.Exif()
    second_e[0x0112] = 3
    second_e[0x011A] = IFDRational(300, 1)
    second_e[0x011B] = IFDRational(300, 1)
    second_e[0x0128] = 2
    put("hdr_exif_twice.jpg", jpeg_splice(base, [jpeg_segment(0xE1, first), jpeg_segment(0xE1, second_e.tobytes())]),
        "two APP1 Exif segments: orientation 6, then orientation 3 with 300 ppi")
    third = Image.Exif()
    third[0x011A] = IFDRational(118, 1)
    third[0x0128] = 3
    put("hdr_exif_cm.jpg", jpeg_splice(base, [jpeg_segment(0xE1, third.tobytes())]),
        "Exif XResolution 118 per cm (ResolutionUnit 3)")
    jfif = bytearray(base)
    assert jfif[2:4] == b"\xff\xe0" and jfif[6:11] == b"JFIF\0"
    jfif[13] = 0                                    # units: none
    jfif[14:18] = struct.pack(">HH", 72, 72)
    put("hdr_jfif_unit0_72.jpg", jfif, "JFIF unit 0 with density 72 x 72")
    jfif_cm = bytearray(base)
    jfif_cm[13] = 2
    jfif_cm[14:18] = struct.pack(">HH", 118, 118)
    put("hdr_jfif_unit2_118.jpg", jfif_cm, "JFIF unit 2 (per cm) with density 118")
    rgb = pillow(jpic, quality=90, keep_rgb=True, restart_marker_rows=4)
    i = rgb.index(b"\xff\xee")
    assert rgb[i + 4:i + 9] == b"Adobe" and rgb[i + 15] == 0, "Pillow's keep_rgb file has no Adobe transform 0"
    put("hdr_adobe_transform0.jpg", rgb, "3 components stored as RGB: Adobe APP14 transform 0 (Pillow keep_rgb)")
    put("hdr_adobe_transform0_nodri.jpg", pillow(pic, quality=90, keep_rgb=True),
        "Adobe APP14 transform 0, no DRI")

    # -- PNG --------------------------------------------------------------------------
    ph, pw = 157, 203
    ppic = photo(np, ph, pw, seed=21)
    rng = np.random.default_rng(22)
    rgb8 = png_file(np, ppic, 8, 2)
    put("png_rgb8.png", rgb8, "8-bit RGB, no chunks")
    put("png_rgb8_ppi_icc.png", png_file(np, ppic, 8, 2, [png_iccp(adobe), png_phys(300)]),
        "8-bit RGB, Adobe RGB iCCP, pHYs 300 ppi")
    # iCCP chunks libvips' libpng skips ("bad keyword", "out of place", a
    # profile it drops), going on to the next; the first it takes wins.
    from _util import rgb_profile
    p3 = rgb_profile("Display P3 (gamma 2.2)", "p3", 2.2)
    for name, chunks, note in (
            ("png_iccp_name0.png", [png_iccp(adobe, b"")], "Adobe RGB iCCP with an empty keyword"),
            ("png_iccp_name79.png", [png_iccp(adobe, b"k" * 79)], "Adobe RGB iCCP with a 79-byte keyword"),
            ("png_iccp_name80.png", [png_iccp(adobe, b"k" * 80)], "Adobe RGB iCCP with an 80-byte keyword"),
            ("png_iccp_after_plte.png", [png_chunk(b"PLTE", bytes(range(48))), png_iccp(adobe)],
             "8-bit RGB: a PLTE, then an Adobe RGB iCCP"),
            ("png_iccp_after_odd_plte.png", [png_chunk(b"PLTE", bytes(31)), png_iccp(adobe)],
             "8-bit RGB: a PLTE of 31 bytes, then an Adobe RGB iCCP"),
            ("png_iccp_name0_then_p3.png", [png_iccp(adobe, b""), png_iccp(p3)],
             "iCCP Adobe RGB with an empty keyword, then iCCP Display P3"),
            ("png_iccp_junk_then_p3.png", [png_iccp(bytes(200)), png_iccp(p3)],
             "iCCP of 200 zero bytes, then iCCP Display P3"),
            ("png_iccp_adobe_then_p3.png", [png_iccp(adobe), png_iccp(p3)], "iCCP Adobe RGB, then iCCP Display P3"),
    ):
        put(name, png_file(np, ppic, 8, 2, chunks), note)
    wide = ppic.astype(np.uint16) * 257 + rng.integers(0, 256, ppic.shape).astype(np.uint16)
    put("png_rgb16.png", png_file(np, wide, 16, 2), "16-bit RGB (low bytes noise)")
    put("png_grey8.png", png_file(np, ppic[:, :, 0], 8, 0), "8-bit grey")
    put("png_grey16.png", png_file(np, wide[:, :, 1], 16, 0), "16-bit grey")
    for depth in (1, 2, 4):
        put(f"png_grey{depth}.png", png_file(np, (ppic[:, :, 1] >> (8 - depth)), depth, 0), f"{depth}-bit grey")
    index = (ppic[:, :, 0] // 16).astype(np.uint8)
    palette = bytes(v for k in range(16) for v in (k * 17, 255 - k * 17, (k * 53) % 256))
    alpha = bytes(255 if k % 4 else k * 16 for k in range(16))
    put("png_palette_trns.png", png_file(np, index, 8, 3, [png_chunk(b"PLTE", palette), png_chunk(b"tRNS", alpha)]),
        "8-bit palette of 16 with tRNS")
    put("png_palette4.png", png_file(np, index, 4, 3, [png_chunk(b"PLTE", palette)]), "4-bit palette")
    rgba = np.dstack([ppic, rng.integers(0, 256, (ph, pw), np.uint8)])
    put("png_rgba8.png", png_file(np, rgba, 8, 6), "8-bit RGBA, random alpha")
    put("png_rgba16.png", png_file(np, np.dstack([wide, (rgba[:, :, 3].astype(np.uint16) * 257)]), 16, 6),
        "16-bit RGBA")
    put("png_greya8.png", png_file(np, rgba[:, :, 2:4], 8, 4), "8-bit grey + alpha")
    put("png_adam7.png", png_file(np, ppic, 8, 2, interlace=True), "8-bit RGB, Adam7 interlaced")
    put("png_adam7_grey2.png", png_file(np, ppic[:, :, 2] >> 6, 2, 0, interlace=True), "2-bit grey, Adam7")
    put("png_exif_turn6.png", png_file(np, ppic, 8, 2, [png_chunk(b"eXIf", exif(x0112=6)[6:])]),
        "8-bit RGB with an eXIf chunk: orientation 6")
    path = os.path.join(out, "png_dfv_slabs.png")
    spic = photo(np, 700, 333, seed=23)
    formats.write_png(path, spic, icc=adobe, ppi=150, threads=4)
    made.append(("png_dfv_slabs.png", "DFV's PNG writer (dfv_core.dll): slabs, dfSL, Adobe RGB, 150 ppi"))
    with open(path, "rb") as fh:
        slabs = fh.read()
    assert slabs.endswith(png_chunk(b"IEND", b""))
    put("png_dfv_slabs_no_iend.png", slabs[:-12], "png_dfv_slabs without its IEND chunk")
    frames = [Image.fromarray(ppic), Image.fromarray(255 - ppic)]
    blob = io.BytesIO()
    frames[0].save(blob, "PNG", save_all=True, append_images=frames[1:], duration=100, loop=0)
    put("png_apng.png", blob.getvalue(), "APNG of two frames, named .png")
    put("png_cut60.png", rgb8[:int(len(rgb8) * 0.6)], "png_rgb8 cut at 60%")
    at = rgb8.index(b"IDAT")
    (size,) = struct.unpack(">I", rgb8[at - 4:at])
    bad = bytearray(rgb8)
    bad[at + 4 + size] ^= 0xFF
    put("png_bad_crc.png", bad, "png_rgb8 with the IDAT chunk's CRC damaged")
    huge = (b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", struct.pack(">IIBBBBB", 20000, 20000, 8, 2, 0, 0, 0))
            + png_chunk(b"IDAT", zlib.compress(bytes(600), 9)) + png_chunk(b"IEND", b""))
    put("png_huge_claim.png", huge, "IHDR says 20,000 x 20,000 in a file well under 1 KB")

    # -- TIFF -------------------------------------------------------------------------
    th, tw = 200, 300
    tpic = photo(np, th, tw, seed=31)

    def tiff(arr, **kw):
        blob = io.BytesIO()
        kw.setdefault("photometric", "rgb" if arr.ndim == 3 else "minisblack")
        kw.setdefault("metadata", None)
        kw.setdefault("software", False)
        tifffile.imwrite(blob, arr, **kw)
        return blob.getvalue()

    names = {None: "none", "lzw": "lzw", "zlib": "deflate", "packbits": "packbits"}
    for layout, where in (("strip", dict(rowsperstrip=32)), ("tile", dict(tile=(64, 64)))):
        for comp, word in names.items():
            for predictor in (1, 2):
                if predictor == 2 and comp is None:
                    continue
                name = f"tif_{layout}_{word}_p{predictor}.tif"
                try:
                    blob = tiff(tpic, compression=comp, predictor=predictor == 2 or None, **where)
                except Exception as exc:        # (tifffile may refuse a predictor with PackBits)
                    made.append((name, f"skipped: tifffile refused it ({type(exc).__name__}: {exc})"))
                    continue
                put(name, blob, f"{layout}s of 32/64 rows, {word}, predictor {predictor}")
    put("tif_deflate32946_p2.tif", tiff(tpic, compression=32946, predictor=True, rowsperstrip=32),
        "strips, old deflate code 32946, predictor 2")
    put("tif_bigtiff_deflate_p2.tif", tiff(photo(np, 300, 400, seed=32), bigtiff=True, compression="zlib",
                                           predictor=True, rowsperstrip=128),
        "BigTIFF, Adobe deflate, predictor 2, 128-row strips (as galactic-center)")
    put("tif_strips2_lzw_p2.tif", tiff(photo(np, 260, 300, seed=33), compression="lzw", predictor=True,
                                       rowsperstrip=2), "LZW, predictor 2, strips of 2 rows (as fornax-a)")
    put("tif_one_strip_none.tif", tiff(tpic, rowsperstrip=th), "uncompressed, one strip (as abell-3128)")
    put("tif_grey.tif", tiff(tpic[:, :, 0], compression="lzw", predictor=True, rowsperstrip=32),
        "8-bit grey, LZW, predictor 2")
    rgba_t = np.dstack([tpic, np.random.default_rng(34).integers(0, 256, (th, tw), np.uint8)])
    put("tif_rgba.tif", tiff(rgba_t, extrasamples=[2], compression="zlib", rowsperstrip=32),
        "RGBA (unassociated alpha), deflate")
    put("tif_rgba_premult.tif", tiff(rgba_t, extrasamples=[1], compression="zlib", rowsperstrip=32),
        "RGBA (associated alpha), deflate")
    put("tif_rgb_extra0.tif", tiff(rgba_t, extrasamples=[0], rowsperstrip=32),
        "RGB + an extra sample that is not alpha (ExtraSamples 0), uncompressed")
    put("tif_rgb16.tif", tiff((tpic.astype(np.uint16) * 257), compression="zlib", rowsperstrip=32),
        "16-bit RGB, deflate")
    put("tif_ppi300_icc.tif", tiff(tpic, compression="lzw", rowsperstrip=32, resolution=(300, 300),
                                   resolutionunit="INCH", iccprofile=adobe),
        "LZW strips, 300 ppi, Adobe RGB profile")
    put("tif_ppi_cm.tif", tiff(tpic, rowsperstrip=32, resolution=(118, 118), resolutionunit="CENTIMETER"),
        "uncompressed strips, 118 px/cm")
    whole = tiff(tpic, compression="lzw", predictor=True, rowsperstrip=32)
    put("tif_cut60.tif", whole[:int(len(whole) * 0.6)], "tif_strip_lzw_p2 cut at 60%")
    with tifffile.TiffFile(io.BytesIO(whole)) as tif:
        tag = tif.pages[0].tags["StripByteCounts"]
        counts, where_at, code = list(tag.value), tag.valueoffset, tag.dtype
    fmt = "<" + {3: "H", 4: "I", 16: "Q"}[int(code)]
    short = bytearray(whole)
    struct.pack_into(fmt, short, where_at + 2 * struct.calcsize(fmt), counts[2] // 2)
    put("tif_strip_short.tif", short, "tif_strip_lzw_p2 with strip 3's byte count halved (data still in the file)")
    old = tiff_by_hand(tw, th, 3, [lzw_old_style(tpic[y:y + 32].tobytes()) for y in range(0, th, 32)], 32, 5, 2)
    put("tif_old_lzw.tif", old, "old-style (LSB-first) LZW strips of 32 rows, hand-built")
    blob = io.BytesIO()
    with tifffile.TiffWriter(blob) as tw2:
        tw2.write(tpic, photometric="rgb", rowsperstrip=32, metadata=None, software=False)
        tw2.write(255 - tpic, photometric="rgb", rowsperstrip=32, metadata=None, software=False)
    put("tif_two_pages.tif", blob.getvalue(), "two pages, uncompressed")
    single = bytearray(tiff(tpic, rowsperstrip=32))
    (ifd,) = struct.unpack("<I", single[4:8])
    (n,) = struct.unpack("<H", single[ifd:ifd + 2])
    struct.pack_into("<I", single, ifd + 2 + 12 * n, len(single) + 1000)
    put("tif_next_ifd_past_end.tif", single, "one page whose next-IFD offset points past the end")
    put("tif_turn6.tif", tiff(tpic, compression="lzw", rowsperstrip=32, extratags=[(274, 3, 1, 6, True)]),
        "LZW strips, Orientation 6")
    rpic = photo(np, 48, 64, seed=35)
    camera = [(271, 2, b"NIKON CORPORATION"), (272, 2, b"NIKON D-TEST")]
    put("raw_like.nef", tiff_by_hand(64, 48, 3, [rpic.tobytes()], 48, 1, 2, camera + [(254, 4, [1])]),
        "TIFF magic, a small uncompressed RGB first IFD marked as a reduced-size preview "
        "(NewSubfileType 1, as a camera's), named .nef")
    put("plain_tiff_named.nef", tiff_by_hand(64, 48, 3, [rpic.tobytes()], 48, 1, 2, camera),
        "an ordinary one-page RGB TIFF named .nef (formats.identify calls it tiff)")
    make_tiff_t15(put, tiff, np, tifffile, imagecodecs)
    make_tiff_jpeg(put, tiff, np, tifffile, imagecodecs)
    make_fits_t17(put, out, np)
    make_small_t17(put, np, Image, imagecodecs)
    make_small_p56(put, np, Image, imagecodecs)
    make_webp_p5(put, np, Image)
    moving.make(put, np, Image, adobe)
    films.make(put, np, Image, adobe, b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0")
    make_avif_p53(put, np, Image, imagecodecs, adobe)
    make_wic_t17(put, out, np, Image, tifffile, imagecodecs)
    make_colour_t17(put, out, np, Image, formats, jpeg_parallel)
    make_rare_p58(put, np, Image, imagecodecs)
    make_rare_jpeg_p57(put, np, imagecodecs, exif)
    make_tiff_p57(put, tiff, np, tifffile, imagecodecs)
    make_cmyk_p57(put, tiff, np, imagecodecs, exif, adobe)
    make_jp2_w4(put, np, Image, imagecodecs, adobe)
    make_jls.make(put, out, np, imagecodecs, grey, pic)
    make_dds_f13(put, out, np, imagecodecs)
    make_tiff_libtiff_codecs_p57(put, np)
    make_jpeg_damage_p57r(put, np, imagecodecs)
    make_tiff_counts_p57r(put, np, Image)
    make_fax.make(out, np, Image)       # (strips for tests/fax.rs, no files to open)
    make_legacy.make(out, np, Image, formats)      # (files for tests/legacy.rs, in a folder of their own)
    make_more.make(out, np, Image)                 # (tests/more.rs)
    make_pdf.make(out, np, Image)                  # (tests/pdf.rs)
    return made


def make_tiff_t15(put, tiff, np, tifffile, imagecodecs):
    """T15's TIFFs: the cases of tests/test_tiff_layouts.py and
    tests/test_tiff_tones.py (types, depths, tones, extra samples, layouts
    read whole), plus predictor 3 big-endian, CMYK, YCbCr and FillOrder 2."""
    import pyvips
    from _util import star_field

    H, W = 96, 144
    rgb = photo(np, H, W)
    rgb[:4, :4] = 255                       # (as test_tiff_tones: a little pure white ...)
    rgb[4:8, :4] = 0                        # (... and black)
    grey = rgb[:, :, 1]

    def t(name, arr, note, **kw):
        try:
            blob = tiff(arr, **kw)
        except Exception as exc:
            raise SystemExit(f"make.py: {name}: tifffile refused it ({type(exc).__name__}: {exc})")
        put(name, blob, note)

    # -- test_tiff_tones.py: display-ready types, three layouts each --------------------
    ready = {
        "f32_grey": (grey / 255).astype(np.float32),
        "f32_rgb": (rgb / 255).astype(np.float32),
        "f16_grey": (grey / 255).astype(np.float16),
        "f64_rgb": rgb / 255.0,
        "f32_0_255": grey.astype(np.float32),
        "f32_0_65535": grey.astype(np.float32) * 257,
        "u32_full": rgb.astype(np.uint32) * 16843009,
        "u32_16bit": grey.astype(np.uint32) * 257,
        "u64_full": grey.astype(np.uint64) * 72340172838076673,
        "i8_offset": (grey.astype(np.int16) - 128).astype(np.int8),
        "i16_offset": (grey.astype(np.int32) * 257 - 32768).astype(np.int16),
        "i32_offset": (grey.astype(np.int64) * 16843009 - 2**31).astype(np.int32),
        "i16_from_zero": (grey.astype(np.int32) * 32767 // 255).astype(np.int16),
    }
    layouts = {"raw": {}, "zlib16": dict(compression="zlib", rowsperstrip=16),
               "lzwtile": dict(compression="lzw", tile=(32, 48))}
    for label, data in ready.items():
        for lname, layout in layouts.items():
            t(f"tif_ready_{label}_{lname}.tif", data, f"display-ready {label}, {lname}", **layout)
    dim = (grey / 255 * 0.8).astype(np.float32)
    t("tif_ready_dim.tif", dim, "float32 grey whose brightest pixel is 0.8")
    t("tif_ready_f32_be.tif", (rgb / 255).astype(">f4"), "float32 RGB, big-endian, 16-row strips",
      byteorder=">", rowsperstrip=16)
    t("tif_ready_f32_pred3.tif", (rgb / 255).astype(np.float32), "float32 RGB, deflate, floating-point predictor",
      compression="zlib", predictor=True, rowsperstrip=16)
    t("tif_ready_f32_pred3_be.tif", (rgb / 255).astype(">f4"), "float32 RGB, big-endian, deflate, predictor 3",
      byteorder=">", compression="zlib", predictor=3, rowsperstrip=16)
    t("tif_ready_f64_pred3_tile.tif", rgb / 255.0, "float64 RGB, LZW tiles, predictor 3",
      compression="lzw", predictor=3, tile=(32, 48))
    t("tif_ready_f16_pred3.tif", (grey / 255).astype(np.float16), "float16 grey, zstd, predictor 3",
      compression="zstd", predictor=3, rowsperstrip=16)
    odd = (grey / 255).astype(np.float32)
    odd[20, :10], odd[21, :10], odd[22, :10] = np.nan, np.inf, -np.inf
    t("tif_ready_nan_inf.tif", odd, "float32 grey with NaN, +inf and -inf rows")

    # -- linear frames: the auto-stretch --------------------------------------------------------
    counts = star_field(240, 320)
    linear = {
        "f32_counts": (counts.astype(np.float32), {}),
        "f32_unit": ((counts / 65535).astype(np.float32), {}),
        "f64_unit": (counts / 65535, {}),
        "u32_counts": (counts.astype(np.uint32), {}),
        "u32_full": ((counts * 65537).astype(np.uint32), {}),
        "i32_below_zero": ((counts - 150).astype(np.int32), {}),
        "f32_counts_zlib16": (counts.astype(np.float32), dict(compression="zlib", rowsperstrip=16)),
        "f32_counts_lzwtile": (counts.astype(np.float32), dict(compression="lzw", tile=(64, 64))),
        "i16_counts_be": ((counts / 2).astype(">i2"), dict(byteorder=">", rowsperstrip=40)),
        "u64_counts_zstd": ((counts * 1e9).astype(np.uint64), dict(compression="zstd", rowsperstrip=16)),
    }
    for label, (data, layout) in linear.items():
        t(f"tif_linear_{label}.tif", data, f"linear star field, {label}", **layout)

    # -- 16-bit and 8-bit pictures keep their plain meaning ----------------------------------------
    for label, data in (("u16_rgb", rgb.astype(np.uint16) * 257), ("u16_grey", grey.astype(np.uint16) * 257),
                        ("u16_dark", (rgb.astype(np.uint16) * 257) >> 4)):
        t(f"tif_{label}_raw.tif", data, f"{label}, uncompressed")
        t(f"tif_{label}_zlib16.tif", data, f"{label}, deflate strips", compression="zlib", rowsperstrip=16)
    t("tif_u16_rgb_pred2.tif", rgb.astype(np.uint16) * 257 + 3, "16-bit RGB, LZW, predictor 2",
      compression="lzw", predictor=True, rowsperstrip=16)
    t("tif_u16_be_pred2_tile.tif", (rgb.astype(np.uint16) * 251).astype(">u2"),
      "16-bit RGB, big-endian, deflate tiles, predictor 2", byteorder=">", compression="zlib", predictor=True,
      tile=(32, 48))
    t("tif_u32_pred2.tif", rgb.astype(np.uint32) * 16843009, "uint32 RGB, deflate, predictor 2",
      compression="zlib", predictor=True, rowsperstrip=16)

    # -- samples past the colour ones --------------------------------------------------------------
    alpha = np.tile(np.linspace(0, 255, W).astype(np.uint8), (H, 1))
    cover = alpha[:, :, None].astype(np.uint16)
    ink = ((rgb * cover + 127) // 255).astype(np.uint8)
    mask = np.ascontiguousarray(rgb[::-1, :, 0])
    extras = [
        ("alpha", np.dstack([rgb, alpha]), ["unassalpha"], "rgb"),
        ("alpha16", np.dstack([rgb, alpha]).astype(np.uint16) * 257, ["unassalpha"], "rgb"),
        ("assoc", np.dstack([ink, alpha]), ["assocalpha"], "rgb"),
        ("assoc16", np.dstack([ink, alpha]).astype(np.uint16) * 257, ["assocalpha"], "rgb"),
        ("unspec1", np.dstack([rgb, mask]), ["unspecified"], "rgb"),
        ("unspec2", np.dstack([rgb, mask, mask]), ["unspecified", "unspecified"], "rgb"),
        ("unspec4", np.dstack([rgb, mask, mask, mask, mask]), ["unspecified"] * 4, "rgb"),
        ("unspec_alpha", np.dstack([rgb, mask, alpha]), ["unspecified", "unassalpha"], "rgb"),
        ("grey_unspec", np.dstack([grey, mask]), ["unspecified"], "minisblack"),
        ("grey_alpha", np.dstack([grey, alpha]), ["unassalpha"], "minisblack"),
        ("f32_alpha", np.dstack([rgb, alpha]).astype(np.float32) / 255, ["unassalpha"], "rgb"),
        ("f32_unspec", np.dstack([rgb, mask]).astype(np.float32) / 255, ["unspecified"], "rgb"),
        ("u12_alpha", (np.dstack([rgb, alpha]).astype(np.uint16) * 16), ["unassalpha"], "rgb"),
    ]
    for label, data, tags, photometric in extras:
        # (tifffile packs 12 bits only uncompressed)
        bits = {"u12_alpha": dict(bitspersample=12)}.get(label, {})
        for lname, layout in layouts.items() if not bits else [("raw", {})]:
            t(f"tif_extra_{label}_{lname}.tif", data, f"{label} ({', '.join(tags)}), {lname}",
              photometric=photometric, extrasamples=tags, **bits, **layout)
    t("tif_extra_planar_unspec.tif", np.moveaxis(np.dstack([rgb, mask]), 2, 0).copy(),
      "RGB + unspecified, planes stored apart", planarconfig="separate", extrasamples=["unspecified"])
    t("tif_extra_turn3_unspec.tif", np.dstack([rgb, mask]), "RGB + unspecified, Orientation 3",
      extrasamples=["unspecified"], extratags=[(274, "H", 1, 3, True)])
    t("tif_extra_turn3_assoc.tif", np.dstack([ink, alpha]), "RGB + associated alpha, Orientation 3",
      extrasamples=["assocalpha"], extratags=[(274, "H", 1, 3, True)])
    t("tif_extra_planar_alpha.tif", np.moveaxis(np.dstack([rgb, alpha]), 2, 0).copy(),
      "RGBA, planes stored apart", planarconfig="separate", extrasamples=["unassalpha"])

    # -- test_tiff_layouts.py: compressions libvips lacks, layouts read whole -----------------------
    lrgb = photo(np, 120, 176)
    lgrey = lrgb[:, :, 1]
    for codec in ("zstd", "lzma"):
        t(f"tif_{codec}_strips.tif", lrgb, f"{codec}, 16-row strips", compression=codec, rowsperstrip=16)
        tall = np.ascontiguousarray(np.tile(lrgb, (40, 1, 1))[:4500, :64])
        t(f"tif_{codec}_tall_strip.tif", tall, f"{codec}, one strip of 4,500 rows", compression=codec,
          rowsperstrip=4500)
        t(f"tif_{codec}_planar.tif", np.moveaxis(lrgb, 2, 0).copy(), f"{codec}, planes stored apart",
          compression=codec, planarconfig="separate")
        t(f"tif_{codec}_turn6.tif", lrgb, f"{codec}, Orientation 6", compression=codec,
          extratags=[(274, "H", 1, 6, True)])
        t(f"tif_{codec}_grey16_turn3.tif", lgrey.astype(np.uint16) * 257, f"{codec}, 16-bit grey, Orientation 3",
          compression=codec, extratags=[(274, "H", 1, 3, True)])
    t("tif_lzma_tiles.tif", lrgb, "lzma, tiles of 48 x 32", compression="lzma", tile=(32, 48))
    t("tif_lzma_predictor.tif", lrgb, "lzma, 16-row strips, predictor", compression="lzma", rowsperstrip=16, predictor=True)
    t("tif_lzma_rgb16_tiles.tif", (lrgb.astype(np.uint16) * 257) ^ (lgrey[:, :, None] >> 3), "lzma, 16-bit tiles, predictor",
      compression="lzma", tile=(64, 64), predictor=True)
    t("tif_lzma_f32_predictor.tif", (lgrey / 255).astype(np.float32), "lzma, float, predictor 3", compression="lzma",
      predictor=True)
    # Strips that no band's rows are a multiple of: decoded once each, a part at a time.
    more = photo(np, 700, 500, seed=642)
    deep = (more.astype(np.uint16) * 257) ^ (more[:, :, 1:2] >> 2)
    tall = dict(compression="lzma", predictor=True)
    t("tif_lzma_one_strip.tif", more, "lzma, one strip of 700 rows, predictor", rowsperstrip=700, **tall)
    t("tif_lzma_one_strip16.tif", deep, "lzma, 16 bits, one strip, predictor", rowsperstrip=700, **tall)
    t("tif_lzma_one_strip_f32.tif", (more[:, :, 0] / 300).astype(np.float32), "lzma, float, one strip, predictor 3", rowsperstrip=700, **tall)
    t("tif_lzma_one_strip_big.tif", photo(np, 2000, 2600, seed=643), "lzma, one strip, half a second's work", compression="lzma",
      rowsperstrip=2000)
    t("tif_lzma_strips300.tif", more, "lzma, strips of 300 rows", compression="lzma", rowsperstrip=300)
    t("tif_lzma_strips300_grey16_be.tif", deep[:, :, 0], "lzma, big-endian 16-bit grey, strips of 300 rows", compression="lzma",
      rowsperstrip=300, byteorder=">")
    t("tif_lzma_strips300_rgba.tif", np.dstack([more, more[::-1, :, 0]]), "lzma, transparency, strips of 300 rows", compression="lzma",
      rowsperstrip=300, extrasamples=["unassalpha"], photometric="rgb")
    # (Black, though a sample of 0 is a grey one of the signed ones, and clear of the last.)
    signed = ((more[:, :, 0].astype(np.int32) - 128) * 250).astype(np.int16)
    clear = (np.dstack([more, more[::-1, :, 0]]) / 255).astype(np.float32)
    for label, data, kw in (("", more, {}), ("_i16", signed, {}), ("_f32_rgba", clear, dict(extrasamples=["unassalpha"], photometric="rgb"))):
        hole = bytearray(tiff(data, compression="lzma", rowsperstrip=300, **kw))
        with tifffile.TiffFile(io.BytesIO(hole)) as tif:
            at = tif.pages[0].tags["StripByteCounts"]
        struct.pack_into("<I", hole, at.valueoffset + 4, 0)
        put(f"tif_lzma_strips300{label}_hole.tif", bytes(hole), "lzma, strips of 300 rows, the second one empty")
    for turn in (2, 4, 5, 7, 8):
        t(f"tif_zstd_turn{turn}.tif", lrgb[:50, :70], f"zstd, Orientation {turn}", compression="zstd",
          extratags=[(274, "H", 1, turn, True)])
    palette = (np.arange(256, dtype=np.uint16)[None, :] * np.array([[257], [129], [65]], np.uint16))
    t("tif_palette_zstd.tif", lgrey, "palette, zstd", compression="zstd", photometric="palette", colormap=palette)
    small = (np.arange(256, dtype=np.uint16)[None, :] % 16 * np.array([[17], [9], [3]], np.uint16))
    t("tif_palette4.tif", (lgrey >> 4).astype(np.uint8), "4-bit palette (a colour map of 256, values "
      "under 256), uncompressed (vips_ok)", photometric="palette", colormap=small, bitspersample=4)
    t("tif_palette_lzw.tif", lgrey, "palette, LZW (libvips reads it in Python)", compression="lzw",
      photometric="palette", colormap=palette)
    t("tif_miniswhite_zstd_turn3.tif", lgrey, "MinIsWhite, zstd, Orientation 3", compression="zstd",
      photometric="miniswhite", extratags=[(274, "H", 1, 3, True)])
    t("tif_miniswhite16_zstd.tif", lgrey.astype(np.uint16) * 257, "16-bit MinIsWhite, zstd", compression="zstd",
      photometric="miniswhite")
    t("tif_miniswhite_bits_zstd.tif", lgrey > 128, "1-bit MinIsWhite, zstd", compression="zstd",
      photometric="miniswhite")
    t("tif_bilevel_zstd.tif", lgrey > 128, "1-bit MinIsBlack, zstd", compression="zstd")
    cmyk = np.dstack([255 - lrgb, np.minimum.reduce([255 - lrgb[:, :, k] for k in range(3)])[:, :, None] // 2])
    t("tif_cmyk_zstd.tif", cmyk.astype(np.uint8), "CMYK, zstd", compression="zstd", photometric="separated")
    t("tif_cmyk16_zstd.tif", cmyk.astype(np.uint16) * 257, "16-bit CMYK, zstd", compression="zstd",
      photometric="separated")
    t("tif_cmyk_lzw.tif", cmyk.astype(np.uint8), "CMYK, LZW (libvips reads it in Python)", compression="lzw",
      photometric="separated")
    t("tif_ycbcr_zstd.tif", lrgb, "YCbCr samples, not subsampled, zstd", compression="zstd", photometric="ycbcr",
      subsampling=(1, 1))
    t("tif_zstd_float_planar_tile.tif", (np.moveaxis(lrgb, 2, 0) / 255).astype(np.float32),
      "float32 RGB, planes apart in tiles", planarconfig="separate", photometric="rgb", tile=(32, 48))

    # odd bit depths, three layouts
    for bits in (2, 4, 10, 12, 14):
        top = (1 << bits) - 1
        values = (lgrey.astype(np.uint32) * top // 255).astype(np.uint8 if bits <= 8 else np.uint16)
        for lname, layout in (("raw", {}), ("strips16", dict(rowsperstrip=16)), ("be", dict(byteorder=">"))):
            t(f"tif_bits{bits}_{lname}.tif", values, f"{bits}-bit grey, {lname}", bitspersample=bits, **layout)
        if bits < 8:
            for codec in ("lzw", "deflate", "packbits"):
                path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "target",
                                    "fixtures_tmp.tif")
                pyvips.Image.new_from_array((values * (255 // top)).astype(np.uint8),
                                            interpretation="b-w").tiffsave(path, bitdepth=bits, compression=codec,
                                                                           predictor="none")
                with open(path, "rb") as fh:
                    put(f"tif_bits{bits}_vips_{codec}.tif", fh.read(), f"{bits}-bit grey written by libvips, {codec}")
                os.remove(path)
    t("tif_bits12_rgb_tile.tif", (lrgb.astype(np.uint16) * 16), "12-bit RGB, tiles", bitspersample=12,
      tile=(32, 48))
    t("tif_bilevel_packbits.tif", lgrey > 128, "1-bit, PackBits (libvips reads it in Python)", compression="packbits")

    # planes stored apart; 64-bit samples
    planes = np.moveaxis(lrgb, 2, 0).copy()
    for lname, layout in (("tile", dict(tile=(32, 48))), ("tile_zlib", dict(tile=(32, 48), compression="zlib")),
                          ("lzw16", dict(rowsperstrip=16, compression="lzw")), ("raw", {})):
        t(f"tif_planar_{lname}.tif", planes, f"RGB planes apart, {lname}", planarconfig="separate", photometric="rgb",
          **layout)
        t(f"tif_planar16_{lname}.tif", planes.astype(np.uint16) * 257, f"16-bit RGB planes apart, {lname}",
          planarconfig="separate", photometric="rgb", **layout)
    t("tif_f64_tile_zlib.tif", lrgb / 255.0, "float64 RGB, deflate tiles", tile=(32, 48), compression="zlib")
    t("tif_u64_grey.tif", lgrey.astype(np.uint64) * 72340172838076673, "uint64 grey")

    # the plain-reads road, both byte orders, one strip or many
    falpha = np.full(lgrey.shape, 255, np.uint8)
    for order, oname in (("<", "le"), (">", "be")):
        for label, data in (("grey16", lgrey.astype(np.uint16) * 256 + 7), ("rgb16", lrgb.astype(np.uint16) * 256 + 7),
                            ("rgba16", np.dstack([lrgb, falpha]).astype(np.uint16) * 257), ("rgb8", lrgb),
                            ("rgba8", np.dstack([lrgb, falpha]))):
            for rows in (120, 16):
                t(f"tif_map_{label}_{oname}_{rows}.tif", data, f"{label}, {oname}, strips of {rows} rows",
                  byteorder=order, rowsperstrip=rows)
    blob = tiff(lrgb.astype(np.uint16) * 257, rowsperstrip=16)
    with tifffile.TiffFile(io.BytesIO(blob)) as tif:
        page = tif.pages[0]
        offsets, counts = list(page.dataoffsets), list(page.databytecounts)
        where = page.tags["StripOffsets"].valueoffset
    gaps = bytearray(blob)
    moved = []
    for o, c in zip(offsets, counts):
        gaps += b"gap!"
        moved.append(len(gaps))
        gaps += blob[o:o + c]
    struct.pack_into(f"<{len(moved)}I", gaps, where, *moved)
    put("tif_u16_gaps.tif", gaps, "16-bit RGB strips with a gap before each (not one run)")

    # thin pictures
    for shape in ((1, 500), (500, 1), (3, 900), (2, 2), (300, 5)):
        line = np.ascontiguousarray(np.resize(lrgb, shape + (3,)))
        t(f"tif_thin_{shape[0]}x{shape[1]}_zlib.tif", line.astype(np.uint16) * 257, f"{shape} 16-bit, deflate",
          compression="zlib")

    # cut short: the incomplete text
    for label, data, layout in (("u16", lrgb.astype(np.uint16) * 257, {}),
                                ("zstd", lrgb, dict(compression="zstd", rowsperstrip=16)),
                                ("f32", (lrgb / 255).astype(np.float32), dict(compression="zlib", rowsperstrip=16))):
        whole = tiff(data, **layout)
        put(f"tif_cut_{label}.tif", whole[:len(whole) * 6 // 10], f"{label} cut at 60%")
        put(f"tif_cut1_{label}.tif", whole[:-1], f"{label} missing its last byte")

    # a whole-read TIFF that lists too few strips
    blob = bytearray(tiff(lrgb, compression="zstd", rowsperstrip=16))
    with tifffile.TiffFile(io.BytesIO(bytes(blob))) as tif:
        tags = tif.pages[0].tags
        entries = [tags["StripOffsets"].offset, tags["StripByteCounts"].offset]
    for at in entries:                      # each entry's count (after its tag and type): 4 of the 8 strips
        struct.pack_into("<I", blob, at + 4, 4)
    put("tif_zstd_few_strips.tif", blob, "zstd strips, both strip tags listing only 4 of 8")

    # FillOrder 2: LZW strips with the bits of every byte reversed
    fpic = photo(np, 48, 64, seed=41)
    strips = [bytes(int(f"{b:08b}"[::-1], 2) for b in imagecodecs.lzw_encode(fpic[y:y + 16].tobytes()))
              for y in range(0, 48, 16)]
    put("tif_fillorder2_lzw.tif", tiff_by_hand(64, 48, 3, strips, 16, 5, 2, [(266, 3, [2])]),
        "LZW strips with FillOrder 2 (bits reversed), hand-built")
    # a damaged zstd strip after the first
    blob = bytearray(tiff(lrgb, compression="zstd", rowsperstrip=16))
    with tifffile.TiffFile(io.BytesIO(bytes(blob))) as tif:
        o, c = tif.pages[0].dataoffsets[3], tif.pages[0].databytecounts[3]
    blob[o + c // 2:o + c] = bytes(c - c // 2)
    put("tif_zstd_bad_strip.tif", blob, "zstd, strip 4 zeroed from its middle on")

    # JPEG inside: grey (MinIsBlack) goes through Python's own strip plan
    # ("jpeg TIFF", imagecodecs), YCbCr to libvips.
    t("tif_jpeg_grey.tif", lgrey, "grey JPEG strips (MinIsBlack), tifffile", compression="jpeg",
      rowsperstrip=16)
    t("tif_jpeg_ycbcr.tif", lrgb, "YCbCr JPEG strips, tifffile (libvips reads it in Python)", compression="jpeg",
      rowsperstrip=16, photometric="ycbcr")
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "target", "fixtures_tmp.tif")
    pyvips.Image.new_from_array(lgrey, interpretation="b-w").tiffsave(path, compression="jpeg", Q=90)
    with open(path, "rb") as fh:
        put("tif_jpeg_grey_tables.tif", fh.read(), "grey JPEG strips with JPEGTables, written by libvips")
    os.remove(path)


def make_tiff_jpeg(put, tiff, np, tifffile, imagecodecs):
    """JPEG-in-TIFF (compression 7, and old-style 6): what Python's own strip
    plan reads (grey MinIsBlack and RGB-photometric pages, through
    imagecodecs' libjpeg-turbo, piece by piece and without the JPEGTables
    tag), in strips and tiles; the colour rules (tifffile forces RGB when the
    first piece has no JFIF marker, else libjpeg's own guess); JPEGTables
    that Python ignores; and damaged pieces."""
    lrgb = photo(np, 120, 176)
    lgrey = np.ascontiguousarray(lrgb[:, :, 1])
    H, W = lgrey.shape

    def enc(arr, **kw):
        return imagecodecs.jpeg8_encode(np.ascontiguousarray(arr), level=90, **kw)

    def strips(arr, rows, pad=False, **kw):
        """One JPEG a strip; `pad`: the last strip encoded as tall as the others."""
        out = []
        for y in range(0, arr.shape[0], rows):
            part = arr[y:y + rows]
            if pad and part.shape[0] < rows:
                part = np.concatenate([part, np.repeat(part[-1:], rows - part.shape[0], axis=0)])
            out.append(enc(part, **kw))
        return out

    def tiles(arr, tl, tw, **kw):
        """One JPEG a tile, the edge tiles padded to the full tile size."""
        out = []
        for y in range(0, arr.shape[0], tl):
            for x in range(0, arr.shape[1], tw):
                part = arr[y:y + tl, x:x + tw]
                full = np.zeros((tl, tw) + arr.shape[2:], arr.dtype)
                full[:part.shape[0], :part.shape[1]] = part
                out.append(enc(full, **kw))
        return out

    def segments_of(blob):
        """(marker, whole segment bytes) up to and including SOS, then the rest."""
        out, i = [], 2
        while True:
            m, n = blob[i + 1], struct.unpack(">H", blob[i + 2:i + 4])[0]
            if m == 0xDA:
                return out, blob[i:]
            out.append((m, blob[i:i + 2 + n]))
            i += 2 + n

    def without(blob, markers):
        segs, rest = segments_of(blob)
        return blob[:2] + b"".join(s for m, s in segs if m not in markers) + rest

    def tables_only(blob, markers=(0xDB, 0xC4)):
        segs, _ = segments_of(blob)
        return b"\xff\xd8" + b"".join(s for m, s in segs if m in markers) + b"\xff\xd9"

    def by_hand(name, note, pieces, rows, compression=7, photometric=1, extra=(), tile=None):
        spp = 1 if photometric == 1 else 3
        put(name, tiff_by_hand(W, H, spp, pieces, rows, compression, photometric, extra, tile=tile), note)

    # Read by Python's own plan: grey and RGB pages, strips and tiles.
    put("tif_jpeg_grey_tile.tif", tiff(lgrey, compression="jpeg", tile=(32, 48)),
        "grey JPEG tiles of 32 x 48 (MinIsBlack), tifffile")
    by_hand("tif_jpeg_rgb_jfif.tif", "RGB page, JFIF YCbCr 4:2:0 strips of 16 rows, the last one encoded "
            "16 rows tall for its 8", strips(lrgb, 16, pad=True), 16, photometric=2)
    by_hand("tif_jpeg_rgb_jfif_422_tile.tif", "RGB page, JFIF YCbCr 4:2:2 tiles of 32 x 48",
            tiles(lrgb, 32, 48, subsampling="422"), 0, photometric=2, tile=(32, 48))
    by_hand("tif_jpeg_rgb_444.tif", "RGB page, JFIF YCbCr 4:4:4 strips of 40 rows",
            strips(lrgb, 40, subsampling="444"), 40, photometric=2)
    # Tall strips, for tests/tiff_jpeg_memory.rs: what a worker holds while
    # it decodes one (the two stages' 4:2:0, the last strip coded 1024 rows
    # tall for its 976; zune's 4:4:4).
    tall = photo(np, 2000, 1024, seed=7)
    put("tif_jpeg_rgb_420_tall.tif", tiff_by_hand(1024, 2000, 3, strips(tall, 1024, pad=True), 1024, 7, 2, ()),
        "RGB page, JFIF YCbCr 4:2:0 strips of 1024 rows, 1024 wide, the last coded 1024 rows for its 976")
    put("tif_jpeg_rgb_444_tall.tif", tiff_by_hand(1024, 2000, 3, strips(tall, 1024, subsampling="444"), 1024, 7, 2,
                                                  ()), "RGB page, JFIF YCbCr 4:4:4 strips of 1024 rows, 1024 wide")
    by_hand("tif_jpeg_rgb_plain.tif", "RGB page, RGB-component strips of 32 rows (Adobe transform 0, "
            "no JFIF)", strips(lrgb, 32, outcolorspace="RGB"), 32, photometric=2)
    by_hand("tif_jpeg_rgb_plain_tile.tif", "RGB page, RGB-component tiles of 32 x 48",
            tiles(lrgb, 32, 48, outcolorspace="RGB"), 0, photometric=2, tile=(32, 48))
    # tifffile forces RGB when the first piece has no JFIF marker: YCbCr data
    # without its APP0 is shown as RGB samples, as Python shows it.
    by_hand("tif_jpeg_rgb_forced.tif", "RGB page, YCbCr strips without their JFIF APP0 (taken as RGB)",
            [without(s, (0xE0,)) for s in strips(lrgb, 16)], 16, photometric=2)
    # JFIF and an Adobe transform 0 in the same piece: libjpeg goes by JFIF (YCbCr).
    adobe0 = jpeg_segment(0xEE, b"Adobe\x00\x64\x00\x00\x00\x00\x00")
    by_hand("tif_jpeg_rgb_jfif_adobe0.tif", "RGB page, JFIF YCbCr strips that also carry Adobe transform 0",
            [jpeg_splice(s, [adobe0]) for s in strips(lrgb, 16)], 16, photometric=2)
    # The first strip JFIF (so no RGB is forced), the rest YCbCr data with
    # component ids 1, 2, 3, no JFIF and Adobe transform 0: libjpeg-turbo
    # takes Adobe's word over the ids (RGB) for those.
    mixed = strips(lrgb, 16)
    mixed = mixed[:1] + [b"\xff\xd8" + adobe0 + without(s, (0xE0,))[2:] for s in mixed[1:]]
    by_hand("tif_jpeg_rgb_mixed.tif", "RGB page, a JFIF first strip, then YCbCr strips with Adobe "
            "transform 0 and no JFIF", mixed, 16, photometric=2)

    # JPEGTables: Python's plan decodes every piece without them.
    grey16 = strips(lgrey, 16)
    other = tables_only(imagecodecs.jpeg8_encode(lgrey[:16], level=20))
    by_hand("tif_jpeg_grey_jpegtables.tif", "grey strips with their own tables, and a JPEGTables tag "
            "holding other (quality 20) tables that Python never uses", grey16, 16, extra=[(347, 7, other)])
    dht = tables_only(grey16[0], (0xC4,))
    by_hand("tif_jpeg_grey_std_huffman.tif", "grey strips with no DHT (libjpeg-turbo's standard tables), "
            "the tables in JPEGTables", [without(s, (0xC4,)) for s in grey16], 16, extra=[(347, 7, dht)])
    abbrev = [s if k != 3 else without(s, (0xDB, 0xC4)) for k, s in enumerate(grey16)]
    by_hand("tif_jpeg_grey_abbrev_4th.tif", "grey strips, the fourth one abbreviated (its tables only in "
            "JPEGTables): Python's plan can't decode it", abbrev, 16, extra=[(347, 7, tables_only(grey16[0]))])

    # Damaged pieces.
    hit = list(grey16)
    s = bytearray(hit[3])
    s[len(s) // 2:len(s) // 2 + 24] = bytes(24)
    hit[3] = bytes(s)
    by_hand("tif_jpeg_grey_bad_strip.tif", "grey strips, 24 bytes of the fourth zeroed in its middle "
            "(libjpeg-turbo draws it without an error)", hit, 16)
    cut = list(grey16)
    cut[3] = cut[3][:len(cut[3]) // 2]
    by_hand("tif_jpeg_grey_cut_strip.tif", "grey strips, the fourth cut to half its bytes", cut, 16)
    notjpeg = list(grey16)
    notjpeg[3] = bytes(2) + notjpeg[3][2:]
    by_hand("tif_jpeg_grey_notjpeg_strip.tif", "grey strips, the fourth one's SOI zeroed", notjpeg, 16)
    first = list(grey16)
    first[0] = bytes(2) + first[0][2:]
    by_hand("tif_jpeg_grey_bad_first.tif", "grey strips, the first one's SOI zeroed", first, 16)

    # Old-style JPEG (compression 6) with whole JPEG streams in its strips.
    by_hand("tif_ojpeg_grey.tif", "compression 6, grey (MinIsBlack) strips that are whole JPEGs",
            grey16, 16, compression=6)
    by_hand("tif_ojpeg_rgb.tif", "compression 6, an RGB page (tifffile takes it for YCbCr)",
            strips(lrgb, 16), 16, compression=6, photometric=2)


def make_fits_t17(put, out, np):
    """T17's FITS files (formats.fits_open, _fits_tiles, fits_stretch): every
    BITPIX, cubes, BZERO/BSCALE/BLANK, ROWORDER, extensions, tables to skip,
    cut files, hostile headers, and tile-compressed images (Rice, gzip 1 and
    2, quantised floats). Built with tests/_util.py's writers."""
    from _util import fits_header, star_field, write_fits, write_fits_tiles

    tmp = os.path.join(out, "_fits_tmp.fits")

    def via(name, note, writer, *args, **kw):
        writer(tmp, *args, **kw)
        with open(tmp, "rb") as fh:
            blob = fh.read()
        os.remove(tmp)
        if name is not None:
            put(name, blob, note)
        return blob

    H, W = 72, 96
    counts = np.round(star_field(H, W))                     # sky near 200, stars up to 60,000
    pic = photo(np, H, W, seed=7)
    via("fits_u8_grey.fits", "8-bit grey", write_fits, pic[:, :, 1].copy())
    via("fits_u8_cube.fits", "8-bit RGB cube (3 planes)", write_fits, np.moveaxis(pic, 2, 0).copy())
    cube4 = np.concatenate([np.moveaxis(pic, 2, 0), pic[None, :, :, 0]], 0)
    via("fits_u8_cube4.fits", "8-bit 4-plane cube (the first three shown)", write_fits, cube4.copy())
    cube5 = np.concatenate([np.moveaxis(pic, 2, 0), pic[None, :, :, 0], pic[None, :, :, 1]], 0)
    via("fits_u8_cube5.fits", "8-bit 5-plane stack (the first plane shown)", write_fits, cube5.copy())
    via("fits_u8_bscale_neg.fits", "8-bit, BSCALE -1 (turned over)", write_fits, pic[:, :, 0].copy(), (("BSCALE", -1),))
    via("fits_u8_topdown.fits", "8-bit, ROWORDER TOP-DOWN", write_fits, pic[:, :, 2].copy(), (("ROWORDER", "'TOP-DOWN'"),))
    via("fits_i16_bzero.fits", "int16 + BZERO 32768", write_fits, (counts - 32768).astype(np.int16), (("BZERO", 32768),))
    stored = (counts - 32768).astype(np.int16)
    stored[:10, :20] = -32768
    via("fits_i16_blank.fits", "int16 with a BLANK corner", write_fits, stored, (("BZERO", 32768), ("BLANK", -32768)))
    via("fits_i16_invert.fits", "int16, BSCALE -1.5", write_fits, (counts - 32768).astype(np.int16), (("BSCALE", -1.5),))
    ready = pic[:, :, 0].astype(np.int32) * 257 - 32768
    via("fits_i16_ready.fits", "int16 display-ready grey", write_fits, ready.astype(np.int16), (("BZERO", 32768),))
    via("fits_i32.fits", "int32 star field", write_fits, counts.astype(np.int32))
    i32 = counts.astype(np.int32)
    i32[:10, :20] = 2**31 - 1
    via("fits_i32_blank.fits", "int32 with BLANK 2**31-1", write_fits, i32, (("BLANK", 2**31 - 1),))
    via("fits_u32.fits", "unsigned 32-bit (int32 + BZERO 2**31)", write_fits, (counts.astype(np.int64) - 2**31).astype(np.int32),
        (("BZERO", 2**31),))
    via("fits_i64.fits", "int64 on a 2**40 pedestal", write_fits, counts.astype(np.int64) + 2**40)
    via("fits_u64.fits", "unsigned 64-bit (int64 + BZERO 2**63)", write_fits, (counts.astype(np.int64) - 2**62) - 2**62,
        (("BZERO", 2**63),))
    i64 = counts.astype(np.int64) + 2**40
    i64[:5, :5] = 7
    via("fits_i64_blank.fits", "int64 with BLANK 7", write_fits, i64, (("BLANK", 7),))
    f32 = counts.astype(np.float32)
    f32[:6] = np.nan
    f32[6, :3] = np.inf
    via("fits_f32_nan.fits", "float32 with NaN rows and infinities", write_fits, f32)
    via("fits_f32_blank.fits", "float32 with a BLANK card (means nothing)", write_fits, counts.astype(np.float32), (("BLANK", 200),))
    via("fits_f64.fits", "float64 star field", write_fits, counts.astype(np.float64))
    via("fits_f64_invert.fits", "float64, BSCALE -1", write_fits, counts.astype(np.float64), (("BSCALE", -1.0),))
    unit = np.clip(pic[:, :, 1] / 255.0, 0, 1).astype(np.float32)
    via("fits_f32_unit.fits", "float32 0..1, display-ready", write_fits, unit)
    rgbf = np.stack([counts, counts[::-1], counts[:, ::-1]]).astype(np.float32)
    via("fits_f32_cube.fits", "float32 RGB cube", write_fits, rgbf)
    flat = np.full((H, W), 1234, np.int16)
    via("fits_i16_flat.fits", "int16, every pixel the same", write_fits, flat)
    allblank = np.full((H, W), -5, np.int32)
    via("fits_i32_allblank.fits", "int32, every pixel BLANK", write_fits, allblank, (("BLANK", -5),))
    big = np.round(star_field(1100, 1900, seed=9)).astype(np.int32)
    via("fits_i32_sampled.fits", "int32 1900 x 1100: sampled every other pixel", write_fits, big)
    # Extensions and tables to step over.
    empty = fits_header([("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 0), ("EXTEND", True)])
    small = pic[:48, :64, 0].copy()
    ext = fits_header([("XTENSION", "'IMAGE   '"), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", 64), ("NAXIS2", 48),
                       ("PCOUNT", 0), ("GCOUNT", 1)])
    table = fits_header([("XTENSION", "'BINTABLE'"), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", 10), ("NAXIS2", 30),
                         ("PCOUNT", 500), ("GCOUNT", 1)])
    pixels = small.tobytes() + bytes(-small.size % 2880)
    put("fits_ext_image.fits", empty + ext + pixels, "an image in an extension after an empty primary")
    put("fits_table_then_image.fits", empty + table + bytes(2880) + ext + pixels, "a table to skip, then the image")
    put("fits_only_table.fits", empty + table + bytes(2880), "only a table: no picture")
    put("fits_header_only.fits", fits_header([("SIMPLE", True), ("BITPIX", 16), ("NAXIS", 2), ("NAXIS1", 64),
                                              ("NAXIS2", 48)]), "a header and no pixels (incomplete)")
    blob = via(None, None, write_fits, counts.astype(np.float32))
    put("fits_cut.fits", blob[:len(blob) // 2], "float32 cut at half")
    no_end = fits_header([("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", 4), ("NAXIS2", 4)])
    put("fits_no_end.fits", no_end.replace(b"END" + b" " * 77, b" " * 80)[:2880], "a header block without END")
    for name, cards in (
            ("fits_bad_pcount.fits", [("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 0), ("PCOUNT", -2880), ("GCOUNT", 1)]),
            ("fits_bad_naxis.fits", [("SIMPLE", True), ("BITPIX", 16), ("NAXIS", 30_000_000)]),
            ("fits_bad_naxis_float.fits", [("SIMPLE", True), ("BITPIX", 16), ("NAXIS", "1E12")]),
            ("fits_bad_naxis_word.fits", [("SIMPLE", True), ("BITPIX", 16), ("NAXIS", "'two'")]),
            ("fits_bad_bitpix.fits", [("SIMPLE", True), ("BITPIX", 12), ("NAXIS", 2), ("NAXIS1", 4), ("NAXIS2", 4)]),
            ("fits_naxis_d.fits", [("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", "4.9D0"), ("NAXIS2", 4)])):
        put(name, fits_header(cards) + bytes(2880), "a hostile or odd header")
    # Tile-compressed images.
    tiles = [
        ("fits_rice_i16.fits", "Rice, int16 rows", (counts - 32768).astype(np.int16), dict(extra=(("BZERO", 32768),))),
        ("fits_rice_i32.fits", "Rice, int32, 16 x 16 tiles", counts.astype(np.int32), dict(tile=(16, 16))),
        ("fits_rice_u8.fits", "Rice, uint8", pic[:, :, 0].copy(), {}),
        ("fits_gzip1_i16.fits", "GZIP_1, int16", (counts - 32768).astype(np.int16), dict(method="GZIP_1")),
        ("fits_gzip2_i32.fits", "GZIP_2, int32, 20 x 30 tiles", counts.astype(np.int32), dict(method="GZIP_2", tile=(20, 30))),
        ("fits_gzip1_f32.fits", "GZIP_1, float32 stored as is", counts.astype(np.float32), dict(method="GZIP_1")),
        ("fits_gzip2_f64.fits", "GZIP_2, float64 stored as is", counts.astype(np.float64), dict(method="GZIP_2")),
        ("fits_gzip1_cube.fits", "GZIP_1, uint8 RGB cube", np.moveaxis(pic, 2, 0).copy(), dict(method="GZIP_1")),
        ("fits_rice_cube16.fits", "Rice, int16 3-plane cube, 32 x 24 tiles",
         np.stack([(counts - 32768), (counts[::-1] - 32768), (counts[:, ::-1] - 32768)]).astype(np.int16), dict(tile=(32, 24))),
    ]
    for name, note, data, kw in tiles:
        via(name, note, write_fits_tiles, data, **kw)
    qf = counts.astype(np.float32)
    qf[:3, :7] = np.nan
    via("fits_rice_quant.fits", "Rice, quantised float32 with NaN", write_fits_tiles, qf, scale=0.25)
    via("fits_gzip2_quant.fits", "GZIP_2, quantised float64", write_fits_tiles, counts.astype(np.float64), method="GZIP_2",
        scale=0.5)
    via("fits_rice_quant_d2.fits", "Rice, quantised, SUBTRACTIVE_DITHER_2", write_fits_tiles, qf, scale=0.25,
        extra=(("ZQUANTIZ", "'SUBTRACTIVE_DITHER_2'"),))
    blob = via(None, None, write_fits_tiles, (counts - 32768).astype(np.int16))
    put("fits_plio.fits", blob.replace(b"'RICE_1'", b"'PLIO_1'"), "an unknown method (PLIO_1)")
    blob = bytearray(via(None, None, write_fits_tiles, (counts - 32768).astype(np.int16)))
    heap = 2 * 2880 + 8 * H                     # two header blocks, then the table of 8-byte rows
    blob[heap + 40:heap + 400] = b"\xff" * 360
    put("fits_rice_damaged.fits", bytes(blob), "Rice tiles overwritten with 0xFF (damaged)")
    blob = via(None, None, write_fits_tiles, counts.astype(np.int32), method="GZIP_1")
    put("fits_gzip_cut.fits", blob[:2 * 2880 + 8 * H + 100], "GZIP_1 heap cut short (incomplete)")
    blob = via(None, None, write_fits_tiles, (counts - 32768).astype(np.int16))
    put("fits_rice_blocksize.fits", blob.replace(b"ZVAL1   = " + b"32".rjust(20), b"ZVAL1   = " + b"0".rjust(20)),
        "Rice with BLOCKSIZE 0 (damaged)")


def _cmyk(Image, pic):
    blob = io.BytesIO()
    Image.fromarray(pic).convert("CMYK").save(blob, "JPEG", quality=90)
    return blob.getvalue()


# --------------------------------------------------------------------------------------
# What Python makes of them
# --------------------------------------------------------------------------------------

def sha(data):
    return hashlib.sha256(bytes(data)).hexdigest() if data is not None else None


def jsonable(value):
    if isinstance(value, (bytes, bytearray, memoryview)):
        return {"len": len(value), "sha256": sha(value)}
    if isinstance(value, float) and not math.isfinite(value):
        return repr(value)
    if hasattr(value, "item"):          # numpy scalars
        return value.item()
    return value


def read_plan_facts(jpeg_parallel, path):
    plan = jpeg_parallel.read_plan(path)
    if plan is None:
        return None
    facts = {key: jsonable(value) for key, value in plan.items() if key not in ("_head", "_starts", "_ends")}
    facts["_head_hex"] = plan["_head"].hex()
    return facts


def expectations(im, formats, jpeg_parallel, path, scrub):
    """What imaging.ImageStore makes of the file at `path`, and levels[0]."""

    class Store(im.ImageStore):
        def _load(self, plan, workers):
            self._fixture_plan = (plan["kind"], plan.get("turn", 1))
            return super()._load(plan, workers)

    with open(path, "rb") as fh:
        data = fh.read()
    facts = {"file_bytes": len(data), "file_sha256": sha(data)}
    try:
        facts["kind"] = formats.identify(path)
    except Exception as exc:
        facts["kind"] = None
        facts["identify_error"] = scrub(f"{type(exc).__name__}: {exc}")
    if data[:3] == b"\xff\xd8\xff":
        facts["read_plan"] = read_plan_facts(jpeg_parallel, path)
    rgb = None
    try:
        store = Store.open(path, workers=WORKERS, ram=RAM)
    except Exception as exc:
        facts.update(error=scrub(str(exc)), error_type=type(exc).__name__, error_at="open")
        return facts, None
    if not store.done.wait(LOAD_TIMEOUT):
        raise SystemExit(f"make.py: {os.path.basename(path)}: loading never finished")
    kind, turn = getattr(store, "_fixture_plan", (None, None))
    facts.update(
        error=scrub(str(store.error)) if store.error is not None else None,
        error_type=type(store.error).__name__ if store.error is not None else None,
        error_at="load" if store.error is not None else None,
        how=store.how, warning=scrub(store.warning) if store.warning else store.warning,
        width=store.width, height=store.height, bits=int(store.bits), grey=bool(store.grey),
        ppi=jsonable(store.ppi), icc_sha256=sha(store.icc), icc_len=len(store.icc) if store.icc else 0,
        turn=turn, plan_kind=kind, band_h=int(store.band_h), streamable=bool(store.streamable),
        top=int(store.top), bands=len(store.band_done), bands_done=int(store.band_done.sum()))
    if store.error is None and store.top == 0 and store.levels and store.levels[0] is not None:
        level = store.levels[0]
        assert level.shape == (store.height, store.width, 3) and level.dtype.name == "uint8", level.shape
        rgb = level.tobytes()
    del store
    gc.collect()
    return facts, rgb


def usual_warning(im, path, scrub, first):
    """The warning Python gives of a damaged CMYK JPEG most of the time. libvips
    keeps one list of errors for the whole process, and its colour conversion on
    the pool now and then empties it, or adds to it, before libjpeg's words are
    taken from it: 1 to 8 opens in a hundred warn in other words (the pixels are
    always the same), on a full PC up to 40. One open would record one of those
    now and then: 15 of them, or as many as it takes until one leads by 5."""
    said = [first]
    while len(said) < 15 or 2 * said.count(max(set(said), key=said.count)) < len(said) + 5:
        if len(said) == 200:
            raise SystemExit(f"make.py: {os.path.basename(path)}: no usual warning among {said}")
        store = im.ImageStore.open(path, workers=WORKERS, ram=RAM)
        store.done.wait(LOAD_TIMEOUT)
        said.append(scrub(store.warning) if store.warning else store.warning)
    return max(set(said), key=said.count)


def bmp_by_hand(w, h, bits, rows, palette=None, compression=0, header=40, masks=None, size_image=None,
                filesize=None, clr_used=None):
    """A BMP of `rows` (the pixel bytes as stored, already padded) and its header."""
    pal = b""
    if palette is not None:
        pal = b"".join(bytes([b, g, r]) + (b"" if header == 12 else b"\0") for r, g, b in palette)
    if header == 12:
        info = struct.pack("<IHHHH", 12, w, h & 0xFFFF, 1, bits)
    else:
        info = struct.pack("<IiiHHIIiiII", header, w, h, 1, bits, compression,
                           len(rows) if size_image is None else size_image, 2835, 2835,
                           (len(palette) if palette is not None else 0) if clr_used is None else clr_used, 0)
        if header > 40:
            extra = b"".join(struct.pack("<I", m) for m in (masks or (0, 0, 0, 0)))
            info += (extra + b"\0" * header)[:header - 40]
    after = b""
    if header == 40 and masks is not None:
        after = b"".join(struct.pack("<I", m) for m in masks)
    off = 14 + len(info) + len(after) + len(pal)
    size = off + len(rows) if filesize is None else filesize
    return b"BM" + struct.pack("<IHHI", size, 0, 0, off) + info + after + pal + rows


def tga_by_hand(w, h, image_type, depth, pixels, desc=0, cmap=None, cmap_depth=0, origin=0, ident=b""):
    cm = cmap or b""
    entry = (cmap_depth + 7) // 8
    head = struct.pack("<BBBHHBHHHHBB", len(ident), 1 if cmap is not None else 0, image_type, origin,
                       len(cm) // entry if entry else 0, cmap_depth, 0, 0, w, h, depth, desc)
    return head + ident + cm + pixels


def make_small_t17(put, np, Image, imagecodecs):
    """T17's array-reader formats (QOI, BMP, TGA, PNM): files Pillow and
    imagecodecs write, and hand-built ones for the layouts and faults their
    first readers (imagecodecs' qoi.h, bmp.c, tga.c; Pillow's PPM plugin)
    handle or refuse."""
    def pillow(picture, fmt, mode=None, **kw):
        blob = io.BytesIO()
        im = Image.fromarray(picture)
        if mode:
            im = im.convert(mode)
        im.save(blob, fmt, **kw)
        return blob.getvalue()

    H, W = 45, 61
    pic = photo(np, H, W, seed=17)
    grey = (pic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8)
    alpha = np.dstack([pic, (np.arange(W)[None, :] * 255 // (W - 1) * np.ones((H, 1), int)).astype(np.uint8)])

    # -- QOI ----------------------------------------------------------------------------
    q = imagecodecs.qoi_encode(pic)
    put("qoi_rgb.qoi", q, "QOI RGB (imagecodecs)")
    put("qoi_rgba.qoi", imagecodecs.qoi_encode(alpha), "QOI RGBA, alpha ramp (imagecodecs)")
    flat = np.zeros((H, W, 3), np.uint8)
    flat[:, : W // 2] = (12, 200, 90)
    put("qoi_runs.qoi", imagecodecs.qoi_encode(flat), "QOI of long runs (imagecodecs)")
    put("qoi_cut.qoi", q[: len(q) * 2 // 3], "QOI cut at two thirds (no end marker: INCOMPLETE)")
    put("qoi_colorspace.qoi", q[:13] + b"\x05" + q[14:], "QOI with colorspace 5 (qoi.h refuses it)")
    put("qoi_tiny.qoi", q[:20], "QOI header and 6 bytes (qoi.h refuses a file under 22 bytes)")
    put("qoi_pillow.qoi", pillow(pic, "QOI"), "QOI written by Pillow")

    # -- BMP ----------------------------------------------------------------------------
    put("bmp_rgb24.bmp", pillow(pic, "BMP"), "24-bit BMP (Pillow)")
    put("bmp_grey8.bmp", pillow(grey, "BMP"), "8-bit grey BMP, identity palette (Pillow)")
    put("bmp_pal8.bmp", pillow(pic, "BMP", "P"), "8-bit palette BMP (Pillow, adaptive palette)")
    put("bmp_bw1.bmp", pillow(grey, "BMP", "1"), "1-bit BMP (Pillow)")
    put("bmp_rgba32.bmp", pillow(alpha, "BMP"), "32-bit BMP with alpha (Pillow)")
    put("bmp_codecs.bmp", imagecodecs.bmp_encode(pic), "24-bit BMP (imagecodecs)")

    def padded(rows, bits):
        stride = (W * bits + 31) // 32 * 4
        return b"".join(bytes(r) + b"\0" * (stride - len(r)) for r in rows)

    rgb_rows = [pic[y, :, ::-1].tobytes() for y in range(H - 1, -1, -1)]
    put("bmp_topdown.bmp", bmp_by_hand(W, -H, 24, padded([pic[y, :, ::-1].tobytes() for y in range(H)], 24)),
        "24-bit BMP stored top-down (negative height)")
    put("bmp_os2.bmp", bmp_by_hand(W, H, 24, padded(rgb_rows, 24), header=12), "24-bit BMP, OS/2 core header")
    pal16 = [(i * 17, 255 - i * 17, (i * 40) % 256) for i in range(16)]
    idx4 = (pic[:, :, 0] // 16).astype(np.uint8)
    rows4 = []
    for y in range(H - 1, -1, -1):
        r = idx4[y]
        rr = np.append(r, 0) if W % 2 else r
        rows4.append(((rr[0::2] << 4) | rr[1::2]).astype(np.uint8).tobytes())
    put("bmp_pal4.bmp", bmp_by_hand(W, H, 4, padded(rows4, 4), pal16), "4-bit palette BMP")
    pal_small = [(i * 28, i * 20, 255 - i * 25) for i in range(10)]
    idx = (pic[:, :, 1] // 26).astype(np.uint8)          # 0..9
    put("bmp_pal8_short.bmp", bmp_by_hand(W, H, 8, padded([idx[y].tobytes() for y in range(H - 1, -1, -1)], 8),
                                          pal_small), "8-bit BMP, 10-colour palette")
    bad = idx.copy()
    bad[3, 5] = 200
    put("bmp_pal_index_past.bmp", bmp_by_hand(W, H, 8, padded([bad[y].tobytes() for y in range(H - 1, -1, -1)], 8),
                                              pal_small), "8-bit BMP with an index past its palette (bmp.c refuses)")
    # 16-bit: RGB555 by default, RGB565 by bit fields
    r5, g5, b5 = (pic[:, :, 0] >> 3).astype(np.uint16), (pic[:, :, 1] >> 3).astype(np.uint16), (pic[:, :, 2] >> 3).astype(np.uint16)
    v555 = (r5 << 10) | (g5 << 5) | b5
    put("bmp_rgb555.bmp", bmp_by_hand(W, H, 16, padded([v555[y].astype("<u2").tobytes() for y in range(H - 1, -1, -1)], 16)),
        "16-bit BMP, RGB555 (no bit fields)")
    v565 = (r5 << 11) | ((pic[:, :, 1] >> 2).astype(np.uint16) << 5) | b5
    rows565 = padded([v565[y].astype("<u2").tobytes() for y in range(H - 1, -1, -1)], 16)
    put("bmp_rgb565.bmp", bmp_by_hand(W, H, 16, rows565, compression=3, masks=(0xF800, 0x07E0, 0x001F)),
        "16-bit BMP, RGB565 bit fields after the header")
    a = alpha.astype(np.uint32)
    v32 = (a[:, :, 3] << 24) | (a[:, :, 0] << 16) | (a[:, :, 1] << 8) | a[:, :, 2]
    rows32 = b"".join(v32[y].astype("<u4").tobytes() for y in range(H - 1, -1, -1))
    put("bmp_v4_alpha.bmp", bmp_by_hand(W, H, 32, rows32, compression=3, header=108,
                                        masks=(0xFF0000, 0xFF00, 0xFF, 0xFF000000)),
        "32-bit BMP, V4 header with an alpha mask")
    v10 = ((a[:, :, 0] * 4) << 20) | ((a[:, :, 1] * 4) << 10) | (a[:, :, 2] * 4)
    put("bmp_10bit.bmp", bmp_by_hand(W, H, 32, b"".join(v10[y].astype("<u4").tobytes() for y in range(H - 1, -1, -1)),
                                     compression=3, header=56, masks=(0x3FF00000, 0xFFC00, 0x3FF, 0)),
        "32-bit BMP, 10-10-10 bit fields")
    # RLE8 and RLE4: runs, absolute runs, a delta, end of line, end of picture
    def rle8_rows(ix):
        out = bytearray()
        for y in range(H - 1, -1, -1):
            row = ix[y].tolist()
            x = 0
            while x < W:
                n = 1
                while x + n < W and row[x + n] == row[x] and n < 255:
                    n += 1
                if n >= 3 or W - x < 3:
                    out += bytes([n, row[x]])
                    x += n
                else:
                    k = min(5, W - x)
                    out += bytes([0, k]) + bytes(row[x:x + k]) + (b"\0" if k & 1 else b"")
                    x += k
            out += b"\0\0"
        return bytes(out[:-2]) + b"\0\1"
    blocky = (np.arange(W)[None, :] // 7 + np.arange(H)[:, None] // 5).astype(np.uint8) % 10
    put("bmp_rle8.bmp", bmp_by_hand(W, H, 8, rle8_rows(blocky), pal_small, compression=1), "8-bit RLE BMP")
    delta = bytes([4, 3, 0, 2, 5, 2, 6, 7, 0, 0, 2, 1]) + bytes([0, 1])
    put("bmp_rle8_delta.bmp", bmp_by_hand(W, H, 8, delta, pal_small, compression=1),
        "8-bit RLE BMP with a delta jump and unwritten pixels")
    rle4 = bytearray()
    for y in range(H):
        rle4 += bytes([W, 0x3A]) + b"\0\0" if y % 3 else bytes([0, 5, 0x12, 0x34, 0x50, 0]) + bytes([W - 5, 0x77]) + b"\0\0"
    rle4 += b"\0\1"
    put("bmp_rle4.bmp", bmp_by_hand(W, H, 4, bytes(rle4), pal16, compression=2), "4-bit RLE BMP")
    rle_cut = rle8_rows(blocky)
    put("bmp_rle8_cut.bmp", bmp_by_hand(W, H, 8, rle_cut[: len(rle_cut) // 2], pal_small, compression=1,
                                        size_image=len(rle_cut) // 2), "8-bit RLE BMP cut half way")
    full = pillow(pic, "BMP")
    put("bmp_cut.bmp", full[: len(full) // 2], "24-bit BMP cut half way (bmp.c refuses)")
    jpeg = io.BytesIO()
    Image.fromarray(pic).save(jpeg, "JPEG", quality=90)
    put("bmp_embedded_jpeg.bmp", bmp_by_hand(W, H, 0, jpeg.getvalue(), compression=4),
        "BMP holding a JPEG (BI_JPEG)")

    # -- TGA ----------------------------------------------------------------------------
    put("tga_rgb.tga", pillow(pic, "TGA"), "24-bit TGA (Pillow)")
    put("tga_rgb_rle.tga", pillow(pic, "TGA", compression="tga_rle"), "24-bit RLE TGA (Pillow)")
    put("tga_rgba.tga", pillow(alpha, "TGA"), "32-bit TGA with alpha (Pillow)")
    put("tga_rgba_rle.tga", pillow(alpha, "TGA", compression="tga_rle"), "32-bit RLE TGA with alpha (Pillow)")
    put("tga_grey.tga", pillow(grey, "TGA"), "8-bit grey TGA (Pillow)")
    put("tga_la.tga", pillow(alpha, "TGA", "LA"), "grey and alpha TGA (Pillow)")
    put("tga_pal.tga", pillow(pic, "TGA", "P"), "colour-mapped TGA (Pillow)")
    put("tga_pal_rle.tga", pillow(pic, "TGA", "P", compression="tga_rle"), "colour-mapped RLE TGA (Pillow)")
    put("tga_bottomright.tga", pillow(pic, "TGA", orientation=-1), "24-bit TGA, bottom-up (Pillow)")
    put("tga_codecs.tga", imagecodecs.tga_encode(pic), "24-bit TGA (imagecodecs)")
    bgr = pic[:, :, ::-1]
    put("tga_righttoleft.tga", tga_by_hand(W, H, 2, 24, bgr[:, ::-1].tobytes(), desc=0x30),
        "24-bit TGA stored right to left, top down")
    put("tga_rgb555.tga", tga_by_hand(W, H, 2, 16, v555.astype("<u2").tobytes(), desc=0x20),
        "16-bit TGA, RGB555, no alpha bit")
    v1555 = v555 | (((np.arange(W)[None, :] % 2) * np.ones((H, 1), int)).astype(np.uint16) << 15)
    put("tga_argb1555.tga", tga_by_hand(W, H, 2, 16, v1555.astype("<u2").tobytes(), desc=0x21),
        "16-bit TGA, one alpha bit in alternate columns")
    put("tga_rgbx32.tga", tga_by_hand(W, H, 2, 32, np.dstack([bgr, np.zeros((H, W), np.uint8) + 9]).tobytes(),
                                      desc=0x20), "32-bit TGA whose header gives no alpha bits")
    put("tga_clear32.tga", tga_by_hand(W, H, 2, 32, np.dstack([bgr, np.zeros((H, W), np.uint8)]).tobytes(),
                                       desc=0x28), "32-bit TGA, alpha clear everywhere")
    cmap16 = np.array([((i >> 3) << 10) | ((255 - i) >> 3 << 5) | (i % 32) for i in range(64)], "<u2").tobytes()
    put("tga_cmap16.tga", tga_by_hand(W, H, 1, 8, (idx + 20).tobytes(), cmap=cmap16, cmap_depth=16, origin=16,
                                      ident=b"hello"), "colour-mapped TGA, 16-bit map from index 16, an ID")
    raw = pillow(pic, "TGA", compression="tga_rle")
    put("tga_rle_cut.tga", raw[: len(raw) // 2], "RLE TGA cut half way (tga.c refuses)")
    put("tga_cut.tga", pillow(pic, "TGA")[:3000], "24-bit TGA cut short (tga.c refuses)")
    put("tga_padded.tga", pillow(pic[:4, :4], "TGA") + b"\0" * (1 << 21), "4 x 4 TGA followed by 2 MB")

    # -- PNM ----------------------------------------------------------------------------
    put("pnm_p6.ppm", pillow(pic, "PPM"), "P6 (Pillow)")
    put("pnm_p5.pgm", pillow(grey, "PPM"), "P5 (Pillow)")
    put("pnm_p4.pbm", pillow(grey, "PPM", "1"), "P4 (Pillow)")
    g16 = (grey.astype(np.uint16) * 257 + 3)
    put("pnm_p5_16.pgm", b"P5\n%d %d\n65535\n" % (W, H) + g16.astype(">u2").tobytes(), "P5, maxval 65535")
    put("pnm_p5_4095.pgm", b"P5 %d %d 4095\n" % (W, H) + (g16 >> 4).astype(">u2").tobytes(), "P5, maxval 4095")
    put("pnm_p6_1000.ppm", b"P6\n# a comment\n%d %d\n1000\n" % (W, H)
        + (pic.astype(np.uint16) * 1000 // 255).astype(">u2").tobytes(), "P6, maxval 1000 (two bytes a value)")
    put("pnm_p6_100.ppm", b"P6\n%d\t%d\r100\n" % (W, H) + (pic.astype(np.uint16) * 100 // 255).astype(np.uint8).tobytes(),
        "P6, maxval 100")
    put("pnm_p5_1.pgm", b"P5 %d %d 1\n" % (W, H) + (grey > 128).astype(np.uint8).tobytes(), "P5, maxval 1")

    def plain(magic, maxval, values, per_line=17, comments=False):
        lines = [magic, b"%d %d" % (W, H)] + ([b"%d" % maxval] if maxval else [])
        vals = [b"%d" % v for v in values.ravel().tolist()]
        for i in range(0, len(vals), per_line):
            lines.append(b" ".join(vals[i:i + per_line]) + (b" # values %d" % i if comments and i % 3 == 0 else b""))
        return b"\n".join(lines) + b"\n"

    put("pnm_p1.pbm", plain(b"P1", 0, (grey < 128).astype(np.uint8), 70), "P1 (plain bitmap)")
    p1 = b"P1\n%d %d\n" % (W, H) + b"".join(((grey[y] < 100).astype(np.uint8) + 48).tobytes() + b"\n" for y in range(H))
    put("pnm_p1_packed.pbm", p1, "P1 with no spaces between its digits")
    put("pnm_p2.pgm", plain(b"P2", 255, grey, comments=True), "P2 with comments")
    put("pnm_p2_300.pgm", plain(b"P2", 300, (grey.astype(int) * 300 // 255)), "P2, maxval 300 (Pillow's mode I)")
    put("pnm_p3.ppm", plain(b"P3", 255, pic), "P3")
    put("pnm_p3_15.ppm", plain(b"P3", 15, pic // 17, per_line=5), "P3, maxval 15")
    put("pnm_p3_big.ppm", plain(b"P3", 255, np.concatenate([pic] * 9, 0), per_line=40).replace(b"%d %d" % (W, H), b"%d %d" % (W, 9 * H), 1),
        "P3 over a megabyte (tokens across Pillow's blocks)")
    p6 = pillow(pic, "PPM")
    put("pnm_p6_cut.ppm", p6[: len(p6) // 2], "P6 cut half way (Pillow refuses)")
    put("pnm_p3_cut.ppm", plain(b"P3", 255, pic)[:5000], "P3 cut short")
    put("pnm_p3_badtoken.ppm", plain(b"P3", 255, pic).replace(b" 1", b" x", 1), "P3 with a token that is no number")
    put("pnm_p3_toolarge.ppm", plain(b"P3", 15, pic // 17).replace(b" 1", b" 99", 1), "P3 with a value over its maxval")
    put("pnm_maxval0.pgm", b"P5 4 4 0\n" + bytes(16), "P5 with maxval 0 (Pillow refuses)")

    # -- JPEG XL (imagecodecs' libjxl) ----------------------------------------------------
    enc = imagecodecs.jpegxl_encode
    put("jxl_lossless_rgb.jxl", enc(pic, lossless=True, effort=7), "lossless RGB JPEG XL")
    put("jxl_lossless_grey.jxl", enc(grey, lossless=True), "lossless grey JPEG XL")
    put("jxl_lossless_rgba.jxl", enc(alpha, lossless=True), "lossless RGBA JPEG XL, alpha ramp")
    put("jxl_lossless_box.jxl", enc(pic, lossless=True, usecontainer=True), "lossless RGB JPEG XL in its container")
    big = photo(np, 700, 1100, seed=18)
    put("jxl_lossless_groups.jxl", enc(big, lossless=True, effort=3), "lossless 1100 x 700 JPEG XL (many groups)")
    lossless = enc(pic, lossless=True)
    put("jxl_lossless_cut.jxl", lossless[: len(lossless) * 2 // 3], "lossless JPEG XL cut at two thirds")
    put("jxl_lossless_16.jxl", enc(pic.astype(np.uint16) * 257, lossless=True), "lossless 16-bit JPEG XL")
    put("jxl_lossless_linear.jxl", enc(pic, lossless=True, transfer=imagecodecs.JPEGXL.TRANSFER_FUNCTION.LINEAR),
        "lossless JPEG XL tagged linear")
    put("jxl_lossy.jxl", enc(pic, distance=1.0), "lossy JPEG XL (XYB), distance 1")
    put("jxl_lossy_alpha.jxl", enc(alpha, distance=2.0), "lossy RGBA JPEG XL")
    put("jxl_from_jpeg.jxl", imagecodecs.jpegxl_encode_jpeg(pillow(big, "JPEG", quality=85)),
        "a JPEG recompressed into JPEG XL (VarDCT, not XYB)")
    # P5-4: every sample type, depth and colour description libjxl gives
    J = imagecodecs.JPEGXL
    S, P3 = J.TRANSFER_FUNCTION.SRGB, J.PRIMARIES.P3
    unit, wide = pic.astype(np.float32) / 255, dict(primaries=J.PRIMARIES.BT2100)
    rgba = alpha.astype(np.float32) / 255
    levels = lambda a, bits: (a * (2**bits - 1) + 0.5).astype(np.uint8 if bits <= 8 else np.uint16)
    put("jxl_lossless_4.jxl", enc(levels(unit, 4), lossless=True, bitspersample=4, transfer=S), "lossless 4-bit JPEG XL")
    put("jxl_lossless_10.jxl", enc(levels(unit, 10), lossless=True, bitspersample=10, transfer=S), "lossless 10-bit JPEG XL")
    put("jxl_lossless_16_srgb.jxl", enc(levels(unit, 16), lossless=True, transfer=S), "lossless 16-bit JPEG XL tagged sRGB")
    put("jxl_lossless_la16.jxl", enc(levels(rgba[..., 2:], 16), lossless=True), "lossless 16-bit grey JPEG XL with alpha, linear")
    put("jxl_lossless_half.jxl", enc(unit.astype(np.float16), lossless=True), "lossless half-float JPEG XL, linear")
    put("jxl_lossless_float.jxl", enc(unit * 1.2 - 0.1, lossless=True), "lossless float JPEG XL, linear, past 0 and 1")
    put("jxl_lossless_float_rgba.jxl", enc(rgba, lossless=True, transfer=S), "lossless float RGBA JPEG XL tagged sRGB")
    put("jxl_lossless_p3.jxl", enc(pic, lossless=True, primaries=P3), "lossless Display P3 JPEG XL: its profile travels")
    put("jxl_lossless_grey_gamma.jxl", enc(grey, lossless=True, gamma=1 / 1.8), "lossless grey JPEG XL of gamma 1.8")
    put("jxl_lossless_pq.jxl", enc(levels(unit, 10), lossless=True, bitspersample=10, transfer=J.TRANSFER_FUNCTION.PQ, **wide),
        "lossless HDR (PQ) JPEG XL: its numbers as they are")
    put("jxl_lossless_planar.jxl", enc(pic.transpose(2, 0, 1), lossless=True, planar=True, photometric="GRAY"),
        "lossless grey JPEG XL with two further channels")
    put("jxl_lossless_anim.jxl", enc(np.stack([pic, pic[::-1], pic[:, ::-1]]), lossless=True), "animated JPEG XL: its first frame")
    put("jxl_lossless_1x1.jxl", enc(pic[:1, :1], lossless=True), "1 x 1 JPEG XL")
    put("jxl_lossy_grey.jxl", enc(grey, distance=1.0), "lossy grey JPEG XL")
    put("jxl_lossy_p3_10.jxl", enc(levels(unit, 10), distance=1.0, bitspersample=10, transfer=S, primaries=P3),
        "lossy 10-bit Display P3 JPEG XL: libjxl makes it sRGB")
    put("jxl_lossy_float.jxl", enc(rgba, distance=1.0), "lossy float RGBA JPEG XL, linear")
    put("jxl_lossy_pq.jxl", enc(levels(unit, 10), distance=1.0, bitspersample=10, transfer=J.TRANSFER_FUNCTION.PQ, **wide),
        "lossy HDR (PQ) JPEG XL")
    put("jxl_lossy_hlg.jxl", enc(levels(unit, 10), distance=1.0, bitspersample=10, transfer=J.TRANSFER_FUNCTION.HLG, **wide),
        "lossy HDR (HLG) JPEG XL")
    put("jxl_lossy_anim.jxl", enc(np.stack([big, big[::-1]]), distance=1.0), "animated lossy JPEG XL of several groups")
    for turn in (3, 6, 7):
        exif = Image.Exif()
        exif[0x0112] = turn
        put(f"jxl_from_jpeg_turn{turn}.jxl", imagecodecs.jpegxl_encode_jpeg(pillow(big, "JPEG", quality=85, exif=exif)),
            f"a JPEG with EXIF orientation {turn} recompressed into JPEG XL")

    # -- GIF and WebP (libvips in Python) -------------------------------------------------
    put("gif_photo.gif", pillow(pic, "GIF"), "GIF of a photo (Pillow, adaptive palette)")
    put("gif_grey.gif", pillow(grey, "GIF"), "grey GIF (Pillow)")
    put("gif_interlaced.gif", pillow(pic, "GIF", interlace=True), "interlaced GIF (Pillow)")
    pmode = Image.fromarray(pic).convert("P", palette=Image.Palette.ADAPTIVE, colors=64)
    blob = io.BytesIO()
    pmode.save(blob, "GIF", transparency=0)
    put("gif_transparent.gif", blob.getvalue(), "GIF with a transparent palette entry")
    frames = [Image.fromarray(photo(np, H, W, seed=s)).convert("P") for s in (30, 31, 32)]
    blob = io.BytesIO()
    frames[0].save(blob, "GIF", save_all=True, append_images=frames[1:], duration=100, loop=0)
    put("gif_animated.gif", blob.getvalue(), "three-frame GIF (the first is shown)")
    anim = blob.getvalue()
    put("gif_animated_cut.gif", anim[: len(anim) * 5 // 6], "three-frame GIF cut in its last frame")
    small_frame = Image.fromarray(pic[:20, :30]).convert("P")
    blob = io.BytesIO()
    small_frame.save(blob, "GIF")
    sf = bytearray(blob.getvalue())
    sf[6:10] = struct.pack("<HH", W, H)          # a screen bigger than the frame
    put("gif_small_frame.gif", bytes(sf), "GIF whose only frame covers part of its screen")
    from _util import rgb_profile
    put("webp_icc.webp", pillow(pic, "WEBP", quality=85, icc_profile=rgb_profile("Adobe RGB (1998)", "adobe", 2.2)),
        "lossy WebP with an Adobe RGB profile")
    turned = Image.Exif()
    turned[0x0112] = 6
    put("webp_exif.webp", pillow(pic, "WEBP", quality=85, exif=turned.tobytes()), "lossy WebP with EXIF orientation 6")
    g = pillow(pic, "GIF")
    put("gif_cut.gif", g[: len(g) // 2], "GIF cut half way")
    put("webp_lossless.webp", pillow(pic, "WEBP", lossless=True), "lossless WebP (Pillow)")
    put("webp_lossless_alpha.webp", pillow(alpha, "WEBP", lossless=True), "lossless WebP with alpha (Pillow)")
    put("webp_lossy.webp", pillow(pic, "WEBP", quality=85), "lossy WebP (Pillow)")
    put("webp_lossy_alpha.webp", pillow(alpha, "WEBP", quality=85), "lossy WebP with alpha (Pillow)")
    put("webp_lossy_odd.webp", pillow(photo(np, 37, 53, seed=33), "WEBP", quality=70), "lossy WebP of odd size")
    w = pillow(pic, "WEBP", quality=85)
    put("webp_cut.webp", w[: len(w) // 2], "lossy WebP cut half way")



def gif_parts(blob):
    """(the header with its global colour table, the image descriptor's
    offset, the offset of the LZW code size) of a GIF Pillow wrote."""
    flags = blob[10]
    at = 13 + (3 << ((flags & 7) + 1) if flags & 0x80 else 0)
    head = blob[:at]
    while blob[at] == 0x21:                     # extensions: label, sub-blocks
        at += 2
        while blob[at]:
            at += blob[at] + 1
        at += 1
    assert blob[at] == 0x2C, "no image descriptor where expected"
    lzw = at + 10 + (3 << ((blob[at + 9] & 7) + 1) if blob[at + 9] & 0x80 else 0)
    return head, at, lzw


def gif_lzw_literals(min_size, values, trick=None):
    """GIF LZW codes of code size `min_size` for `values`: literals only,
    with a clear before the width would pass `min_size + 2` bits; with
    `trick`, "clear, end, clear" before value `trick`, then the rest (the
    gif crate and libnsgif end the frame at that end code; Pillow, fed more
    of the file, reads on past it)."""
    clear = 1 << min_size
    out, state = bytearray(), {"acc": 0, "n": 0, "width": min_size + 1, "entry": clear + 2, "first": True}

    def put(code):
        s = state
        s["acc"] |= code << s["n"]
        s["n"] += s["width"]
        while s["n"] >= 8:
            out.append(s["acc"] & 255)
            s["acc"] >>= 8
            s["n"] -= 8
        if code == clear:
            s["width"], s["entry"], s["first"] = min_size + 1, clear + 2, True
        elif code != clear + 1:
            if s["first"]:
                s["first"] = False
            elif s["entry"] < 4096:         # the decoder's table grows; its width at 2^width - 1
                if s["entry"] == (1 << s["width"]) - 1 and s["width"] < 12:
                    s["width"] += 1
                s["entry"] += 1

    put(clear)
    for i, v in enumerate(values):
        if i == trick:
            put(clear)
            put(clear + 1)
            put(clear)
        if state["width"] > min_size + 2:
            put(clear)
        put(int(v))
    put(clear + 1)
    if state["n"]:
        out.append(state["acc"] & 255)
    return bytes(out)


def gif_one_frame(w, h, table, min_size, codes, transparent=None, interlaced=False):
    """A GIF89a of one `w` x `h` frame at (0, 0): the global colour table
    `table` (a list of (r, g, b), a power of 2 long), a graphic control
    extension when `transparent` is an index, LZW `codes`."""
    k = (len(table) - 1).bit_length() - 1
    g = bytearray(b"GIF89a") + struct.pack("<HHBBB", w, h, 0x80 | max(k, 0), 0, 0)
    g += b"".join(bytes(c) for c in table)
    if transparent is not None:
        g += bytes([0x21, 0xF9, 4, 1, 0, 0, transparent, 0])
    g += b"\x2c" + struct.pack("<HHHHB", 0, 0, w, h, 0x40 if interlaced else 0) + bytes([min_size])
    for i in range(0, len(codes), 255):
        block = codes[i:i + 255]
        g += bytes([len(block)]) + block
    return bytes(g + b"\x00\x3b")


def make_small_p56(put, np, Image, imagecodecs):
    """P5-6 (PHASE5_DESIGN 4.6, 4.7): the headerless DIB of each header size
    Pillow takes, a BMP holding a PNG, the GIF cases libvips and Pillow read
    or refuse their own way (the canvas, a damaged first frame, no frame),
    and TGA files Pillow reads after imagecodecs gives up."""
    def pillow(picture, fmt, mode=None, **kw):
        blob = io.BytesIO()
        im = Image.fromarray(picture)
        if mode:
            im = im.convert(mode)
        im.save(blob, fmt, **kw)
        return blob.getvalue()

    H, W = 45, 61
    pic = photo(np, H, W, seed=56)

    # -- headerless DIBs (formats.identify: "pillow"; Pillow's DIB reader) ----------------------
    def stride_rows(rows, bits):
        stride = (W * bits + 31) // 32 * 4
        return b"".join(bytes(r) + b"\0" * (stride - len(r)) for r in rows)

    bgr_rows = stride_rows([pic[y, :, ::-1].tobytes() for y in range(H - 1, -1, -1)], 24)
    pal = [(i * 21, 255 - i * 20, (i * 61) % 256) for i in range(12)]
    idx = (pic[:, :, 0].astype(int) * 12 // 256).astype(np.uint8)
    idx_rows = stride_rows([idx[y].tobytes() for y in range(H - 1, -1, -1)], 8)
    v = ((pic[:, :, 0] >> 3).astype(np.uint16) << 11) | ((pic[:, :, 1] >> 2).astype(np.uint16) << 5) | (pic[:, :, 2] >> 3)
    rows565 = stride_rows([v[y].astype("<u2").tobytes() for y in range(H - 1, -1, -1)], 16)
    for header, bits, rows, palette, comp, masks, what in (
            (12, 24, bgr_rows, None, 0, None, "24-bit"),
            (40, 8, idx_rows, pal, 0, None, "8-bit palette"),
            (52, 16, rows565, None, 3, (0xF800, 0x07E0, 0x001F, 0), "16-bit RGB565 bit fields"),
            (56, 24, bgr_rows, None, 0, None, "24-bit"),
            (64, 8, idx_rows, pal, 0, None, "8-bit palette"),
            (108, 24, bgr_rows, None, 0, None, "24-bit"),
            (124, 16, rows565, None, 3, (0xF800, 0x07E0, 0x001F, 0), "16-bit RGB565 bit fields")):
        blob = bmp_by_hand(W, H, bits, rows, palette, compression=comp, header=header, masks=masks)[14:]
        put(f"dib_hs{header}.dib", blob, f"headerless DIB, {header}-byte header, {what} (Pillow's DIB reader)")

    # -- BMP holding a PNG (BI_PNG: imagecodecs reads the PNG) ----------------------------------
    put("bmp_embedded_png.bmp", bmp_by_hand(W, H, 0, pillow(pic, "PNG"), compression=5), "BMP holding a PNG (BI_PNG)")

    # -- GIF: libvips (libnsgif) first, then Pillow, then libvips without fail_on ---------------
    g = pillow(pic, "GIF")
    head, desc, lzw = gif_parts(g)
    put("gif_noframe.gif", head + b";", "GIF with a palette and no frame (no reader reads it)")
    bad = bytearray(g)
    bad[lzw + 40:lzw + 60] = b"\xff" * 20
    put("gif_badcode.gif", bytes(bad), "GIF whose first frame has a code past the table (libvips and Pillow refuse)")
    put("gif_cut_start.gif", g[:lzw + 100], "GIF cut in its first sub-block (nothing of the picture comes through)")
    put("gif_garbage_before.gif", g[:desc] + b"\x99" + g[desc:],
        "GIF with a stray byte before its frame (libnsgif finds no frame; Pillow skips it)")
    put("gif_junk_after.gif", g[:-1] + b"\x99" + bytes(12) + b";",
        "GIF with junk after its frame (libvips warns: Invalid frame data)")
    small = pillow(pic[:20, :30], "GIF")
    head, desc, _ = gif_parts(small)
    ed = bytearray(small)
    ed[6:10] = struct.pack("<HH", 640, 480)              # an editor's screen size: libnsgif takes the frame's
    ed[desc + 1:desc + 5] = struct.pack("<HH", 5, 7)
    put("gif_editor_screen.gif", bytes(ed), "GIF of a 640 x 480 screen with a 30 x 20 frame at (5, 7)")
    small_t = io.BytesIO()
    Image.fromarray(pic[:20, :30]).convert("P").save(small_t, "GIF", transparency=0)
    st = bytearray(small_t.getvalue())
    head, desc, _ = gif_parts(bytes(st))
    st[6:10] = struct.pack("<HH", W, H)
    st[desc + 1:desc + 5] = struct.pack("<HH", 9, 4)
    put("gif_small_frame_t.gif", bytes(st), "GIF whose transparent frame covers part of its screen")

    # P5-6 review: "clear, end, clear" in the LZW after some rows, the rest after it, the file over
    # 64 KB. The gif crate shows the bands above the end code; libnsgif's decode fails there (Invalid
    # frame data); Pillow, fed 65536 bytes at a time, reads on, and Python's _load_again puts its
    # whole picture in place of the rows shown. Pillow colours index 2 of a 2-entry table black,
    # libvips PAGE (4 bands, a transparent index) or black (3 bands); a grey-ramp table is L to Pillow.
    gw, gh = 128, 512
    ones_twos = [1 if i % 3 == 0 else 2 for i in range(gw * gh)]
    two = [(200, 0, 0), (0, 200, 0)]
    for name, table, transparent, interlaced, rows, note in (
            ("gif_eoi_past_table.gif", two, 0, False, 200, "index 2 past a 2-entry table, transparent index"),
            ("gif_eoi_past_table_interlaced.gif", two, 0, True, 400,
             "interlaced; index 2 past a 2-entry table, transparent index"),
            ("gif_eoi_grey_ramp.gif", [(0, 0, 0), (1, 1, 1)], None, False, 200,
             "index 2 past a grey-ramp table (Pillow: mode L)")):
        blob = gif_one_frame(gw, gh, table, 8, gif_lzw_literals(8, ones_twos, rows * gw), transparent, interlaced)
        assert len(blob) > 65536 + 64, len(blob)
        put(name, blob, f"GIF {gw} x {gh} whose LZW ends after {rows} rows (file order) and goes on: {note}")

    # P5-6 review: BMPs holding the JPEG kinds the engine's JPEG road leaves for libjpeg-turbo (P5-7,
    # PHASE5_DESIGN 4.8); imagecodecs reads them all.
    put("bmp_embedded_jpeg_cmyk.bmp", bmp_by_hand(W, H, 0, _cmyk(Image, pic), compression=4),
        "BMP holding a CMYK JPEG (Pillow, Adobe APP14)")
    put("bmp_embedded_jpeg_12bit.bmp",
        bmp_by_hand(W, H, 0, imagecodecs.jpeg8_encode(pic.astype(np.uint16) * 16 + 7, level=90, bitspersample=12),
                    compression=4), "BMP holding a 12-bit JPEG (imagecodecs)")
    put("bmp_embedded_jpeg_lossless.bmp",
        bmp_by_hand(W, H, 0, imagecodecs.jpeg8_encode(pic, lossless=True), compression=4),
        "BMP holding a lossless JPEG, SOF3 (imagecodecs)")

    # -- TGA: Pillow after imagecodecs ("far bigger" than its header) ---------------------------
    pad = b"\0" * (1 << 21)
    put("tga_rle_padded.tga", pillow(pic, "TGA", compression="tga_rle") + pad, "RLE TGA followed by 2 MB (Pillow reads it)")
    bgr = pic[:, :, ::-1].reshape(-1, 3)
    across = bytearray()
    for at in range(0, W * H, 9):                        # packets of 9 pixels, across the lines
        n = min(9, W * H - at)
        across += bytes([n - 1]) + bgr[at:at + n].tobytes()
    put("tga_rle_across.tga", tga_by_hand(W, H, 10, 24, bytes(across), desc=0x20) + pad,
        "RLE TGA whose packets run across lines, followed by 2 MB (Pillow refuses)")


def make_webp_p5(put, np, Image):
    """P5-5 review: WebP files for the native decoder's other paths, each
    against what Python (libvips, libwebp) makes of it.

    - One lossy picture of 7 x 21 macroblocks (Pillow, as every file libwebp's
      encoder writes: the normal loop filter, sharpness 0, no loop-filter
      deltas, segment values absolute, one token partition), and the same
      frame with its header rewritten (vp8_rewrite): the simple filter,
      sharpness above 0, filter level 0, loop-filter deltas, segment values
      relative to the frame's, and its tokens dealt into 2, 4 and 8
      partitions. (With absolute segment values the frame's own level counts
      only as 0 or not: libwebp's VP8ParseProba/PrecomputeFilterStrengths.)
    - Pictures one macroblock wide or tall (the ring of rows and the
      wavefront at their edges), one with alpha, and one pixel.
    - VP8X stills whose alpha flag and lossless bitstream's alpha bit
      disagree (libvips goes by the flag, WEBP_FF_FORMAT_FLAGS), and files
      whose first chunk Pillow's WebP reader does not take (its `_accept`):
      Python's words for those name the file."""
    def pillow(picture, **kw):
        blob = io.BytesIO()
        Image.fromarray(picture).save(blob, "WEBP", **kw)
        return blob.getvalue()

    def decoded(blob):
        with Image.open(io.BytesIO(blob)) as img:
            return np.asarray(img.convert("RGB"))

    tables = vp8_tables()
    tall = pillow(photo(np, 330, 100, seed=34), quality=80)
    ((tag, vp8),) = webp_chunks(tall)
    assert tag == b"VP8 "
    put("webp_vp8_tall.webp", tall, "lossy WebP of 7 x 21 macroblocks (Pillow): normal loop filter, one partition")
    unchanged = decoded(webp_file([(b"VP8 ", vp8_rewrite(vp8, tables))]))
    assert (unchanged == decoded(tall)).all(), "vp8_rewrite changed a frame it was asked to leave as it is"
    seen = [unchanged]
    for name, change, note in (
            ("simple", dict(simple=1), "the simple loop filter"),
            ("simple_sharp5", dict(simple=1, sharp=5), "the simple loop filter, sharpness 5"),
            ("sharp4", dict(sharp=4), "the normal loop filter, sharpness 4"),
            ("sharp7", dict(sharp=7), "the normal loop filter, sharpness 7"),
            ("level0", dict(level=0), "filter level 0 (no loop filter)"),
            ("deltas", dict(deltas=[6, None, None, None, -9, None, None, None]),
             "loop-filter deltas: intra frame +6, B_PRED -9"),
            ("deltas_neg", dict(deltas=[-30, 5, None, 7, 12, None, -3, None]),
             "loop-filter deltas: intra frame -30 (most macroblocks at level 0), B_PRED +12"),
            ("simple_deltas", dict(simple=1, deltas=[10, None, None, None, -20, None, None, None]),
             "the simple loop filter with deltas: intra frame +10, B_PRED -20"),
            ("seg_relative", dict(seg_relative=True), "segment quantisers and filter levels relative to the frame's")):
        blob = webp_file([(b"VP8 ", vp8_rewrite(vp8, tables, **change))])
        px = decoded(blob)
        assert not any((px == s).all() for s in seen), f"webp_vp8_{name}: decodes as another fixture of these does"
        seen.append(px)
        put(f"webp_vp8_{name}.webp", blob, f"webp_vp8_tall's frame rewritten: {note}")
    for n in (2, 4, 8):
        blob = webp_file([(b"VP8 ", vp8_rewrite(vp8, tables, parts=n))])
        assert (decoded(blob) == unchanged).all(), f"webp_vp8_parts{n}: the tokens changed"
        put(f"webp_vp8_parts{n}.webp", blob, f"webp_vp8_tall's tokens dealt into {n} partitions (row y into y % {n})")

    put("webp_lossy_16x300.webp", pillow(photo(np, 300, 16, seed=35), quality=80),
        "lossy WebP one macroblock wide, 19 rows")
    put("webp_lossy_300x16.webp", pillow(photo(np, 16, 300, seed=36), quality=80),
        "lossy WebP one macroblock tall, 19 columns")
    ramp = (np.arange(300)[:, None] * 255 // 299 * np.ones((1, 16), int)).astype(np.uint8)
    put("webp_lossy_alpha_16x300.webp", pillow(np.dstack([photo(np, 300, 16, seed=37), ramp]), quality=80),
        "lossy WebP with alpha (ALPH, a ramp down the rows), one macroblock wide")
    put("webp_lossy_1x1.webp", pillow(photo(np, 1, 1, seed=38), quality=80), "lossy WebP of one pixel")
    see_through = np.dstack([photo(np, 60, 90, seed=40), np.add.outer(np.arange(60) * 3, np.arange(90)).astype(np.uint8)])
    kept = webp_chunks(pillow(see_through, quality=80))
    for method, how in enumerate(("not filtered", "filtered from the left", "filtered from above", "filtered from both")):
        put(f"webp_lossy_alpha_plain{method}.webp",
            webp_file([(tag, moving.plain_alpha(np, see_through[:, :, 3], method) if tag == b"ALPH" else data) for tag, data in kept]),
            f"lossy WebP with alpha that is not compressed, {how}")

    H, W = 45, 61
    rgba = np.dstack([photo(np, H, W, seed=39),
                      (np.arange(W)[None, :] * 255 // (W - 1) * np.ones((H, 1), int)).astype(np.uint8)])
    ((tag, vp8l),) = webp_chunks(pillow(rgba, lossless=True))
    assert tag == b"VP8L" and (int.from_bytes(vp8l[1:5], "little") >> 28) & 1, "Pillow's VP8L has no alpha bit"
    bit_off = vp8l[:1] + (int.from_bytes(vp8l[1:5], "little") & ~(1 << 28)).to_bytes(4, "little") + vp8l[5:]

    def vp8x(flags):
        return b"VP8X", bytes([flags, 0, 0, 0]) + (W - 1).to_bytes(3, "little") + (H - 1).to_bytes(3, "little")

    put("webp_x_vp8l_bit_noflag.webp", webp_file([vp8x(0), (b"VP8L", vp8l)]),
        "VP8X without the alpha flag, a lossless image with its alpha bit (libvips: 3 bands)")
    put("webp_x_vp8l_flag_nobit.webp", webp_file([vp8x(0x10), (b"VP8L", bit_off)]),
        "VP8X with the alpha flag, a lossless image without its alpha bit (libvips: 4 bands)")
    chunks = webp_chunks(pillow(rgba, quality=85))
    alph = next(c for c in chunks if c[0] == b"ALPH")
    lossy = next(c for c in chunks if c[0] == b"VP8 ")
    put("webp_junk_first.webp", webp_file([(b"JUNK", b"abcd"), lossy]),
        "a JUNK chunk before the image (refused by libwebp; Pillow can't identify it)")
    put("webp_alph_first.webp", webp_file([alph, lossy]),
        "ALPH, then VP8, no VP8X (refused by libwebp; Pillow can't identify it)")


# An AV1 picture of 90 x 66 pixels in three spatial layers (0 at half the size,
# 1 whole and coarse, 2 whole and fine), written by layers.c beside this file.
AV1_LAYERS = """
    EgAKDwAnAQGAgEBAzWYJtfMQgDYAZxIBYggCyAILQAGmjAChLgCAtVc1JSglgcyTgN5Gc9Fy/WyqkvObNHU2FfqbVfD8nthOUo/Z7KY/
    nIuLC0QRYTzFfurvJ6BadqdcpBCC71M+ldo80BpCGdmfg3LULS+pT0Oe0tbPP2AKDwAnAQGAgEBAzWYJtfMQgDYI4QIQAI8gGGEECTrg
    CN0rVxbeWv0IYH9xKS4LeVz7w2vM5ryOQ8ASSdia7DYeys0Mwobb5TDcMvSPcGOzDy6gkC8cPkEDLrPLUpBpkhmxzNjhXd6wSpIZ75uv
    Irauvkp29qEsdjaHl4Rjf8IS7YqgwfhjVD1Xt+dF2POkPVMfJewHrwZbEScCgvDMwi3N5WoVspLe75xijrUtRjKBNCXmHa7KeUnVpBnr
    yH3xNV+VD4CJHZCFK1w6vMDcuwyES6gfwvSYv8hQx7kL+L6JhbScOMNKQxCkdjzt+F3Qz4/DMRGScIQhETP9ketayv0/k4CVI+YQJVvi
    r/NL3rz0SO4u9Zr3RHqOessl0XXcu0ScGsiuxyNzX8v7chEDhL7Eic5lSG5yPfPnCbZQXGEs73qoFPM7nSqpEvPQtpebBD8nSkrZTCpJ
    n7AzVFurovUYYni50CTRhIjx84TRMZc5ITS+pCJTmDYQrwIwA8CAAABGhAAYYQQIQuAiAKAAxQjuAXf3C8ck6NZ+KLGTSTgCp1MCK29g
    wFTQ5QKu48v/oUtNzTHl7u+wxHGfbQ4O9Z2ZOdgGlSb5lTm2SOkQJC1y0hqygf5EFLF3iCz8WWI8I7Jg++AcxGXnlopgKVsNVcRGkhx4
    KFH11LnG+Gl7c+F6DBDAwVc5uq8i4CfevEWWWv5zcSqev+k0ZZYP/heqyf7GcUt8LuP/BAXO1CgRpD0D03nwOhd3n0yXdWVTZFa1rHID
    dGe7kdyEWZ4YDGUZBnEnhvoBX/gqlWD0Izp3tlTUxKr5e95YblIVy2I6+H5N+Tv40L5y4HZqMgcqvS38tnXNFRA21IdOSILp54LMfqT6
    ckZwpXBDcdH0psGJSaqJxINdkWalF5A1BOg=
"""


def make_avif_p53(put, np, Image, imagecodecs, adobe):
    """P5-3: AVIF files of every layout, depth, matrix and range, with
    transparency, turns, crops, grids, sequences, profiles and film grain,
    each against what Python (libavif, dav1d) makes of it. imagecodecs and
    Pillow write the pictures; the boxes neither writes are added after
    (heif_edit.py). dfv_engine's tests/avif.rs has the marks: within 2
    levels, exact where no matrix is needed (`avif_lossless*`, `avif_grey*`),
    and three files Python itself is further off (GATE1 1.4 item 33)."""
    import heif_edit as he

    H, W = 149, 203                             # halved chroma ends inside a pair both ways
    pic = photo(np, H, W, seed=60)
    ramp = np.tile(np.arange(W) * 255 // (W - 1), (H, 1)).astype(np.uint8)
    grey = (pic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8)

    def wide(p, bits):
        """8-bit samples in `bits`, their upper bits again below."""
        return (p.astype(np.uint16) << (bits - 8)) | (p >> (16 - bits))

    def enc(p, bits=8, layout="444", level=80, **kw):
        p = p if bits == 8 else wide(p, bits)
        return imagecodecs.avif_encode(p, level=level, speed=8, bitspersample=bits, pixelformat="yuv" + layout, **kw)

    def pillow(p, **kw):
        blob = io.BytesIO()
        Image.fromarray(p).save(blob, "AVIF", **{"quality": 80, "speed": 8, **kw})
        return blob.getvalue()

    def said(blob, **change):
        """`blob` with other words in its `nclx` than its stream's."""
        at = blob.index(b"colrnclx") + 8
        words = dict(zip(("primaries", "transfer", "matrix", "full"), struct.unpack(">HHHB", blob[at:at + 7])))
        words.update(change)
        return blob[:at] + struct.pack(">HHHB", *words.values()) + blob[at + 7:]

    for layout in ("420", "422", "444"):
        put(f"avif_{layout}.avif", enc(pic, layout=layout), f"8-bit 4:{layout[1]}:{layout[2]}, full range, BT.601 (libavif)")
    put("avif_grey.avif", enc(grey, layout="400"), "8-bit grey (monochrome)")
    put("avif_grey_12.avif", enc(grey, bits=12, layout="400"), "12-bit grey")
    put("avif_grey_limited.avif", said(enc(grey, layout="400"), full=0), "8-bit grey, limited range by its nclx")
    for bits, layout in ((10, "420"), (10, "444"), (12, "420"), (12, "422")):
        put(f"avif_{bits}_{layout}.avif", enc(pic, bits=bits, layout=layout), f"{bits}-bit 4:{layout[1]}:{layout[2]}")
    for bits in (8, 10, 12):
        put("avif_lossless" + ("" if bits == 8 else f"_{bits}") + ".avif", enc(pic, bits=bits, level=100),
            f"{bits}-bit lossless: red, green and blue as they are (identity matrix)")
    put("avif_limited_420.avif", pillow(pic, range="limited"), "8-bit 4:2:0, limited range (Pillow)")
    put("avif_limited_444.avif", pillow(pic, range="limited", subsampling="4:4:4"), "8-bit 4:4:4, limited range (Pillow)")
    put("avif_limited_10.avif", said(enc(pic, bits=10, layout="420"), full=0),
        "10-bit 4:2:0, limited range by its nclx alone (the stream says full: the nclx counts)")
    for name, primaries, transfer, matrix, bits in (
            ("709", 1, 13, 1, 8), ("2020", 9, 13, 9, 8), ("ycgco", 1, 13, 8, 8), ("derived", 12, 13, 12, 8),
            ("240m", 1, 13, 7, 8), ("p3", 12, 13, 6, 8), ("pq", 9, 16, 9, 10), ("hlg", 9, 18, 9, 10)):
        put(f"avif_{name}.avif", enc(pic, bits=bits, primaries=primaries, transfer=transfer, matrix=matrix),
            f"{bits}-bit 4:4:4, primaries {primaries}, transfer {transfer}, matrix {matrix}"
            + (" (shown as Python shows it, as if the curve were sRGB's)" if transfer in (16, 18) else ""))
    put("avif_icc.avif", enc(pic, layout="420", iccprofile=adobe), "8-bit 4:2:0 with an Adobe RGB profile")
    rgba = np.dstack([pic, ramp])
    put("avif_alpha.avif", enc(rgba), "8-bit 4:4:4 with transparency, a ramp across")
    put("avif_alpha_420.avif", enc(rgba, layout="420"), "8-bit 4:2:0 with transparency")
    put("avif_alpha_10.avif", enc(rgba, bits=10, layout="420"), "10-bit 4:2:0 with transparency")
    put("avif_grey_alpha.avif", enc(np.dstack([grey, ramp]), layout="400"), "8-bit grey with transparency")
    put("avif_alpha_prem.avif", pillow(rgba, alpha_premultiplied=True),
        "8-bit 4:2:0, colours multiplied by the transparency (`prem`): libavif divides them in 8 bits first")
    for turn in range(2, 9):
        exif = Image.Exif()
        exif[0x0112] = turn
        put(f"avif_turn{turn}.avif", pillow(pic, exif=exif.tobytes()), f"irot and imir for EXIF orientation {turn} (Pillow)")
    still = enc(pic, layout="420")
    put("avif_clap.avif", he.add_properties(still, [he.clap((101, 1), (80, 1), (1, 1), (-5, 2)), he.irot(1)]),
        "cropped to 101 x 80 from (52, 32) (`clap`), then turned: Python leaves the crop out")
    put("avif_clap_half.avif", he.add_properties(still, [he.clap((100, 1), (80, 1))]),
        "a crop that starts between two pixels: left out, as Python leaves out every crop")
    whole = photo(np, 240, 390, seed=61)        # 3 x 2 tiles of 136 x 128, cut off on the right and below
    padded = np.pad(whole, ((0, 16), (0, 18), (0, 0)), mode="edge")
    cut = [np.ascontiguousarray(padded[y:y + 128, x:x + 136]) for y in (0, 128) for x in (0, 136, 272)]
    veil = [np.tile(np.arange(x, x + 136) * 255 // 407, (128, 1)).astype(np.uint8) for _ in (0, 1) for x in (0, 136, 272)]
    tiles, veils = [enc(c, layout="420") for c in cut], [enc(v, layout="400") for v in veil]
    put("avif_grid.avif", he.grid_file(tiles, 3, 390, 240), "a grid of 3 x 2 tiles, 4:2:0")
    put("avif_grid_10.avif", he.grid_file([enc(c, bits=10, layout="422") for c in cut], 3, 390, 240), "likewise, 10-bit 4:2:2")
    put("avif_grid_irot.avif", he.grid_file(tiles, 3, 390, 240, props=[he.irot(1), he.imir(0)]), "likewise, turned and mirrored")
    put("avif_grid_alpha.avif", he.grid_file(tiles, 3, 390, 240, alpha=veils), "likewise, with a grid of transparency")
    put("avif_grid_tile_alpha.avif", he.grid_file(tiles, 3, 390, 240, alpha=veils, alpha_by_tile=True),
        "likewise, with transparency tile by tile")
    moving = dict(save_all=True, append_images=[Image.fromarray(pic[:, ::-1].copy())])
    put("avif_seq.avif", pillow(pic, **moving), "a sequence of two pictures (`avis`): the first")
    put("avif_seq_alpha.avif", pillow(rgba, save_all=True, append_images=[Image.fromarray(rgba[:, ::-1].copy())]),
        "a sequence with a track of transparency")
    grain = dict(quality=60, advanced=(("film-grain-test", "1"),))
    put("avif_grain.avif", pillow(pic, subsampling="4:4:4", **grain), "film grain, 4:4:4")
    put("avif_grain_420.avif", pillow(pic, **grain), "film grain, 4:2:0")
    layers = he.with_data(enc(np.zeros((66, 90, 3), np.uint8), layout="420"), base64.b64decode(AV1_LAYERS))
    put("avif_layers.avif", layers, "a picture in three layers: the best, the third")
    put("avif_layer1.avif", he.add_properties(layers, [he.lsel(1)]), "likewise, naming the second (`lsel`), of the same size")
    put("avif_layer0.avif", he.add_properties(layers, [he.lsel(0)]),
        "likewise, naming the first, of half the size: made as large as the picture")
    put("avif_1x1.avif", enc(pic[:1, :1], layout="420"), "one pixel, 4:2:0")
    put("avif_1x37.avif", enc(np.ascontiguousarray(pic[40:77, 100:101]), layout="420"), "one pixel wide, 4:2:0")
    put("avif_37x2.avif", enc(np.ascontiguousarray(pic[40:42, 100:137]), layout="420"), "two rows, 4:2:0")


def jp2_box(kind, body):
    return struct.pack(">I4s", len(body) + 8, kind) + body


def jp2_file(stream, w, h, comps, bits=8, colr=b"", extra=b""):
    """A .jp2 by hand around a bare codestream; `colr`: the body of its colour
    box, None for a file without one."""
    ihdr = jp2_box(b"ihdr", struct.pack(">IIHBBBB", h, w, comps, bits - 1, 7, 0, 0))
    said = b"" if colr is None else jp2_box(b"colr", colr or b"\1\0\0" + struct.pack(">I", 16 if comps >= 3 else 17))
    header = ihdr + said + extra
    return (jp2_box(b"jP  ", b"\r\n\x87\n") + jp2_box(b"ftyp", b"jp2 \0\0\0\0jp2 ") + jp2_box(b"jp2h", header)
            + jp2_box(b"jp2c", stream))


def j2k_markers(stream):
    """(marker, start, end) of the main header, and where the first tile part begins."""
    at, found = 2, []
    while stream[at:at + 2] != b"\xff\x90":
        n = struct.unpack_from(">H", stream, at + 2)[0] + 2
        found.append((stream[at + 1], at, at + n))
        at += n
    return found, at


def j2k_join(streams, steps):
    """One codestream of several bare ones of a component each, of one tile
    and coded alike: component after component (progression CPRL), the first
    one's grid the picture's, `steps`: (dx, dy) of each."""
    parts = [j2k_markers(s) for s in streams]
    (head, _), first = parts[0], streams[0]
    siz = next(first[a:b] for m, a, b in head if m == 0x51)
    siz = (siz[:2] + struct.pack(">H", 38 + 3 * len(streams)) + siz[4:38] + struct.pack(">H", len(streams))
           + b"".join(siz[40:41] + bytes(step) for step in steps))
    cod = bytearray(next(first[a:b] for m, a, b in head if m == 0x52))
    cod[5], cod[8] = 4, 0       # CPRL, no colour transform
    rest = b"".join(first[a:b] for m, a, b in head if m == 0x5C)
    # (After SOT, 12 bytes, and SOD, 2; the end marker off.)
    body = b"".join(s[at + 14:-2] for s, (_, at) in zip(streams, parts))
    sot = b"\xff\x90" + struct.pack(">HHIBB", 10, 0, len(body) + 14, 0, 1)
    return b"\xff\x4f" + siz + bytes(cod) + rest + sot + b"\xff\x93" + body + b"\xff\xd9"


def make_jp2_w4(put, np, Image, imagecodecs, adobe):
    """JPEG 2000 (PHASE6_DESIGN W4): by imagecodecs (OpenJPEG), Pillow (tiles,
    layers, progressions) and OpenJPH (high throughput); what none of them
    writes, boxes and subsampled colours, by hand. `jp2_lossy_` files are
    within a level or two of Python, all others exact, but for `jp2_icc_`,
    whose profile Python's decoder applies itself, and `jp2_own_`, where
    Python has another picture or none, checked against what is written here."""
    w, h = 211, 157
    rgb = photo(np, h, w, seed=640)
    grey = rgb[:, :, 1]
    rng = np.random.default_rng(641)
    fade = np.linspace(0, 255, w).astype(np.uint8)[None, :].repeat(h, 0)
    fade[40:60] = rng.integers(0, 256, (20, w))
    deep = rgb.astype(np.uint16) * 257
    deep ^= rng.integers(0, 64, deep.shape, dtype=np.uint16)
    rgba, la = np.dstack([rgb, fade]), np.dstack([grey, fade])

    def enc(arr, **kw):
        return bytes(imagecodecs.jpeg2k_encode(arr, **kw))

    def pillow(arr, **kw):
        out = io.BytesIO()
        Image.fromarray(arr).save(out, "JPEG2000", **kw)
        return out.getvalue()

    put("jp2_rgb.jp2", enc(rgb), "lossless RGB")
    put("jp2_rgb.j2k", enc(rgb, codecformat="j2k"), "a bare codestream, lossless RGB")
    put("jp2_grey.jp2", enc(grey), "lossless grey")
    put("jp2_rgba.jp2", enc(rgba), "lossless RGB with transparency")
    put("jp2_rgba.j2k", enc(rgba, codecformat="j2k"), "a bare codestream of four components: the fourth is transparency")
    clear = np.dstack([rgb, np.zeros_like(grey)])
    put("jp2_rgba_zero.j2k", enc(clear, codecformat="j2k"), "the same, the fourth all zeros: not transparency")
    put("jp2_rgba_zero.jp2", enc(clear), "all zeros, and said to be transparency: a white picture")
    put("jp2_rgb_spot.jp2", enc(rgba, extrasample="unspecified"), "a fourth component that is none of the picture's")
    put("jp2_la.jp2", enc(la), "grey with transparency")
    put("jp2_rgb16.jp2", enc(deep), "16-bit RGB")
    put("jp2_rgba16.jp2", enc(np.dstack([deep, fade.astype(np.uint16) * 257])), "16-bit RGB with transparency")
    put("jp2_grey16.j2k", enc(deep[:, :, 0], codecformat="j2k"), "a bare codestream, 16-bit grey")
    put("jp2_grey16_signed.jp2", enc((deep[:, :, 0].astype(np.int32) - 32768).astype(np.int16)), "16-bit signed grey")
    put("jp2_rgb10.jp2", enc(deep >> 6, bitspersample=10), "10-bit RGB")
    put("jp2_grey12.jp2", enc(deep[:, :, 0] >> 4, bitspersample=12), "12-bit grey")
    put("jp2_grey4.jp2", enc(grey >> 4, bitspersample=4), "4-bit grey")
    put("jp2_grey1.jp2", enc((grey > 100).astype(np.uint8), bitspersample=1), "1-bit grey")
    put("jp2_1x1.jp2", enc(rgb[:1, :1]), "one pixel")
    put("jp2_row.jp2", enc(rgb[:1]), "one row")
    put("jp2_column.j2k", enc(grey[:, :1], codecformat="j2k"), "one column")
    put("jp2_sycc.jp2", enc(rgb, colorspace="sycc"), "lossless, its colours said to be sYCC")
    put("jp2_cmyk.jp2", enc(np.dstack([255 - rgb, grey // 3]), colorspace="cmyk"), "lossless CMYK")
    premultiplied = np.dstack([(rgb.astype(np.uint32) * fade[:, :, None] // 255).astype(np.uint8), fade])
    said = enc(premultiplied)
    at = said.index(b"cdef") + 6 + 3 * 6 + 2
    put("jp2_rgba_premultiplied.jp2", said[:at] + b"\0\2" + said[at + 2:], "its colours multiplied by its transparency")

    put("jp2_tiles.jp2", pillow(rgb, tile_size=(64, 48)), "tiles of 64 x 48")
    put("jp2_tiles_offset.jp2", pillow(rgb, tile_size=(64, 48), tile_offset=(10, 7), offset=(20, 13)),
        "tiles, the picture not at the grid's corner")
    put("jp2_tiles_grey16.jp2", pillow(deep[:, :, 0], tile_size=(100, 100)), "16-bit grey in tiles")
    put("jp2_pcrl.j2k", pillow(rgb, no_jp2=True, progression="PCRL", precinct_size=(64, 64), codeblock_size=(32, 32),
                               num_resolutions=4), "place by place, precincts of 64, blocks of 32")
    put("jp2_ycbcr.jp2", (lambda out: (Image.fromarray(rgb).convert("YCbCr").save(out, "JPEG2000"), out.getvalue())[1])(io.BytesIO()),
        "Pillow's YCbCr")

    put("jp2_lossy_rgb.jp2", enc(rgb, level=42), "lossy, 42 dB")
    put("jp2_lossy_rough.jp2", enc(rgb, level=26), "lossy, 26 dB")
    put("jp2_lossy_grey.j2k", enc(grey, level=40, codecformat="j2k"), "a bare codestream, lossy grey")
    put("jp2_lossy_rgba.jp2", enc(rgba, level=42), "lossy RGB with transparency")
    put("jp2_lossy_rgb16.jp2", enc(deep, level=60), "lossy 16-bit RGB")
    put("jp2_lossy_layers.jp2", pillow(rgb, irreversible=True, quality_mode="rates", quality_layers=[60, 20, 6], mct=1,
                                       tile_size=(128, 128), progression="RPCL"), "lossy, three layers, tiles, by resolution")

    put("jp2_ht_rgb.j2c", bytes(imagecodecs.htj2k_encode(rgb)), "high throughput, lossless, its colours transformed")
    put("jp2_ht_grey16.j2c", bytes(imagecodecs.htj2k_encode(deep[:, :, 0], tile=(100, 100))), "high throughput, 16-bit grey, tiles")
    put("jp2_lossy_ht.j2c", bytes(imagecodecs.htj2k_encode(rgb, level=90.0)), "high throughput, lossy")

    # Boxes by hand.
    bare = enc(rgb, codecformat="j2k")
    res = jp2_box(b"res ", jp2_box(b"resc", struct.pack(">HHHHbb", 300, 254, 300, 254, 2, 2))
                  + jp2_box(b"resd", struct.pack(">HHHHbb", 720, 254, 720, 254, 2, 2)))
    put("jp2_own_resolution.jp2", jp2_file(bare, w, h, 3, extra=res), "for a screen of 72 pixels an inch, taken at 30")
    put("jp2_icc_adobe.jp2", jp2_file(bare, w, h, 3, colr=b"\2\0\0" + adobe), "the Adobe RGB profile")
    index = (grey // 16).astype(np.uint8)
    colours = rng.integers(0, 256, (16, 3), dtype=np.uint8)
    table = struct.pack(">HB", 16, 3) + b"\7\7\7" + colours.tobytes()
    maps = b"".join(struct.pack(">HBB", 0, 1, i) for i in range(3))
    put("jp2_palette.jp2", jp2_file(enc(index, codecformat="j2k"), w, h, 1, colr=b"\1\0\0" + struct.pack(">I", 16),
                                    extra=jp2_box(b"pclr", table) + jp2_box(b"cmap", maps)), "a palette of 16 colours")
    cdef = struct.pack(">H", 3) + b"".join(struct.pack(">HHH", i, 0, 3 - i) for i in range(3))
    put("jp2_bgr.jp2", jp2_file(enc(rgb[:, :, ::-1], codecformat="j2k", mct=False), w, h, 3, extra=jp2_box(b"cdef", cdef)),
        "blue first, by its channel definitions")

    # Subsampled: luminance, and colour differences of half the columns, or half of both.
    y, cb, cr = (np.asarray(c) for c in Image.fromarray(rgb[:156, :210]).convert("YCbCr").split())
    ycc = b"\1\0\0" + struct.pack(">I", 18)
    kw = dict(codecformat="j2k", resolutions=3)     # (of more, a small picture gets fewer, and they are to have the same)
    half = [enc(c[::2, ::2], **kw) for c in (cb, cr)]
    put("jp2_sycc420.jp2", jp2_file(j2k_join([enc(y, **kw), *half], [(1, 1), (2, 2), (2, 2)]), 210, 156, 3, colr=ycc),
        "sYCC, half the colour both ways")
    wide = [enc(c[:, ::2], **kw) for c in (cb, cr)]
    put("jp2_sycc422.jp2", jp2_file(j2k_join([enc(y, **kw), *wide], [(1, 1), (2, 1), (2, 1)]), 210, 156, 3, colr=ycc),
        "sYCC, half the colour across")

    # The same without a word of their being sYCC, or with another.
    s420, s422 = (j2k_join([enc(y, **kw), *c], [(1, 1), s, s]) for c, s in ((half, (2, 2)), (wide, (2, 1))))
    put("jp2_sub420.j2k", s420, "a bare codestream, half the colour both ways")
    put("jp2_sub422.j2k", s422, "a bare codestream, half the colour across")
    put("jp2_sub420_srgb.jp2", jp2_file(s420, 210, 156, 3), "half the colour both ways, said to be sRGB")
    put("jp2_sub420_nocolr.jp2", jp2_file(s420, 210, 156, 3, colr=None), "half the colour both ways, without a colour box")
    put("jp2_icc_sub420.jp2", jp2_file(s420, 210, 156, 3, colr=b"\2\0\0" + adobe), "half the colour both ways, the Adobe RGB profile")
    for name, sx, sy in (("440", 1, 2), ("411", 4, 1)):
        put(f"jp2_own_sub{name}.j2k", j2k_join([enc(y, **kw), *(enc(c[::sy, ::sx], **kw) for c in (cb, cr))],
                                               [(1, 1), (sx, sy), (sx, sy)]), f"4:{name[1]}:{name[2]}, which imagecodecs refuses")

    # CIELab: L* of 0 to 100, a* and b* of the usual ranges, or of the colour box's own.
    c = rgb / 255.0
    c = np.where(c <= 0.04045, c / 12.92, ((c + 0.055) / 1.055) ** 2.4)
    xyz = c @ np.array([[0.4360747, 0.2225045, 0.0139322], [0.3850649, 0.7168786, 0.0971045], [0.1430804, 0.0606169, 0.7141733]])
    f = xyz / np.array([0.9642, 1.0, 0.8249])
    f = np.where(f > 216 / 24389, np.cbrt(f), (24389 / 27 * f + 16) / 116)
    lab = np.stack([116 * f[..., 1] - 16, 500 * (f[..., 0] - f[..., 1]), 200 * (f[..., 1] - f[..., 2])], -1)
    for name, bits, ranges in (("jp2_own_lab8", 8, None), ("jp2_own_lab16", 16, None), ("jp2_own_lab_ranges", 8, (120, 10, 300, 120, 280, 100)),
                               ("jp2_own_lab12", 12, None)):
        most = (1 << bits) - 1
        span = ranges or (100, 0, 170, 1 << (bits - 1), 200, (1 << (bits - 2)) + (1 << (bits - 3)))
        v = np.clip(np.rint(lab * most / np.array(span[::2]) + np.array(span[1::2])), 0, most).astype(np.uint8 if bits == 8 else np.uint16)
        colr = b"\1\0\0" + struct.pack(">I", 14) + (struct.pack(">7I", *ranges, 0x00443530) if ranges else b"")
        put(name + ".jp2", jp2_file(enc(v, codecformat="j2k", mct=False, bitspersample=bits), w, h, 3, bits=bits, colr=colr),
            f"CIELab, {bits} bits" + (", its own ranges" if ranges else ""))

    put("jp2_own_cut.jp2", enc(rgb)[:33000], "lossless, cut")
    put("jp2_own_tiles_cut.j2k", (lambda d: d[:len(d) * 6 // 10])(pillow(rgb, no_jp2=True, tile_size=(64, 48))), "tiles, cut at 60%")
    put("jp2_header_only.jp2", enc(rgb)[:150], "cut before the picture")


def make_wic_t17(put, out, np, Image, tifffile, imagecodecs):
    """T17 (SPEED_PLAN 1.7): Windows' codecs.

    Fixtures through the whole engine (kinds raw, raw?, heif and jpegxr, read
    by `_read_wic` or `_codec_jxr`'s Windows short cut), and in wicraw/ the
    lower step alone: files of every container and pixel layout Windows
    reads, with what imagecodecs.wic_decode hands back for each
    (wicraw/expect.json: shape, dtype, sha256 of the samples, wic_info's
    format and pixelformat, or the error)."""
    H, W = 37, 53
    pic = photo(np, H, W, seed=41)
    grey = (pic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8)
    ramp = (np.arange(W)[None, :] * 255 // (W - 1) * np.ones((H, 1), int)).astype(np.uint8)
    rgba = np.dstack([pic, ramp])
    dng = [(50706, 1, 4, (1, 4, 0, 0), True)]           # DNGVersion: no plain TIFF, so kind "raw"

    def tif(arr, **kw):
        blob = io.BytesIO()
        tifffile.imwrite(blob, arr, **kw)
        return blob.getvalue()

    def pillow(picture, fmt, mode=None, **kw):
        blob = io.BytesIO()
        im = Image.fromarray(picture)
        if mode:
            im = im.convert(mode)
        im.save(blob, fmt, **kw)
        return blob.getvalue()

    # -- through the engine --------------------------------------------------------------
    put("wic_raw_rgb.dng", tif(pic, photometric="rgb", extratags=dng), "8-bit RGB TIFF with DNGVersion (Windows' TIFF codec)")
    put("wic_raw_rgb.cr2", tif(pic, photometric="rgb", extratags=dng), "the same, named .cr2")
    put("wic_raw_grey.dng", tif(grey, photometric="minisblack", extratags=dng), "8-bit grey, DNGVersion")
    put("wic_raw_rgba.dng", tif(rgba, photometric="rgb", extrasamples=[2], extratags=dng), "RGBA (unassociated), DNGVersion")
    put("wic_raw_assoc.dng", tif(rgba, photometric="rgb", extrasamples=[1], extratags=dng),
        "RGBA with associated alpha (Windows: 32bpp pBGRA), DNGVersion")
    put("wic_raw_rgb16.dng", tif(pic.astype(np.uint16) * 257 + 3, photometric="rgb", extratags=dng), "16-bit RGB, DNGVersion")
    put("wic_raw_grey16.dng", tif(grey.astype(np.uint16) * 251, photometric="minisblack", extratags=dng), "16-bit grey, DNGVersion")
    put("wic_raw_bilevel.dng", tif(grey > 128, photometric="minisblack", extratags=dng), "1-bit, DNGVersion")
    put("wic_raw_palette.dng", tif(grey, photometric="palette",
                                   colormap=np.array([np.arange(256) * 257, np.arange(256)[::-1] * 257,
                                                      np.full(256, 30000)], np.uint16), extratags=dng),
        "8-bit palette, DNGVersion")
    put("wic_raw_cmyk.dng", tif(np.dstack([pic, ramp]), photometric="separated", extratags=dng), "CMYK, DNGVersion")
    put("wic_raw_cmyka.dng", tif(np.dstack([pic, ramp, ramp[::-1]]), photometric="separated", extrasamples=[2],
                                 extratags=dng), "CMYK with alpha, DNGVersion")
    blob = io.BytesIO()
    with tifffile.TiffWriter(blob) as t:
        t.write(pic, photometric="rgb", subifds=1)
        t.write(pic[::2, ::2].copy(), photometric="rgb", subfiletype=1)
    put("wic_raw_subifd.nef", blob.getvalue(), "RGB TIFF with a SubIFD (a camera's layout), named .nef")
    put("wic_raw_odd.arw", tif(photo(np, 31, 47, seed=42), photometric="rgb", rowsperstrip=7, compression="lzw", extratags=dng),
        "odd-sized LZW RGB, DNGVersion, named .arw")
    put("wic_raw_cut.dng", tif(pic, photometric="rgb", extratags=dng)[:3000], "RGB with DNGVersion, cut short")
    put("wic_rawq_junk.nef", bytes(range(256)) * 8, "junk named .nef (kind raw?)")
    put("wic_heic_junk.heic", b"\0\0\0\x18ftypheic\0\0\0\0mif1heic" + bytes(range(200)) * 4,
        "an ftyp heic box and junk (no picture Windows can read)")
    for name, what in (("plain", "one picture"), ("deep", "one picture of 10 bits"), ("tiles", "a grid of four tiles")):
        with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "heic_streams", name + ".heic"), "rb") as fh:
            put(f"heic_{name}.heic", fh.read(), f"HEIC, {what}, lossless (heic_streams/make.py)")
    enc = imagecodecs.jpegxr_encode
    put("wic_jxr_rgb.jxr", enc(pic, level=0.9), "8-bit RGB JPEG XR (Windows' codec in Python)")
    put("wic_jxr_rgb_lossless.jxr", enc(pic, level=1.0), "lossless 8-bit RGB JPEG XR")
    put("wic_jxr_odd.jxr", enc(photo(np, 31, 47, seed=43), level=0.8), "odd-sized 8-bit RGB JPEG XR")
    put("wic_jxr_grey.jxr", enc(grey, level=1.0), "grey JPEG XR (jxrlib in Python)")
    put("wic_jxr_rgb16.jxr", enc(pic.astype(np.uint16) * 257, level=1.0), "16-bit RGB JPEG XR (jxrlib)")
    whole = enc(pic, level=0.9)
    put("wic_jxr_cut.jxr", whole[: len(whole) * 2 // 3], "8-bit RGB JPEG XR cut short (jxrlib)")

    # -- wic_decode alone ----------------------------------------------------------------
    folder = os.path.join(out, "wicraw")
    os.makedirs(folder, exist_ok=True)
    files = {}
    pal = Image.fromarray(pic).convert("P", palette=Image.Palette.ADAPTIVE, colors=40)

    def pal_bytes(fmt, **kw):
        blob = io.BytesIO()
        pal.save(blob, fmt, **kw)
        return blob.getvalue()

    files["png_bilevel.png"] = pillow(grey, "PNG", "1")
    for bits in (2, 4):
        files[f"png_grey{bits}.png"] = pillow(grey, "PNG", bits=bits)
    files["png_grey.png"] = pillow(grey, "PNG")
    files["png_grey_alpha.png"] = pillow(np.dstack([grey, ramp]), "PNG")
    files["png_palette.png"] = pal_bytes("PNG")
    files["png_palette_trns.png"] = pal_bytes("PNG", transparency=0)
    files["png_rgb.png"] = pillow(pic, "PNG")
    files["png_rgba.png"] = pillow(rgba, "PNG")
    files["png_grey16.png"] = imagecodecs.png_encode(grey.astype(np.uint16) * 257 + 1)
    files["png_rgb16.png"] = imagecodecs.png_encode(pic.astype(np.uint16) * 255)
    files["png_rgba16.png"] = imagecodecs.png_encode(rgba.astype(np.uint16) * 257)
    files["tif_rgb.tif"] = tif(pic, photometric="rgb")
    files["tif_grey.tif"] = tif(grey, photometric="minisblack")
    files["tif_rgba.tif"] = tif(rgba, photometric="rgb", extrasamples=[2])
    files["tif_assoc.tif"] = tif(rgba, photometric="rgb", extrasamples=[1])
    files["tif_assoc16.tif"] = tif(rgba.astype(np.uint16) * 257, photometric="rgb", extrasamples=[1])
    files["tif_cmyk.tif"] = tif(rgba, photometric="separated")
    files["tif_half.tif"] = tif(pic.astype(np.float16) / 255, photometric="rgb")
    files["tif_float.tif"] = tif(grey.astype(np.float32) / 255, photometric="minisblack")
    files["bmp_rgb.bmp"] = pillow(pic, "BMP")
    files["bmp_palette8.bmp"] = pal_bytes("BMP")
    files["bmp_bilevel.bmp"] = pillow(grey, "BMP", "1")
    w4 = W + (-W) % 4
    for name, bits, masks in (("bmp_555.bmp", 16, None), ("bmp_565.bmp", 16, (0xF800, 0x07E0, 0x001F))):
        r, g, b = (pic[::-1, :, k].astype(np.uint16) for k in range(3))
        v = (r >> 3 << 11) | (g >> 2 << 5) | (b >> 3) if masks else (r >> 3 << 10) | (g >> 3 << 5) | (b >> 3)
        rows = np.zeros((H, (W * 2 + 3) // 4 * 2), np.uint16)
        rows[:, :W] = v
        files[name] = bmp_by_hand(W, H, 16, rows.tobytes(), compression=3 if masks else 0, masks=masks)
    del w4
    bgrx = np.zeros((H, W, 4), np.uint8)
    bgrx[:, :, :3] = pic[::-1, :, ::-1]
    files["bmp_32.bmp"] = bmp_by_hand(W, H, 32, bgrx.tobytes())
    files["gif.gif"] = pal_bytes("GIF")
    files["jpeg_rgb.jpg"] = pillow(pic, "JPEG", quality=90)
    files["jpeg_grey.jpg"] = pillow(grey, "JPEG", quality=90)
    files["jpeg_cmyk.jpg"] = pillow(pic, "JPEG", "CMYK", quality=90)
    files["ico.ico"] = pillow(rgba[:32, :32].copy(), "ICO", sizes=[(32, 32)])
    files["webp.webp"] = pillow(rgba, "WEBP", lossless=True)
    files["jxr_rgb.jxr"] = enc(pic, level=0.9)
    files["jxr_grey.jxr"] = enc(grey, level=1.0)
    files["jxr_rgb16.jxr"] = enc(pic.astype(np.uint16) * 257, level=1.0)
    files["jxr_grey16.jxr"] = enc(grey.astype(np.uint16) * 257, level=1.0)
    files["jxr_rgba16.jxr"] = enc(rgba.astype(np.uint16) * 257, level=1.0)
    files["junk.bin"] = bytes(range(256)) * 4
    expect = {}
    for name, data in sorted(files.items()):
        with open(os.path.join(folder, name), "wb") as fh:
            fh.write(data)
        e = {"file_sha256": sha(data)}
        try:
            info = imagecodecs.wic_info(data)
            arr = imagecodecs.wic_decode(data)
            e.update(shape=list(arr.shape), dtype=arr.dtype.name, sha256=sha(np.ascontiguousarray(arr).tobytes()),
                     format=info.get("format"), pixelformat=info.get("pixelformat"))
        except Exception as exc:
            e["error"] = str(exc)
        expect[name] = e
    with open(os.path.join(folder, "expect.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(expect, fh, indent=1, sort_keys=True)
        fh.write("\n")


def make_colour_t17(put, out, np, Image, formats, jpeg_parallel):
    """T17 (SPEED_PLAN 1.8): colour profiles, in colour/ (colour/expect.json).

    - profiles: real ones (libvips' own Display P3 and sRGB, Windows' sRGB
      and SWOP CMYK when the PC has them) and hand-built ones from
      tests/_util.py (Adobe RGB (1998) with Adobe's published colourants,
      Display P3, ProPhoto, grey gammas, linear, table profiles) and from
      icc_profiles.py (every kind of table LittleCMS reads). For each:
      what imaging.profile_name, profile_is_srgb and needs_srgb (colour and
      grey picture) say, and, where needs_srgb is true, what the window
      (LittleCMS through Pillow, ScreenColour._littlecms) and export/preview
      (libvips, imaging._converted_to_srgb) make of probe.rgb (and, for a
      grey profile on a grey picture, of probe_grey.rgb).
    - variants: broken and odd profiles (cut at every length, every header
      byte set to 0 and 255, tag table damage, versions, classes, names in
      every tag type, small tables with each byte changed), with what Python says of each and, where needs_srgb
      is true, LittleCMS's answer for a short probe (or the error).
    - cmyk: CMYK numbers with every kind of profile a CMYK picture may
      carry, as libvips brings them to sRGB (imaging._to_srgb8), 8 and 16
      bits, and the first line it logs of the profile.
    - pictures: picture fixtures carrying profiles; for each, levels[0]
      converted by libvips and by LittleCMS, as above.
    """
    import imaging as im
    import pyvips
    from PIL import ImageCms
    sys.path.insert(1, os.path.join(REPO, "tests"))
    from _util import rgb_profile, grey_profile, table_profile
    import icc_profiles
    folder = os.path.join(out, "colour")
    os.makedirs(folder, exist_ok=True)
    expect = {"profiles": {}, "variants": [], "pictures": {}}

    # -- probes ------------------------------------------------------------------------
    steps = np.linspace(0, 255, 33).round().astype(np.uint8)
    grid = np.stack(np.meshgrid(steps, steps, steps, indexing="ij"), -1).reshape(-1, 3)
    rng = np.random.default_rng(1801)
    probe = np.concatenate([np.frombuffer(im._SRGB_PROBE, np.uint8).reshape(-1, 3), grid,
                            np.repeat(np.arange(256, dtype=np.uint8)[:, None], 3, 1),
                            rng.integers(0, 256, (8192, 3), dtype=np.uint8)])
    probe = np.ascontiguousarray(probe[None, :, :])
    short = np.ascontiguousarray(probe[:, :72])          # the 8 probe colours and 64 of the grid
    greys = np.ascontiguousarray(np.arange(256, dtype=np.uint8)[None, :])
    with open(os.path.join(folder, "probe.rgb"), "wb") as fh:
        fh.write(probe.tobytes())
    with open(os.path.join(folder, "probe_grey.rgb"), "wb") as fh:
        fh.write(np.repeat(greys[..., None], 3, 2).tobytes())

    def littlecms(icc, pixels, mode):
        """deep_field_viewer.ScreenColour._littlecms."""
        t = ImageCms.buildTransform(ImageCms.ImageCmsProfile(io.BytesIO(bytes(icc))), ImageCms.createProfile("sRGB"),
                                    mode, "RGB", ImageCms.Intent.RELATIVE_COLORIMETRIC)
        return np.asarray(ImageCms.applyTransform(Image.fromarray(pixels), t))

    def vips(icc, rgb, grey):
        """imaging._converted_to_srgb on an RGB (rows, columns, 3) array, as save_preview and export do."""
        rgb = np.ascontiguousarray(rgb)
        img = pyvips.Image.new_from_memory(rgb.tobytes(), rgb.shape[1], rgb.shape[0], 3, "uchar")
        img = im._converted_to_srgb(img, icc, grey)
        if img.format != "uchar":
            img = img.cast("uchar")
        if img.bands == 1:
            img = img.bandjoin([img, img])
        return np.ndarray((rgb.shape[0], rgb.shape[1], img.bands), np.uint8, img.write_to_memory())[..., :3]

    def facts(icc):
        e = {"name": im.profile_name(icc), "is_srgb": bool(im.profile_is_srgb(icc)) if icc else False,
             "needs_colour": bool(im.needs_srgb(icc, False)), "needs_grey": bool(im.needs_srgb(icc, True)),
             "space": bytes(icc[16:20]).decode("latin-1") if len(icc) >= 20 else None}
        return e

    def outputs(key, icc, e):
        if e["needs_colour"]:
            for label, fn in (("lcms", lambda: littlecms(icc, probe, "RGB")), ("vips", lambda: vips(icc, probe, False))):
                try:
                    data = fn().tobytes()
                    with open(os.path.join(folder, f"{key}.{label}.rgb"), "wb") as fh:
                        fh.write(data)
                    e[label] = f"{key}.{label}.rgb"
                except Exception as exc:
                    e[label + "_error"] = f"{type(exc).__name__}: {exc}"
        if e["needs_grey"] and e["space"] == "GRAY":
            rgb = np.repeat(greys[..., None], 3, 2)
            for label, fn in (("lcms_grey", lambda: littlecms(icc, greys, "L")), ("vips_grey", lambda: vips(icc, rgb, True))):
                try:
                    data = fn().tobytes()
                    with open(os.path.join(folder, f"{key}.{label}.rgb"), "wb") as fh:
                        fh.write(data)
                    e[label] = f"{key}.{label}.rgb"
                except Exception as exc:
                    e[label + "_error"] = f"{type(exc).__name__}: {exc}"

    # -- profiles ----------------------------------------------------------------------
    black = pyvips.Image.black(2, 2, bands=3).copy(interpretation="srgb")
    profiles = {
        "vips_p3": bytes(black.icc_transform("p3").get("icc-profile-data")),
        "vips_srgb": bytes(black.icc_transform("srgb").get("icc-profile-data")),
        "adobe": rgb_profile("Adobe RGB (1998)", "adobe", 2.2),
        "p3_g22": rgb_profile("Display P3 (gamma 2.2)", "p3", 2.2),
        "prophoto": rgb_profile("ProPhoto RGB", "prophoto", 1.8),
        "srgb_linear": rgb_profile("sRGB Linear (g10)", "srgb", 1.0),
        "srgb_g22": rgb_profile("my own space", "srgb", 2.2),
        "srgb_matrix_g24": rgb_profile("sRGB IEC61966-2.1 (2.4 curve)", "srgb", 2.4),
        "grey_g22": grey_profile("Gray Gamma 2.2", 2.2),
        "grey_g18": grey_profile("Gray Gamma 1.8", 1.8),
        "grey_linear": grey_profile("Linear Gray", 1.0),
        # LittleCMS's sRGB as imaging embeds it: the same profile with a fixed
        # creation date (LittleCMS stamps the current second, so the file
        # changed on every run).
        "lcms_srgb": im.srgb_profile_bytes(),
    }
    profiles["table_adobe"] = table_profile("Adobe RGB as a table", profiles["adobe"])
    profiles["table_two"] = table_profile("Proofing table", profiles["prophoto"], profiles["adobe"])
    # Every other kind of table, and the CMYK profiles the CMYK pictures carry (P5-7).
    profiles.update(icc_profiles.rgb_profiles())
    profiles.update(icc_profiles.grey_profiles())
    profiles.update(icc_profiles.cmyk_profiles())
    colour_dir = os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32", "spool", "drivers", "color")
    for key, file in (("windows_srgb", "sRGB Color Space Profile.icm"), ("windows_swop", "RSWOP.icm")):
        try:
            with open(os.path.join(colour_dir, file), "rb") as fh:
                profiles[key] = fh.read()
        except OSError:
            pass
    for key, icc in sorted(profiles.items()):
        with open(os.path.join(folder, key + ".icc"), "wb") as fh:
            fh.write(icc)
        e = {"file": key + ".icc", "file_sha256": sha(icc), **facts(icc)}
        outputs(key, icc, e)
        expect["profiles"][key] = e

    # -- CMYK, as libvips' readers bring it to sRGB (imaging._to_srgb8) ----------------
    def at(icc, where, data):
        return icc[:where] + data + icc[where + len(data):]

    press, a2b0 = profiles["cmyk_lut16"], profiles["cmyk_lut16_a2b0"]
    inks = {
        "none": None, "press": press, "press_lut8": profiles["cmyk_lut8"], "press_v4": profiles["cmyk_mab"],
        # Without the relative table: the header's intent, with black point compensation.
        "press_a2b0": a2b0, "press_a2b0_v4": at(a2b0, 8, b"\x04\x20"),
        "press_a2b0_relative": at(a2b0, 64, struct.pack(">I", 1)), "press_a2b0_saturation": at(a2b0, 64, struct.pack(">I", 2)),
        "press_a2b0_absolute": at(a2b0, 64, struct.pack(">I", 3)), "press_a2b0_intent9": at(a2b0, 64, struct.pack(">I", 9)),
        # Profiles libvips does not take for inks, or LittleCMS makes nothing of.
        "rgb": profiles["adobe"], "grey": profiles["grey_g22"], "rgb_a2b0": at(profiles["tab_lut16_a2b0"], 64, struct.pack(">I", 2)),
        "junk": b"junk" * 40, "cut": press[:300], "version5": at(press, 8, b"\x05\0"), "unknown_space": at(press, 16, b"zzzz"),
        "lab_space": at(press, 16, b"Lab "), "six_inks": at(press, 16, b"6CLR"), "four_colours": at(press, 16, b"4CLR"),
        "unknown_pcs": at(press, 20, b"zzzz"),
        "unreadable": press.replace(b"mft2", b"zzzz", 1),
    }
    inks.update(icc_profiles.odd_cmyk_profiles())
    if "windows_swop" in profiles:
        inks["windows_swop"] = profiles["windows_swop"]
    nine = np.linspace(0, 255, 9).round().astype(np.uint8)
    ink8 = np.concatenate([np.stack(np.meshgrid(nine, nine, nine, nine, indexing="ij"), -1).reshape(-1, 4),
                           rng.integers(0, 256, (16384, 4), dtype=np.uint8)])[None]
    ink16 = np.concatenate([ink8[0, :4096].astype(np.uint16) * 257, rng.integers(0, 65536, (16384, 4), dtype=np.uint16)])[None]
    for name, arr in (("ink8.raw", ink8), ("ink16.raw", ink16)):
        with open(os.path.join(folder, name), "wb") as fh:
            fh.write(np.ascontiguousarray(arr).tobytes())
    import tifffile
    with open(os.path.join(folder, "tif_cmyk_lzw.inks"), "wb") as fh:       # (that picture's own samples)
        fh.write(tifffile.imread(os.path.join(out, "tif_cmyk_lzw.tif")).tobytes())
    expect["cmyk"] = {}
    for key, icc in inks.items():
        e = {"file": None}
        if icc is not None:
            e["file"] = f"ink_{key}.icc"
            with open(os.path.join(folder, e["file"]), "wb") as fh:
                fh.write(icc)
        for label, arr, fmt in (("rgb8", ink8, "uchar"), ("rgb16", ink16, "ushort")):
            img = pyvips.Image.new_from_memory(np.ascontiguousarray(arr).tobytes(), arr.shape[1], 1, 4, fmt)
            img = img.copy(interpretation="cmyk")
            if icc is not None:
                img.set_type(pyvips.GValue.blob_type, "icc-profile-data", icc)
            with im._VipsWarnings() as heard:
                data = im._to_srgb8(img).write_to_memory()
            pyvips.vips_lib.vips_error_clear()
            e[label] = f"ink_{key}.{label}"
            with open(os.path.join(folder, e[label]), "wb") as fh:
                fh.write(data)
            e["said"] = im._vips_words(heard.said[0]) if heard.said else None
        expect["cmyk"][key] = e

    # -- variants ----------------------------------------------------------------------
    def tag_table(icc):
        count = struct.unpack(">I", icc[128:132])[0]
        return [(i, icc[132 + 12 * i:136 + 12 * i], *struct.unpack(">II", icc[136 + 12 * i:144 + 12 * i]))
                for i in range(min(count, (len(icc) - 132) // 12))]

    def with_desc(base, payload):
        """`base` with its desc tag's data replaced by `payload` (moved to the end)."""
        icc = bytearray(base)
        for i, sig, off, size in tag_table(base):
            if sig == b"desc":
                payload = bytes(payload) + b"\0" * (-len(payload) % 4)
                icc[136 + 12 * i:144 + 12 * i] = struct.pack(">II", len(icc), len(payload))
                icc += payload
                icc[0:4] = struct.pack(">I", len(icc))
                return bytes(icc)
        raise AssertionError("no desc tag")

    def mluc(*records):
        head = b"mluc\0\0\0\0" + struct.pack(">II", len(records), 12)
        body, offset = b"", 16 + 12 * len(records)
        for lang, country, text in records:
            data = text.encode("utf-16-be")
            head += lang.encode() + country.encode() + struct.pack(">II", len(data), offset + len(body))
            body += data
        return head + body

    variants = []

    def var(label, icc):
        variants.append((label, bytes(icc)))

    adobe, p3, grey22 = profiles["adobe"], profiles["vips_p3"], profiles["grey_g22"]
    for base_key, base, every in (("adobe", adobe, 1), ("vips_p3", p3, 1), ("grey_g22", grey22, 3)):
        for n in range(0, len(base), every):
            var(f"{base_key} cut to {n}", base[:n])
        for at in range(132):
            for v in (0, 255):
                if base[at] != v:
                    b = bytearray(base)
                    b[at] = v
                    var(f"{base_key} byte {at} = {v}", b)
        for i, sig, off, size in tag_table(base):
            for label, entry in (("offset 0", (0, size)), ("size 0", (off, 0)), ("past the end", (len(base), size)),
                                 ("size huge", (off, 0xFFFFFFF0)), ("one byte long", (off, size + 1))):
                b = bytearray(base)
                b[136 + 12 * i:144 + 12 * i] = struct.pack(">II", *entry)
                var(f"{base_key} tag {sig.decode('latin-1')} {label}", b)
            b = bytearray(base)
            b[132 + 12 * i:136 + 12 * i] = b"zzzz"
            var(f"{base_key} tag {sig.decode('latin-1')} renamed", b)
            if i > 0:
                b = bytearray(base)
                b[132 + 12 * i:136 + 12 * i] = base[132:136]
                var(f"{base_key} tag {sig.decode('latin-1')} duplicates tag 0", b)
            b = bytearray(base)
            b[off:off + 4] = b"junk"
            var(f"{base_key} tag {sig.decode('latin-1')} of an unknown type", b)
            b = bytearray(base)
            b[off + 8:off + size] = bytes(size - 8)
            var(f"{base_key} tag {sig.decode('latin-1')} zeroed", b)
        for count in (0, 1, 99, 100, 101, 1000, 0xFFFFFFFF):
            b = bytearray(base)
            b[128:132] = struct.pack(">I", count)
            var(f"{base_key} tag count {count}", b)
        for version in (0x02000000, 0x02400000, 0x04300000, 0x04FF0000, 0x05000000, 0x05100000, 0x06000000,
                        0x09990000, 0x0A000000, 0xFF000000, 0x00000000):
            b = bytearray(base)
            b[8:12] = struct.pack(">I", version)
            var(f"{base_key} version {version:08x}", b)
        for cls in (b"scnr", b"mntr", b"prtr", b"link", b"abst", b"spac", b"nmcl", b"\0\0\0\0", b"zzzz", b"MNTR"):
            b = bytearray(base)
            b[12:16] = cls
            var(f"{base_key} class {cls!r}", b)
        for space in (b"RGB ", b"GRAY", b"CMYK", b"Lab ", b"XYZ ", b"zzzz", b"rgb "):
            b = bytearray(base)
            b[16:20] = space
            var(f"{base_key} space {space!r}", b)
        for pcs in (b"XYZ ", b"Lab ", b"zzzz"):
            b = bytearray(base)
            b[20:24] = pcs
            var(f"{base_key} pcs {pcs!r}", b)
        for size in (0, 1, 131, 132, len(base) - 1, len(base) + 1, 0xFFFFFFFF):
            b = bytearray(base)
            b[0:4] = struct.pack(">I", size)
            var(f"{base_key} size field {size}", b)
        for intent in (0, 1, 2, 3, 4, 0xFFFFFFFF):
            b = bytearray(base)
            b[64:68] = struct.pack(">I", intent)
            var(f"{base_key} intent {intent}", b)
        var(f"{base_key} with junk after", base + bytes(range(256)))
    # Tables damaged a byte at a time: the first 260 of the tag (of lut8 its head), each two ways.
    for base_key, (base, sig) in icc_profiles.small_profiles().items():
        var(f"small {base_key}", base)
        _, _, off, size = next(t for t in tag_table(base) if t[1] == sig)
        for at in range(min(size, 64 if base_key == "lut8" else 260)):
            for v in (0 if base[off + at] else 255, base[off + at] ^ 2):
                b = bytearray(base)
                b[off + at] = v
                var(f"small {base_key} table byte {at} = {v}", b)
    # Names, in every tag type a description can have.
    desc_ascii = lambda text, count=None: (b"desc\0\0\0\0" + struct.pack(">I", len(text) + 1 if count is None else count)
                                           + text + b"\0" + bytes(4 + 4 + 2 + 1 + 67))
    for label, payload in (
            ("desc ascii", desc_ascii(b"Plain name")),
            ("desc spaces round it", desc_ascii(b"  Padded name \t")),
            ("desc empty", desc_ascii(b"")),
            ("desc latin-1", desc_ascii(b"Caf\xe9 RGB")),
            ("desc count past the tag", desc_ascii(b"Short", 5000)),
            ("desc count 0", desc_ascii(b"Zero", 0)),
            ("desc nul inside", desc_ascii(b"Before\0After")),
            ("desc no unicode part", b"desc\0\0\0\0" + struct.pack(">I", 5) + b"Bare\0"),
            ("desc cut", b"desc\0\0\0\0" + struct.pack(">I", 40) + b"Cut"),
            ("text type", b"text\0\0\0\0" + b"Text name\0"),
            ("text no nul", b"text\0\0\0\0" + b"Text name"),
            ("mluc en-US", mluc(("en", "US", "English US"))),
            ("mluc de en-GB en-US", mluc(("de", "DE", "Deutsch"), ("en", "GB", "English GB"), ("en", "US", "English US"))),
            ("mluc fr en-GB", mluc(("fr", "FR", "Francais"), ("en", "GB", "English GB"))),
            ("mluc fr de", mluc(("fr", "FR", "Francais"), ("de", "DE", "Deutsch"))),
            ("mluc empty string", mluc(("en", "US", ""))),
            ("mluc no records", mluc()),
            ("mluc unicode", mluc(("en", "US", "Profil \u00e9t\u00e9 \u2603 \U0001F308"))),
            ("mluc nul inside", mluc(("en", "US", "Front\0Back"))),
            ("mluc spaces", mluc(("en", "US", "  Spaced  "))),
            ("mluc record past the end", mluc(("en", "US", "Fine"))[:-2]),
            ("mluc odd length", mluc(("en", "US", "Odd"))[:-1] + b"\0" + b"\0"),
            ("unknown type", b"zzzz\0\0\0\0Something"),
            ("XYZ type", b"XYZ \0\0\0\0" + bytes(12))):
        for base_key, base in (("adobe", adobe), ("vips_p3", p3)):
            var(f"{base_key} {label}", with_desc(base, payload))
    var("junk 200", rng.integers(0, 256, 200, dtype=np.uint8).tobytes())
    var("junk 1000 with acsp", (lambda b: b[:36] + b"acsp" + b[40:])(rng.integers(0, 256, 1000, dtype=np.uint8).tobytes()))
    var("one byte", b"\0")

    tiny_rgb, tiny_grey = np.zeros((2, 2, 3), np.uint8), np.zeros((2, 2), np.uint8)

    def png_keeps(icc, arr):
        """What of the profile libvips' PNG header read keeps (imaging._plan_any_png's icc):
        None, or the sha256 of the profile it gives."""
        if not icc:
            return None
        data = png_file(np, arr, 8, 2 if arr.ndim == 3 else 0, [png_iccp(icc)])
        img = pyvips.Image.new_from_buffer(data, "")
        return sha(img.get("icc-profile-data")) if img.get_typeof("icc-profile-data") != 0 else None

    blob = bytearray()
    for label, icc in variants:
        e = {"label": label, "at": len(blob), "len": len(icc), **facts(icc),
             "png_keeps_rgb": png_keeps(icc, tiny_rgb), "png_keeps_grey": png_keeps(icc, tiny_grey)}
        blob += icc
        if e["needs_colour"]:
            try:
                e["short_lcms"] = littlecms(icc, short, "RGB").tobytes().hex()
            except Exception as exc:
                e["short_lcms_error"] = f"{type(exc).__name__}: {exc}"
            try:
                e["short_vips"] = vips(icc, short, False).tobytes().hex()
            except Exception as exc:
                e["short_vips_error"] = f"{type(exc).__name__}: {exc}"
                pyvips.vips_lib.vips_error_clear()    # (words that are not UTF-8 stay in it, and fail the next call)
        if e["needs_grey"] and e["space"] == "GRAY":
            try:
                e["grey_lcms"] = littlecms(icc, greys, "L").tobytes().hex()
            except Exception as exc:
                e["grey_lcms_error"] = f"{type(exc).__name__}: {exc}"
            try:
                e["grey_vips"] = vips(icc, np.repeat(greys[..., None], 3, 2), True).tobytes().hex()
            except Exception as exc:
                e["grey_vips_error"] = f"{type(exc).__name__}: {exc}"
                pyvips.vips_lib.vips_error_clear()
        expect["variants"].append(e)
    with open(os.path.join(folder, "variants.bin"), "wb") as fh:
        fh.write(blob)
    expect["variants_sha256"] = sha(blob)

    # -- pictures ----------------------------------------------------------------------
    pic = photo(np, 67, 91, seed=1801)
    grey = (pic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8)

    def pillow(picture, fmt, **kw):
        blob = io.BytesIO()
        Image.fromarray(picture).save(blob, fmt, **kw)
        return blob.getvalue()

    pictures = [
        ("colour_p3.png", png_file(np, pic, 8, 2, [png_iccp(profiles["vips_p3"])]), "RGB PNG, libvips' Display P3 profile"),
        ("colour_adobe.jpg", pillow(pic, "JPEG", quality=92, icc_profile=adobe), "RGB JPEG, Adobe RGB (1998) profile"),
        ("colour_prophoto.tif", pillow(pic, "TIFF", icc_profile=profiles["prophoto"]), "RGB TIFF, ProPhoto profile"),
        ("colour_grey22.png", png_file(np, grey, 8, 0, [png_iccp(grey22)]), "grey PNG, Gray Gamma 2.2 profile"),
        ("colour_grey_linear.jpg", pillow(grey, "JPEG", quality=92, icc_profile=profiles["grey_linear"]),
         "grey JPEG, linear grey profile"),
        ("colour_grey_rgbprofile.png", png_file(np, grey, 8, 0, [png_iccp(adobe)]), "grey PNG with an RGB profile (Adobe)"),
        ("colour_rgb_greyprofile.png", png_file(np, pic, 8, 2, [png_iccp(grey22)]),
         "RGB PNG with a grey profile (can't be used)"),
        ("colour_srgb.png", png_file(np, pic, 8, 2, [png_iccp(profiles["vips_srgb"])]), "RGB PNG, sRGB profile (kept)"),
        ("colour_lut16.jpg", pillow(pic, "JPEG", quality=92, icc_profile=profiles["tab_lut16"]),
         "RGB JPEG, a lut16 table profile"),
        ("colour_mab.png", png_file(np, pic, 8, 2, [png_iccp(profiles["tab_mab_16"])]), "RGB PNG, a lutAtoB table profile"),
        ("colour_lab.tif", pillow(pic, "TIFF", icc_profile=profiles["mat_lab"]), "RGB TIFF, a matrix-shaper into Lab"),
        ("colour_grey_table.png", png_file(np, grey, 8, 0, [png_iccp(profiles["grey_lut16"])]),
         "grey PNG, a grey table profile"),
        ("colour_broken.png", png_file(np, pic, 8, 2, [png_iccp(adobe[:100])]), "RGB PNG, a cut profile (unreadable)"),
        ("colour_broken.jpg", pillow(pic, "JPEG", quality=92, icc_profile=b"junk" * 64), "RGB JPEG, junk for a profile"),
    ]
    if "windows_srgb" in profiles:
        pictures.append(("colour_windows_srgb.jpg", pillow(pic, "JPEG", quality=92, icc_profile=profiles["windows_srgb"]),
                         "RGB JPEG, Windows' own sRGB profile"))
    for name, data, note in pictures:
        put(name, data, note)
        path = os.path.join(out, name)
        f, rgb = expectations(im, formats, jpeg_parallel, path, lambda t: t)
        assert rgb is not None, (name, f)
        store = im.ImageStore.open(path, workers=WORKERS, ram=RAM)
        store.done.wait(LOAD_TIMEOUT)
        icc, is_grey = store.icc, bool(store.grey)
        level = store.levels[0]
        e = {"file_sha256": sha(data), "rgb_sha256": sha(rgb), "grey": is_grey,
             "icc_sha256": sha(icc), "needs_srgb": bool(im.needs_srgb(icc, is_grey))}
        if e["needs_srgb"]:
            stem = name.replace(".", "_")
            v = vips(icc, level, is_grey)
            if is_grey and bytes(icc[16:20]) == b"GRAY":
                l = littlecms(icc, np.ascontiguousarray(level[..., 0]), "L")
            else:
                l = littlecms(icc, np.ascontiguousarray(level), "RGB")
            for label, arr in (("vips", v), ("lcms", l)):
                with open(os.path.join(folder, f"{stem}.{label}.rgb"), "wb") as fh:
                    fh.write(np.ascontiguousarray(arr).tobytes())
                e[label] = f"{stem}.{label}.rgb"
        del store
        gc.collect()
        expect["pictures"][name] = e

    import PIL
    expect["versions"] = {"pillow": PIL.__version__, "libvips": ".".join(str(pyvips.version(k)) for k in range(3))}
    with open(os.path.join(folder, "expect.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(expect, fh, indent=1, sort_keys=True, ensure_ascii=True)
        fh.write("\n")


# --------------------------------------------------------------------------------------
# P5-8: the rare kinds (PHASE5_DESIGN 4.9) and the dropped ones (4.10)
# --------------------------------------------------------------------------------------

def exr_file(np, chans, compression=0, line_order=0, tiles=None, window=None):
    """An uncompressed OpenEXR of `chans` [(name, array (h, w) of float16, float32 or uint32)],
    written in name order, scanlines or `tiles` (w, h); `window`: the data window's top left."""
    def attr(name, typ, data):
        return name.encode() + b"\0" + typ.encode() + b"\0" + struct.pack("<i", len(data)) + data
    chans = sorted(chans, key=lambda c: c[0])
    h, w = chans[0][1].shape
    x0, y0 = window or (0, 0)
    dw = (x0, y0, x0 + w - 1, y0 + h - 1)
    cl = b"".join(n.encode() + b"\0" + struct.pack("<iB3xii", {"uint32": 0, "float16": 1, "float32": 2}[a.dtype.name], 0, 1, 1)
                  for n, a in chans) + b"\0"
    head = b"\x76\x2f\x31\x01" + struct.pack("<I", 2 | (0x200 if tiles else 0))
    head += attr("channels", "chlist", cl) + attr("compression", "compression", bytes([compression]))
    head += attr("dataWindow", "box2i", struct.pack("<4i", *dw)) + attr("displayWindow", "box2i", struct.pack("<4i", *dw))
    head += attr("lineOrder", "lineOrder", bytes([line_order])) + attr("pixelAspectRatio", "float", struct.pack("<f", 1))
    head += attr("screenWindowCenter", "v2f", struct.pack("<ff", 0, 0)) + attr("screenWindowWidth", "float", struct.pack("<f", 1))
    if tiles:
        head += attr("tiles", "tiledesc", struct.pack("<IIB", tiles[0], tiles[1], 0))
    head += b"\0"
    chunks = []
    if not tiles:
        rows = range(h) if line_order == 0 else range(h - 1, -1, -1)
        for y in rows:
            data = b"".join(a[y].tobytes() for _, a in chans)
            chunks.append((y, struct.pack("<ii", y0 + y, len(data)) + data))
        chunks = [c for _, c in chunks]
    else:
        tw, th = tiles
        for ty in range(0, h, th):
            for tx in range(0, w, tw):
                data = b"".join(a[y, tx:tx + tw].tobytes() for y in range(ty, min(h, ty + th)) for _, a in chans)
                chunks.append(struct.pack("<iiiii", tx // tw, ty // th, 0, 0, len(data)) + data)
    at = len(head) + 8 * len(chunks)
    offsets = []
    for c in chunks:
        offsets.append(at)
        at += len(c)
    if not tiles and line_order == 1:
        offsets = offsets[::-1]          # the table is in row order whatever the order stored
    return head + b"".join(struct.pack("<Q", o) for o in offsets) + b"".join(chunks)


def dds_file(width, height, fourcc=None, dxgi=None, data=b"", pf_flags=None, bitcount=0, masks=(0, 0, 0, 0),
             array=1, mips=0, depth=0, caps2=0, misc=0):
    """A DDS header (legacy, or DX10 when `dxgi` is given) and `data`."""
    flags = pf_flags if pf_flags is not None else (4 if fourcc or dxgi is not None else 0x40)
    cc = b"DX10" if dxgi is not None else (fourcc or b"\0\0\0\0")
    head = struct.pack("<7I", 124, 0x1007 | (0x20000 if mips else 0) | (0x800000 if depth else 0), height, width, 0, depth, mips)
    head += b"\0" * 44 + struct.pack("<2I4s5I", 32, flags, cc, bitcount, *masks)
    head += struct.pack("<4I", 0x1000, caps2, 0, 0) + b"\0" * 4
    out = b"DDS " + head
    if dxgi is not None:
        out += struct.pack("<5I", dxgi, 3, misc, array, 0)
    return out + data


def make_dds_f13(put, out, np, imagecodecs):
    """P6-F13: all modes of BC7 and BC6H, with imagecodecs' samples beside
    them (dds_all_*.samples), and signed values."""
    rng = np.random.default_rng(613)
    w, h = 253, 254                                                   # (4,096 blocks, those at two edges cut)
    many = rng.integers(0, 256, (4096, 16), dtype=np.uint8)
    seven = many.copy()                                               # (its mode is the number of zeros a block begins with)
    mode = np.arange(4096) % 8
    seven[:, 0] = seven[:, 0] & (0xFE << mode) & 0xFF | 1 << mode
    for name, dxgi, blocks, code, channels in (("bc7", 98, seven, 7, 4), ("bc7_srgb", 99, seven, 7, 4), ("bc6h", 95, many, 6, 3),
                                               ("bc6h_signed", 96, many, -6, 3)):
        put(f"dds_all_{name}.dds", dds_file(w, h, dxgi=dxgi, data=blocks.tobytes()), f"every mode of {name}")
        samples = imagecodecs.bcn_decode(blocks.tobytes(), code, shape=(256, 256, channels))[:h, :w]
        with open(os.path.join(out, f"dds_all_{name}.samples"), "wb") as fh:
            fh.write(np.ascontiguousarray(samples).tobytes())
    put("dds_bc7_cube.dds", dds_file(64, 64, dxgi=98, misc=4, data=many[:256 * 6].tobytes()), "BC7 cube: its first face")
    put("dds_bc6h_array.dds", dds_file(64, 48, dxgi=95, array=2, mips=2, data=many[:(192 + 48) * 2].tobytes()),
        "BC6H array of 2 with mipmaps: the first layer")
    put("dds_bc7_cut.dds", dds_file(64, 64, dxgi=98, data=many[:255].tobytes()), "BC7 cut short")
    put("dds_dx10_bc5s.dds", dds_file(64, 64, dxgi=84, data=many[:256].tobytes()), "BC5S by its DXGI number (Pillow)")
    # Nothing in Python reads BC4S: it is BC4 with both ends of a block moved by 128.
    half = many[:512, :8].copy()
    put("dds_bc4s.dds", dds_file(128, 64, dxgi=81, data=half.tobytes()), "BC4S")
    half[:, :2] ^= 0x80
    put("dds_bc4s_as_bc4.dds", dds_file(128, 64, dxgi=80, data=half.tobytes()), "BC4 that shows the same")


def psd_packbits(row):
    out, i = bytearray(), 0
    while i < len(row):
        n = 1
        while i + n < len(row) and row[i + n] == row[i] and n < 128:
            n += 1
        if n > 1:
            out += bytes([257 - n, row[i]])
            i += n
            continue
        j = i + 1
        while j < len(row) and j - i < 128 and not (j + 1 < len(row) and row[j + 1] == row[j]):
            j += 1
        out += bytes([j - i - 1]) + row[i:j]
        i = j
    return bytes(out)


def psd_file(np, planes, mode, depth, version=1, compression=0, transparent=False, icc=None, colour_data=b"",
             packed_rows=None):
    """A Photoshop file holding only its merged picture: `planes` (c, h, w) of uint8, uint16 or
    float32; `mode` 0 bitmap, 1 grey, 2 indexed, 3 RGB, 4 CMYK, 7 multichannel, 8 duotone, 9 Lab.
    `packed_rows` {(channel, row): bytes}: those rows' packed bytes (and counts) in place of their own."""
    planes = np.asarray(planes)
    c, h, w = planes.shape
    out = b"8BPS" + struct.pack(">H6xHIIHH", version, c, h, w, depth, mode)
    out += struct.pack(">I", len(colour_data)) + colour_data
    res = b""
    if icc:
        res = b"8BIM" + struct.pack(">H", 1039) + b"\0\0" + struct.pack(">I", len(icc)) + icc + (b"\0" if len(icc) & 1 else b"")
    out += struct.pack(">I", len(res)) + res
    wide = ">I" if version == 1 else ">Q"
    if transparent:
        layers = struct.pack(wide, 2) + struct.pack(">h", -1)     # layer count below 0: alpha in the merged picture
        out += struct.pack(wide, len(layers)) + layers
    else:
        out += struct.pack(wide, 0)
    big = {"uint8": ">u1", "uint16": ">u2", "float32": ">f4"}[planes.dtype.name]
    if depth == 1:
        rows = [np.packbits(planes[k, y]).tobytes() for k in range(c) for y in range(h)]
    else:
        rows = [planes[k, y].astype(big).tobytes() for k in range(c) for y in range(h)]
    if compression == 0:
        return out + struct.pack(">H", 0) + b"".join(rows)
    packed = [psd_packbits(r) for r in rows]
    for (k, y), blob in (packed_rows or {}).items():
        packed[k * h + y] = blob
    counts = b"".join(struct.pack(">H" if version == 1 else ">I", len(p)) for p in packed)
    return out + struct.pack(">H", 1) + counts + b"".join(packed)


def pcx_file(w, h, bits, planes, lines, version=5, stride=None, palette16=b"", palette256=None, raw=False):
    """A PCX of `lines` (one bytes object of planes x stride a row), run-length packed."""
    def rle(line):
        out, i = bytearray(), 0
        while i < len(line):
            v, n = line[i], 1
            while i + n < len(line) and line[i + n] == v and n < 63:
                n += 1
            out += bytes([0xC0 | n, v]) if n > 1 or v >= 0xC0 else bytes([v])
            i += n
        return bytes(out)
    stride = stride if stride is not None else ((w * bits + 7) // 8 + 1) // 2 * 2
    head = struct.pack("<BBBBHHHHHH", 10, version, 0 if raw else 1, bits, 0, 0, w - 1, h - 1, 72, 72)
    head += palette16.ljust(48, b"\0")[:48] + b"\0" + bytes([planes]) + struct.pack("<HH", stride, 1)
    body = b"".join(line if raw else rle(line) for line in lines)
    return head.ljust(128, b"\0") + body + (b"\x0c" + palette256 if palette256 is not None else b"")


def ico_file(entries, kind=1):
    """An icon or cursor of `entries` [(width, height, colours, planes, bpp, picture bytes)]."""
    out = struct.pack("<HHH", 0, kind, len(entries))
    at = 6 + 16 * len(entries)
    body = b""
    for w, h, colours, planes, bpp, pic in entries:
        out += struct.pack("<BBBBHHII", w % 256, h % 256, colours, 0, planes, bpp, len(pic), at + len(body))
        body += pic
    return out + body


def dib_icon(np, pixels, bits, palette=None, mask=None):
    """A bitmap picture for an icon: BITMAPINFOHEADER with twice the height, the colours (bottom
    row first) and the AND mask (1: transparent)."""
    h, w = pixels.shape[:2]
    head = struct.pack("<IiiHHIIiiII", 40, w, 2 * h, 1, bits, 0, 0, 0, 0, 0, 0)
    pal = b"" if palette is None else b"".join(bytes([b, g, r, 0]) for r, g, b in palette)
    rows = []
    for y in range(h - 1, -1, -1):
        row = pixels[y]
        if bits == 32:
            line = np.dstack([row[:, 2], row[:, 1], row[:, 0], row[:, 3]]).tobytes()
        elif bits == 24:
            line = row[:, ::-1].tobytes()
        else:
            per = 8 // bits
            v = np.zeros(-(-w // per) * per, np.uint8)
            v[:w] = row
            line = bytes(int(sum(int(v[i + k]) << (8 - bits * (k + 1)) for k in range(per))) for i in range(0, len(v), per))
        rows.append(line + b"\0" * (-len(line) % 4))
    m = np.zeros((h, w), np.uint8) if mask is None else mask
    mrows = []
    for y in range(h - 1, -1, -1):
        v = np.zeros(-(-w // 32) * 32, np.uint8)
        v[:w] = m[y]
        mrows.append(np.packbits(v).tobytes())
    return head + pal + b"".join(rows) + b"".join(mrows)


def make_rare_p58(put, np, Image, imagecodecs):
    """P5-8: the rare kinds of formats.READERS (PHASE5_DESIGN 4.9) and the dropped kinds (4.10):
    each kind's sound files, damaged ones and hostile headers, with Python's answer for each."""
    H, W = 37, 53
    pic = photo(np, H, W, seed=58)
    grey = (pic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8)
    ramp = (np.arange(W)[None, :] * 255 // (W - 1) * np.ones((H, 1), int)).astype(np.uint8)
    rgba = np.dstack([pic, ramp])
    rng = np.random.default_rng(58)

    def pillow(picture, fmt, mode=None, **kw):
        blob = io.BytesIO()
        img = Image.fromarray(picture)
        if mode:
            img = img.convert(mode)
        img.save(blob, fmt, **kw)
        return blob.getvalue()

    def pil_img(img, fmt, **kw):
        blob = io.BytesIO()
        img.save(blob, fmt, **kw)
        return blob.getvalue()

    # -- APNG (the PNG module; imagecodecs' frame 0 in Python) -------------------------------
    put("apng_rgb.apng", imagecodecs.apng_encode(np.stack([pic, pic[::-1]])), "APNG of two RGB frames (imagecodecs)")
    put("apng_rgba.apng", imagecodecs.apng_encode(np.stack([rgba, rgba[:, ::-1]])), "APNG of two RGBA frames")
    put("apng_rgb16.apng", imagecodecs.apng_encode(np.stack([pic.astype(np.uint16) * 257] * 2)), "16-bit RGB APNG")
    put("apng_grey.apng", imagecodecs.apng_encode(np.stack([grey, 255 - grey])), "grey APNG")
    actl = png_chunk(b"acTL", struct.pack(">II", 1, 0))
    fctl = png_chunk(b"fcTL", struct.pack(">IIIIIHHBB", 0, W, H, 0, 0, 1, 10, 0, 0))
    put("apng_grey2.apng", png_file(np, grey >> 6, 2, 0, [actl, fctl]), "2-bit grey APNG (one frame)")
    plte = png_chunk(b"PLTE", bytes(rng.integers(0, 256, 48, dtype=np.uint8)))
    trns = png_chunk(b"tRNS", bytes(range(0, 256, 16)))
    put("apng_palette_trns.apng", png_file(np, grey >> 4, 4, 3, [plte, trns, actl, fctl]), "4-bit palette APNG with tRNS")
    key = png_chunk(b"tRNS", struct.pack(">HHH", int(pic[0, 0, 0]), int(pic[0, 0, 1]), int(pic[0, 0, 2])))
    put("apng_rgb_key.apng", png_file(np, pic, 8, 2, [key, actl, fctl]), "RGB APNG with a colour key")
    put("apng_default_not_frame.apng", png_file(np, pic, 8, 2, [actl]), "APNG whose default picture is outside the animation")
    # Damaged APNGs (P5-8 review): which of Python's readers takes each (png/apng.rs).
    bad_trns = trns[:-1] + bytes([trns[-1] ^ 1])
    put("apng_bad_crc.apng", png_file(np, grey >> 4, 4, 3, [plte, bad_trns, actl, fctl]),
        "palette APNG whose tRNS checksum is wrong: imagecodecs drops the tRNS")
    two = imagecodecs.apng_encode(np.stack([pic, pic[::-1]]))
    at = 8
    while two[at + 4:at + 8] != b"IDAT":
        at += 12 + struct.unpack_from(">I", two, at)[0]
    idat_end = at + 8 + struct.unpack_from(">I", two, at)[0]
    put("apng_idat_crc.apng", two[:idat_end] + bytes([two[idat_end] ^ 0xFF]) + two[idat_end + 1:],
        "APNG whose IDAT checksum is wrong: imagecodecs refuses it, Pillow reads it")
    put("apng_cut.apng", two[:(at + 8 + idat_end) // 2], "APNG cut inside its picture data: libvips refuses its pixels")
    put("apng_cut_crc.apng", two[:idat_end + 2], "APNG cut inside the IDAT checksum: Pillow reads it")

    # -- JPEG XR (Windows' codec here; jxrlib in Python but for 8-bit RGB) --------------------
    enc = imagecodecs.jpegxr_encode
    for dt in ("uint8", "uint16", "float16", "float32"):
        if dt == "uint8":
            c1, c3, c4 = grey, pic, rgba
        elif dt == "uint16":
            c1, c3, c4 = grey.astype(np.uint16) * 257, pic.astype(np.uint16) * 257, rgba.astype(np.uint16) * 257
        else:
            c1, c3, c4 = ((a.astype(np.float32) / 200).astype(dt) for a in (grey, pic, rgba))
        put(f"jxr_{dt}_grey.jxr", enc(c1, level=1.0), f"{dt} grey JPEG XR (lossless)")
        put(f"jxr_{dt}_rgb.jxr", enc(c3, level=1.0), f"{dt} RGB JPEG XR (lossless)")
        put(f"jxr_{dt}_rgba.jxr", enc(c4, level=1.0, hasalpha=True), f"{dt} RGBA JPEG XR (lossless)")
    put("jxr_uint8_rgb_lossy.jxr", enc(pic, level=0.7), "8-bit RGB JPEG XR, lossy")
    put("jxr_float16_rgba_lossy.jxr", enc((rgba.astype(np.float32) / 255).astype(np.float16), level=0.8, hasalpha=True),
        "half RGBA, lossy (an HDR screenshot's layout)")
    put("jxr_cmyk8.jxr", enc(rgba, level=1.0, photometric="CMYK"), "8-bit CMYK JPEG XR")
    put("jxr_cmyk16.jxr", enc(rgba.astype(np.uint16) * 257, level=1.0, photometric="CMYK"), "16-bit CMYK JPEG XR")
    whole = enc(grey, level=1.0)
    put("jxr_cut.jxr", whole[: len(whole) * 2 // 3], "grey JPEG XR cut short (Python: jxrlib's part, warned; here Damaged)")
    put("jxr_junk_pixels.jxr", whole[:len(whole) // 2] + rng.integers(0, 256, len(whole) - len(whole) // 2, dtype=np.uint8).tobytes(),
        "grey JPEG XR whose picture data is noise")
    # Cut inside the directory (`_jxr_cut_short`'s struct.error): jxrlib refuses it, as
    # WMP_errUnsupportedFormat at 60 bytes and WMP_errFail at 100 (GATE1 1.4 item 27).
    put("jxr_dir_cut60.jxr", whole[:60], "grey JPEG XR cut inside its directory, at 60 bytes")
    put("jxr_dir_cut100.jxr", whole[:100], "grey JPEG XR cut inside its directory, at 100 bytes")
    half = enc((rgba.astype(np.float32) / 200).astype(np.float16), level=1.0, hasalpha=True)
    put("jxr_half_rgba_cut.jxr", half[:len(half) * 3 // 10],
        "half RGBA JPEG XR cut at 30% (Python: jxrlib refuses it; here Damaged)")
    # jxrlib's N-channel layouts (photometric NCH), and its black and white.
    nch = rng.integers(0, 256, (H, W, 9), dtype=np.uint8)
    for n, alpha, dt in ((3, False, "uint8"), (4, False, "uint8"), (5, True, "uint8"), (8, False, "uint8"),
                         (6, False, "uint16"), (9, True, "uint16")):
        a = nch[:, :, :n].astype(dt) * (257 if dt == "uint16" else 1)
        put(f"jxr_nch{n}{'a' if alpha else ''}_{dt}.jxr", enc(a, level=1.0, photometric=100, hasalpha=alpha),
            f"{n}-channel {dt} JPEG XR{' with alpha' if alpha else ''} (jxrlib's NCH)")
    put("jxr_bool.jxr", enc(grey > 128, level=1.0), "black and white JPEG XR (jxrlib)")
    # Windows' own encoder's layouts (WPF): BGR, BGRA and their padded and packed forms,
    # premultiplied RGBA, padded float RGB, black and white.
    wpf, u8 = [], np.random.default_rng(81)
    for fmt, bpp in (("Bgr24", 24), ("Bgr32", 32), ("Bgra32", 32), ("Pbgra32", 32), ("Prgba64", 64),
                     ("Prgba128Float", 128), ("Rgb128Float", 128), ("BlackWhite", 1)):
        row = (W * bpp + 7) // 8
        stride = row + (-row) % 4
        if fmt.endswith("Float"):
            data = (u8.random((H, stride // 4)) * 1.1).astype("<f4").tobytes()
        else:
            data = u8.integers(0, 256, H * stride, dtype=np.uint8).tobytes()
        wpf.append((f"jxr_wpf_{fmt.lower()}", fmt, W, H, stride, data))
    for fmt in ("Bgr555", "Bgr565", "Bgr101010"):
        stride, data = wpf_pattern(np, fmt, W, H)
        wpf.append((f"jxr_wpf_{fmt.lower()}", fmt, W, H, stride, data))
    for fmt, channels, dt in (("Bgr24", 3, "<u1"), ("Bgr32", 4, "<u1"), ("Bgra32", 4, "<u1"), ("Rgb48", 3, "<u2")):
        a = np.dstack([pic, ramp])[:, :, :channels].astype(dt) * (257 if dt == "<u2" else 1)
        row = W * channels * np.dtype(dt).itemsize
        stride = row + (-row) % 4
        rows = np.zeros((H, stride), np.uint8)
        rows[:, :row] = np.ascontiguousarray(a).view(np.uint8).reshape(H, row)
        wpf.append((f"jxr_wpf_brightness_{fmt.lower()}", fmt, W, H, stride, rows.tobytes()))
    for name, blob in wpf_jpeg_xr(wpf).items():
        put(name + ".jxr", blob, f"{name[8:]} JPEG XR by Windows' own encoder (WPF), " +
            ("lossy, brightness alone" if "_brightness_" in name else "lossless"))

    # -- DDS (bcdec's BC1-BC5, then Pillow's readers) -------------------------------------------
    def blocks(n, size):
        return rng.integers(0, 256, n * size, dtype=np.uint8).tobytes()
    nb = ((W + 3) // 4) * ((H + 3) // 4)
    for cc, size in ((b"DXT1", 8), (b"DXT3", 16), (b"DXT5", 16), (b"BC4U", 8), (b"ATI1", 8), (b"BC5U", 16), (b"ATI2", 16)):
        put(f"dds_{cc.decode().lower()}.dds", dds_file(W, H, fourcc=cc, data=blocks(nb, size)), f"{cc.decode()} DDS (bcdec)")
    b1 = rng.integers(0, 256, (nb, 8), dtype=np.uint8)
    b1[:, :4] = np.sort(b1[:, :4].copy().view("<u2"), axis=1).view(np.uint8)      # c0 <= c1: BC1's transparent mode
    put("dds_dxt1_alpha.dds", dds_file(W, H, fourcc=b"DXT1", data=b1.tobytes()), "DXT1 in its 1-bit alpha mode")
    for name, g, size in (("bc1", 71, 8), ("bc2", 74, 16), ("bc3", 77, 16), ("bc4", 80, 8), ("bc5", 83, 16)):
        put(f"dds_dx10_{name}.dds", dds_file(W, H, dxgi=g, data=blocks(nb, size)), f"DX10 {name.upper()} DDS (bcdec)")
    nb1 = ((W // 2 + 3) // 4) * ((H // 2 + 3) // 4)
    put("dds_dx10_array_mips.dds", dds_file(W, H, dxgi=71, array=3, mips=2, data=blocks((nb + nb1) * 3, 8)),
        "DX10 BC1 array of 3 with mipmaps: the first layer")
    put("dds_cube.dds", dds_file(W, H, fourcc=b"DXT5", caps2=0xFE00, data=blocks(nb * 6, 16)), "DXT5 cube map: its first face")
    put("dds_volume.dds", dds_file(W, H, fourcc=b"DXT1", depth=3, caps2=0x200000, data=blocks(nb * 3, 8)), "DXT1 volume: its first slice")
    # The header's depth counts only with DDSD_DEPTH; mipMapCount only for a cube or an array.
    one = dds_file(W, H, fourcc=b"DXT1", data=blocks(nb, 8))
    def poke(blob, *pairs):
        b = bytearray(blob)
        for off, value in pairs:
            struct.pack_into("<I", b, off, value)
        return bytes(b)
    put("dds_depth_noflag.dds", poke(one, (24, 70000)), "DXT1 DDS with a depth of 70,000 but no DDSD_DEPTH flag")
    put("dds_depth_huge.dds", poke(one, (24, 70000), (8, 0x1007 | 0x800000), (112, 0x200000)),
        "DXT1 volume of 70,000 slices (out of range)")
    put("dds_depth_zero.dds", poke(one, (8, 0x1007 | 0x800000)), "DXT1 DDS with DDSD_DEPTH and a depth of 0")
    put("dds_mips_over.dds", poke(one, (28, 1000), (8, 0x1007 | 0x20000)), "DXT1 DDS claiming 1,000 smaller copies")
    cube = dds_file(W, H, fourcc=b"DXT1", caps2=0xFE00, data=blocks(nb * 6, 8))
    put("dds_cube_mips_over.dds", poke(cube, (28, 7)), "DXT1 cube claiming 7 levels, one more than its size has")
    put("dds_bc7.dds", dds_file(W, H, dxgi=98, data=blocks(nb, 16)), "BC7 DDS (bcdec)")
    put("dds_bc6h.dds", dds_file(W, H, dxgi=95, data=blocks(nb, 16)), "BC6H DDS (bcdec)")
    put("dds_rgb24.dds", pillow(pic, "DDS"), "uncompressed RGB DDS (Pillow)")
    put("dds_rgba32.dds", pillow(rgba, "DDS"), "uncompressed RGBA DDS (Pillow)")
    put("dds_l8.dds", pillow(grey, "DDS"), "8-bit luminance DDS (Pillow)")
    put("dds_la8.dds", pillow(np.dstack([grey, ramp]), "DDS"), "luminance and alpha DDS (Pillow)")
    v565 = ((pic[:, :, 0].astype(np.uint16) >> 3 << 11) | (pic[:, :, 1].astype(np.uint16) >> 2 << 5) | (pic[:, :, 2].astype(np.uint16) >> 3))
    put("dds_rgb565.dds", dds_file(W, H, bitcount=16, masks=(0xF800, 0x7E0, 0x1F, 0), data=v565.astype("<u2").tobytes()),
        "16-bit 5-6-5 DDS (Pillow)")
    pal = rng.integers(0, 256, (256, 4), dtype=np.uint8)
    put("dds_palette.dds", dds_file(W, H, pf_flags=0x20, bitcount=8, data=pal.tobytes() + grey.tobytes()), "8-bit palette DDS (Pillow)")
    put("dds_dx10_rgba8.dds", dds_file(W, H, dxgi=28, data=rgba.tobytes()), "DX10 R8G8B8A8 DDS (Pillow)")
    for fmt in ("DXT1", "DXT3", "DXT5", "BC5"):
        try:
            put(f"dds_pillow_{fmt.lower()}.dds", pillow(rgba if fmt != "BC5" else pic, "DDS", pixel_format=fmt), f"{fmt} DDS written by Pillow")
        except Exception:                                   # noqa: BLE001  (an older Pillow writes fewer)
            pass
    put("dds_bc5s.dds", dds_file(W, H, fourcc=b"BC5S", data=blocks(nb, 16)), "BC5S DDS (Pillow only)")
    put("dds_dxt2.dds", dds_file(W, H, fourcc=b"DXT2", data=blocks(nb, 16)), "DXT2 DDS (read by neither)")
    full = dds_file(W, H, fourcc=b"DXT1", data=blocks(nb, 8))
    put("dds_cut.dds", full[:-11], "DXT1 DDS cut short")
    put("dds_header_cut.dds", full[:100], "DDS cut inside its header")
    put("dds_no_pixels.dds", full[:128], "DDS with a header and no pixels")
    put("dds_zero_width.dds", dds_file(0, H, fourcc=b"DXT1", data=blocks(nb, 8)), "DDS of width 0")
    put("dds_alpha_only.dds", dds_file(W, H, pf_flags=0x2, bitcount=8, masks=(0, 0, 0, 0xFF), data=grey.tobytes()),
        "DDS of alpha only (neither reads it)")
    put("dds_rgb_cut.dds", pillow(pic, "DDS")[:2000], "uncompressed DDS cut short (Pillow)")

    # -- OpenEXR (the exr crate) --------------------------------------------------------------
    lin = (pic.astype(np.float32) / 255) ** 2.2
    lina = np.dstack([lin * (ramp[:, :, None] / 255), ramp.astype(np.float32) / 255]).astype(np.float32)
    ee = imagecodecs.exr_encode
    put("exr_half_rgb.exr", ee(lin.astype(np.float16), compression="NONE"), "half RGB OpenEXR, uncompressed")
    put("exr_float_rgba.exr", ee(lina, compression="ZIP"), "float RGBA OpenEXR (premultiplied), ZIP")
    put("exr_half_grey.exr", ee(lin[:, :, 1].astype(np.float16), compression="PIZ"), "half Y OpenEXR, PIZ")
    put("exr_half_ya.exr", ee(lina[:, :, 1::2].astype(np.float16), compression="ZIPS"), "half Y and A OpenEXR")
    put("exr_uint.exr", ee(grey.astype(np.uint32) * 1000, compression="RLE"), "32-bit unsigned Y OpenEXR, RLE")
    for comp in ("RLE", "ZIPS", "ZIP", "PIZ", "PXR24", "B44", "B44A", "DWAA", "DWAB"):
        put(f"exr_comp_{comp.lower()}.exr", ee(lina.astype(np.float16), compression=comp), f"half RGBA OpenEXR, {comp}")
    put("exr_comp_pxr24_float.exr", ee(lin, compression="PXR24"), "float RGB OpenEXR, PXR24")
    for comp in ("HTJ2K256", "LJ2K", "ZSTD"):
        put(f"exr_comp_{comp.lower()}.exr", ee(lin.astype(np.float16), compression=comp), f"{comp} OpenEXR (dropped)")
    half = lin.astype(np.float16)
    put("exr_layers.exr", exr_file(np, [("diffuse.R", half[:, :, 0]), ("diffuse.G", half[:, :, 1]), ("diffuse.B", half[:, :, 2]),
                                        ("Z", lin[:, :, 0]), ("normal.X", half[:, :, 1])]), "OpenEXR with layers and depth")
    put("exr_lower_rgb.exr", exr_file(np, [("r", half[:, :, 0]), ("g", half[:, :, 1]), ("b", half[:, :, 2]), ("a", half[:, :, 1])]),
        "OpenEXR with lower-case channel names")
    put("exr_depth_only.exr", exr_file(np, [("Z", lin[:, :, 0]), ("id", grey.astype(np.uint32))]), "OpenEXR of depth and ids only")
    put("exr_mixed.exr", exr_file(np, [("R", half[:, :, 0]), ("G", lin[:, :, 1]), ("B", half[:, :, 2])]), "half and float channels")
    put("exr_mixed_uint.exr", exr_file(np, [("R", half[:, :, 0]), ("G", half[:, :, 1]), ("B", grey.astype(np.uint32))]),
        "half and unsigned channels")
    rgb3 = [("R", half[:, :, 0]), ("G", half[:, :, 1]), ("B", half[:, :, 2])]
    put("exr_tiled.exr", exr_file(np, rgb3, tiles=(16, 16)), "tiled OpenEXR")
    put("exr_decreasing.exr", exr_file(np, rgb3, line_order=1), "OpenEXR stored bottom row first")
    put("exr_window.exr", exr_file(np, rgb3, window=(-7, 11)), "OpenEXR whose data window starts off the origin")
    put("exr_five.exr", exr_file(np, [(n, half[:, :, k % 3]) for k, n in enumerate("ABCDE")]), "OpenEXR of five channels named A to E")
    whole = ee(lin.astype(np.float16), compression="NONE")
    put("exr_cut.exr", whole[: len(whole) * 2 // 3], "OpenEXR cut short")
    put("exr_header_cut.exr", whole[:60], "OpenEXR cut inside its header")
    # P5-8 review: header values OpenEXR reads past and the exr crate refuses (the native reader puts
    # them right in a copy of the header), two OpenEXR refuses (the native reader says its words), and
    # one the crate still refuses where OpenEXR reads it (GATE1 1.4 item 31).
    def exr_attr(data, name):
        """(where the attribute starts, where its type starts, where its value starts) in the first header."""
        at = 8
        while data[at] != 0:
            ne = data.index(b"\0", at)
            te = data.index(b"\0", ne + 1)
            size, = struct.unpack_from("<i", data, te + 1)
            if data[at:ne] == name:
                return at, ne + 1, te + 5
            at = te + 5 + size
        raise KeyError(name)

    def exr_edit(data, name, part, new):
        out = bytearray(data)
        at = exr_attr(out, name)[{"name": 0, "type": 1, "value": 2}[part]]
        out[at:at + len(new)] = new
        return bytes(out)
    put("exr_type_odd.exr", exr_edit(whole, b"type", "value", b"scanlinXimage"),
        "OpenEXR whose type attribute is none of the four (OpenEXR goes by the version field)")
    put("exr_lineorder_7.exr", exr_edit(whole, b"lineOrder", "value", b"\x07"), "OpenEXR of line order 7")
    zipped = ee(lin.astype(np.float16), compression="ZIP")
    put("exr_comp_retyped.exr", exr_edit(zipped, b"compression", "type", b"compresSion"),
        "ZIP OpenEXR whose compression attribute's type is damaged (OpenEXR takes ZIP)")
    put("exr_dispwin_renamed.exr", exr_edit(whole, b"displayWindow", "name", b"displayWindoW"),
        "OpenEXR whose display window's name is damaged (OpenEXR takes a default)")
    put("exr_aspect_neg.exr", exr_edit(whole, b"pixelAspectRatio", "value", struct.pack("<f", -1)),
        "OpenEXR of pixel aspect ratio -1 (OpenEXR refuses it)")
    put("exr_dispwin_inside_out.exr", exr_edit(whole, b"displayWindow", "value", struct.pack("<4i", 5, 5, 2, 2)),
        "OpenEXR whose display window is inside out (OpenEXR refuses it)")
    swapped = bytearray(whole)
    first = exr_attr(swapped, b"channels")[2]
    assert swapped[first:first + 2] == b"B\0" and swapped[first + 36:first + 38] == b"R\0"
    swapped[first], swapped[first + 36] = ord("R"), ord("B")
    put("exr_unsorted.exr", swapped, "OpenEXR of channels listed R, G, B (not sorted: the exr crate refuses it)")

    # -- Radiance HDR ----------------------------------------------------------------------------
    flat = imagecodecs.rgbe_encode(lin)
    put("rgbe_rle.hdr", flat, "Radiance HDR (imagecodecs)")
    size_at = flat.index(b"\n\n") + 2
    body = flat[flat.index(b"\n", size_at) + 1:]
    head = flat[:size_at]
    for res, note in ((b"+Y %d +X %d" % (H, W), "bottom row first"), (b"-Y %d -X %d" % (H, W), "right to left"),
                      (b"+X %d +Y %d" % (W, H), "column by column")):
        put(f"rgbe_{note.split()[0]}.hdr", head + res + b"\n" + body, f"Radiance HDR stored {note}")
    put("rgbe_cut.hdr", flat[: len(flat) * 2 // 3], "Radiance HDR cut short")
    put("rgbe_no_format.hdr", b"#?RADIANCE\nEXPOSURE=1\n\n-Y 2 +X 2\n" + bytes(16), "Radiance HDR without its FORMAT line")
    put("rgbe_trailing.hdr", flat + b"junk", "Radiance HDR with bytes after its picture")
    put("rgbe_xyze.hdr", flat.replace(b"32-bit_rle_rgbe", b"32-bit_rle_xyze"), "Radiance HDR in XYZE")
    put("rgbe_no_rows.hdr", b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 0 +X 5\n", "Radiance HDR of no rows")

    # -- Photoshop ----------------------------------------------------------------------------------
    rgbp = np.moveaxis(pic, 2, 0)
    rgbap = np.moveaxis(rgba, 2, 0)
    icc = b"\0" * 128 + b"a profile, of sorts"
    put("psd_rgb8.psd", psd_file(np, rgbp, 3, 8), "8-bit RGB Photoshop, raw")
    put("psd_rgb8_rle.psd", psd_file(np, rgbp, 3, 8, compression=1, icc=icc), "8-bit RGB Photoshop, RLE, with a profile")
    put("psd_rgb16.psd", psd_file(np, rgbp.astype(np.uint16) * 257, 3, 16, compression=1), "16-bit RGB Photoshop, RLE")
    put("psd_rgb32.psd", psd_file(np, rgbp.astype(np.float32) / 255, 3, 32), "32-bit RGB Photoshop")
    put("psd_grey8.psd", psd_file(np, grey[None], 1, 8, compression=1), "8-bit grey Photoshop")
    put("psd_grey16.psd", psd_file(np, grey[None].astype(np.uint16) * 257, 1, 16), "16-bit grey Photoshop")
    put("psd_duotone.psd", psd_file(np, grey[None], 8, 8, colour_data=b"duotone curves"), "duotone Photoshop")
    put("psd_cmyk8.psd", psd_file(np, rgbap, 4, 8, compression=1), "8-bit CMYK Photoshop")
    put("psd_cmyk16.psd", psd_file(np, rgbap.astype(np.uint16) * 257, 4, 16), "16-bit CMYK Photoshop")
    put("psd_lab8.psd", psd_file(np, rgbp, 9, 8), "8-bit Lab Photoshop")
    put("psd_rgba8.psd", psd_file(np, rgbap, 3, 8, compression=1, transparent=True), "8-bit RGB Photoshop, transparent merged picture")
    put("psd_rgba16.psd", psd_file(np, rgbap.astype(np.uint16) * 257, 3, 16, transparent=True),
        "16-bit RGB Photoshop, transparent merged picture")
    put("psd_psb.psb", psd_file(np, rgbp, 3, 8, version=2, compression=1), "PSB (large document) RGB, RLE")
    put("psd_indexed.psd", psd_file(np, grey[None], 2, 8, colour_data=bytes(768)), "indexed Photoshop (dropped)")
    put("psd_bitmap.psd", psd_file(np, (grey[None] > 127).astype(np.uint8), 0, 1), "bitmap-mode Photoshop (dropped)")
    put("psd_multichannel.psd", psd_file(np, rgbp, 7, 8), "multichannel Photoshop (Pillow: its first channel)")
    good = psd_file(np, rgbp, 3, 8)
    put("psd_cut.psd", good[: len(good) * 2 // 3], "Photoshop cut short")
    rle = bytearray(psd_file(np, rgbp, 3, 8, compression=1))
    rle[-200:] = bytes(200)
    put("psd_bad_rle.psd", bytes(rle), "Photoshop whose packed rows are damaged")
    zipped = bytearray(good)
    at = len(good) - 3 * H * W - 2
    zipped[at:at + 2] = b"\0\x02"
    put("psd_zip.psd", bytes(zipped), "Photoshop whose merged picture is ZIP-compressed (dropped)")
    # What `_read_psd` refuses and Pillow's reader reads, or refuses in its own words.
    zipped[at:at + 2] = b"\0\x07"
    put("psd_comp7.psd", bytes(zipped), "Photoshop of compression 7 (no such): refused by both")
    put("psd_mode0_8bit.psd", psd_file(np, grey[None], 0, 8), "bitmap-mode Photoshop at 8 bits (Pillow: grey)")
    short = bytes([W - 1]) + grey[H - 1, :W - 1].tobytes()          # a literal of W bytes holding W - 1
    put("psd_lit_short.psd", psd_file(np, grey[None], 1, 8, compression=1, packed_rows={(0, H - 1): short}),
        "grey Photoshop whose last packed row ends inside a literal (neither reader reads it)")
    over = bytes([257 - 100, 99])                                    # a run of 100 in a row of 53
    put("psd_row_over.psd", psd_file(np, rgbp, 3, 8, compression=1, packed_rows={(0, 1): over}),
        "RGB Photoshop whose second row's run overruns it (Pillow reads on)")
    put("psd_run_noval.psd", psd_file(np, rgbp, 3, 8, compression=1, packed_rows={(2, H - 1): bytes([257 - 6])}),
        "RGB Photoshop whose last run has no value byte (Pillow: truncated)")
    put("psd_rgba8_row_over.psd", psd_file(np, rgbap, 3, 8, compression=1, packed_rows={(3, 2): over}),
        "four-channel RGB Photoshop, a run overrunning a row (this viewer's reader reads it)")
    put("psd_cmyk8_row_over.psd", psd_file(np, rgbap, 4, 8, compression=1, packed_rows={(1, 5): over}),
        "8-bit CMYK Photoshop, a run overrunning a row (Pillow's CMYK to RGB)")
    put("psd_lab8_row_over.psd", psd_file(np, rgbp, 9, 8, compression=1, packed_rows={(0, 3): over}),
        "8-bit Lab Photoshop, a run overrunning a row (Pillow's Lab, shown as its lightness)")
    rle = psd_file(np, rgbp, 3, 8, compression=1)
    counts_at = len(rle) - sum(len(psd_packbits(r.tobytes())) for r in rgbp.reshape(3 * H, W)) - 3 * H * 2
    put("psd_counts_cut.psd", rle[:counts_at + 3 * H], "RGB Photoshop cut inside its row counts (an odd length)")
    multi = psd_file(np, rgbp, 7, 8)
    put("psd_multichannel_cut.psd", multi[: len(multi) - 2 * H * W - 30],
        "multichannel Photoshop cut inside its first channel (Pillow: truncated)")
    put("psd_cmyk_two.psd", psd_file(np, rgbap[:2], 4, 8), "CMYK Photoshop of two channels (Pillow: not enough channels)")

    # -- PFM and PAM ------------------------------------------------------------------------------------
    linf = lin.astype(np.float32)
    put("pfm_rgb_le.pfm", b"PF\n%d %d\n-1.0\n" % (W, H) + linf[::-1].astype("<f4").tobytes(), "colour PFM, little-endian")
    put("pfm_rgb_be.pfm", b"PF\n%d %d\n1.0\n" % (W, H) + linf[::-1].astype(">f4").tobytes(), "colour PFM, big-endian")
    put("pfm_grey.pfm", b"Pf\n%d %d\n-1\n" % (W, H) + linf[::-1, :, 1].astype("<f4").tobytes(), "grey PFM")
    put("pfm_cut.pfm", (b"PF\n%d %d\n-1.0\n" % (W, H) + linf[::-1].astype("<f4").tobytes())[:5000], "PFM cut short")
    put("pfm_bad_scale.pfm", b"PF\n%d %d\nscale\n" % (W, H) + linf[::-1].astype("<f4").tobytes(), "PFM whose scale is no number")
    put("pfm_grey_comment.pfm", b"Pf\n# made by hand\n%d %d\n-1\n" % (W, H) + linf[::-1, :, 1].astype("<f4").tobytes(),
        "grey PFM with a comment")
    pam = b"P7\nWIDTH %d\nHEIGHT %d\nDEPTH %d\nMAXVAL %d\nTUPLTYPE %s\nENDHDR\n"
    put("pam_rgb.pam", pam % (W, H, 3, 255, b"RGB") + pic.tobytes(), "RGB PAM")
    put("pam_rgba.pam", pam % (W, H, 4, 255, b"RGB_ALPHA") + rgba.tobytes(), "RGB_ALPHA PAM")
    put("pam_grey16.pam", pam % (W, H, 1, 65535, b"GRAYSCALE") + (grey.astype(">u2") * 257).tobytes(), "16-bit grey PAM")
    put("pam_greya.pam", pam % (W, H, 2, 255, b"GRAYSCALE_ALPHA") + np.dstack([grey, ramp]).tobytes(), "grey and alpha PAM")
    put("pam_odd_maxval.pam", pam % (W, H, 3, 1000, b"RGB") + (pic.astype(np.uint32) * 1000 // 255).astype(">u2").tobytes(), "PAM of maxval 1000")
    put("pam_bw.pam", pam % (W, H, 1, 1, b"BLACKANDWHITE") + (grey > 127).astype(np.uint8).tobytes(), "black-and-white PAM")
    put("pam_cut.pam", (pam % (W, H, 3, 255, b"RGB") + pic.tobytes())[:3000], "PAM cut short")
    put("pam_no_end.pam", b"P7\nWIDTH 4\nHEIGHT 4\nDEPTH 3\nMAXVAL 255\n" + bytes(48), "PAM without ENDHDR")

    # -- ICO and CUR -------------------------------------------------------------------------------------
    sq = rgba[:32, :32].copy()
    put("ico_png.ico", pillow(sq, "ICO", sizes=[(16, 16), (32, 32)]), "icon of PNG pictures (Pillow)")
    put("ico_bmp32.ico", pillow(sq, "ICO", sizes=[(16, 16), (32, 32)], bitmap_format="bmp"), "icon of 32-bit bitmaps (Pillow)")
    idx = (grey[:32, :32] >> 4).astype(np.uint8)
    palette16 = [tuple(int(v) for v in rng.integers(0, 256, 3)) for _ in range(16)]
    mask = (ramp[:32, :32] < 100).astype(np.uint8)
    p4 = dib_icon(np, idx, 4, palette16, mask)
    p8 = dib_icon(np, grey[:32, :32], 8, [(i, 255 - i, i // 2) for i in range(256)], mask)
    p1 = dib_icon(np, (grey[:32, :32] > 127).astype(np.uint8), 1, [(0, 0, 0), (255, 255, 255)], mask)
    p24 = dib_icon(np, pic[:32, :32], 24, None, mask)
    put("ico_4bit.ico", ico_file([(32, 32, 16, 0, 0, p4)]), "16-colour icon with an AND mask, planes and bits left 0")
    put("ico_sizes.ico", ico_file([(32, 32, 16, 1, 4, p4), (32, 32, 0, 1, 8, p8), (16, 16, 0, 1, 24, dib_icon(np, pic[:16, :16], 24))]),
        "icon of three pictures")
    put("ico_1bit.ico", ico_file([(32, 32, 2, 1, 1, p1)]), "black-and-white icon")
    put("ico_24bit.ico", ico_file([(32, 32, 0, 1, 24, p24)]), "24-bit icon with an AND mask")
    put("cur_24bit.cur", ico_file([(32, 32, 0, 5, 7, p24)], kind=2), "cursor (its hotspot where an icon keeps planes and bits)")
    put("cur_png.cur", bytes([0, 0, 2]) + pillow(sq, "ICO", sizes=[(32, 32)])[3:], "cursor holding a PNG")
    put("ico_cut.ico", ico_file([(32, 32, 0, 1, 24, p24)])[:1500], "icon cut short")
    put("ico_mask_cut.ico", ico_file([(32, 32, 0, 1, 24, p24[:-100])]), "icon whose AND mask is cut short")
    big_png = png_file(np, np.zeros((1, 1), np.uint8), 8, 0)
    big_png = big_png[:16] + struct.pack(">II", 20000, 20000) + big_png[24:]
    put("ico_huge_png.ico", ico_file([(0, 0, 0, 1, 32, big_png)]), "icon whose PNG says 20,000 px a side")
    put("ico_bad_offset.ico", struct.pack("<HHH", 0, 1, 1) + struct.pack("<BBBBHHII", 32, 32, 0, 0, 1, 24, 100, 99999) + bytes(40),
        "icon entry pointing past the file")

    # -- PCX (Pillow, then imagecodecs) ------------------------------------------------------------
    put("pcx_rgb.pcx", pillow(pic, "PCX"), "RGB PCX (Pillow)")
    put("pcx_grey.pcx", pillow(grey, "PCX"), "grey PCX (Pillow)")
    put("pcx_palette.pcx", pillow(pic, "PCX", "P"), "8-bit palette PCX (Pillow)")
    put("pcx_bilevel.pcx", pillow(grey, "PCX", "1"), "black-and-white PCX (Pillow)")
    s1 = ((W + 7) // 8 + 1) // 2 * 2

    def plane_lines(values, planes):
        out = []
        for y in range(H):
            line = b""
            for k in range(planes):
                v = np.zeros(s1 * 8, np.uint8)
                v[:W] = (values[y] >> k) & 1
                line += np.packbits(v).tobytes()
            out.append(line)
        return out
    pal16 = rng.integers(0, 256, 48, dtype=np.uint8).tobytes()
    put("pcx_4plane.pcx", pcx_file(W, H, 1, 4, plane_lines(grey >> 4, 4), palette16=pal16), "16-colour PCX in 4 bit planes")
    put("pcx_2plane.pcx", pcx_file(W, H, 1, 2, plane_lines(grey >> 6, 2), palette16=pal16), "4-colour PCX in 2 bit planes")
    sw = W + W % 2
    put("pcx_rgba.pcx", pcx_file(W, H, 8, 4, [b"".join(np.pad(rgba[y, :, k], (0, sw - W)).tobytes() for k in range(4)) for y in range(H)]),
        "RGBA PCX in 4 planes (imagecodecs)")
    s4 = ((W * 4 + 7) // 8 + 1) // 2 * 2
    nib = np.pad((grey >> 4).astype(np.uint8), ((0, 0), (0, s4 * 2 - W)))
    put("pcx_4bit.pcx", pcx_file(W, H, 4, 1, [bytes((nib[y, 0::2] << 4) | nib[y, 1::2]) for y in range(H)], palette16=pal16),
        "4-bit PCX, one plane (imagecodecs)")
    put("pcx_v3_rgb.pcx", pcx_file(W, H, 8, 3, [b"".join(np.pad(pic[y, :, k], (0, sw - W)).tobytes() for k in range(3)) for y in range(H)],
                                   version=3), "RGB PCX of version 3")
    good = pillow(pic, "PCX")
    put("pcx_cut.pcx", good[: len(good) * 3 // 4], "RGB PCX cut short")
    put("pcx_header_only.pcx", good[:128] + bytes(10), "PCX header with almost no pixels")
    put("pcx_overrun.pcx", good[:128] + bytes([0xFF, 7]) * 400, "PCX whose runs overrun its lines")
    put("pcx_8bit_small.pcx", pcx_file(8, 4, 8, 1, [bytes(8)] * 4), "8-bit PCX smaller than a palette")
    put("pcx_unsupported.pcx", pcx_file(W, H, 8, 2, [bytes(2 * sw)] * H), "8-bit PCX of 2 planes (read by neither)")
    # Runs packed across the ends of scan lines (one stream for the whole picture), in a
    # layout Pillow refuses: imagecodecs cuts each run at the end of its line.
    bands = (np.arange(H)[:, None] // 5 * 40 * np.ones((1, sw), int)).astype(np.uint8)
    stream = b"".join(b"".join(bands[y].tobytes() for _ in range(4)) for y in range(H))
    put("pcx_rle_cross.pcx", pcx_file(W, H, 8, 4, [stream]), "RGBA PCX whose runs cross its scan lines (imagecodecs)")
    pal = rng.integers(0, 256, 768, dtype=np.uint8).tobytes()
    lines = [bytes(grey[y]) + b"\0" * (sw - W) for y in range(H)]
    whole = pcx_file(W, H, 8, 1, lines, raw=True, palette256=pal)
    put("pcx_palette_marker.pcx", whole[:128 + sw * H - 1] + whole[128 + sw * H:],
        "raw 8-bit palette PCX one byte short of its palette (imagecodecs takes the marker for a pixel)")

    small = pic[:16, :16].copy()
    # -- One of each of the ten old kinds (P6-F1, F2; all their varieties: make_legacy.py) -------------
    bw = Image.fromarray(grey[:16, :16]).point(lambda v: 255 if v > 127 else 0).convert("1")
    put("old_icns.icns", pil_img(Image.fromarray(np.dstack([small, small[:, :, 0]])).resize((32, 32)), "ICNS"), "ICNS")
    put("old_sgi.sgi", pillow(small, "SGI"), "SGI")
    put("old_sgi.bw", pillow(grey[:16, :16], "SGI"), "SGI named .bw")
    put("old_xbm.xbm", pil_img(bw, "XBM"), "XBM")
    put("old_xpm.xpm", b'/* XPM */\nstatic char *x[] = {\n"2 2 2 1",\n"a c #FFFFFF",\n"b c #000000",\n"ab",\n"ba"\n};\n', "XPM")
    put("old_ras.ras", struct.pack(">8I", 0x59A66A95, 16, 16, 24, 768, 1, 0, 0) + small[:, :, ::-1].tobytes(), "Sun raster")
    put("old_im.im", pil_img(Image.fromarray(small), "IM"), "IM")
    put("old_msp.msp", pil_img(bw, "MSP"), "MSP")
    put("old_dcx.dcx", struct.pack("<III", 0x3ADE68B1, 12, 0) + pillow(small, "PCX"), "DCX (one PCX page)")
    put("old_blp.blp", pil_img(Image.fromarray(small).quantize(16), "BLP"), "BLP")
    ramp = (np.add.outer(np.arange(512), np.arange(768)) // 5).astype(np.uint8)
    put("old_pcd.pcd", make_legacy.pcd(np, ramp, 156 - ramp[::2, ::2] // 8, 120 + ramp[::2, ::2] // 8, 0), "Photo CD")


# --------------------------------------------------------------------------------------
# P5-7 step 2: the rare JPEG kinds and the TIFF ports (PHASE5_DESIGN 4.8)
# --------------------------------------------------------------------------------------

def libjpeg_tools():
    """cjpeg and jpegtran of the libjpeg-turbo 3.1.0 that turbojpeg-sys builds
    into native\\target (the engine's own decoder; nothing is downloaded):
    the only writers here of arithmetic-coded and lossless JPEG files."""
    import glob
    found = []
    for pattern in (os.path.join(REPO, "native", "target", "release", "build", "turbojpeg-sys*", "*", "bin"),
                    os.path.join(REPO, "native", "target", "release", "build", "turbojpeg-sys*", "*", "out", "bin")):
        found += [d for d in glob.glob(pattern) if os.path.exists(os.path.join(d, "cjpeg.exe"))]
    if not found:
        raise SystemExit("make.py: cjpeg.exe of turbojpeg-sys is needed: build the engine first (build_app.ps1)")
    where = max(found, key=lambda d: os.path.getmtime(os.path.join(d, "cjpeg.exe")))
    return os.path.join(where, "cjpeg.exe"), os.path.join(where, "jpegtran.exe")


def make_rare_jpeg_p57(put, np, imagecodecs, exif):
    """P5-7: 12-bit, lossless (SOF3) and arithmetic-coded (SOF9-11) JPEGs, read
    through libjpeg-turbo as Python reads them (libvips, then Pillow or
    imagecodecs), and the kinds libjpeg refuses (hierarchical SOF5-7,
    SOF13), with Python's words."""
    import tempfile
    cjpeg, jpegtran = libjpeg_tools()
    h, w = 45, 61
    rng = np.random.default_rng(57)
    yy, xx = np.mgrid[:h, :w]
    pic = np.clip(np.dstack([xx * 255 // (w - 1), yy * 255 // (h - 1), (xx + yy) * 255 // (w + h - 2)])
                  + rng.integers(-6, 7, (h, w, 3)), 0, 255).astype(np.uint8)
    grey = np.ascontiguousarray(pic[:, :, 0])
    p12 = pic.astype(np.uint16) * 16 + 7

    def pnm(a, maxval):
        head = f"{'P5' if a.ndim == 2 else 'P6'}\n{a.shape[1]} {a.shape[0]}\n{maxval}\n".encode()
        return head + (a.astype(">u2").tobytes() if maxval > 255 else a.astype(np.uint8).tobytes())

    def cj(args, arr, maxval=255):
        r = subprocess.run([cjpeg] + args, input=pnm(arr, maxval), capture_output=True)
        if r.returncode not in (0, 2):
            raise SystemExit(f"make.py: cjpeg {args}: {r.stderr.decode()}")
        return r.stdout

    def jt(args, data):
        r = subprocess.run([jpegtran] + args, input=data, capture_output=True)
        if r.returncode not in (0, 2):
            raise SystemExit(f"make.py: jpegtran {args}: {r.stderr.decode()}")
        return r.stdout

    def turned(blob, turn):
        return jpeg_splice(blob, [jpeg_segment(0xE1, exif(x0112=turn))])      # (exif() starts with "Exif\0\0")

    def marker(blob, old, new):
        at = blob.index(bytes([0xFF, old]))
        return blob[:at + 1] + bytes([new]) + blob[at + 2:]

    # Arithmetic coding: libvips' libjpeg has no decoder for it, Pillow reads
    # the file (fed 64 KiB at a time), imagecodecs a deep one.
    a8 = cj(["-arithmetic", "-quality", "90"], pic)
    put("jpeg_arith.jpg", a8, "arithmetic-coded baseline 4:2:0 (cjpeg)")
    put("jpeg_arith_grey.jpg", cj(["-arithmetic", "-quality", "90"], grey), "arithmetic-coded grey")
    put("jpeg_arith_progressive.jpg", cj(["-arithmetic", "-progressive", "-quality", "90"], pic),
        "arithmetic-coded progressive (SOF10)")
    put("jpeg_arith_444.jpg", cj(["-arithmetic", "-sample", "1x1", "-quality", "90"], pic), "arithmetic-coded 4:4:4")
    put("jpeg_arith_jpegtran.jpg", jt(["-arithmetic"], cj(["-quality", "90"], pic)),
        "a Huffman JPEG transcoded to arithmetic coding (jpegtran)")
    put("jpeg_arith_turn6.jpg", turned(a8, 6), "arithmetic-coded, EXIF orientation 6")
    put("jpeg_arith_exif_twice.jpg", jpeg_splice(a8, [jpeg_segment(0xE1, b"Exif\0\0" + exif(x0112=6))]),
        "arithmetic-coded, EXIF orientation 6 behind its Exif header written twice (libvips: no turn; Pillow: 6)")
    put("jpeg_arith_cut60.jpg", a8[:len(a8) * 6 // 10], "arithmetic-coded, cut at 60%")
    put("jpeg_arith_cut60_eoi.jpg", a8[:len(a8) * 6 // 10] + b"\xff\xd9", "arithmetic-coded, cut at 60%, an end marker put back")
    zeroed = bytearray(a8)
    zeroed[len(a8) // 2:len(a8) // 2 + 24] = bytes(24)
    put("jpeg_arith_zeroed.jpg", zeroed, "arithmetic-coded, 24 bytes zeroed at the middle")
    noise = np.random.default_rng(3).integers(0, 256, (300, 300, 3), dtype=np.uint8)
    put("jpeg_arith_noise_small.jpg", cj(["-arithmetic", "-quality", "95"], noise[:120, :120]),
        "arithmetic-coded noise under 64 KiB (Pillow reads it)")
    put("jpeg_arith_noise_mid.jpg", cj(["-arithmetic", "-quality", "95"], noise[:200, :200]),
        "arithmetic-coded noise, about 40 KB")
    put("jpeg_arith_noise_big.jpg", cj(["-arithmetic", "-quality", "95"], noise),
        "arithmetic-coded noise over 64 KiB (Pillow's 64 KiB feed starves libjpeg)")
    put("jpeg_arith_progressive_big.jpg", cj(["-arithmetic", "-progressive", "-quality", "95"], noise),
        "arithmetic-coded progressive noise over 64 KiB")
    a = cj(["-arithmetic", "-quality", "95"], noise[:100, :200])
    put("jpeg_arith_no_eoi.jpg", a[:-2], "arithmetic-coded, no end marker")
    put("jpeg_arith_restart.jpg", cj(["-arithmetic", "-quality", "95", "-restart", "1"], noise[:100, :200]),
        "arithmetic-coded with a restart marker every MCU row")
    a12 = cj(["-precision", "12", "-arithmetic", "-quality", "90"], p12, 4095)
    put("jpeg_arith_12bit.jpg", a12, "12-bit arithmetic-coded (imagecodecs reads it)")
    put("jpeg_arith_12bit_progressive.jpg", cj(["-precision", "12", "-arithmetic", "-progressive", "-quality", "90"],
                                               p12, 4095), "12-bit arithmetic-coded progressive")

    # 12 bits a sample: libvips opens it, can't decode it; imagecodecs reads it.
    b12 = cj(["-precision", "12", "-quality", "90"], p12, 4095)
    put("jpeg_12bit_cjpeg.jpg", b12, "12-bit baseline (cjpeg)")
    put("jpeg_12bit_progressive.jpg", cj(["-precision", "12", "-progressive", "-quality", "90"], p12, 4095),
        "12-bit progressive")
    put("jpeg_12bit_grey.jpg", cj(["-precision", "12", "-quality", "90"], p12[:, :, 0], 4095), "12-bit grey")
    put("jpeg_12bit_restart.jpg", cj(["-quality", "95", "-restart", "1", "-precision", "12"],
                                     noise[:100, :200].astype(np.uint16) * 16, 4095), "12-bit with restart markers")
    put("jpeg_12bit_cut60.jpg", b12[:len(b12) * 6 // 10], "12-bit, cut at 60%")
    put("jpeg_12bit_turn3.jpg", turned(b12, 3), "12-bit, EXIF orientation 3 (Python shows it unturned)")
    put("jpeg_12bit_turn6.jpg", turned(b12, 6), "12-bit, EXIF orientation 6, not square (Python refuses it)")

    # Lossless (SOF3): libvips reads 8 bits; 12 and 16 through imagecodecs;
    # other precisions libvips refuses at the header, and imagecodecs reads.
    ll8 = cj(["-lossless", "1"], pic)
    put("jpeg_lossless.jpg", ll8, "lossless (SOF3), predictor 1, 8 bits")
    put("jpeg_lossless_grey.jpg", cj(["-lossless", "7"], grey), "lossless grey, predictor 7")
    put("jpeg_lossless_pt.jpg", cj(["-lossless", "1,2"], pic), "lossless, point transform 2")
    put("jpeg_lossless_restart.jpg", cj(["-lossless", "1", "-restart", "1"], noise[:100, :200]),
        "lossless with restart markers")
    put("jpeg_lossless_cut60.jpg", ll8[:len(ll8) * 6 // 10], "lossless 8-bit, cut at 60%")
    put("jpeg_lossless_turn6.jpg", turned(ll8, 6), "lossless 8-bit, EXIF orientation 6")
    ll12 = cj(["-precision", "12", "-lossless", "1"], p12, 4095)
    put("jpeg_lossless_12bit.jpg", ll12, "lossless 12-bit")
    put("jpeg_lossless_12bit_cut60.jpg", ll12[:len(ll12) * 6 // 10], "lossless 12-bit, cut at 60%")
    put("jpeg_lossless_16bit.jpg", cj(["-precision", "16", "-lossless", "7"], pic.astype(np.uint16) * 257, 65535),
        "lossless 16-bit, predictor 7")
    put("jpeg_lossless_2bit.jpg", cj(["-precision", "2", "-lossless", "1"], pic >> 6, 3), "lossless 2-bit")
    put("jpeg_lossless_7bit.jpg", cj(["-precision", "7", "-lossless", "4"], pic >> 1, 127), "lossless 7-bit, predictor 4")
    put("jpeg_lossless_10bit.jpg", cj(["-precision", "10", "-lossless", "1"], pic.astype(np.uint16) * 4, 1023),
        "lossless 10-bit")
    put("jpeg_lossless_13bit.jpg", cj(["-precision", "13", "-lossless", "6"], pic.astype(np.uint16) * 32, 8191),
        "lossless 13-bit, predictor 6")
    put("jpeg_lossless_sof11.jpg", marker(ll8, 0xC3, 0xCB),
        "a lossless file whose frame marker says arithmetic coding (SOF11), Huffman data kept")

    # What libjpeg refuses at the header: Python's words.
    base = cj(["-quality", "90"], pic)
    put("jpeg_sof5.jpg", marker(base, 0xC0, 0xC5), "a baseline file whose frame marker says hierarchical (SOF5)")
    put("jpeg_sof7.jpg", marker(base, 0xC0, 0xC7), "frame marker SOF7 (hierarchical lossless)")
    put("jpeg_sof13.jpg", marker(base, 0xC0, 0xCD), "frame marker SOF13 (hierarchical arithmetic)")

    # A healthy sequential file whose components come in scans of their own
    # (jpegtran -scans, some cameras and scanners): zune-jpeg gave wrong
    # pixels for the subsampled ones without a word.
    with tempfile.TemporaryDirectory() as tmp:
        def scans(name, script, args, note, arr=pic):
            path = os.path.join(tmp, "scans.txt")
            with open(path, "w") as f:
                f.write(script)
            blob = cj(["-quality", "90", "-scans", path] + args, arr)
            put(f"jpeg_scans_{name}.jpg", blob, note)
            return blob
        each = "0;\n1;\n2;\n"
        s420 = scans("420", each, ["-sample", "2x2"], "baseline 4:2:0, a scan for each component")
        scans("422", each, ["-sample", "2x1"], "baseline 4:2:2, a scan for each component")
        scans("440", each, ["-sample", "1x2"], "baseline 4:4:0, a scan for each component")
        scans("444", each, ["-sample", "1x1"], "baseline 4:4:4, a scan for each component")
        scans("420_two", "0;\n1 2;\n", ["-sample", "2x2"], "baseline 4:2:0, luma alone and both colours together")
        scans("420_restart", each, ["-sample", "2x2", "-restart", "1"], "4:2:0, a scan each, restart markers")
        put("jpeg_scans_420_turn6.jpg", turned(s420, 6), "baseline 4:2:0, a scan each, turned")
        put("jpeg_scans_420_cut80.jpg", s420[:len(s420) * 8 // 10], "baseline 4:2:0, a scan each, cut at 80%")

    # Two components (a colour space libjpeg has no name for): libvips shows
    # the first.
    two = imagecodecs.jpeg8_encode(np.ascontiguousarray(pic[:, :, :2]), level=90)
    put("jpeg_two_components.jpg", two, "two components (imagecodecs)")
    put("jpeg_two_components_progressive.jpg", jt(["-progressive"], two), "two components, progressive (jpegtran)")
    put("jpeg_two_components_arith.jpg", jt(["-arithmetic"], two), "two components, arithmetic-coded (jpegtran)")
    two_noise = imagecodecs.jpeg8_encode(np.ascontiguousarray(noise[:64, :80, :2]), level=95)
    put("jpeg_two_components_cut60.jpg", two_noise[:len(two_noise) * 6 // 10], "two components of noise, cut at 60%")


def make_cmyk_p57(put, tiff, np, imagecodecs, exif, adobe):
    """P5-7: CMYK and YCCK JPEGs, and CMYK TIFFs libvips reads: with a press
    profile of their own, none, one that is not for inks, and one only the
    header's intent finds a table in; turned, damaged, cut; and those Python
    reads the plain way (Pillow, tifffile) after libvips gives up."""
    from icc_profiles import cmyk_profiles, odd_cmyk_profiles
    presses, odd = cmyk_profiles(), odd_cmyk_profiles()
    press, a2b0 = presses["cmyk_lut16"], presses["cmyk_lut16_a2b0"]
    cjpeg, jpegtran = libjpeg_tools()
    h, w = 99, 141
    rgb = photo(np, h, w, seed=77).astype(np.int16)
    black = (255 - rgb.max(axis=2)) * 3 // 4
    ink = np.dstack([255 - rgb - black[:, :, None], black]).clip(0, 255).astype(np.uint8)
    # Full and no ink, each ink alone, and every ink at once.
    for i, patch in enumerate([(0, 0, 0, 0), (255, 0, 0, 0), (0, 255, 0, 0), (0, 0, 255, 0), (0, 0, 0, 255), (255,) * 4]):
        ink[:8, 8 * i:8 * i + 8] = patch
    paper = 255 - ink

    def enc(arr, **kw):
        return imagecodecs.jpeg8_encode(np.ascontiguousarray(arr), **{"level": 92, "colorspace": "CMYK", **kw})

    def jt(args, data):
        r = subprocess.run([jpegtran] + args, input=data, capture_output=True)
        if r.returncode not in (0, 2):
            raise SystemExit(f"make.py: jpegtran {args}: {r.stderr.decode()}")
        return r.stdout

    def with_icc(blob, icc):
        return jpeg_splice(blob, icc_segments(icc, [1, 2], 2))

    # -- JPEG ----------------------------------------------------------------------------
    base = enc(paper)
    ycck = enc(paper, outcolorspace="YCCK", subsampling="420")
    put("jpeg_cmyk_press.jpg", with_icc(base, press), "CMYK, its own press profile (16-bit table)")
    put("jpeg_cmyk_press_lut8.jpg", with_icc(base, presses["cmyk_lut8"]), "CMYK, a press profile of 8-bit tables")
    put("jpeg_cmyk_press_v4.jpg", with_icc(base, presses["cmyk_mab"]), "CMYK, a version 4 press profile")
    put("jpeg_cmyk_press_a2b0.jpg", with_icc(base, a2b0),
        "CMYK, a press profile without the relative table (libvips says so)")
    put("jpeg_cmyk_adobe_rgb.jpg", with_icc(base, adobe), "CMYK carrying the Adobe RGB profile")
    put("jpeg_cmyk_junk_icc.jpg", with_icc(base, b"not a profile" * 20), "CMYK carrying a profile that is none")
    put("jpeg_cmyk_unreadable_icc.jpg", with_icc(base, press.replace(b"mft2", b"zzzz", 1)),
        "CMYK, a press profile whose table can't be read")
    for name in ("empty_mft2_xyz", "empty_mab_lab", "gives_1_lab", "full_l100_v2_intent0"):
        put(f"jpeg_cmyk_{name}.jpg", with_icc(base, odd[name]), f"CMYK, a profile no press has ({name}, icc_profiles.py)")
    put("jpeg_cmyk_no_adobe.jpg", enc(paper, colorspace=None), "four components, no Adobe marker")
    put("jpeg_cmyk_ycck.jpg", ycck, "YCCK (Adobe transform 2), 4:2:0")
    put("jpeg_cmyk_ycck_press.jpg", with_icc(ycck, press), "YCCK, its own press profile")
    put("jpeg_cmyk_progressive.jpg", with_icc(jt(["-progressive"], ycck), press), "YCCK, progressive, a press profile")
    put("jpeg_cmyk_restart.jpg", jt(["-restart", "1"], ycck), "YCCK with restart markers")
    for turn in (3, 6):
        put(f"jpeg_cmyk_turn{turn}.jpg", jpeg_splice(with_icc(ycck, press), [jpeg_segment(0xE1, exif(x0112=turn))]),
            f"YCCK, a press profile, EXIF orientation {turn}")
    for name, blob in (("", base), ("_adobe_rgb", with_icc(base, adobe))):
        put(f"jpeg_cmyk{name}_cut60.jpg", blob[:len(blob) * 6 // 10], f"CMYK{name}, cut at 60%")
        hit = bytearray(blob)
        at = len(blob) * 7 // 10
        hit[at:at + 60] = b"\xff\xd0" * 30
        put(f"jpeg_cmyk{name}_hit.jpg", hit, f"CMYK{name}, 60 bytes of restart markers in its scan")
        put(f"jpeg_cmyk{name}_padded.jpg", blob[:-2] + bytes(7) + blob[-2:], f"CMYK{name}, 7 bytes before its end marker")
    # What `make_jpeg_damage_p57r` does to the other kinds: what is wrong past
    # the last row, restart markers lost or wrong, nothing of the picture left.
    each = jt(["-restart", "1B"], base)                     # (a marker after every block of pixels)
    table = jpeg_segment(0xDB, bytes([7]) + bytes(64))
    for name, icc in (("", None), ("_adobe_rgb", adobe)):
        blob, marked = (with_icc(b, icc) if icc else b for b in (base, each))
        sos = blob.rfind(b"\xff\xda")
        put(f"jpeg_cmyk{name}_tail_dqt.jpg", blob[:-2] + table + b"\xff\xd9",
            f"CMYK{name}, a quantisation table numbered 7 between the scan and the end marker")
        put(f"jpeg_cmyk{name}_tail_scan.jpg", blob[:-2] + blob[sos:], f"CMYK{name}, its scan twice")
        put(f"jpeg_cmyk{name}_no_eoi.jpg", blob[:-2], f"CMYK{name}, no end marker")
        put(f"jpeg_cmyk{name}_no_scan.jpg", blob[:sos + 2 + int.from_bytes(blob[sos + 2:sos + 4], "big")],
            f"CMYK{name}, cut before the first byte of its scan")
        at = [i for i in range(marked.rfind(b"\xff\xda") + 2, len(marked) - 2)
              if marked[i] == 0xFF and 0xD0 <= marked[i + 1] <= 0xD7]
        mid = at[len(at) // 2]
        put(f"jpeg_cmyk{name}_restart_gone.jpg", marked[:mid] + marked[mid + 2:], f"CMYK{name}, a restart marker left out")
        many = bytearray(marked)
        for i in at[:101]:
            many[i + 1] = 0xD0 + (many[i + 1] - 0xD0 + 4) % 8
        put(f"jpeg_cmyk{name}_restart_101_bad.jpg", many,
            f"CMYK{name}, 101 restart markers wrong (libvips gives up at libjpeg's hundredth warning)")
    put("jpeg_cmyk_arith.jpg", with_icc(jt(["-arithmetic"], ycck), press), "YCCK, arithmetic-coded (Pillow reads it)")
    put("jpeg_cmyk_arith_no_eoi.jpg", jt(["-arithmetic"], ycck)[:-2], "YCCK, arithmetic-coded, no end marker")
    put("jpeg_cmyk_arith_turn6.jpg", jpeg_splice(jt(["-arithmetic"], base), [jpeg_segment(0xE1, exif(x0112=6))]),
        "CMYK, arithmetic-coded, EXIF orientation 6")
    put("jpeg_cmyk_12bit.jpg", enc(paper.astype(np.uint16) * 16 + 7, bitspersample=12), "12-bit CMYK (no reader has it)")

    # -- TIFF ----------------------------------------------------------------------------
    def t(name, arr, note, icc=None, spare=None, **kw):
        tags = kw.pop("extratags", [])
        if icc is not None:
            tags = tags + [(34675, "B", len(icc), icc, True)]
        put(name, tiff(arr, photometric="separated", extratags=tags, **{"compression": "lzw", "rowsperstrip": 16, **kw}), note)

    deep = ink.astype(np.uint16) * 257
    deep[8:] ^= np.random.default_rng(78).integers(0, 256, deep[8:].shape, dtype=np.uint16)
    t("tif_cmyk_press_lzw.tif", ink, "CMYK, LZW, its own press profile", press)
    t("tif_cmyk16_press_lzw.tif", deep, "16-bit CMYK, LZW, predictor, a press profile", press, predictor=True)
    t("tif_cmyk16_none.tif", deep, "16-bit CMYK, uncompressed, no profile", compression=None)
    t("tif_cmyk16_unreadable_icc.tif", deep, "16-bit CMYK, a press profile whose table can't be read",
      press.replace(b"mft2", b"zzzz", 1))
    t("tif_cmyk_adobe_rgb_tile.tif", ink, "CMYK, deflate tiles, the Adobe RGB profile", adobe, compression="zlib",
      rowsperstrip=None, tile=(32, 48))
    t("tif_cmyk_press_a2b0.tif", ink, "CMYK, PackBits, a press profile without the relative table", a2b0,
      compression="packbits")
    t("tif_cmyk_planar.tif", np.moveaxis(ink, 2, 0), "CMYK, planes apart, LZW", planarconfig="separate")
    t("tif_cmyk_turn6.tif", ink, "CMYK, LZW, Orientation 6, a press profile", press, extratags=[(274, "H", 1, 6, True)])
    alpha = np.dstack([ink, np.arange(w, dtype=np.uint8)[None, :].repeat(h, 0)])
    t("tif_cmyk_alpha.tif", alpha, "CMYK with alpha, LZW", press, extrasamples=["unassalpha"])
    t("tif_cmyk_spot.tif", alpha, "CMYK with a fifth, unspecified sample, LZW", extrasamples=["unspecified"])
    t("tif_cmyk_jpeg.tif", ink, "CMYK, JPEG strips, a press profile", press, compression="jpeg",
      compressionargs={"level": 92})
    t("tif_cmyk_jpeg_tile.tif", ink, "CMYK, JPEG tiles", compression="jpeg", rowsperstrip=None, tile=(32, 48))
    t("tif_cmyk_jpeg_adobe2.tif", ink, "CMYK, JPEG strips whose Adobe marker says YCCK (not looked at)",
      compression="jpeg", compressionargs={"level": 92, "colorspace": "CMYK", "outcolorspace": "YCCK", "subsampling": "444"})
    good = tiff(ink, photometric="separated", compression="lzw", rowsperstrip=16)
    put("tif_cmyk_cut60.tif", good[:len(good) * 6 // 10], "CMYK, LZW, cut at 60%")
    # Separated, and not CMYK to libvips: an InkSet other than 1, or fewer than four inks.
    not_cmyk = [(332, "H", 1, 2, True)]
    t("tif_cmyk_inkset2.tif", ink, "four inks, InkSet 2 (not CMYK), a press profile", press, extratags=not_cmyk)
    t("tif_cmyk16_inkset2.tif", deep, "four 16-bit inks, InkSet 2", extratags=not_cmyk)
    t("tif_cmyk16_inkset2_five.tif", np.dstack([deep // 200, deep[:, :, 0]]), "five 16-bit inks, InkSet 2",
      extratags=not_cmyk, extrasamples=["unspecified"])
    for n in (1, 3):
        few = tiff(ink[:, :, 0] if n == 1 else ink[:, :, :n], photometric="minisblack" if n == 1 else "rgb",
                   compression="lzw", rowsperstrip=16)
        put(f"tif_separated_{n}.tif", tiff_short_tag(few, 262, 5), f"separated, {n} ink{'s' if n > 1 else ''} a pixel")
    # Every other type of sample: libvips cuts it to 8 bits before the profile (0 to 1 is
    # no ink); what is out of range, infinite or not a number too.
    real = ink * np.float32(1.05) - np.float32(4.5)
    real[40:60] = ink[40:60] / 255
    real[60, :6] = np.array([np.nan, np.inf, -np.inf, 1e9, -1e9, 255.99], np.float32)[:, None]
    t("tif_cmyk_float.tif", real, "32-bit float CMYK, a press profile", press)
    t("tif_cmyk_half.tif", real.astype(np.float16), "16-bit float CMYK, no profile")
    t("tif_cmyk_i8.tif", (ink.astype(np.int16) - 100).clip(-128, 127).astype(np.int8), "8-bit signed CMYK", press)
    t("tif_cmyk_i16.tif", ink.astype(np.int16) * 2 - 100, "16-bit signed CMYK, uncompressed", compression=None)
    wide = ink.astype(np.uint32) + 20
    wide[40:60] <<= 24
    t("tif_cmyk_u32.tif", wide, "32-bit CMYK, a press profile", press)
    t("tif_cmyk_i32_unreadable_icc.tif", wide.astype(np.int64).astype(np.int32),
      "32-bit signed CMYK, a press profile whose table can't be read", press.replace(b"mft2", b"zzzz", 1))
    t("tif_cmyk_float_alpha.tif", np.dstack([real, real[:, :, :1]]), "32-bit float CMYK with alpha (no reader has it)",
      extrasamples=["unassalpha"])
    # JPEG pieces with the planes apart: libtiff's strips, and tiles, which only tifffile reads.
    apart = np.moveaxis(ink, 2, 0)
    t("tif_cmyk_jpeg_planar.tif", apart, "CMYK, JPEG strips, planes apart, a press profile", press, compression="jpeg",
      planarconfig="separate", compressionargs={"level": 92})
    t("tif_cmyk_jpeg_planar_inkset2.tif", apart, "four inks, InkSet 2, JPEG strips, planes apart", compression="jpeg",
      planarconfig="separate", extratags=not_cmyk)
    t("tif_cmyk_jpeg_planar_tile.tif", apart, "CMYK, JPEG tiles, planes apart (tifffile reads it)", press, compression="jpeg",
      planarconfig="separate", rowsperstrip=None, tile=(32, 48))
    t("tif_cmyk_jpeg_420.tif", ink, "CMYK, JPEG strips of YCCK 4:2:0 (libtiff refuses the sampling, tifffile reads it)",
      compression="jpeg", rowsperstrip=32,
      compressionargs={"level": 92, "colorspace": "CMYK", "outcolorspace": "YCCK", "subsampling": "420"})


def tiff_short_tag(blob, tag, value):
    """A little-endian TIFF with its first page's one-value SHORT `tag` set to `value`."""
    out = bytearray(blob)
    ifd = struct.unpack_from("<I", out, 4)[0]
    for i in range(struct.unpack_from("<H", out, ifd)[0]):
        at = ifd + 2 + 12 * i
        if struct.unpack_from("<HHI", out, at) == (tag, 3, 1):
            struct.pack_into("<H", out, at + 8, value)
            return bytes(out)
    raise SystemExit(f"make.py: no SHORT tag {tag}")


def pack_rows(np, arr, bits):
    """Rows of samples below 8 bits packed MSB-first, each row from a new byte."""
    return b"".join(np.packbits(np.unpackbits(row.astype(np.uint8)[:, None], axis=1)[:, 8 - bits:].ravel()).tobytes()
                    for row in arr.reshape(arr.shape[0], -1))


def make_tiff_libtiff_codecs_p57(put, np):
    """P5-7: deflate and PackBits strips on a turned page (Orientation 3, so
    Python reads it with libvips), damaged as libtiff takes damage and
    imagecodecs does not: libtiff stops when the strip is full (what follows,
    a zlib checksum included, is not read), cuts a PackBits run too long for
    the room left with a warning, and words its errors its own way."""
    import zlib
    h, w = 32, 16
    pic = np.random.default_rng(5701).integers(0, 256, (h, w)).astype(np.uint8)
    s0, s1 = pic[:16].tobytes(), pic[16:].tobytes()

    def lit(b):
        return b"".join(bytes([len(b[k:k + 128]) - 1]) + b[k:k + 128] for k in range(0, len(b), 128))

    def page(comp, first, second):
        return tiff_by_hand(w, h, 1, [first, second], 16, comp, 1, [(274, 3, [3])])

    z0, z1 = zlib.compress(s0), zlib.compress(s1)
    for name, first, note in (
            ("tif_vips_deflate_long.tif", zlib.compress(s0 + b"more than the strip holds"),
             "deflate, first strip's stream longer than the strip: libtiff reads the strip"),
            ("tif_vips_deflate_no_sum.tif", z0[:-2], "deflate, first strip's checksum cut: libtiff reads the strip"),
            ("tif_vips_deflate_bad_sum.tif", z0[:-4] + bytes(4), "deflate, first strip's checksum wrong: incorrect data check"),
            ("tif_vips_deflate_cut.tif", z0[:len(z0) // 2], "deflate, first strip cut in half: ZLib error"),
            ("tif_vips_deflate_short.tif", zlib.compress(s0[:200]), "deflate, first strip's stream ends 56 bytes short")):
        put(name, page(8, first, z1), note)
    for name, first, note in (
            ("tif_vips_packbits_trailing.tif", lit(s0) + b"\x7f" * 5, "PackBits, bytes after the full strip: read"),
            ("tif_vips_packbits_overrun.tif", lit(s0[:250]) + bytes([9]) + bytes(range(10)),
             "PackBits, a last literal run 4 bytes too long: libtiff's warning"),
            ("tif_vips_packbits_cut.tif", lit(s0[:200]) + bytes([55]) + s0[200:230], "PackBits, a literal run the data ends inside")):
        put(name, page(32773, first, lit(s1)), note)


def make_tiff_p57(put, tiff, np, tifffile, imagecodecs):
    """P5-7: the TIFF variants of 4.8 that the first fixtures leave out: what
    libvips reads (palettes of every depth, turned pages of every kind, alpha
    turned, YCbCr, a strip over 4,096 rows, strips missing, tags out of
    order), 24-bit floats (tifffile) and old-style LZW with wide codes."""
    h, w = 40, 56
    pic = photo(np, h, w, seed=57)
    grey = (pic.astype(np.uint16).sum(axis=2) // 3).astype(np.uint8)
    ramp = (np.arange(w)[None, :] * 255 // (w - 1) * np.ones((h, 1), int)).astype(np.uint8)
    rng = np.random.default_rng(571)
    lzw = imagecodecs.lzw_encode

    def strips(rows, data_rows, encode=lambda b: b):
        return [encode(b"".join(data_rows[y:y + rows])) for y in range(0, len(data_rows), rows)]

    # Palettes at 1, 2, 4, 8 and 16 bits, with maps of the right length.
    for bits, comp, name in ((1, 1, "tif_palette1.tif"), (2, 5, "tif_palette2_lzw.tif"),
                             (4, 1, "tif_palette4_full.tif"), (4, 5, "tif_palette4_small_values.tif")):
        n = 1 << bits
        idx = (grey.astype(np.uint16) * n // 256).astype(np.uint8)
        rows = [pack_rows(np, idx[y:y + 1], bits) for y in range(h)]
        if name.endswith("small_values.tif"):
            cmap = [int(v) for v in rng.integers(0, 256, 3 * n)]        # all under 256: kept as they are
            note = "4-bit palette, LZW, a map of 16 whose values are all under 256 (libvips keeps them)"
        else:
            cmap = [int(v) * 257 for v in rng.integers(0, 256, 3 * n)]
            note = f"{bits}-bit palette, {'LZW' if comp == 5 else 'uncompressed'}, a map of {n}"
        put(name, tiff_by_hand(w, h, 1, strips(16, rows, lzw if comp == 5 else (lambda b: b)), 16, comp, 3,
                               [(320, 3, cmap)], bits=bits), note)
    levels = [int(v) * 257 for v in range(256)]
    put("tif_palette_grey.tif", tiff_by_hand(w, h, 1, strips(16, [grey[y].tobytes() for y in range(h)], lzw), 16, 5, 3,
                                             [(320, 3, levels[::-1] * 3)]),
        "8-bit palette whose entries are grey (libvips: one band)")
    big = rng.integers(0, 65536, (h, w)).astype("<u2")
    cmap16 = [int(v) for v in rng.integers(0, 65536, 3 * 65536)]
    put("tif_palette16.tif", tiff_by_hand(w, h, 1, [big.tobytes()], h, 1, 3, [(320, 3, cmap16)], bits=16),
        "16-bit palette (a map of 65,536)")
    put("tif_palette_unsorted.tif", tiff_by_hand(w, h, 1, strips(16, [grey[y].tobytes() for y in range(h)], lzw), 16, 5,
                                                 3, [(320, 3, levels * 3)], unsorted=True),
        "8-bit palette, LZW, its first two tags out of order (libtiff warns)")

    # Every turn, through libvips.
    for turn in (2, 3, 4, 5, 7, 8):
        put(f"tif_turn{turn}.tif", tiff(pic, compression="lzw", rowsperstrip=16, extratags=[(274, 3, 1, turn, True)]),
            f"RGB, LZW strips, Orientation {turn}")
    put("tif_turn6_unsorted.tif",
        tiff_by_hand(w, h, 3, strips(16, [pic[y].tobytes() for y in range(h)], lzw), 16, 5, 2, [(274, 3, [6])],
                     unsorted=True), "RGB, LZW, Orientation 6, its first two tags out of order (libtiff warns)")
    put("tif_grey4_turn4.tif", tiff_by_hand(w, h, 1, strips(8, [pack_rows(np, grey[y:y + 1] >> 4, 4) for y in range(h)]),
                                            8, 1, 1, [(274, 3, [4])], bits=4), "4-bit grey, Orientation 4")
    put("tif_grey2_white.tif", tiff_by_hand(w, h, 1, strips(8, [pack_rows(np, grey[y:y + 1] >> 6, 2) for y in range(h)], lzw),
                                            8, 5, 0, bits=2), "2-bit grey, MinIsWhite, LZW")
    bilevel = (grey > 120).astype(np.uint8)
    put("tif_bilevel_turn7.tif",
        tiff_by_hand(w, h, 1, strips(8, [pack_rows(np, bilevel[y:y + 1], 1) for y in range(h)],
                                     lambda b: imagecodecs.packbits_encode(b)), 8, 32773, 0, [(274, 3, [7])], bits=1),
        "1-bit MinIsWhite, PackBits, Orientation 7")
    g16 = (grey.astype(np.uint16) * 257 + rng.integers(0, 200, (h, w))).astype("<u2")
    put("tif_grey16_white_turn5.tif",
        tiff_by_hand(w, h, 1, strips(16, [g16[y].tobytes() for y in range(h)], lzw), 16, 5, 0, [(274, 3, [5])], bits=16),
        "16-bit grey, MinIsWhite, LZW, Orientation 5")
    put("tif_grey_alpha_turn2.tif", tiff(np.dstack([grey, ramp]), photometric="minisblack", extrasamples=[2],
                                         compression="lzw", rowsperstrip=16, extratags=[(274, 3, 1, 2, True)]),
        "8-bit grey with alpha, LZW, Orientation 2")
    rgba16 = np.dstack([pic.astype(np.uint16) * 257, ramp.astype(np.uint16) * 257 + 128])
    rgba16[:, :, :3] = (rgba16[:, :, :3].astype(np.uint32) * rgba16[:, :, 3:] // 65535).astype(np.uint16)
    put("tif_rgba16_assoc_turn8.tif", tiff(rgba16, extrasamples=[1], compression="zlib", rowsperstrip=16,
                                           extratags=[(274, 3, 1, 8, True)]),
        "16-bit RGBA, associated alpha, deflate, Orientation 8")
    put("tif_rgba_turn3_unassoc.tif", tiff(np.dstack([pic, ramp]), extrasamples=[2], compression="packbits",
                                           rowsperstrip=16, extratags=[(274, 3, 1, 3, True)]),
        "RGBA, unassociated alpha, PackBits, Orientation 3")
    put("tif_ppi_unitless_turn6.tif", tiff(pic, compression="lzw", rowsperstrip=16, resolution=(300, 300),
                                           resolutionunit="NONE", extratags=[(274, 3, 1, 6, True)]),
        "LZW, Orientation 6, 300 to the unit with no unit (libvips takes it per millimetre)")
    put("tif_ppi_cm_turn2.tif", tiff(pic, compression="lzw", rowsperstrip=16, resolution=(118, 118),
                                     resolutionunit="CENTIMETER", extratags=[(274, 3, 1, 2, True)]),
        "LZW, Orientation 2, 118 px/cm")

    # YCbCr samples not subsampled, not JPEG: libvips takes them as they are.
    put("tif_ycbcr_lzw.tif", tiff_by_hand(w, h, 3, strips(16, [pic[y].tobytes() for y in range(h)], lzw), 16, 5, 6,
                                          [(530, 3, [1, 1])]), "YCbCr 1x1, LZW (libvips shows the samples)")

    # JPEG pieces through libtiff.
    put("tif_jpeg_rgb_turn6.tif", tiff(pic, compression="jpeg", rowsperstrip=16, extratags=[(274, 3, 1, 6, True)]),
        "RGB JPEG strips, Orientation 6 (libtiff gives the components as they are)")
    put("tif_jpeg_ycbcr_turn3.tif", tiff(pic, photometric="ycbcr", compression="jpeg", rowsperstrip=16,
                                         extratags=[(274, 3, 1, 3, True)]), "YCbCr JPEG strips, Orientation 3")
    put("tif_jpeg_grey_turn8.tif", tiff(grey, compression="jpeg", rowsperstrip=16, extratags=[(274, 3, 1, 8, True)]),
        "grey JPEG strips, Orientation 8")

    # A strip over 4,096 rows: libvips.
    tall = photo(np, 4500, 24, seed=572)
    put("tif_tall_lzw.tif", tiff(tall, compression="lzw", rowsperstrip=4500), "LZW, one strip of 4,500 rows")
    # Too few strips listed: libvips reads up to the first missing one.
    full = strips(5, [pic[y].tobytes() for y in range(h)], lzw)
    put("tif_missing_strips.tif", tiff_by_hand(w, h, 3, full[:4], 5, 5, 2), "LZW strips of 5 rows, 4 of the 8 listed")
    short = list(full)
    short[3] = short[3][:len(short[3]) // 3]
    put("tif_short_strip_turn6.tif", tiff_by_hand(w, h, 3, short, 5, 5, 2, [(274, 3, [6])]),
        "LZW, Orientation 6, strip 4 cut to a third")

    # 24-bit floats (tifffile's float24_decode).
    lin = (np.arange(h * w, dtype=np.float32).reshape(h, w) / (h * w - 1) * 1.5 - 0.25)
    f24 = imagecodecs.float24_encode(np.ascontiguousarray(lin), byteorder="<")
    put("tif_float24_grey.tif", tiff_by_hand(w, h, 1, [f24], h, 1, 1, [(339, 3, [3])], bits=24),
        "24-bit float grey, uncompressed")
    rgbf = np.ascontiguousarray(np.dstack([lin, lin[::-1], pic[:, :, 2].astype(np.float32) / 255]))
    rows = [imagecodecs.float24_encode(rgbf[y], byteorder="<") for y in range(h)]
    put("tif_float24_rgb_deflate.tif", tiff_by_hand(w, h, 3, strips(8, rows, zlib.compress), 8, 8, 2, [(339, 3, [3, 3, 3])],
                                                     bits=24), "24-bit float RGB, deflate strips of 8 rows")

    # Old-style LZW whose codes widen to 12 bits.
    th, tw = 200, 300
    tpic = photo(np, th, tw, seed=31)
    put("tif_old_lzw_wide.tif", tiff_by_hand(tw, th, 3, [lzw_old_style(tpic[y:y + 64].tobytes(), limit=4094)
                                                         for y in range(0, th, 64)], 64, 5, 2),
        "old-style (LSB-first) LZW strips of 64 rows whose codes widen to 12 bits")

    # RGB at 4 bits: libvips refuses it at the header, tifffile reads it.
    put("tif_rgb4.tif", tiff_by_hand(w, h, 3, [pack_rows(np, pic >> 4, 4)], h, 1, 2, bits=4), "4-bit RGB, uncompressed")


# ---------------------------------------------------------------------------
# P5-7 review (2026-12-21): damage libjpeg passes by or stops at past the
# scan, and strips whose byte counts or JPEG sizes are not the strip's
# ---------------------------------------------------------------------------

def make_jpeg_damage_p57r(put, np, imagecodecs):
    """P5-7 review: JPEGs libvips reads through libjpeg (lossless, two
    components, read again by Pillow or imagecodecs for the rest) with
    something wrong after the last row: libvips never asks libjpeg to finish
    a file of one scan, so nothing past it is an error, while a file that
    ends inside a scan, or whose restart markers are lost, is."""
    cjpeg, jpegtran = libjpeg_tools()
    h, w = 130, 61
    rng = np.random.default_rng(5771)
    yy, xx = np.mgrid[:h, :w]
    pic = np.clip(np.dstack([xx * 255 // (w - 1), yy * 255 // (h - 1), (xx + yy) * 255 // (w + h - 2)])
                  + rng.integers(-6, 7, (h, w, 3)), 0, 255).astype(np.uint8)

    def run(tool, args, data):
        r = subprocess.run([tool] + args, input=data, capture_output=True)
        if r.returncode not in (0, 2) or not r.stdout:
            raise SystemExit(f"make.py: {os.path.basename(tool)} {args}: {r.stderr.decode()}")
        return r.stdout

    def cj(args, arr, maxval=255):
        head = f"P6\n{w} {h}\n{maxval}\n".encode()
        return run(cjpeg, args, head + (arr.astype(">u2") if maxval > 255 else arr).tobytes())

    two = imagecodecs.jpeg8_encode(np.ascontiguousarray(pic[:, :, :2]), level=90)
    lossless = cj(["-lossless", "1"], pic)
    restarts = cj(["-lossless", "1", "-restart", "1"], pic)
    base = {"jpeg_lossless": lossless, "jpeg_two_components": two, "jpeg_arith": cj(["-arithmetic", "-quality", "90"], pic),
            "jpeg_12bit": cj(["-precision", "12", "-quality", "90"], pic.astype(np.uint16) * 16 + 7, 4095)}
    table = jpeg_segment(0xDB, bytes([7]) + bytes(64))
    for name, blob in base.items():
        assert blob[-2:] == b"\xff\xd9"
        put(f"{name}_tail_dqt.jpg", blob[:-2] + table + b"\xff\xd9",
            "a quantisation table numbered 7 between the scan and the end marker")
        put(f"{name}_tail_unknown.jpg", blob[:-2] + b"\xff\x20\x00\x04ab\xff\xd9",
            "a marker libjpeg does not know (FF 20) between the scan and the end marker")
    for name in ("jpeg_lossless", "jpeg_two_components"):
        blob = base[name]
        put(f"{name}_no_eoi.jpg", blob[:-2], "no end marker")
        put(f"{name}_tail_junk.jpg", blob[:-2] + b"abcde\xff\xd9", "five stray bytes before the end marker")
        put(f"{name}_tail_scan.jpg", blob[:-2] + blob[blob.rfind(b"\xff\xda"):], "its scan twice")
    scan = two.find(b"\xff\xda")
    flipped = bytearray(two)
    flipped[(scan + 14 + len(two)) // 2] ^= 0x10
    put("jpeg_two_components_flip.jpg", flipped, "two components, one bit of its scan turned over")

    at = [i for i in range(restarts.rfind(b"\xff\xda") + 2, len(restarts) - 2)
          if restarts[i] == 0xFF and 0xD0 <= restarts[i + 1] <= 0xD7]
    mid = at[len(at) // 2]

    def marker(blob, i, code):
        return blob[:i + 1] + bytes([code]) + blob[i + 2:]

    n = restarts[mid + 1] - 0xD0
    put("jpeg_lossless_restart_gone.jpg", restarts[:mid] + restarts[mid + 2:], "lossless, a restart marker left out")
    put("jpeg_lossless_restart_next.jpg", marker(restarts, mid, 0xD0 + (n + 1) % 8), "lossless, a restart marker one ahead")
    put("jpeg_lossless_restart_far.jpg", marker(restarts, mid, 0xD0 + (n + 4) % 8), "lossless, a restart marker four off")
    many = restarts
    for i in at[:101]:
        many = marker(many, i, 0xD0 + (many[i + 1] - 0xD0 + 4) % 8)
    put("jpeg_lossless_restart_101_bad.jpg", many,
        "lossless, 101 restart markers wrong (libvips gives up at libjpeg's hundredth warning)")


def tiff_counts(blob, counts, tag=279):
    """`blob`, a TIFF of `tiff_by_hand`, with some of its byte counts put as
    `counts` ({piece: count}) says."""
    out = bytearray(blob)
    (ifd,) = struct.unpack_from("<I", out, 4)
    (n,) = struct.unpack_from("<H", out, ifd)
    for k in range(n):
        at = ifd + 2 + 12 * k
        found, kind, count = struct.unpack_from("<HHI", out, at)
        if found == tag:
            assert kind == 4
            where = at + 8 if count == 1 else struct.unpack_from("<I", out, at + 8)[0]
            for i, value in counts.items():
                struct.pack_into("<I", out, where + 4 * i, value)
            return bytes(out)
    raise SystemExit(f"make.py: no tag {tag}")


def make_tiff_counts_p57r(put, np, Image):
    """P5-7 review: TIFFs on the libvips road (a palette, or a page stored
    turned) whose StripByteCounts are not their strips', and JPEG strips of
    another size or sampling than the page says, as libtiff takes them: it
    puts counts of its own where they can't be, never reads past the others,
    and warns."""
    import io
    import zlib
    rng = np.random.default_rng(5772)
    h, w = 40, 64
    idx = rng.integers(0, 256, (h, w)).astype(np.uint8)
    cmap = [int(v) for v in rng.integers(0, 65536, 768)]

    def pal(rows, comp=1, encode=lambda b: b, tile=None, drop=0):
        if tile:
            th, tw = tile
            full = np.pad(idx, ((0, -h % th), (0, -w % tw)))
            pieces = [encode(full[y:y + th, x:x + tw].tobytes()) for y in range(0, h, th) for x in range(0, w, tw)]
        else:
            pieces = [encode(idx[y:y + rows].tobytes()) for y in range(0, h, rows)]
        return tiff_by_hand(w, h, 1, pieces[:len(pieces) - drop], rows, comp, 3, [(320, 3, cmap)], tile=tile)

    three, one, tiles = pal(16), pal(40), pal(0, tile=(16, 32))
    packed, packed_tiles = pal(16, 8, zlib.compress), pal(0, 8, zlib.compress, tile=(16, 32))
    for name, blob, note in (
            ("tif_count_short.tif", tiff_counts(three, {1: 100}),
             "palette, strip 2's byte count 100 of its 1,024 (libtiff works out all of them)"),
            ("tif_count_last_short.tif", tiff_counts(three, {2: 100}),
             "palette, the last strip's byte count 100 of its 512: Not enough data"),
            ("tif_count_one_short.tif", tiff_counts(one, {0: 100}), "palette, its one strip's byte count 100: Bogus"),
            ("tif_count_one_zero.tif", tiff_counts(one, {0: 0}), "palette, its one strip's byte count 0: Bogus"),
            ("tif_count_zero.tif", tiff_counts(three, {2: 0}), "palette, the last strip's byte count 0"),
            ("tif_count_first_zero.tif", tiff_counts(three, {0: 0}), "palette, the first strip's byte count 0"),
            ("tif_count_long.tif", tiff_counts(three, {0: 1100}) + bytes(8),
             "palette, the first strip's byte count 76 too many: Wrong"),
            ("tif_count_deflate_short.tif", tiff_counts(packed, {1: 500}), "palette, deflate, strip 2's byte count 500"),
            ("tif_count_deflate_huge.tif", tiff_counts(packed, {1: 1500000}) + bytes(1600000),
             "palette, deflate, strip 2's byte count 1,500,000: Too large"),
            ("tif_count_tile_zero.tif", tiff_counts(tiles, {3: 0}, 325), "palette, a tile not stored (byte count 0)"),
            ("tif_count_tile_deflate_zero.tif", tiff_counts(packed_tiles, {3: 0}, 325),
             "palette, deflate, a tile not stored (byte count 0)"),
            ("tif_count_tile_first_short.tif", tiff_counts(tiles, {0: 300}, 325),
             "palette, the first tile's byte count 300 of its 512 (libtiff works out all of them)"),
            ("tif_count_tile_missing.tif", pal(0, tile=(16, 32), drop=2), "palette, 4 of its 6 tiles listed")):
        put(name, blob, note)
    rgb = photo(np, h, w, seed=5773)
    turned = tiff_by_hand(w, h, 3, [rgb[y:y + 16].tobytes() for y in range(0, h, 16)], 16, 1, 2, [(274, 3, [6])])
    put("tif_count_turn6_short.tif", tiff_counts(turned, {1: 300}), "RGB, Orientation 6, strip 2's byte count 300 of its 3,072")
    put("tif_count_huge_page.tif", tiff_by_hand(600, 30000, 1, [bytes(64)], 1, 1, 3, [(320, 3, cmap)]),
        "palette, 600 x 30,000 in strips of a row, one of 64 bytes listed")

    # JPEG strips of 16 rows, the last of 8.
    grey = (np.add.outer(np.arange(48), np.arange(w)) * 2 % 256).astype(np.uint8)
    colour = photo(np, h, w, seed=5774)

    def jpeg(arr, **kw):
        b = io.BytesIO()
        Image.fromarray(arr).save(b, "JPEG", quality=90, **kw)
        return b.getvalue()

    def sized(blob, rows):
        at = blob.index(b"\xff\xc0") + 5
        return blob[:at] + struct.pack(">H", rows) + blob[at + 2:]

    good = [jpeg(grey[y:min(y + 16, h)]) for y in range(0, h, 16)]

    def page(pieces, rows=16):
        return tiff_by_hand(w, h, 1, pieces, rows, 7, 1, [(274, 3, [6])])

    for name, pieces, note in (
            ("tif_jpeg_strip_short.tif", [good[0], jpeg(grey[16:24]), good[2]], "strip 2's JPEG 8 rows of its 16: Improper"),
            ("tif_jpeg_strip_narrow.tif", [good[0], jpeg(grey[16:32, :48]), good[2]], "strip 2's JPEG 48 columns of its 64"),
            ("tif_jpeg_strip_tall.tif", [good[0], jpeg(grey[16:40]), good[2]], "strip 2's JPEG 24 rows for its 16: an error"),
            ("tif_jpeg_strip_last_tall.tif", good[:2] + [jpeg(grey[32:48])], "the last strip's JPEG 16 rows for its 8"),
            ("tif_jpeg_strip_last_huge.tif", good[:2] + [sized(jpeg(grey[32:48]), 65000)],
             "the last strip's JPEG says 65,000 rows and holds 16")):
        put(name, page(pieces), "grey JPEG strips, Orientation 6, " + note)
    put("tif_jpeg_strip_last_cut.tif", page(good[:2] + [jpeg(grey[32:48])[:-120]]),
        "grey JPEG strips, Orientation 6, the last strip's JPEG 16 rows for its 8 and cut")
    wide = 4000
    tall = jpeg(np.full((16000, wide), 128, np.uint8)) + bytes(1200000)
    put("tif_jpeg_strip_16000_rows.tif", tiff_by_hand(wide, 8, 1, [tall], 8, 7, 1, [(274, 3, [6])]),
        "a grey JPEG strip of 16,000 rows for its 8, its byte count more than ten times the strip")

    def ycc(sampling, extra, tile=None):
        if tile:
            full = np.pad(colour, ((0, -h % 16), (0, 0), (0, 0)))
            pieces = [jpeg(full[y:y + 16, x:x + 32], subsampling=sampling) for y in range(0, h, 16) for x in range(0, w, 32)]
        else:
            pieces = [jpeg(colour[y:min(y + 16, h)], subsampling=sampling) for y in range(0, h, 16)]
        return tiff_by_hand(w, h, 3, pieces, 16, 7, 6, extra, tile=tile)

    put("tif_jpeg_strip_sampling_corrected.tif", ycc("4:4:4", []),
        "YCbCr JPEG strips sampled 1 x 1, no YCbCrSubSampling (libtiff puts its 2 x 2 right)")
    put("tif_jpeg_strip_sampling_wrong.tif", ycc("4:4:4", [(530, 3, [2, 2])]),
        "YCbCr JPEG strips sampled 1 x 1, YCbCrSubSampling 2 x 2: Improper JPEG sampling factors")
    put("tif_jpeg_strip_sampling_none.tif", ycc("4:2:0", []), "YCbCr JPEG strips sampled 2 x 2, no YCbCrSubSampling")
    put("tif_jpeg_tile_sampling.tif", ycc("4:4:4", [(530, 3, [2, 2])], tile=(16, 32)),
        "YCbCr JPEG tiles sampled 1 x 1, YCbCrSubSampling 2 x 2 (libvips reads the tiles itself)")
    tiles = [jpeg(np.pad(grey, ((0, 0), (0, 0)))[y:y + 16, x:x + 32]) for y in range(0, h, 16) for x in range(0, w, 32)]
    put("tif_jpeg_tile_bad.tif", tiff_by_hand(w, h, 1, tiles[:2] + [b"\0\0" + tiles[2][2:]] + tiles[3:], 0, 7, 1,
                                              [(274, 3, [6])], tile=(16, 32)),
        "grey JPEG tiles, Orientation 6, tile 3 without its start marker: decompress error")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--out", default=DEFAULT_OUT, help="folder to write into (default: %(default)s)")
    args = parser.parse_args()
    out = os.path.abspath(args.out)

    running = benchmark_processes()
    if running:
        print("make.py: a benchmark is running, so no fixtures are made now (PHASE1_DESIGN.md §0.1):",
              file=sys.stderr)
        for pid, command in running:
            print(f"  {pid}  {command}", file=sys.stderr)
        return REFUSED

    sys.path.insert(0, REPO)
    sys.path.insert(1, os.path.join(REPO, "tests"))
    import numpy as np
    import imagecodecs
    import tifffile
    from PIL import Image
    import formats
    import imaging as im
    import jpeg_parallel
    import native
    if not (native.available and native.extras and native.checks):
        raise SystemExit(f"make.py: dfv_core.dll is needed ({native.why_unavailable})")
    from _util import rgb_profile
    adobe = rgb_profile("Adobe RGB (1998)", "adobe", 2.2)

    if os.path.isdir(out):
        if os.listdir(out) and not os.path.exists(os.path.join(out, "index.json")):
            raise SystemExit(f"make.py: {out} holds files this script did not write; not touching it")
        shutil.rmtree(out)
    os.makedirs(out)
    with open(os.path.join(out, "index.json"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write("{}\n")      # (written in full at the end; until then it marks the folder as this script's)

    forms = {out, formats.long_path(out), formats.short_path(out)}
    forms |= {f.replace("\\", "/") for f in list(forms)} | {f.replace("\\", "\\\\") for f in list(forms)}

    def scrub(text):
        if text is None:
            return None
        for form in sorted(forms, key=len, reverse=True):
            text = text.replace(form, "<fixtures>")
        return text

    made = make_all(out, np, Image, tifffile, imagecodecs, jpeg_parallel, formats, adobe)
    index = []
    for name, note in made:
        path = os.path.join(out, name)
        if not os.path.exists(path):
            index.append({"name": name, "note": note, "made": False})
            continue
        facts, rgb = expectations(im, formats, jpeg_parallel, path, scrub)
        if name.startswith("jpeg_cmyk") and facts.get("warning"):
            facts["warning"] = usual_warning(im, path, scrub, facts["warning"])
        facts = {"name": name, "note": note, **facts, "rgb": None, "rgb_sha256": None}
        if rgb is not None:
            with open(path + ".rgb", "wb") as fh:
                fh.write(rgb)
            facts["rgb"], facts["rgb_sha256"] = name + ".rgb", sha(rgb)
        with open(path + ".expect.json", "w", encoding="utf-8", newline="\n") as fh:
            json.dump(facts, fh, indent=1, sort_keys=True, ensure_ascii=False)
            fh.write("\n")
        index.append({"name": name, "note": note, "made": True, "how": facts.get("how"),
                      "error": facts.get("error") is not None, "warning": facts.get("warning") is not None})
        print(f"{name:34} {facts.get('how') or '-':28} "
              f"{'error' if facts.get('error') else 'warning' if facts.get('warning') else 'ok'}")
    import PIL
    with open(os.path.join(out, "index.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump({"workers": WORKERS, "ram": RAM,
                   "versions": {"pillow": PIL.__version__, "tifffile": tifffile.__version__,
                                "imagecodecs": imagecodecs.__version__, "numpy": np.__version__,
                                "libvips": ".".join(str(im.pyvips.version(k)) for k in range(3))},
                   "fixtures": index}, fh, indent=1, sort_keys=True)
        fh.write("\n")
    print(f"{sum(1 for e in index if e['made'])} fixtures in {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

