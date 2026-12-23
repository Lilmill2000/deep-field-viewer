"""Small edits of HEIF files (ISO/IEC 23008-12), for the photo.heic samples of
bench\\make_heic_samples.py (docs/PHASE5_DESIGN.md 4.2, P5-2). (dfv_engine's tests/heic.rs makes the
same `colr prof` edit in Rust, in memory.)

A property box (colr, irot, imir, clap) is added to the item property container (`ipco`) and
associated with items in `ipma`; the boxes that hold it grow (`ipco`, `ipma`, `iprp`, `meta`), and
every `iloc` extent stored in the file after `meta` moves by as many bytes. Nothing else changes, so
the coded pictures (`mdat`) stay byte for byte what Windows' encoder or the camera wrote.

[`grid_file`] puts whole AVIF pictures together as the tiles of one (P5-3): neither Pillow nor
imagecodecs writes grids.

Only the layouts the files here use are followed: a top-level `meta`, one `iprp` holding one `ipco`
and one `ipma`, `iloc` versions 0 to 2. Anything else raises ValueError.
"""
import struct

CONTAINERS = {b"iprp", b"ipco", b"dinf", b"iref"}


def box(kind, body):
    """A plain box."""
    return struct.pack(">I4s", 8 + len(body), kind) + body


def full_box(kind, version, flags, body):
    """A FullBox: version and 24-bit flags before the body."""
    return box(kind, bytes([version]) + flags.to_bytes(3, "big") + body)


def colr_icc(icc, kind=b"prof"):
    """`colr` with an ICC profile, `prof` (unrestricted) or `rICC` (restricted)."""
    assert kind in (b"prof", b"rICC")
    return box(b"colr", kind + bytes(icc))


def colr_nclx(primaries, transfer, matrix, full_range):
    """`colr` of type `nclx`: the coding-independent code points (ISO/IEC 23091-2)."""
    return box(b"colr", b"nclx" + struct.pack(">HHHB", primaries, transfer, matrix, 0x80 if full_range else 0))


def irot(angle):
    """Turned anticlockwise by angle * 90 degrees."""
    return box(b"irot", bytes([angle & 3]))


def imir(axis):
    """Mirrored: axis 0 swaps top and bottom, 1 left and right (as Windows' codec has it, 2026-12-21)."""
    return box(b"imir", bytes([axis & 1]))


def clap(width, height, horiz_off=(0, 1), vert_off=(0, 1)):
    """Clean aperture: width and height as (numerator, denominator), offsets of its centre from the
    picture's centre likewise (signed numerators)."""
    return box(b"clap", struct.pack(">IIIIiIiI", width[0], width[1], height[0], height[1],
                                    horiz_off[0], horiz_off[1], vert_off[0], vert_off[1]))


def lsel(layer):
    """Which layer of a picture in layers to show (0xFFFF: none in particular)."""
    return box(b"lsel", struct.pack(">H", layer))


def item_data(data, item):
    """The bytes of `item`'s one extent, stored in the file itself."""
    _, _, inside = _meta(data)
    _, start, head, size = _child(inside, b"iloc")
    at = start + head
    version, sizes, more = data[at], data[at + 4], data[at + 5]
    if version > 1:
        raise ValueError("an iloc of version 2")
    offset_size, length_size, base_size = sizes >> 4, sizes & 15, more >> 4
    index_size = more & 15 if version else 0
    count = struct.unpack_from(">H", data, at + 6)[0]
    at += 8

    def number(n):
        nonlocal at
        at += n
        return int.from_bytes(data[at - n:at], "big")

    for _ in range(count):
        found = number(2)
        method = number(2) if version else 0
        number(2)
        base, extents = number(base_size), number(2)
        spots = []
        for _ in range(extents):
            number(index_size)
            offset = number(offset_size)
            spots.append((base + offset, number(length_size)))
        if found == item:
            if method or len(spots) != 1:
                raise ValueError("not one extent in the file")
            return data[spots[0][0]:spots[0][0] + spots[0][1]]
    raise ValueError(f"no item {item}")


def with_data(data, new):
    """`data` with `new` for its primary item's data, in an `mdat` of its own at the end: the item's
    one extent, 32-bit numbers in `iloc`, names it there."""
    old = item_data(data, primary(data))
    extent = struct.pack(">II", data.index(old), len(old))
    if data.count(extent, 0, _meta(data)[1]) != 1:
        raise ValueError("no single extent of 32-bit numbers")
    return data.replace(extent, struct.pack(">II", len(data) + 8, len(new)), 1) + box(b"mdat", new)


