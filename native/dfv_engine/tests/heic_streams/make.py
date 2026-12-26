"""The coded pictures that tests/heic_kinds.rs puts into HEIC files: small HEVC streams (Annex B, parameter
sets first, one intra picture, lossless), made once and kept beside this script.

    python make.py          needs numpy and an ffmpeg with an 8 and 10-bit libx265 (or DFV_FFMPEG)

Each shows the same 128 x 96 picture of four flat quarters, [QUARTERS] in tests/heic_kinds.rs. `silent`: its
stream says nothing of its colours, which are BT.709's, limited; all else is BT.601's, full range, and
says so. The three `*.heic` are whole files, which fixtures/make.py takes; every system's decoder must show them within
2 levels of Windows' (ci/sweep.py). So they have no edges, where each blends the colours in its own way, and only the
box names their colours: Windows' codec reads a single picture otherwise whose stream names them too. Headless.
"""
import os
import shutil
import struct
import subprocess
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [os.path.join(HERE, *up) for up in (("..", "..", "..", "..", "bench"), ("..", "fixtures"))]
import heif_edit as he                              # noqa: E402
import make_heic10_samples as samples               # noqa: E402

FFMPEG = os.environ.get("DFV_FFMPEG") or shutil.which("ffmpeg")
QUARTERS = [(200, 60, 40), (50, 170, 80), (60, 70, 190), (220, 210, 180)]
W, H = 128, 96


