"""ICC profiles made of tables, for make.py's colour fixtures (PHASE5_DESIGN 4.8, P5-7).

tests/_util.py builds the plain ones (colorants and one gamma, and lut8 into Lab).
These cover the rest of what LittleCMS reads on the way from a picture's numbers
to its connection space: lut8 and lut16 (`mft1`, `mft2`) into Lab and XYZ, with
and without their matrix; lutAtoB (`mAB `) with all or some of its five parts, 8
and 16 bits, a grid of a different size along each channel; the floating-point
tables of version 4.3 (`mpet` in D2B1); matrix-shaper and grey profiles into Lab;
grey and CMYK tables; and the shapes that send LittleCMS down each of its
optimisers' other roads: a grey ramp that goes down and up again, one clipped at
both ends, white that is not white, a negative.

Everything is computed with numpy from fixed numbers and seeds, so two runs give
the same bytes.
"""
import struct

import numpy as np

D50 = np.array([0.9642, 1.0, 0.8249])

ADOBE = np.array([[0.6097, 0.2053, 0.1492], [0.3111, 0.6257, 0.0632], [0.0195, 0.0609, 0.7446]])
SRGB = np.array([[0.4361, 0.3851, 0.1431], [0.2225, 0.7169, 0.0606], [0.0139, 0.0971, 0.7141]])


# -- bytes -----------------------------------------------------------------------------

def s15(*values):
    return b"".join(struct.pack(">i", int(round(float(v) * 65536))) for v in values)


def f32(*values):
    return np.asarray(values, ">f4").tobytes()


def padded(data):
    return data + b"\0" * (-len(data) % 4)


def desc(name):
    text = name.encode("ascii") + b"\0"
    return b"desc\0\0\0\0" + struct.pack(">I", len(text)) + text + b"\0" * (4 + 4 + 2 + 1 + 67)


def xyz(x, y, z):
    return b"XYZ \0\0\0\0" + s15(x, y, z)


def curv(values=None, gamma=None):
    """A `curv`: a table of 16-bit `values`, one `gamma`, or nothing (straight)."""
    if gamma is not None:
        return b"curv\0\0\0\0" + struct.pack(">IH", 1, int(round(gamma * 256))) + b"\0\0"
    values = np.asarray([] if values is None else values)
    return padded(b"curv\0\0\0\0" + struct.pack(">I", len(values)) + words(values))


def para(kind, *params):
    return b"para\0\0\0\0" + struct.pack(">HH", kind, 0) + s15(*params)


def words(values):
    return np.clip(np.round(np.asarray(values, float)), 0, 65535).astype(">u2").tobytes()


def profile(space, pcs, tags, version=0x02400000, cls=b"prtr", intent=0, name="table"):
    tags = [(b"desc", desc(name)), (b"cprt", b"text\0\0\0\0test\0"), (b"wtpt", xyz(*D50))] + list(tags)
    table, body, offset = b"", b"", 128 + 4 + 12 * len(tags)
    for sig, data in tags:
        table += sig + struct.pack(">II", offset + len(body), len(data))
        body += padded(data)
    size = offset + len(body)
    head = struct.pack(">I4sI4s4s4s", size, b"test", version, cls, space, pcs)
    head += struct.pack(">6H", 2026, 1, 1, 0, 0, 0) + b"acsp" + b"MSFT" + b"\0" * 20
    head += struct.pack(">I", intent) + s15(*D50) + b"test" + b"\0" * 44
    assert len(head) == 128
    return head + struct.pack(">I", len(tags)) + table + body


# -- tables ----------------------------------------------------------------------------

IDENTITY = (1, 0, 0, 0, 1, 0, 0, 0, 1)