ALPHA = b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0"


def grid_file(tiles, columns, width, height, alpha=(), alpha_by_tile=False, props=()):
    """One AVIF whose main picture is a `grid` of the AVIF files `tiles` (each one picture, all of a
    size, row by row), `width` x `height` pixels of it shown. `alpha`: as many grey AVIF files, the
    transparency, as a grid of its own or (`alpha_by_tile`) each with its tile. `props`: more
    property boxes of the main picture (turns, a crop)."""
    rows = len(tiles) // columns
    grid = bytes([0, 0, rows - 1, columns - 1]) + struct.pack(">HH", width, height)
    items, boxes, assoc, refs, blobs = [], [], [], [], []

    def prop(b):
        if b not in boxes:
            boxes.append(b)
        return boxes.index(b) + 1

    def ispe(w, h):
        return full_box(b"ispe", 0, 0, struct.pack(">II", w, h))

    def add(kind, data, listed, hidden=True):
        items.append((kind, hidden))
        blobs.append(data)
        assoc.append((len(items), [(b[4:8] in (b"av1C", b"irot", b"imir", b"clap"), prop(b)) for b in listed]))
        return len(items)

    def coded(file, extra=()):
        item = primary(file)
        kept = [box(k, body) for k, _, body in properties(file, item) if k in (b"ispe", b"pixi", b"av1C", b"colr")]
        return add(b"av01", item_data(file, item), kept + list(extra))

    colour = [box(k, body) for k, _, body in properties(tiles[0], primary(tiles[0])) if k in (b"colr", b"pixi")]
    main = add(b"grid", grid, [ispe(width, height)] + colour + list(props), hidden=False)
    ids = [coded(t) for t in tiles]
    refs.append((b"dimg", main, ids))
    aux = full_box(b"auxC", 0, 0, ALPHA)
    if alpha and alpha_by_tile:
        refs += [(b"auxl", coded(a, [aux]), [i]) for a, i in zip(alpha, ids)]
    elif alpha:
        whole = add(b"grid", grid, [ispe(width, height), aux])
        refs += [(b"auxl", whole, [main]), (b"dimg", whole, [coded(a) for a in alpha])]

    infe = b"".join(full_box(b"infe", 2, int(hidden), struct.pack(">HH4s", i + 1, 0, kind) + b"\0")
                    for i, (kind, hidden) in enumerate(items))
    iref = b"".join(box(k, struct.pack(f">HH{len(to)}H", a, len(to), *to)) for k, a, to in refs)
    iprp = box(b"iprp", box(b"ipco", b"".join(boxes)) + _ipma_bytes(0, 0, assoc))

    def meta(start):
        at, places = start, b""
        for i, b in enumerate(blobs):
            places += struct.pack(">HHHII", i + 1, 0, 1, at, len(b))
            at += len(b)
        return full_box(b"meta", 0, 0, full_box(b"hdlr", 0, 0, bytes(4) + b"pict" + bytes(13))
                        + full_box(b"pitm", 0, 0, struct.pack(">H", main))
                        + full_box(b"iloc", 0, 0, struct.pack(">BBH", 0x44, 0, len(blobs)) + places)
                        + full_box(b"iinf", 0, 0, struct.pack(">H", len(items)) + infe)
                        + full_box(b"iref", 0, 0, iref) + iprp)

    head = box(b"ftyp", b"avif" + bytes(4) + b"avifmif1miaf")
    start = len(head) + len(meta(0)) + 8
    return head + meta(start) + box(b"mdat", b"".join(blobs))


def children(data, start, end):
    """(kind, start, header length, size) of each box in data[start:end]."""
    out, at = [], start
    while at < end:
        if end - at < 8:
            raise ValueError(f"a box header cut short at {at}")
        size, kind = struct.unpack_from(">I4s", data, at)
        head = 8
        if size == 1:
            size, head = struct.unpack_from(">Q", data, at + 8)[0], 16
        elif size == 0:
            size = end - at
        if size < head or at + size > end:
            raise ValueError(f"box {kind!r} at {at} runs past its parent")
        out.append((kind, at, head, size))
        at += size
    return out