def picture(w=W, h=128):
    rgb = np.zeros((h, w, 3))
    for i, c in enumerate(QUARTERS):
        rgb[48 * (i // 2):48 if i < 2 else h, 64 * (i % 2):64 * (i % 2 + 1)] = c
    return rgb


def yuv(rgb, bits, kr, kb, full):
    rgb = rgb / 255.0
    y = kr * rgb[..., 0] + (1 - kr - kb) * rgb[..., 1] + kb * rgb[..., 2]
    u, v = (rgb[..., 2] - y) / (2 * (1 - kb)), (rgb[..., 0] - y) / (2 * (1 - kr))
    one, most = 1 << (bits - 8), (1 << bits) - 1
    if full:
        planes = y * most, u * most + 128 * one, v * most + 128 * one
    else:
        planes = (219 * y + 16) * one, (224 * u + 128) * one, (224 * v + 128) * one
    return [np.clip(np.round(p), 0, most) for p in planes]


def encode(name, rgb, chroma="420", bits=8, params="", silent=False, planes=None, more=(), muxer="hevc", frames=1):
    kr, kb = (0.2126, 0.0722) if silent else (0.299, 0.114)
    y, u, v = planes or yuv(rgb, bits, kr, kb, not silent)
    if chroma in ("420", "422"):
        u, v = u[:, ::2], v[:, ::2]
    if chroma == "420":
        u, v = u[::2], v[::2]
    kind = "u1" if bits == 8 else "<u2"
    raw = b"".join(p.astype(kind).tobytes() for p in ([y] if chroma == "400" else [y, u, v])) * frames
    form = ("gray" if chroma == "400" else f"yuv{chroma}p") + ("" if bits == 8 else f"{bits}le")
    said = "" if silent else ":range=full:colorprim=bt709:transfer=iec61966-2-1:colormatrix=bt470bg"
    args = [FFMPEG, "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-f", "rawvideo", "-pix_fmt", form,
            "-s", f"{y.shape[1]}x{y.shape[0]}", "-r", "1", "-t", str(frames), "-i", "-", "-c:v", "libx265", "-pix_fmt", form,
            "-x265-params", "lossless=1:info=0:keyint=1:repeat-headers=1:log-level=error" + said + params, *more, "-f", muxer, os.path.join(HERE, name)]
    subprocess.run(args, input=raw, check=True, timeout=60, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    print(name, os.path.getsize(os.path.join(HERE, name)))


all4 = picture()
one = all4[:H]
encode("plain.hevc", one)
encode("silent.hevc", one, silent=True)
encode("slices.hevc", one, params=":slices=2:ctu=16")
encode("deep.hevc", one, bits=10)
encode("grey.hevc", one, chroma="400")
encode("half.hevc", one, chroma="422")
encode("full.hevc", one, chroma="444")
encode("deep444.hevc", one, chroma="444", bits=10)
# A tile of odd size (its window cuts a column and three rows off).
y, x = np.mgrid[0:61, 0:63]
encode("odd444.hevc", np.stack([40 + 3.0 * x, 220 - 3.0 * y, 60 + x + y], axis=2), chroma="444")
# Green, blue and red as they are.
encode("gbr.hevc", one, chroma="444", planes=[one[..., 1], one[..., 2], one[..., 0]])
# Transparency: nothing in the left half, all in the right, 128 of 255 in the lower right quarter.
alpha = np.zeros((H, W))
alpha[:, 64:] = 255
alpha[48:, 64:] = 128
encode("alpha.hevc", None, chroma="400", planes=[alpha, alpha, alpha])
encode("alpha_small.hevc", None, chroma="400", planes=[alpha[:64, :64]] * 3)
# A slope of transparency, 0, 17, 34 ... 255 from left to right, whose stream
# says that its range is limited (ffmpeg's default), and it isn't.
encode("alpha_silent.hevc", None, chroma="400", silent=True, planes=[np.repeat(np.arange(16) * 17, 8)[None].repeat(H, 0)] * 3)
encode("deep_silent.hevc", one, bits=10, silent=True)
# Tiles; the last with parameter sets of its own.
for i in range(4):
    tile = all4[64 * (i // 2):64 * (i // 2) + 64, 64 * (i % 2):64 * (i % 2) + 64]
    encode(f"tile{i}.hevc", tile, params=":ctu=16" if i == 3 else "")
# A window in the middle: 144 x 112 coded, of which the picture starts at 8, 6.
wide = np.zeros((112, 144, 3))
wide[...] = (255, 0, 255)
wide[6:6 + H, 8:8 + W] = one
encode("window.hevc", wide, more=("-bsf:v", "hevc_metadata=crop_left=8:crop_right=8:crop_top=6:crop_bottom=10"))
# A window that cuts off more than half of each side.
wide = np.zeros((224, 272, 3))
wide[...] = (255, 0, 255)
wide[:H, :W] = one
for name, bits in (("cut", 8), ("cut_deep", 10)):
    encode(name + ".hevc", wide, bits=bits, more=("-bsf:v", "hevc_metadata=crop_right=144:crop_bottom=128"))
# Large ones in one piece, all of one grey: only their size matters. (Lossless, they are a few KB.)
for name, bits, w, h in (("mp33_deep", 10, 7008, 4672), ("mp48", 8, 8064, 6048)):
    encode(name + ".hevc", np.full((h, w, 3), 128.0), bits=bits, params=":ctu=64")
# Two pictures in a track.
encode("two.heics", one, muxer="mp4", frames=2, more=("-tag:v", "hvc1", "-brand", "hevc"))


def slopes(w, h):
    y, x = np.mgrid[0:h, 0:w]
    return np.stack([70 + x * 0.4, 150 - y * 0.4, 80 + (x + y) * 0.2], axis=2)


def picture_of(name, bits=8):
    """(hvcC box, coded picture) of a 4:2:0 stream."""
    with open(os.path.join(HERE, name + ".hevc"), "rb") as fh:
        units = samples.nal_units(fh.read())
    sps = next(u for u in units if u[0] >> 1 == 33).replace(b"\0\0\3", b"\0\0")
    config = b"\1" + sps[3:15] + struct.pack(">HBBBBH", 0xF000, 0xFC, 0xFD, 0xF8 | bits - 8, 0xF8 | bits - 8, 0) + bytes([15, 3])
    for kind in (32, 33, 34):
        (unit,) = [u for u in units if u[0] >> 1 == kind]
        config += struct.pack(">BHH", 0x80 | kind, 1, len(unit)) + unit
    return he.box(b"hvcC", config), b"".join(struct.pack(">I", len(u)) + u for u in units if u[0] >> 1 < 32)


def whole(name, data):
    with open(os.path.join(HERE, name), "wb") as fh:
        fh.write(data)
    print(name, len(data))


nclx = he.colr_nclx(1, 13, 1, False)
smooth = slopes(W, 128)
for name, bits in (("plain", 8), ("deep", 10)):
    encode("smooth.hevc", smooth[:H], bits=bits, silent=True)
    config, data = picture_of("smooth", bits)
    whole(name + ".heic", samples.heif([(b"hvc1", data, False, [-1, 2, 3])], [config, samples.ispe(W, H), nclx]))
tiles = []
for i in range(4):
    encode("smooth.hevc", smooth[64 * (i // 2):64 * (i // 2) + 64, 64 * (i % 2):64 * (i % 2) + 64], silent=True)
    tiles.append(picture_of("smooth"))
# (For tests/big_tiles.rs on macOS, whose ImageIO is slow by the tile: larger ones.)
for name, bits in (("wide", 8), ("wide_deep", 10)):
    encode("smooth.hevc", slopes(256, 256), bits=bits, silent=True)
    config, data = picture_of("smooth", bits)
    whole(name + ".heic", samples.heif([(b"hvc1", data, False, [-1, 2, 3])], [config, samples.ispe(256, 256), nclx]))
os.remove(os.path.join(HERE, "smooth.hevc"))
# (Each tile with parameter sets by itself, all the same.)
whole("tiles.heic", samples.heif(
    [(b"grid", struct.pack(">BBBBHH", 0, 0, 1, 1, W, H), False, [1, 2])] + [(b"hvc1", d, True, [-4 - i, 3, 2]) for i, (_, d) in enumerate(tiles)],
    [samples.ispe(W, H), nclx, samples.ispe(64, 64)] + [c for c, _ in tiles], [(b"dimg", 1, [2, 3, 4, 5])]))