def lut(grid, inputs, outputs, clut, table_in, table_out, wide=True, matrix=IDENTITY):
    """`mft2` (wide) or `mft1`: `clut`, `table_in`, `table_out` are numbers from 0 to 1."""
    head = bytes([inputs, outputs, grid, 0]) + s15(*matrix)
    if wide:
        table_in, table_out = np.asarray(table_in), np.asarray(table_out)
        return (b"mft2\0\0\0\0" + head + struct.pack(">HH", table_in.shape[-1], table_out.shape[-1])
                + words(np.broadcast_to(table_in, (inputs, table_in.shape[-1])) * 65535)
                + words(np.asarray(clut) * 65535)
                + words(np.broadcast_to(table_out, (outputs, table_out.shape[-1])) * 65535))
    eight = lambda a, n: np.clip(np.round(np.broadcast_to(a, (n, 256)) * 255), 0, 255).astype(np.uint8).tobytes()
    return (b"mft1\0\0\0\0" + head + eight(table_in, inputs)
            + np.clip(np.round(np.asarray(clut) * 255), 0, 255).astype(np.uint8).tobytes() + eight(table_out, outputs))


def mab(inputs, outputs, b, matrix=None, m=None, grid=None, clut=None, wide=True, a=None):
    """`mAB `: the curves are lists of finished `curv`/`para` data, `matrix` 12 numbers."""
    parts, offsets = b"", {}

    def add(key, data):
        nonlocal parts
        offsets[key] = 32 + len(parts)
        parts += padded(data)

    if b is not None:
        add("b", b"".join(padded(c) for c in b))
    if matrix is not None:
        add("matrix", s15(*matrix))
    if m is not None:
        add("m", b"".join(padded(c) for c in m))
    if clut is not None:
        t = np.asarray(clut)
        data = words(t * 65535) if wide else np.clip(np.round(t * 255), 0, 255).astype(np.uint8).tobytes()
        add("clut", bytes(grid) + bytes(16 - len(grid)) + bytes([2 if wide else 1, 0, 0, 0]) + data)
    if a is not None:
        add("a", b"".join(padded(c) for c in a))
    return (b"mAB \0\0\0\0" + bytes([inputs, outputs, 0, 0])
            + struct.pack(">5I", *(offsets.get(k, 0) for k in ("b", "matrix", "m", "clut", "a"))) + parts)


def placed(items, start):
    """A position table (offset, size) for `items` after `start` bytes, and the items."""
    table, body, at = b"", b"", start + 8 * len(items)
    for item in items:
        table += struct.pack(">II", at + len(body), len(item))
        body += padded(item)
    return table + body


def mpet(inputs, outputs, elements):
    return (b"mpet\0\0\0\0" + struct.pack(">HHI", inputs, outputs, len(elements)) + placed(elements, 16))


def formula(kind, *params):
    return b"parf\0\0\0\0" + struct.pack(">HH", kind, 0) + f32(*params)


def sampled(*values):
    return b"samf\0\0\0\0" + struct.pack(">I", len(values)) + f32(*values)


def segments(breaks, parts):
    return b"curf\0\0\0\0" + struct.pack(">HH", len(parts), 0) + f32(*breaks) + b"".join(parts)


def cvst(curves):
    return b"cvst\0\0\0\0" + struct.pack(">HH", len(curves), len(curves)) + placed(curves, 12)


def matf(m, off):
    m = np.asarray(m, float)
    return b"matf\0\0\0\0" + struct.pack(">HH", m.shape[1], m.shape[0]) + f32(*m.ravel()) + f32(*off)


def fclut(grid, outputs, values):
    return (b"clut\0\0\0\0" + struct.pack(">HH", len(grid), outputs) + bytes(grid) + bytes(16 - len(grid))
            + f32(*np.asarray(values).ravel()))


# -- colours ---------------------------------------------------------------------------

def nodes(*grids):
    """Every node of a grid as numbers from 0 to 1, the last channel moving quickest."""
    return np.stack(np.meshgrid(*(np.linspace(0, 1, g) for g in grids), indexing="ij"), -1).reshape(-1, len(grids))


def rgb_xyz(rgb, gamma=2.2, m=ADOBE, black=0.0, white=(1, 1, 1)):
    """XYZ (D50) of RGB numbers; `black` is the least luminance, `white` the brightest colour."""
    light = (np.clip(rgb, 0, 1) ** gamma * np.asarray(white)) @ m.T
    return black * D50 + (1 - black) * light