def _meta(data):
    top = children(data, 0, len(data))
    found = [b for b in top if b[0] == b"meta"]
    if len(found) != 1:
        raise ValueError("no single top-level meta box")
    kind, start, head, size = found[0]
    return start, start + size, children(data, start + head + 4, start + size)


def _child(boxes, kind):
    found = [b for b in boxes if b[0] == kind]
    if len(found) != 1:
        raise ValueError(f"no single {kind!r} box")
    return found[0]


def primary(data):
    """The primary item's ID (`pitm`)."""
    _, _, inside = _meta(data)
    _, start, head, size = _child(inside, b"pitm")
    version = data[start + head]
    return struct.unpack_from(">H" if version == 0 else ">I", data, start + head + 4)[0]


def references(data, kind, item):
    """The items `item` references with an `iref` of `kind` (`dimg`: a grid's tiles, in order)."""
    _, _, inside = _meta(data)
    _, start, head, size = _child(inside, b"iref")
    version = data[start + head]
    wide = ">I" if version else ">H"
    step = 4 if version else 2
    for k, s, h, n in children(data, start + head + 4, start + size):
        at = s + h
        source = struct.unpack_from(wide, data, at)[0]
        count = struct.unpack_from(">H", data, at + step)[0]
        if k == kind and source == item:
            return [struct.unpack_from(wide, data, at + step + 2 + step * i)[0] for i in range(count)]
    return []


def _ipma(data, start, head, size):
    """(version, flags, [(item, [(essential, index)])]) of an ipma box."""
    version, flags = data[start + head], int.from_bytes(data[start + head + 1:start + head + 4], "big")
    at = start + head + 4
    count = struct.unpack_from(">I", data, at)[0]
    at += 4
    entries = []
    for _ in range(count):
        if version < 1:
            item = struct.unpack_from(">H", data, at)[0]
            at += 2
        else:
            item = struct.unpack_from(">I", data, at)[0]
            at += 4
        n = data[at]
        at += 1
        assoc = []
        for _ in range(n):
            if flags & 1:
                v = struct.unpack_from(">H", data, at)[0]
                at += 2
                assoc.append((bool(v >> 15), v & 0x7FFF))
            else:
                v = data[at]
                at += 1
                assoc.append((bool(v >> 7), v & 0x7F))
        entries.append((item, assoc))
    return version, flags, entries


def _ipma_bytes(version, flags, entries):
    body = struct.pack(">I", len(entries))
    for item, assoc in entries:
        body += struct.pack(">H" if version < 1 else ">I", item) + bytes([len(assoc)])
        for essential, index in assoc:
            if flags & 1:
                body += struct.pack(">H", (0x8000 if essential else 0) | index)
            else:
                if index > 0x7F:
                    raise ValueError("a property index over 127 in an 8-bit ipma")
                body += bytes([(0x80 if essential else 0) | index])
    return full_box(b"ipma", version, flags, body)


def associations(data, item):
    """The properties associated with `item`, in order: [(kind, essential)]."""
    return [(kind, essential) for kind, essential, _ in properties(data, item)]


def properties(data, item):
    """The properties associated with `item`, in order: [(kind, essential, the box's body)]."""
    _, _, inside = _meta(data)
    _, ps, ph, pn = _child(inside, b"iprp")
    props = children(data, ps + ph, ps + pn)
    _, cs, ch, cn = _child(props, b"ipco")
    listed = children(data, cs + ch, cs + cn)
    _, _, entries = _ipma(data, *_child(props, b"ipma")[1:])
    for it, assoc in entries:
        if it == item:
            boxes = [(listed[index - 1] if index else (None, 0, 0, 0), essential) for essential, index in assoc]
            return [(kind, essential, data[s + h:s + n]) for (kind, s, h, n), essential in boxes]
    return []


