"""Cases for the TIFF codec comparison in tests/tiff.rs (T14, ZSTD from T15;
`#[ignore]`d, run with `cargo test -- --ignored`).

Run with the repository's own Python (it needs tifffile and imagecodecs):
    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\tiff_codecs.py OUT_DIR FIXTURES_DIR

For every strip or tile of every LZW, deflate, PackBits and ZSTD fixture, and for
damaged copies of some of them (cut, bytes flipped, garbage), it writes
`<n>.in` (the compressed bytes), and `<n>.out` with what tifffile's own
decompressor (`TIFF.DECOMPRESSORS[compression](data, out=size)`) gives, or
`<n>.err` when it raises. `cases.txt` lists `<n> <codec> <size>` a line.

JPEG pieces (compression 7 and 6, grey and RGB pages) are decoded as
`_tiff_plan` decodes them, `page.decode(data, i)` (imagecodecs' libjpeg-turbo,
no JPEGTables), and their lines go on with `<rows> <cols> <bands> <force_rgb>
<tiled>`: the piece's shape and how tifffile takes its colour. The damaged
copies add a zeroed SOI and pieces without their DQT or DHT segments.
"""

import os
import random
import sys

import tifffile


EARLIER_CMYK = ("tif_cmyk_lzw.tif", "tif_cmyk_zstd.tif", "tif_cmyk16_zstd.tif")