def ink_xyz(cmyk, black=0.005):
    """XYZ of inks: Neugebauer's mix of the sixteen solids, a little darker than the sum."""
    c, m, y, k = np.asarray(cmyk, float).T
    paper = np.array([0.93, 0.95, 0.97])
    ink = np.stack([1 - 0.93 * c, 1 - 0.80 * m - 0.08 * c, 1 - 0.88 * y - 0.22 * m], -1)
    solid = np.clip(ink, 0.02, 1) * (1 - 0.94 * k)[:, None] * paper
    return black * D50 + (1 - black) * (solid ** 1.6) @ SRGB.T


def lab(v):
    t = np.asarray(v) / D50
    f = np.where(t <= (24 / 116) ** 3, 841 / 108 * t + 16 / 116, np.cbrt(t))
    return np.stack([116 * f[..., 1] - 16, 500 * (f[..., 0] - f[..., 1]), 200 * (f[..., 1] - f[..., 2])], -1)


def lab8(v):
    v = lab(v)
    return np.stack([v[..., 0] / 100, (v[..., 1] + 128) / 255, (v[..., 2] + 128) / 255], -1)


def lab16v2(v):
    """Version 2's 16-bit Lab: 100 is 0xFF00."""
    v = lab(v)
    return np.stack([v[..., 0] * 652.8, (v[..., 1] + 128) * 256, (v[..., 2] + 128) * 256], -1) / 65535


def xyz16(v):
    return np.asarray(v) * 32768 / 65535


STRAIGHT = np.linspace(0, 1, 2)
RAMP8 = np.linspace(0, 1, 256)