def _move_iloc(data, start, head, size, after, delta):
    """The iloc box with every extent that lies at or after `after` moved by `delta`."""
    body = bytearray(data[start:start + size])
    at = head
    version = body[at]
    at += 4
    offset_size, length_size = body[at] >> 4, body[at] & 15
    base_size, index_size = body[at + 1] >> 4, (body[at + 1] & 15 if version in (1, 2) else 0)
    at += 2
    if version < 2:
        count = struct.unpack_from(">H", body, at)[0]
        at += 2
    else:
        count = struct.unpack_from(">I", body, at)[0]
        at += 4

    def get(n, where):
        return int.from_bytes(body[where:where + n], "big") if n else 0

    def put(n, where, value):
        if n:
            body[where:where + n] = value.to_bytes(n, "big")

    for _ in range(count):
        at += 2 if version < 2 else 4                      # item_ID
        method = 0
        if version in (1, 2):
            method = struct.unpack_from(">H", body, at)[0] & 15
            at += 2
        at += 2                                            # data_reference_index
        base_at, base = at, get(base_size, at)
        at += base_size
        extents = struct.unpack_from(">H", body, at)[0]
        at += 2
        spots = []
        for _ in range(extents):
            at += index_size
            spots.append((at, get(offset_size, at)))
            at += offset_size + length_size
        if method != 0:
            continue                                       # in idat, or in another item: not moved
        if base_size and base >= after:
            put(base_size, base_at, base + delta)
            continue
        for where, offset in spots:
            if base + offset >= after:
                if not offset_size:
                    raise ValueError("an extent with no offset field after meta")
                put(offset_size, where, offset + delta)
    return bytes(body)


def add_properties(data, props, items=None, essential=True):
    """`data` with the property boxes `props` added and associated, in that order, with each of
    `items` (default: the primary item), after the associations it has."""
    items = [primary(data)] if items is None else list(items)
    meta_start, meta_end, inside = _meta(data)
    _, ps, ph, pn = _child(inside, b"iprp")
    in_iprp = children(data, ps + ph, ps + pn)
    _, cs, ch, cn = _child(in_iprp, b"ipco")
    first = len(children(data, cs + ch, cs + cn)) + 1
    new_ipco = box(b"ipco", data[cs + ch:cs + cn] + b"".join(props))
    version, flags, entries = _ipma(data, *_child(in_iprp, b"ipma")[1:])
    added = [(essential, first + i) for i in range(len(props))]
    entries = [(it, assoc + added if it in items else assoc) for it, assoc in entries]
    have = {it for it, _ in entries}
    entries = sorted(entries + [(it, list(added)) for it in items if it not in have])
    new_ipma = _ipma_bytes(version, flags, entries)
    body = b""
    for kind, s, h, n in in_iprp:
        body += new_ipco if kind == b"ipco" else new_ipma if kind == b"ipma" else data[s:s + n]
    new_iprp = box(b"iprp", body)
    delta = len(new_iprp) - pn
    meta_body = data[meta_start + 8:meta_start + 12]       # version and flags
    for kind, s, h, n in inside:
        if kind == b"iprp":
            meta_body += new_iprp
        elif kind == b"iloc":
            meta_body += _move_iloc(data, s, h, n, meta_end, delta)
        else:
            meta_body += data[s:s + n]
    new_meta = box(b"meta", meta_body)
    if data[meta_start:meta_start + 4] == b"\0\0\0\1":
        raise ValueError("a 64-bit meta box")
    return data[:meta_start] + new_meta + data[meta_end:]


def without_signal_type(data):
    """`data` with the video signal type taken out of its one SPS, so that the stream says no range, curve,
    primaries or matrix. Only as Windows' encoder writes it: video format 5, full range, primaries 1,
    the sRGB curve, no matrix (2). The SPS keeps its length (zero bytes after its end), so no box changes."""
    at = data.index(b"\x42\x01\x01")
    size = struct.unpack_from(">H", data, at - 2)[0]
    old = data[at:at + size]
    if data.count(b"\x42\x01\x01", 0, _meta(data)[1]) != 1:
        raise ValueError("no single SPS")
    raw = old.replace(b"\0\0\3", b"\0\0")               # emulation prevention
    bits = "".join(f"{b:08b}" for b in raw)
    said = "1" + "101" + "1" + "1" + f"{1:08b}{13:08b}{2:08b}"
    if bits.count(said) != 1:
        raise ValueError("no video signal type as Windows' encoder writes it")
    bits = bits.replace(said, "0")
    bits += "0" * (-len(bits) % 8)
    new, zeros = bytearray(), 0
    for b in (int(bits[i:i + 8], 2) for i in range(0, len(bits), 8)):
        if zeros >= 2 and b <= 3:
            new.append(3)
            zeros = 0
        new.append(b)
        zeros = zeros + 1 if b == 0 else 0
    if len(new) > size:
        raise ValueError("the new SPS is longer")
    return data[:at] + bytes(new) + bytes(size - len(new)) + data[at + size:]
