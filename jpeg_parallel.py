"""JPEG written and read on every CPU core, through restart markers.

Writing   encode() cuts the picture into strips of whole MCU rows, compresses
          the strips on a thread pool and joins them into ONE ordinary
          baseline JPEG: a header for the full size with a DRI segment, then
          every strip's entropy-coded bytes with RST0..RST7 markers between
          them. A strip encoded alone starts with zeroed DC predictors and
          ends on a byte boundary, which is exactly what a restart interval
          is, so nothing is re-encoded and any JPEG reader opens the result.

          Two encoders, both free of Python's lock while they work:
          - libjpeg-turbo (imagecodecs.jpeg8_encode) compresses each strip as
            a little JPEG of its own with the standard Huffman tables. The
            default, and all that is needed.
          - optimize=True uses the encoder in dfv_core.dll (native.py) when
            it is there: the strips' Huffman symbols are counted first, one
            set of optimised tables is built for the whole picture and every
            strip is encoded with it. Files come out as small as libjpeg's
            own optimised ones, still on every core. Its arithmetic is
            libjpeg's step for step, so the pixels are the same either way.

Reading   read_plan() looks at a JPEG's header. If it is a baseline JPEG with
          restart markers (this module's files, or anyone else's), locate()
          finds the markers and decode_rows() decodes any run of rows on its
          own, by handing libjpeg-turbo a small JPEG put together from the
          file's own tables and that run's bytes. Runs decode independently,
          so a thread pool loads the file on every core. The pixels are the
          same as a whole-file libjpeg-turbo decode, bit for bit: with
          vertically subsampled chroma (4:2:0) each run is decoded with a
          neighbouring restart interval above and below, so the chroma
          upsampling filter sees the same rows as it would in one piece.

Needs numpy and imagecodecs; dfv_core.dll is optional (without it files are
written with the standard Huffman tables).

A cancelled call raises formats.Cancelled (this module's own Cancelled when
formats isn't there), as native.py does.
"""

import math
import mmap
import os
import struct
import sys
import threading
from concurrent.futures import ThreadPoolExecutor

import imagecodecs
import numpy as np

try:
    import native
except ImportError:           # used on its own: the standard tables only
    native = None

try:
    from formats import Cancelled
except ImportError:           # used on its own, or imported while formats is still loading
    class Cancelled(Exception):
        """Raised by encode() and decode() when the `cancel` event is set."""

__all__ = ["encode", "read_plan", "locate", "decode_rows", "decode", "strip_layout",
           "native_available", "Cancelled", "MAX_SIDE"]

# The format's own limit is 65,535 px a side, but libjpeg stops at 65,500 and so do
# libvips, Pillow, Qt and Windows' decoder: a bigger JPEG opens almost nowhere.
MAX_SIDE = 65500
SUBSAMPLING = {"444": (1, 1), "422": (2, 1), "420": (2, 2), "440": (1, 2), "411": (4, 1)}
_STRIP_BYTES = 2 << 20      # pixels handed to one encoder call, about
_ICC_CHUNK = 65519          # profile bytes that fit in one APP2 segment
_SAMPLE_EVERY = 8           # optimize='sample' counts the symbols of one strip in this many


def _cancelled():
    """The exception for a cancelled call: formats.Cancelled whenever that module is loaded."""
    global Cancelled
    cls = getattr(sys.modules.get("formats"), "Cancelled", None)
    if isinstance(cls, type) and issubclass(cls, BaseException):
        Cancelled = cls       # formats was still loading when this module was imported
    return Cancelled()


# ---------------------------------------------------------------------------
# Writing
# ---------------------------------------------------------------------------