def rgb_profiles():
    """{name: profile} for RGB pictures."""
    rng = np.random.default_rng(57)
    out = {}
    x = np.linspace(0, 1, 1024)
    shaped = np.stack([x ** 1.3, x ** 1.5, x ** 1.1])
    bent = nodes(9, 9, 9) ** (1 / np.array([1.3, 1.5, 1.1]))
    # lut16 into Lab, curves in front, black not black.
    table = lut(9, 3, 3, lab16v2(rgb_xyz(bent, black=0.006)), shaped, STRAIGHT)
    out["tab_lut16"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table), (b"A2B1", table)], intent=1, name="lut16 Lab")
    # The same with the perceptual table alone, as scanners' and cameras' profiles have it.
    out["tab_lut16_a2b0"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table)], cls=b"scnr", name="lut16 Lab, A2B0 only")
    out["tab_lut16_a2b0_v4"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table)], cls=b"scnr", version=0x04200000,
                                       name="lut16 Lab, A2B0 only, v4")
    # Only the saturation table: the relative intent falls back to A2B0, which is missing.
    out["tab_a2b2_only"] = profile(b"RGB ", b"Lab ", [(b"A2B2", table)], name="A2B2 only")
    # The perceptual table alone under a header that names another intent, or none there is: Pillow's
    # LittleCMS (the window) converts by it, libvips (a save) does not take the profile.
    out["tab_a2b0_relative"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table)], intent=1, name="A2B0 only, relative")
    out["tab_a2b0_intent7"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table)], intent=7, name="A2B0 only, intent 7")
    # Into XYZ, with a matrix in front (LittleCMS uses it for any three channels).
    twist = (0.9, 0.08, 0.02, 0.05, 0.9, 0.05, 0.0, 0.1, 0.9)
    table = lut(17, 3, 3, xyz16(rgb_xyz(nodes(17, 17, 17), 1.0)), RAMP8 ** 2.2, STRAIGHT, matrix=twist)
    out["tab_lut16_xyz"] = profile(b"RGB ", b"XYZ ", [(b"A2B0", table), (b"A2B1", table)], name="lut16 XYZ, matrix")
    table = lut(17, 3, 3, xyz16(rgb_xyz(nodes(17, 17, 17), 1.0)) ** (1 / 1.8), RAMP8 ** 2.2, RAMP8 ** 1.8, wide=False)
    out["tab_lut8_xyz"] = profile(b"RGB ", b"XYZ ", [(b"A2B1", table), (b"A2B0", table)], name="lut8 XYZ")
    # No grid at all: a lut16 of curves and a matrix.
    head = b"mft2\0\0\0\0" + bytes([3, 3, 0, 0]) + s15(*(ADOBE.ravel() * 0.5)) + struct.pack(">HH", 2, 2)
    out["tab_lut16_no_grid"] = profile(b"RGB ", b"XYZ ", [(b"A2B1", head + words([0, 65535] * 6))], name="lut16, no grid")
    # lutAtoB with all five parts.
    a = [para(0, 1.4), curv(x ** 1.5 * 65535), para(3, 1.6, 0.9, 0.1, 0.02, 0.05)]
    m = [para(0, 1 / 1.8), para(0, 1 / 2.2), curv(gamma=0.5)]
    b = [curv(), curv(np.linspace(0, 65535, 33)), para(0, 1.0)]
    five = np.clip(rgb_xyz(nodes(11, 7, 5) ** (1 / 1.5), black=0.003) / np.array([1.0, 1.0, 0.9]), 0, 1)
    soft = (0.45, 0.05, 0.0, 0.02, 0.48, 0.0, 0.0, 0.02, 0.42, 0.001, 0.0, 0.002)
    for key, wide in (("tab_mab_16", True), ("tab_mab_8", False)):
        table = mab(3, 3, b, soft, m, (11, 7, 5), five, wide, a)
        out[key] = profile(b"RGB ", b"XYZ ", [(b"A2B1", table), (b"A2B0", table)], 0x04300000, b"mntr", name=key)
    even = nodes(17, 9, 13)
    v4 = lab8(rgb_xyz(even ** (1 / 1.1), black=0.004))
    table = mab(3, 3, [curv()] * 3, None, None, (17, 9, 13), v4, True, [para(0, 1.1)] * 3)
    out["tab_mab_lab"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table), (b"A2B1", table)], 0x04200000, b"scnr", 1,
                                 name="lutAtoB Lab")
    out["tab_mab_lab_a2b0"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table)], 0x04200000, b"scnr", 0,
                                      name="lutAtoB Lab, A2B0 only")
    # lutAtoB without a grid: curves and a matrix, whose offsets (even 0) keep LittleCMS from the matrix-shaper.
    half = tuple(ADOBE.ravel() * 32768 / 65535)
    for key, off in (("tab_mab_matrix", (0, 0, 0)), ("tab_mab_offset", (0.004, 0.003, 0.002))):
        table = mab(3, 3, [curv()] * 3, half + off, [para(0, 2.2)] * 3)
        out[key] = profile(b"RGB ", b"XYZ ", [(b"A2B0", table), (b"A2B1", table)], 0x04200000, b"mntr", name=key)
    out["tab_mab_b_only"] = profile(b"RGB ", b"Lab ", [(b"A2B1", mab(3, 3, [para(0, 1.2), curv(), curv()]))],
                                    0x04200000, b"scnr", name="lutAtoB, B curves only")
    # Floating-point tables (version 4.3).
    grey = segments((0.0, 0.5), [formula(0, 1.0, 0.0, 0.0, 0.0), sampled(*(np.linspace(0.05, 0.5, 9) ** 2.0)),
                                 formula(0, 2.0, 1.0, 0.0, 0.0)])
    logs = segments((0.02,), [formula(0, 1.0, 1.0, 0.0, 0.0), formula(1, 1.0, 0.45, 9.0, 1.0, 0.0)])
    exps = segments((), [formula(2, 0.12, 9.0, 1.0, 0.0, -0.12)])
    table = mpet(3, 3, [cvst([grey, logs, exps]), matf(ADOBE, (0.001, 0.0, -0.001))])
    plain = lut(9, 3, 3, xyz16(rgb_xyz(nodes(9, 9, 9), 1.0)), RAMP8 ** 2.2, STRAIGHT)
    out["tab_mpet_xyz"] = profile(b"RGB ", b"XYZ ", [(b"A2B0", plain), (b"D2B1", table)], 0x04300000, b"mntr",
                                  name="mpet XYZ")
    table = mpet(3, 3, [b"bACS\0\0\0\0mine", fclut((9, 11, 7), 3, lab(rgb_xyz(nodes(9, 11, 7), black=0.002))),
                        b"eACS\0\0\0\0mine"])
    good = lut(9, 3, 3, lab8(rgb_xyz(nodes(9, 9, 9))), RAMP8, RAMP8, wide=False)
    out["tab_mpet_lab"] = profile(b"RGB ", b"Lab ", [(b"A2B0", good), (b"D2B1", table)], 0x04300000, b"mntr",
                                  name="mpet Lab")
    # Grey ramps LittleCMS does not linearise by: one that turns back, one flat at both ends.
    wave = np.clip(nodes(17, 17, 17) + 0.09 * np.sin(nodes(17, 17, 17) * 21), 0, 1)
    table = lut(17, 3, 3, lab16v2(rgb_xyz(wave)), STRAIGHT, STRAIGHT)
    out["tab_ripple"] = profile(b"RGB ", b"Lab ", [(b"A2B1", table), (b"A2B0", table)], name="a ramp that turns back")
    flat = np.clip((nodes(17, 17, 17) - 0.15) / 0.7, 0, 1)
    table = lut(17, 3, 3, lab16v2(rgb_xyz(flat)), STRAIGHT, STRAIGHT)
    out["tab_clipped"] = profile(b"RGB ", b"Lab ", [(b"A2B1", table), (b"A2B0", table)], name="a ramp cut at both ends")
    # White that is not white (LittleCMS makes it white), and a negative (white far from white: left).
    table = lut(9, 3, 3, lab8(rgb_xyz(nodes(9, 9, 9), white=(0.93, 0.97, 0.88))), RAMP8, RAMP8, wide=False)
    out["tab_white_off"] = profile(b"RGB ", b"Lab ", [(b"A2B1", table), (b"A2B0", table)], name="white not white")
    table = lut(9, 3, 3, lab8(rgb_xyz(1 - nodes(9, 9, 9), black=0.001)), RAMP8, RAMP8, wide=False)
    out["tab_negative"] = profile(b"RGB ", b"Lab ", [(b"A2B1", table), (b"A2B0", table)], name="a negative")
    # sRGB itself as a table: needs no conversion.
    linear = lambda v: np.where(v <= 0.04045, v / 12.92, ((v + 0.055) / 1.055) ** 2.4)
    table = lut(33, 3, 3, lab16v2(rgb_xyz(linear(nodes(33, 33, 33)), 1.0, SRGB)), STRAIGHT, STRAIGHT)
    out["tab_srgb"] = profile(b"RGB ", b"Lab ", [(b"A2B0", table), (b"A2B1", table)], cls=b"mntr", name="sRGB as a table")
    # Noise: every order of the interpolation counts.
    table = lut(5, 3, 3, rng.random((125, 3)), np.sort(rng.random((3, 64)), 1), rng.random((3, 32)))
    out["tab_noise16"] = profile(b"RGB ", b"XYZ ", [(b"A2B1", table)], name="noise, lut16")
    table = lut(6, 3, 3, rng.random((216, 3)), rng.random((3, 256)), rng.random((3, 256)), wide=False)
    out["tab_noise8"] = profile(b"RGB ", b"Lab ", [(b"A2B1", table)], name="noise, lut8")
    table = mpet(3, 3, [fclut((4, 5, 6), 3, rng.random((120, 3)) * 0.9 - 0.05), matf(rng.random((3, 3)) / 3, (0, 0, 0))])
    out["tab_noise_float"] = profile(b"RGB ", b"XYZ ", [(b"D2B1", table)], 0x04300000, name="noise, mpet")
    # A table LittleCMS can't read (of an unknown type), beside one it can: no conversion at all.
    out["tab_unreadable"] = profile(b"RGB ", b"Lab ", [(b"A2B0", good), (b"A2B1", b"zzzz" + good[4:])],
                                    name="A2B1 of an unknown type")
    # Matrix-shapers the plain ones do not cover: into Lab, sampled, falling and parametric curves.
    colorants = [(b"rXYZ", xyz(*ADOBE[:, 0])), (b"gXYZ", xyz(*ADOBE[:, 1])), (b"bXYZ", xyz(*ADOBE[:, 2]))]
    trc = lambda r, g, b: [(b"rTRC", r), (b"gTRC", g), (b"bTRC", b)]
    out["mat_lab"] = profile(b"RGB ", b"Lab ", colorants + trc(*[curv(gamma=2.2)] * 3), cls=b"mntr", name="matrix, Lab")
    out["mat_sampled"] = profile(b"RGB ", b"XYZ ", colorants + trc(
        curv(x ** 2.2 * 65535), curv(np.linspace(0, 1, 17) ** 1.8 * 65535), curv([0, 9000, 65535])), cls=b"mntr",
        name="matrix, sampled curves")
    out["mat_falling"] = profile(b"RGB ", b"XYZ ", colorants + trc(*[curv((1 - x) ** 2.2 * 65535)] * 3), cls=b"mntr",
                                 name="matrix, falling curves")
    out["mat_para"] = profile(b"RGB ", b"XYZ ", colorants + trc(
        para(1, 2.4, 0.95, 0.05), para(2, 2.0, 1.02, -0.02, 0.01), para(4, 2.4, 0.94, 0.05, 0.08, 0.04, 0.005, 0.002)),
        0x04200000, b"mntr", name="matrix, parametric curves")
    # sRGB's own shape with another exponent: 1 to 4 levels off on profile_is_srgb's probe (its limit is 2).
    colorants = [(b"rXYZ", xyz(*SRGB[:, 0])), (b"gXYZ", xyz(*SRGB[:, 1])), (b"bXYZ", xyz(*SRGB[:, 2]))]
    for off, g in ((1, 2.43), (2, 2.45), (3, 2.47), (4, 2.495)):
        curves = trc(*[para(3, g, 1 / 1.055, 0.055 / 1.055, 1 / 12.92, 0.04045)] * 3)
        out[f"near_{off}"] = profile(b"RGB ", b"XYZ ", colorants + curves, 0x04200000, b"mntr", name=f"near sRGB, {off}")
        light = np.where(nodes(33, 33, 33) <= 0.04045, nodes(33, 33, 33) / 12.92,
                         ((nodes(33, 33, 33) + 0.055) / 1.055) ** g)
        table = lut(33, 3, 3, lab16v2(rgb_xyz(light, 1.0, SRGB)), STRAIGHT, STRAIGHT)
        out[f"near_tab_{off}"] = profile(b"RGB ", b"Lab ", [(b"A2B1", table)], name=f"near sRGB as a table, {off}")
    return out