def main():
    out, fixtures = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    for name in os.listdir(out):
        os.remove(os.path.join(out, name))
    shared = random.Random(14)
    lines, n = [], 0

    def case(codec, comp, data, size):
        nonlocal n
        base = os.path.join(out, str(n))
        with open(base + ".in", "wb") as fh:
            fh.write(data)
        try:
            got = bytes(tifffile.TIFF.DECOMPRESSORS[comp](bytes(data), out=size))
            with open(base + ".out", "wb") as fh:
                fh.write(got)
        except Exception as exc:
            with open(base + ".err", "w") as fh:
                fh.write(f"{type(exc).__name__}: {exc}")
        lines.append(f"{n} {codec} {size}")
        n += 1

    def jpeg_case(page, i, data, rows, cols, bands, force):
        nonlocal n
        base = os.path.join(out, str(n))
        with open(base + ".in", "wb") as fh:
            fh.write(data)
        try:
            seg = page.decode(bytes(data), i)[0]
            with open(base + ".out", "wb") as fh:
                fh.write(seg.reshape(-1).tobytes())
        except Exception as exc:
            with open(base + ".err", "w") as fh:
                fh.write(f"{type(exc).__name__}: {exc}")
        lines.append(f"{n} jpeg {rows * cols * bands} {rows} {cols} {bands} {int(force)} {int(page.is_tiled)}")
        n += 1

    def without(data, markers):
        """The piece with its header segments of these markers left out (as is when its walk fails)."""
        kept, i = bytearray(data[:2]), 2
        while i + 4 <= len(data) and data[i] == 0xFF:
            m, size = data[i + 1], int.from_bytes(data[i + 2:i + 4], "big")
            if m == 0xDA:
                return bytes(kept + data[i:])
            if m not in markers:
                kept += data[i:i + 2 + size]
            i += 2 + size
        return data

    names = {5: "lzw", 8: "deflate", 32946: "deflate", 32773: "packbits", 50000: "zstd"}
    for fixture in sorted(os.listdir(fixtures)):
        if not fixture.endswith(".tif") or "old_lzw" in fixture:
            continue
        # One stream of random damage for all; the CMYK fixtures of P5-7, made
        # later, draw from their own, so that the others' damage stays as it was.
        own = fixture.startswith("tif_cmyk") and fixture not in EARLIER_CMYK
        rng = random.Random(fixture) if own else shared
        path = os.path.join(fixtures, fixture)
        try:
            tif = tifffile.TiffFile(path)
        except Exception:
            continue
        with tif:
            page = tif.pages[0]
            comp = int(page.compression)
            if comp in (6, 7) and int(page.photometric) in (1, 2) and page.samplesperpixel in (1, 3) \
                    and page.bitspersample == 8 and page.planarconfig == 1:
                raw = open(path, "rb").read()
                force = not page.extrasamples and int(page.photometric) == 2 and not page.is_jfif
                tl, tw = (page.tilelength, page.tilewidth) if page.is_tiled else (page.rowsperstrip, page.imagewidth)
                spp = page.samplesperpixel
                for i, (off, cnt) in enumerate(zip(page.dataoffsets, page.databytecounts)):
                    rows = tl if page.is_tiled else min(tl, page.imagelength - i * tl)
                    data = raw[off:off + cnt]
                    jpeg_case(page, i, data, rows, tw, spp, force)
                    if i % 2 == 0 and len(data) > 8:
                        jpeg_case(page, i, data[:len(data) * rng.randint(1, 9) // 10], rows, tw, spp, force)
                        bad = bytearray(data)
                        for _ in range(rng.randint(1, 4)):
                            bad[rng.randrange(len(bad))] ^= 1 << rng.randrange(8)
                        jpeg_case(page, i, bytes(bad), rows, tw, spp, force)
                        jpeg_case(page, i, data + bytes(rng.randrange(256) for _ in range(16)), rows, tw, spp, force)
                        jpeg_case(page, i, bytes(2) + data[2:], rows, tw, spp, force)
                        jpeg_case(page, i, without(data, (0xDB,)), rows, tw, spp, force)
                        jpeg_case(page, i, without(data, (0xC4,)), rows, tw, spp, force)
                continue
            if comp not in names:
                continue
            raw = open(path, "rb").read()
            if page.is_tiled:
                shape = (page.tilelength, page.tilewidth)
            else:
                shape = (page.rowsperstrip, page.imagewidth)
            # (planes stored apart: one sample a piece, the pieces of each
            # plane in turn; samples packed to the bit, each row from a byte)
            spp = 1 if page.planarconfig == 2 else page.samplesperpixel
            per_plane = len(page.dataoffsets) // (page.samplesperpixel if page.planarconfig == 2 else 1)
            row_bytes = (shape[1] * spp * page.bitspersample + 7) // 8
            for i, (off, cnt) in enumerate(zip(page.dataoffsets, page.databytecounts)):
                k = i % per_plane
                rows = shape[0] if page.is_tiled else min(shape[0], page.imagelength - k * shape[0])
                size = rows * row_bytes
                data = raw[off:off + cnt]
                case(names[comp], comp, data, size)
                if i % 3 == 0 and len(data) > 8:
                    case(names[comp], comp, data[:len(data) * rng.randint(1, 9) // 10], size)
                    bad = bytearray(data)
                    for _ in range(rng.randint(1, 4)):
                        bad[rng.randrange(len(bad))] ^= 1 << rng.randrange(8)
                    case(names[comp], comp, bytes(bad), size)
                    case(names[comp], comp, data, max(1, size // 2))
                    case(names[comp], comp, data + bytes(rng.randrange(256) for _ in range(16)), size)
    rng = shared
    for codec, comp in (("lzw", 5), ("deflate", 8), ("packbits", 32773), ("zstd", 50000)):
        for k in range(40):
            junk = bytes(rng.randrange(256) for _ in range(rng.randrange(0, 200)))
            if codec == "lzw" and k % 2 == 0:
                junk = b"\x80" + junk     # starts with a clear code
            if codec == "zstd" and k % 2 == 0:
                junk = b"\x28\xb5\x2f\xfd" + junk     # starts with the frame magic
            case(codec, comp, junk, rng.randrange(1, 2000))
    with open(os.path.join(out, "cases.txt"), "w") as fh:
        fh.write("\n".join(lines) + "\n")
    print(f"{n} cases")


if __name__ == "__main__":
    main()