def strip_layout(width, height, subsampling="444", bands=3):
    """How encode() cuts a picture up for libjpeg-turbo.

    Returns (strip_rows, restart_interval, strips): pixel rows per strip (a
    whole number of MCU rows), the MCUs in one strip (what DRI records, at
    most 65,535) and the number of strips.

    Strips are about 2 MB of pixels, so a call into the encoder is long
    compared with what it costs to make one. Pictures with vertically
    subsampled chroma get strips of a single MCU row: a reader that decodes a
    run of rows on its own needs one restart interval of context on each side
    to upsample the chroma exactly, and that should be cheap.
    """
    hs, vs = (1, 1) if bands == 1 else SUBSAMPLING[subsampling]
    mcu_w, mcu_h = 8 * hs, 8 * vs
    per_row = -(-width // mcu_w)
    if vs > 1:
        mcu_rows = 1
    else:
        fit = max(1, _STRIP_BYTES // (width * bands * mcu_h))
        mcu_rows = min(1 << (fit.bit_length() - 1), 512 // mcu_h)
    mcu_rows = max(1, min(mcu_rows, 65535 // per_row))
    rows = mcu_rows * mcu_h
    return rows, mcu_rows * per_row, -(-height // rows)


def _segments(data):
    """(marker, start of payload, end of payload) for each header segment up to
    and including SOS; the scan's bytes start where the last one ends."""
    if bytes(data[:2]) != b"\xff\xd8":
        raise ValueError("not a JPEG")
    out, i, size = [], 2, len(data)
    while True:
        if i + 4 > size:
            raise ValueError("JPEG header is cut short")
        if data[i] != 0xFF:
            raise ValueError("JPEG header is damaged")
        marker = data[i + 1]
        if marker == 0xFF:              # fill byte before a marker
            i += 1
            continue
        if marker in (0x01, 0xD8) or 0xD0 <= marker <= 0xD7:
            i += 2                      # markers that stand alone
            continue
        if marker == 0xD9:
            raise ValueError("JPEG has no image data")
        length = (data[i + 2] << 8) | data[i + 3]
        if length < 2 or i + 2 + length > size:
            raise ValueError("JPEG header is cut short")
        out.append((marker, i + 4, i + 2 + length))
        i += 2 + length
        if marker == 0xDA:
            return out


def _segment(marker, payload):
    return b"\xff" + bytes([marker]) + struct.pack(">H", len(payload) + 2) + payload


def _file_header(strip, segs, width, height, icc, ppi, restart, huffman=None):
    """The joined file's header: JFIF, the colour profile, then the tables of
    `strip` (a JPEG libjpeg wrote with the same settings) with the full size
    written into its frame header. `huffman`, a list of DHT payloads, takes
    the place of the strip's own Huffman tables."""
    out = [b"\xff\xd8"]
    if ppi:
        density = int(min(65535, max(1, round(ppi))))
        out.append(_segment(0xE0, b"JFIF\0\x01\x01\x01" + struct.pack(">HH", density, density) + b"\0\0"))
    else:
        out.append(_segment(0xE0, b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\0\0"))
    if icc:
        icc = bytes(icc)
        count = -(-len(icc) // _ICC_CHUNK)
        if count > 255:
            raise ValueError("the colour profile is too big for a JPEG (16 MB at most)")
        for n in range(count):
            out.append(_segment(0xE2, b"ICC_PROFILE\0" + bytes([n + 1, count])
                                + icc[n * _ICC_CHUNK:(n + 1) * _ICC_CHUNK]))
    for marker, a, b in segs:
        payload = bytes(strip[a:b])
        if marker in (0xC0, 0xC1):
            payload = payload[:1] + struct.pack(">HH", height, width) + payload[5:]
        elif marker == 0xDA:
            for table in huffman or ():
                out.append(_segment(0xC4, table))
            if restart:
                out.append(_segment(0xDD, struct.pack(">H", restart)))
        elif marker != 0xDB and (marker != 0xC4 or huffman is not None):
            continue                    # the strip's own JFIF segment and the like
        out.append(_segment(marker, payload))
    return b"".join(out)


def _in_order(pool, work, items, ahead):
    """Results of work(item) in the order of `items`, at most `ahead` of them
    running or waiting in memory at once."""
    pending, todo = [], iter(items)
    while True:
        while len(pending) < ahead:
            try:
                pending.append(pool.submit(work, next(todo)))
            except StopIteration:
                break
        if not pending:
            return
        yield pending.pop(0).result()


def encode(arr, path, quality=90, subsampling="444", icc=None, ppi=None, threads=8, cancel=None,
           on_progress=None, optimize=False):
    """Write 8-bit pixels as a baseline JPEG, compressing on `threads` cores.

    arr          (h, w, 3) RGB or (h, w) grey, uint8; may be a view into a
                 bigger image (rows are read in place; pixels that are not
                 side by side in memory are copied a strip at a time)
    path         file to write (the caller renames it into place)
    quality      1-100, libjpeg's scale
    subsampling  '444' (full colour detail), '422' or '420' (also '440', '411'
                 without optimize)
    icc          colour profile bytes to embed, or None
    ppi          resolution recorded in the JFIF header, or None
    cancel       threading.Event; formats.Cancelled is raised soon after it is set
    on_progress  called with a percentage as the work goes on
    optimize     False: the standard Huffman tables (fastest).
                 True or 'sample': tables optimised for this picture from the
                 symbols of every 8th strip; within a hair of the smallest file.
                 'full': from all of it: exactly libjpeg's optimised output, for
                 about twice the work.
                 Optimising needs dfv_core.dll (see native_available()); without
                 it the standard tables are used and 'optimized' comes back 'no'.

    Returns {'bytes', 'strips', 'strip_rows', 'restart_interval', 'optimized'}.

    The pixels a reader gets do not depend on `optimize`, on `threads` or on
    how the picture was cut up: they are those of a one-pass libjpeg encode
    at the same quality.

    At most MAX_SIDE (65,500) px a side: the format itself allows 65,535, but
    libvips, Pillow, Qt and Windows all refuse to open anything over 65,500.
    """
    arr = np.asarray(arr)
    if arr.ndim == 3 and arr.shape[2] == 1:
        arr = arr[:, :, 0]
    if arr.dtype != np.uint8 or not (arr.ndim == 2 or (arr.ndim == 3 and arr.shape[2] == 3)):
        raise ValueError("encode() takes (h, w, 3) or (h, w) uint8 pixels")
    height, width = arr.shape[:2]
    bands = 1 if arr.ndim == 2 else 3
    if not (1 <= width <= MAX_SIDE and 1 <= height <= MAX_SIDE):
        raise ValueError(f"JPEG can't hold more than {MAX_SIDE:,} px on a side "
                         f"(this is {width:,} x {height:,})")
    if bands == 3 and subsampling not in SUBSAMPLING:
        raise ValueError(f"unknown subsampling {subsampling!r}")
    if optimize not in (False, True, "sample", "full"):
        raise ValueError(f"unknown optimize {optimize!r}")
    quality = int(min(100, max(1, quality)))
    threads = max(1, int(threads))
    options = {"level": quality, "optimize": False}
    if bands == 3:
        options["subsampling"] = subsampling
    # The encoders read rows in place, however far apart they lie in memory (a crop
    # out of a wider picture); only pixels that are not side by side need copying.
    packed = arr.strides[0] >= width * bands and arr.strides[1:] == ((3, 1) if bands == 3 else (1,))
    job = (arr, width, height, bands, packed, options, icc, ppi, threads, cancel, on_progress)
    pool = ThreadPoolExecutor(threads)
    try:
        with open(path, "wb") as fh:
            if optimize and native_available() and (bands == 1 or subsampling in ("444", "422", "420")):
                return _encode_native(fh, pool, job, "full" if optimize == "full" else "sample")
            return _encode_libjpeg(fh, pool, job)
    finally:
        pool.shutdown(wait=True, cancel_futures=True)


def _encode_libjpeg(fh, pool, job):
    """Strips compressed by libjpeg-turbo as JPEGs of their own; their scans joined."""
    arr, width, height, bands, packed, options, icc, ppi, threads, cancel, on_progress = job
    rows, restart, strips = strip_layout(width, height, options.get("subsampling", "444"), bands)
    # Short strips share a task, so a task is worth the trip through the pool.
    per_task = max(1, _STRIP_BYTES // (rows * width * bands))

    def task(first):
        out = []
        for n in range(first, min(strips, first + per_task)):
            if cancel is not None and cancel.is_set():
                raise _cancelled()
            strip = arr[n * rows:min(height, (n + 1) * rows)]
            out.append(imagecodecs.jpeg8_encode(strip if packed else strip.copy(), **options))
        return out

    reference = frame = None        # the first strip's header, and where its height is
    written = total = 0
    for batch in _in_order(pool, task, range(0, strips, per_task), 2 * threads):
        for data in batch:
            view = memoryview(data)
            if reference is None:
                segs = _segments(view)
                frame = next(a for marker, a, _ in segs if marker in (0xC0, 0xC1)) + 1
                reference = bytes(view[:segs[-1][2]])
                if any(marker == 0xDD for marker, _, _ in segs):
                    raise ValueError("the encoder added restart markers of its own")
                header = _file_header(view, segs, width, height, icc, ppi, restart if strips > 1 else 0)
                fh.write(header)
                total += len(header)
            scan = len(reference)
            # Every strip must carry the very tables the header promises:
            # its header may differ from the first strip's in the height only.
            if (view[:frame] != reference[:frame] or view[frame + 2:scan] != reference[frame + 2:]
                    or view[-2:] != b"\xff\xd9"):
                raise ValueError("JPEG strips came out with different tables: can't be joined")
            fh.write(view[scan:-2])
            written += 1
            fh.write(b"\xff\xd9" if written == strips else bytes((0xFF, 0xD0 + (written - 1) % 8)))
            total += len(data) - scan
            view.release()
        if on_progress is not None:
            on_progress(100 * written / strips)
    return {"bytes": total, "strips": strips, "strip_rows": rows,
            "restart_interval": restart if strips > 1 else 0, "optimized": "no"}


# -- the native encoder -------------------------------------------------------

def native_available():
    """True if dfv_core.dll has the strip encoder, so encode(optimize=...) can optimise."""
    return native is not None and native.available and getattr(native, "extras", False)


def _encode_native(fh, pool, job, mode):
    """Count Huffman symbols, build one set of tables, encode every strip with it."""
    arr, width, height, bands, packed, options, icc, ppi, threads, cancel, on_progress = job
    hs, vs = (1, 1) if bands == 1 else SUBSAMPLING[options["subsampling"]]
    mcu_w, mcu_h = 8 * hs, 8 * vs
    per_row = -(-width // mcu_w)
    mcu_rows = -(-height // mcu_h)
    # libjpeg's own header for these settings: its quantisation tables go into the
    # file as they are and tell the native encoder what to divide by.
    probe = imagecodecs.jpeg8_encode(np.zeros((mcu_h, mcu_w, 3)[:2 if bands == 1 else 3], np.uint8), **options)
    segs = _segments(probe)
    quant = np.zeros((2, 64), np.uint8)
    for marker, a, b in segs:
        if marker == 0xDB:
            for at in range(a, b, 65):
                if probe[at] > 1:
                    raise ValueError("unexpected quantisation table")
                quant[probe[at]] = np.frombuffer(probe, np.uint8, 64, at + 1)
    # About 2 MB of pixels a strip, with a restart marker after every MCU row
    # inside it: readers can then start decoding at any MCU row.
    strip_mcus = max(1, min(mcu_rows, _STRIP_BYTES // (width * bands * mcu_h)))
    rows = strip_mcus * mcu_h
    strips = -(-mcu_rows // strip_mcus)
    wp = per_row * mcu_w
    local = threading.local()

    def pixels(n):
        strip = arr[n * rows:min(height, (n + 1) * rows)]
        return strip if packed else strip.copy()

    def count_task(n):
        if cancel is not None and cancel.is_set():
            raise _cancelled()
        freq = np.zeros((4, 256), np.uint64)
        native.jpeg_count(pixels(n), hs, vs, quant, freq, restart_rows=1)
        return freq

    # A sample needs enough strips to speak for the picture; small pictures are counted whole.
    every = 1 if mode == "full" or strips < 4 * _SAMPLE_EVERY else _SAMPLE_EVERY
    sampled = range(0, strips, every)
    share = 45 if every == 1 else 8          # of the progress bar
    total_freq = np.zeros((4, 256), np.uint64)
    for done, freq in enumerate(_in_order(pool, count_task, sampled, 4 * threads), 1):
        total_freq += freq
        if on_progress is not None:
            on_progress(share * done / len(sampled))
    tables = np.zeros((4, 272), np.uint8)
    dht = []
    for t in range(2 if bands == 1 else 4):
        # A sample may have missed a symbol the rest of the picture uses: every
        # possible symbol gets a code then. Counted in full, only what occurs does.
        ensure = 0 if every == 1 else 1 + t % 2
        tables[t], used = native.jpeg_optimal_table(total_freq[t], ensure)
        dht.append(bytes([(t % 2) << 4 | t // 2]) + tables[t, :16 + used].tobytes())

    def encode_task(n):
        if cancel is not None and cancel.is_set():
            raise _cancelled()
        buffer = getattr(local, "buffer", None)
        if buffer is None:
            buffer = local.buffer = np.empty(rows * wp * bands + (64 << 10), np.uint8)
        strip = pixels(n)
        size = native.jpeg_strip(strip, hs, vs, quant, tables, buffer, 1, (n * strip_mcus) % 8)
        if size < 0:        # the rare strip that doesn't compress: room for the worst case
            buffer = local.buffer = np.empty(rows * wp * bands * 7 + (64 << 10), np.uint8)
            size = native.jpeg_strip(strip, hs, vs, quant, tables, buffer, 1, (n * strip_mcus) % 8)
        if size < 0:
            raise ValueError("the native JPEG encoder ran out of room for a strip")
        return buffer[:size].tobytes()

    restart = per_row if mcu_rows > 1 else 0
    header = _file_header(probe, segs, width, height, icc, ppi, restart, dht)
    fh.write(header)
    total = len(header)
    for n, data in enumerate(_in_order(pool, encode_task, range(strips), 2 * threads)):
        fh.write(data)
        last_row = min(mcu_rows, (n + 1) * strip_mcus) - 1
        fh.write(b"\xff\xd9" if n == strips - 1 else bytes((0xFF, 0xD0 + last_row % 8)))
        total += len(data) + 2
        if on_progress is not None:
            on_progress(share + (100 - share) * (n + 1) / strips)
    return {"bytes": total, "strips": strips, "strip_rows": rows, "restart_interval": restart,
            "optimized": "full" if every == 1 else "sample"}


# ---------------------------------------------------------------------------
# Reading
# ---------------------------------------------------------------------------

def _exif_orientation(exif):
    """The Orientation tag (1-8) from an Exif block's first directory."""
    try:
        order = {b"II": "<", b"MM": ">"}[exif[:2]]
        (ifd,) = struct.unpack(order + "I", exif[4:8])
        (count,) = struct.unpack(order + "H", exif[ifd:ifd + 2])
        for n in range(count):
            entry = exif[ifd + 2 + n * 12:ifd + 14 + n * 12]
            tag, kind = struct.unpack(order + "HH", entry[:4])
            if tag == 0x0112 and kind == 3:
                value = struct.unpack(order + "H", entry[8:10])[0]
                return value if 1 <= value <= 8 else 1
    except (KeyError, struct.error):
        pass
    return 1


def read_plan(source):
    """Look at a JPEG's header; say how to decode it in parallel, or None.

    `source` is a file path or the file's bytes. None means "not this way":
    not a JPEG, progressive, arithmetic-coded, 12-bit, CMYK, more than one
    scan, or no restart markers. Only the header is read here.

    The plan is a dict:
      width, height   in pixels, as stored (see orientation)
      bands           1 (grey) or 3 in the file; decode_rows always gives RGB
      subsampling     e.g. '444', '420'
      icc             the embedded colour profile, or None
      ppi             resolution from the JFIF header, or None
      orientation     Exif orientation, 1-8 (1: stored upright)
      seg_h           rows that can be decoded on their own start at multiples
                      of this many pixel rows
      context         True if a run is decoded with a neighbour above and below
      restart_interval, intervals   as the file records them
    """
    if isinstance(source, (bytes, bytearray, memoryview)):
        head = bytes(source[:1 << 20]) if len(source) > (1 << 20) else bytes(source)
        whole = lambda: bytes(source)
    else:
        with open(source, "rb") as fh:
            head = fh.read(1 << 18)

        def whole():
            with open(source, "rb") as fh:
                return fh.read(64 << 20)    # far more than any header
    if head[:3] != b"\xff\xd8\xff":
        return None
    try:
        try:
            segs = _segments(head)
        except ValueError:
            head = whole()                  # a big profile or thumbnail: read further
            segs = _segments(head)
    except ValueError:
        return None

    frame = restart = ppi = None
    icc_parts, exif, keep = {}, None, [b"\xff\xd8"]
    hpos = 0
    for marker, a, b in segs:
        payload = head[a:b]
        if marker in (0xC0, 0xC1):                      # baseline or extended sequential, Huffman
            if frame is not None:
                return None
            frame = payload
            hpos = sum(len(k) for k in keep) + 5        # where the height sits in the kept header
        elif 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC):
            return None                                 # progressive, lossless, arithmetic ...
        elif marker == 0xDD:
            restart = struct.unpack(">H", payload[:2])[0]
        elif marker == 0xE0 and payload[:5] == b"JFIF\0" and len(payload) >= 12:
            unit, xd = payload[7], struct.unpack(">H", payload[8:10])[0]
            ppi = float(xd) if unit == 1 and xd else xd * 2.54 if unit == 2 and xd else None
        elif marker == 0xE1 and payload[:6] == b"Exif\0\0" and exif is None:
            exif = payload[6:]
        elif marker == 0xE2 and payload[:12] == b"ICC_PROFILE\0" and len(payload) > 14:
            icc_parts[payload[12]] = payload[14:]
        # Pass on what the decoder needs: the tables, the frame and scan headers and the
        # two segments that say what colour space the components are in.
        if (marker in (0xDB, 0xC4, 0xC0, 0xC1, 0xDD, 0xDA, 0xEE)
                or (marker == 0xE0 and payload[:5] == b"JFIF\0")):
            keep.append(_segment(marker, payload))
    if frame is None or not restart or len(frame) < 6:
        return None
    precision, height, width, bands = struct.unpack(">BHHB", frame[:6])
    if precision != 8 or bands not in (1, 3) or not width or not height or len(frame) < 6 + 3 * bands:
        return None
    factors = [(frame[7 + 3 * c] >> 4, frame[7 + 3 * c] & 15) for c in range(bands)]
    if bands == 1:
        factors = [(1, 1)]                              # a lone component is never interleaved
    hmax, vmax = max(f[0] for f in factors), max(f[1] for f in factors)
    if not all(h in (1, 2, 4) and v in (1, 2, 4) for h, v in factors):
        return None
    scan = head[segs[-1][1]:segs[-1][2]]
    if scan[0] != bands or scan[-3:] != b"\x00\x3f\x00":
        return None                                     # the scan must hold every component
    mcu_w, mcu_h = 8 * hmax, 8 * vmax
    per_row = -(-width // mcu_w)
    mcu_rows = -(-height // mcu_h)
    intervals = -(-per_row * mcu_rows // restart)
    # Restart intervals need not be whole MCU rows: rows can be cut wherever a
    # marker falls at the end of a row, every `unit_rows` MCU rows.
    shared = math.gcd(per_row, restart)
    unit_rows, unit_intervals = restart // shared, per_row // shared
    seg_h = unit_rows * mcu_h
    if intervals < 2 or seg_h > 4096 or seg_h >= height:
        return None
    names = {((1, 1),): "444", ((2, 1),): "422", ((2, 2),): "420", ((1, 2),): "440", ((4, 1),): "411"}
    ratio = tuple(sorted({(hmax // h, vmax // v) for h, v in factors[1:]})) or ((1, 1),)
    icc = None
    if icc_parts and sorted(icc_parts) == list(range(1, len(icc_parts) + 1)):
        icc = b"".join(icc_parts[n] for n in sorted(icc_parts))
    return {"width": width, "height": height, "bands": bands,
            "subsampling": names.get(ratio, "other") if factors[0] == (hmax, vmax) else "other",
            "icc": icc, "ppi": ppi, "orientation": _exif_orientation(exif) if exif else 1,
            "seg_h": seg_h, "context": any(v < vmax for _, v in factors),
            "restart_interval": restart, "intervals": intervals,
            "_head": b"".join(keep), "_hpos": hpos, "_scan": segs[-1][2],
            "_unit_intervals": unit_intervals, "_starts": None, "_ends": None}


_SCAN_CHUNK = 4 << 20


def locate(plan, data, pool=None, cancel=None):
    """Find every restart marker in the file. Must be called once before
    decode_rows(); returns False if the markers are not where the header says
    (a damaged or cut-short file: decode it the ordinary way).

    `data` is the whole file as a buffer (bytes or, better, an mmap). With a
    ThreadPoolExecutor in `pool` the search runs on all its threads.
    """
    buf = np.frombuffer(data, np.uint8)
    try:
        found = _find_markers(plan, buf, pool, cancel)
    finally:
        del buf     # so nothing here still points into the caller's mmap, even after an error
    if found is None:
        raise _cancelled()
    return found


def _find_markers(plan, buf, pool, cancel):
    """True, False (the markers don't add up) or None (cancelled)."""
    first, size = plan["_scan"], buf.size
    stop = [size]                       # nothing past the first other marker is image data
    lock = threading.Lock()

    def chunk(lo):
        if lo > stop[0] or (cancel is not None and cancel.is_set()):
            return None
        part = buf[lo:min(size, lo + _SCAN_CHUNK + 1)]   # one byte over: a marker may straddle
        ff = np.flatnonzero(part[:-1] == 0xFF)
        after = part[ff + 1]
        is_rst = (after & 0xF8) == 0xD0
        # In scan data 0xFF is followed by 0x00 (a stuffed byte), by a restart
        # marker, or by more 0xFF (fill); anything else ends the scan.
        other = ff[(after != 0) & (after != 0xFF) & ~is_rst]
        end = -1
        if other.size:
            end = lo + int(other[0])
            with lock:
                stop[0] = min(stop[0], end)
        return ff[is_rst] + lo, after[is_rst], end

    offsets = range(first, size, _SCAN_CHUNK)
    found = list(pool.map(chunk, offsets) if pool is not None else map(chunk, offsets))
    if cancel is not None and cancel.is_set():
        return None
    marks, numbers, end = [], [], -1
    for result in found:
        if result is None or end >= 0:
            break
        marks.append(result[0])
        numbers.append(result[1])
        end = result[2]
    if end < 0 or not marks:
        return False
    marks, numbers = np.concatenate(marks), np.concatenate(numbers)
    inside = marks < end
    marks, numbers = marks[inside], numbers[inside]
    count = plan["intervals"]
    if (marks.size != count - 1 or buf[end + 1] != 0xD9
            or not np.array_equal(numbers - 0xD0, np.arange(count - 1) % 8)):
        return False
    plan["_starts"] = np.concatenate(([first], marks + 2)).astype(np.int64)
    plan["_ends"] = np.concatenate((marks, [end])).astype(np.int64)
    return True


def _piece(plan, data, y0, y1):
    """A complete little JPEG holding rows [y0, y1) (and, with subsampled chroma,
    a neighbour above and below). Returns (its bytes, its first row, its row count)."""
    seg_h, height = plan["seg_h"], plan["height"]
    starts, ends = plan["_starts"], plan["_ends"]
    if starts is None:
        raise ValueError("call locate() first")
    if y0 % seg_h or not (0 <= y0 < y1 <= height) or (y1 % seg_h and y1 != height):
        raise ValueError(f"rows {y0}-{y1} don't start and end on restart markers")
    units = -(-height // seg_h)
    u0, u1 = y0 // seg_h, -(-y1 // seg_h)
    if plan["context"]:
        # The chroma upsampler leans on the rows just outside: decode a neighbour too.
        u0, u1 = max(0, u0 - 1), min(units, u1 + 1)
    per_unit = plan["_unit_intervals"]
    i0, i1 = u0 * per_unit, min(plan["intervals"], u1 * per_unit)
    top = u0 * seg_h
    rows = min(height, u1 * seg_h) - top
    head, hpos = plan["_head"], plan["_hpos"]
    a, b = int(starts[i0]), int(ends[i1 - 1])
    # The file's own tables, this run's height, this run's bytes.
    piece = np.empty(len(head) + (b - a) + 2, np.uint8)
    piece[:len(head)] = np.frombuffer(head, np.uint8)
    piece[hpos] = rows >> 8
    piece[hpos + 1] = rows & 255
    body = piece[len(head):-2]
    body[:] = np.frombuffer(data, np.uint8, b - a, a)
    if i0 % 8 and i1 - i0 > 1:
        # Restart markers count 0-7 from the top of a scan: renumber this run's.
        at = (ends[i0:i1 - 1] - a + 1).astype(np.intp)
        body[at] = 0xD0 + np.arange(i1 - i0 - 1) % 8
    piece[-2], piece[-1] = 0xFF, 0xD9
    return piece, top, rows


def decode_rows(plan, data, y0, y1, out):
    """Decode pixel rows [y0, y1) into `out`, a (y1 - y0, width, 3) uint8 array.

    y0 must be a multiple of plan['seg_h']; y1 is one too, or the height.
    `data` is the buffer given to locate(). Safe to call from many threads
    at once (libjpeg-turbo runs without Python's lock).
    """
    piece, top, rows = _piece(plan, data, y0, y1)
    direct = top == y0 and rows == y1 - y0 and out.flags.c_contiguous and out.flags.writeable
    pixels = imagecodecs.jpeg8_decode(piece, outcolorspace="RGB", out=out if direct else None)
    if pixels.shape != (rows, plan["width"], 3):
        raise ValueError("a run of JPEG rows decoded to the wrong size")
    if not (direct and np.may_share_memory(pixels, out)):
        out[...] = pixels[y0 - top:y1 - top]


def decode(path, threads=8, cancel=None, on_progress=None):
    """Decode a whole JPEG on `threads` cores.

    Returns (pixels, plan): pixels is (h, w, 3) uint8 RGB as stored (not turned
    by plan['orientation']). Returns None when the file isn't one this module
    can decode in parallel: use any ordinary decoder then.
    """
    plan = read_plan(path)
    if plan is None:
        return None
    seg_h, height, width = plan["seg_h"], plan["height"], plan["width"]
    threads = max(1, int(threads))
    # Rows per task: enough tasks to keep every thread busy, but with context
    # rows to decode on each side a task should not be too short either.
    rows = max(seg_h, 64, min(512, height // (threads * 3)))
    if plan["context"]:
        rows = max(rows, 8 * seg_h)
    rows = -(-rows // seg_h) * seg_h
    with open(path, "rb") as fh:
        mm = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
    view = memoryview(mm)
    pool = ThreadPoolExecutor(threads)
    try:
        if not locate(plan, view, pool, cancel):
            return None
        out = np.empty((height, width, 3), np.uint8)

        def task(y0):
            if cancel is not None and cancel.is_set():
                raise _cancelled()
            y1 = min(height, y0 + rows)
            decode_rows(plan, view, y0, y1, out[y0:y1])

        tasks = [pool.submit(task, y0) for y0 in range(0, height, rows)]
        for done, future in enumerate(tasks, 1):
            future.result()
            if on_progress is not None:
                on_progress(100 * done / len(tasks))
        return out, plan
    finally:
        pool.shutdown(wait=True, cancel_futures=True)
        try:
            view.release()
            mm.close()
        except BufferError:
            pass    # an error's traceback still holds a view of the file; it closes with that


if __name__ == "__main__":
    import sys
    import time

    if len(sys.argv) < 2:
        sys.exit("usage: python jpeg_parallel.py image.jpg   (decodes it and re-encodes beside it)")
    started = time.perf_counter()
    result = decode(sys.argv[1], threads=os.cpu_count() or 8)
    if result is None:
        sys.exit("not a baseline JPEG with restart markers: nothing to do in parallel")
    pixels, info = result
    print(f"decoded {info['width']} x {info['height']} ({info['subsampling']}, "
          f"{info['intervals']} restart intervals) in {time.perf_counter() - started:.3f} s")
    started = time.perf_counter()
    target = os.path.splitext(sys.argv[1])[0] + ".parallel.jpg"
    made = encode(pixels, target, 90, info["subsampling"] if info["subsampling"] in SUBSAMPLING else "444",
                  icc=info["icc"], ppi=info["ppi"], threads=os.cpu_count() or 8)
    print(f"wrote {target}: {made['bytes']:,} bytes in {time.perf_counter() - started:.3f} s")