def grey_profiles():
    """{name: profile} for grey pictures."""
    out = {}
    x = np.linspace(0, 1, 33)
    y = lambda v, black=0.004: (black + (1 - black) * v[:, None] ** 2.2) * D50
    table = lut(33, 1, 3, lab8(y(x)), RAMP8, RAMP8, wide=False)
    out["grey_lut8"] = profile(b"GRAY", b"Lab ", [(b"A2B0", table), (b"A2B1", table)], name="grey lut8")
    out["grey_lut8_a2b0"] = profile(b"GRAY", b"Lab ", [(b"A2B0", table)], name="grey lut8, A2B0 only")
    out["grey_lut8_relative"] = profile(b"GRAY", b"Lab ", [(b"A2B0", table)], intent=1, name="grey A2B0 only, relative")
    warm = lab16v2(y(np.linspace(0, 1, 9) ** (1 / 1.4)) * np.array([1.0, 0.97, 0.8]))
    table = lut(9, 1, 3, warm, np.linspace(0, 1, 256) ** 1.4, STRAIGHT)
    out["grey_lut16"] = profile(b"GRAY", b"Lab ", [(b"A2B1", table), (b"A2B0", table)], name="grey lut16, warm")
    table = mab(1, 3, [curv()] * 3, None, None, (17,), xyz16(y(np.linspace(0, 1, 17) ** (1 / 1.8))), True,
                [para(0, 1.8)])
    out["grey_mab"] = profile(b"GRAY", b"XYZ ", [(b"A2B0", table), (b"A2B1", table)], 0x04200000, name="grey lutAtoB")
    out["grey_lab"] = profile(b"GRAY", b"Lab ", [(b"kTRC", curv(gamma=1.2))], name="grey curve into Lab")
    out["grey_sampled"] = profile(b"GRAY", b"XYZ ", [(b"kTRC", curv(np.linspace(0, 1, 256) ** 1.9 * 65535))],
                                  name="grey, sampled curve")
    out["grey_falling"] = profile(b"GRAY", b"XYZ ", [(b"kTRC", curv((1 - x) ** 2.2 * 65535))], name="grey, falling")
    out["grey_dim"] = profile(b"GRAY", b"XYZ ", [(b"kTRC", curv(x ** 2.2 * 40000))], name="grey, dim white")
    return out


def small_profiles():
    """{name: (profile, the tag its table is in)}: tables of 2 or 3 nodes, whose every byte make.py changes in turn."""
    two = nodes(2, 2, 2)
    v2, v8, vx = lab16v2(rgb_xyz(two, 1.0)), lab8(rgb_xyz(two, 1.0)), xyz16(rgb_xyz(two, 1.0))
    soft = (0.45, 0.05, 0.0, 0.02, 0.48, 0.0, 0.0, 0.02, 0.42, 0.001, 0.0, 0.002)
    ends = segments((0.25, 0.75), [formula(0, 1.0, 1.0, 0.0, 0.0), sampled(0.3, 0.5, 0.75), formula(0, 1.0, 1.0, 0.0, 0.0)])
    pow2 = segments((), [formula(0, 2.0, 1.0, 0.0, 0.0)])
    grey = np.linspace(0, 1, 3)[:, None] ** 2 * D50
    return {
        "lut16": (profile(b"RGB ", b"Lab ", [(b"A2B1", lut(2, 3, 3, v2, np.linspace(0, 1, 3) ** 2, STRAIGHT))]), b"A2B1"),
        "lut8": (profile(b"RGB ", b"Lab ", [(b"A2B1", lut(2, 3, 3, v8, RAMP8 ** 2, RAMP8, wide=False))]), b"A2B1"),
        "mab": (profile(b"RGB ", b"XYZ ", [(b"A2B1", mab(
            3, 3, [curv()] * 3, soft, [para(0, 1.0), curv([0, 30000, 65535]), para(3, 1.0, 1.0, 0.0, 1.0, 0.0)],
            (2, 3, 2), np.clip(rgb_xyz(nodes(2, 3, 2), 1.0), 0, 1), True, [para(0, 2.0)] * 3))], 0x04300000), b"A2B1"),
        "mpet": (profile(b"RGB ", b"XYZ ", [(b"A2B1", lut(2, 3, 3, vx, RAMP8 ** 2, RAMP8, wide=False)), (b"D2B1", mpet(
            3, 3, [cvst([ends, pow2, pow2]), matf(ADOBE, (0, 0, 0)), fclut((2, 2, 2), 3, two)]))], 0x04300000), b"D2B1"),
        "grey": (profile(b"GRAY", b"Lab ", [(b"A2B1", lut(3, 1, 3, lab16v2(grey), STRAIGHT, STRAIGHT))]), b"A2B1"),
    }


def cmyk_profiles():
    """{name: profile} for CMYK pictures (libvips reads these through LittleCMS)."""
    out = {}
    press = lut(9, 4, 3, lab16v2(ink_xyz(nodes(9, 9, 9, 9))), RAMP8, STRAIGHT)
    out["cmyk_lut16"] = profile(b"CMYK", b"Lab ", [(b"A2B0", press), (b"A2B1", press), (b"A2B2", press)], intent=1,
                                name="Test press")
    out["cmyk_lut16_a2b0"] = profile(b"CMYK", b"Lab ", [(b"A2B0", press)], name="Test press, A2B0 only")
    small = lut(7, 4, 3, lab8(ink_xyz(nodes(7, 7, 7, 7) ** 1.2)), RAMP8 ** (1 / 1.2), RAMP8, wide=False)
    out["cmyk_lut8"] = profile(b"CMYK", b"Lab ", [(b"A2B0", small), (b"A2B1", small)], name="Test press, lut8")
    table = mab(4, 3, [curv()] * 3, None, None, (7, 5, 6, 9), xyz16(ink_xyz(nodes(7, 5, 6, 9))), True, [para(0, 1.0)] * 4)
    out["cmyk_mab"] = profile(b"CMYK", b"XYZ ", [(b"A2B0", table), (b"A2B1", table)], 0x04200000, name="Test press, v4")
    return out


def odd_cmyk_profiles():
    """{name: profile} for CMYK pictures, of what only a hand-made or damaged ink profile
    holds: a table without a stage in it, one that gives other than three channels, tables
    whose darkest inks are light (LittleCMS's black, by which the perceptual and saturation
    intents are stretched, has rules for those), and `mpet` tables of 50 elements, the most
    LittleCMS 2.20 reads, and of 51."""
    out = {}
    empty = b"mft2\0\0\0\0" + bytes([4, 3, 0, 0]) + s15(*IDENTITY) + struct.pack(">HH", 0, 0)
    for name, table, pcs, version in (
            ("empty_mft2_xyz", empty, b"XYZ ", 0x02100000), ("empty_mft2_lab", empty, b"Lab ", 0x02100000),
            ("empty_mab_xyz", mab(4, 3, None), b"XYZ ", 0x04200000), ("empty_mab_lab", mab(4, 3, None), b"Lab ", 0x04200000),
            ("empty_mab44_lab", mab(4, 4, None), b"Lab ", 0x04200000)):
        out[name] = profile(b"CMYK", pcs, [(b"A2B1", table)], version, name=name)
    ink = nodes(3, 3, 3, 3)
    light = 1 - ink @ [0.25, 0.3, 0.1, 0.35]
    ends = np.array([[0.0, 1.0]])
    for n in (1, 2, 4):
        for pcs in (b"XYZ ", b"Lab "):
            table = lut(3, 4, n, np.column_stack([light] * n), ends, ends)
            name = f"gives_{n}_{pcs.decode().strip().lower()}"
            out[name] = profile(b"CMYK", pcs, [(b"A2B0", table), (b"A2B1", table)], name=name)
    # L* of all inks full, by a table with a little colour in it: 100 (a negative), 96 and 94
    # (either side of the L* that LittleCMS takes for one), 60, 30.
    tint = 0.5 + 0.1 * (ink[:, :2] - 0.5)
    for full in (100, 96, 94, 60, 30):
        l = (full / 100 + (1 - full / 100) * light) if full != 100 else 1 - light
        for version, table in ((0x02400000, lut(3, 4, 3, np.column_stack([l, tint]) * (65280 / 65535), ends, ends)),
                               (0x04200000, mab(4, 3, [curv()] * 3, None, None, (3, 3, 3, 3), np.column_stack([l, tint]),
                                                True, [curv()] * 4))):
            for intent in range(4):
                name = f"full_l{full}_v{version >> 24}_intent{intent}"
                out[name] = profile(b"CMYK", b"Lab ", [(b"A2B0", table), (b"A2B2", table)], version, intent=intent, name=name)
    same = matf(np.eye(4), (0, 0, 0, 0))
    last = matf([[0.2, 0.3, 0.1, 0.3], [0.2, 0.2, 0.2, 0.3], [0.1, 0.1, 0.4, 0.2]], (0.01, 0.01, 0.01))
    table = lut(3, 4, 3, np.column_stack([light] * 3) * 0.5, ends, ends)
    for count in (50, 51):
        name = f"mpet_{count}"
        out[name] = profile(b"CMYK", b"XYZ ", [(b"A2B1", table), (b"D2B1", mpet(4, 3, [same] * (count - 1) + [last]))],
                            0x04300000, name=name)
    return out
