"""PDF files for tests/pdf.rs (PHASE6_DESIGN, item F18), for make.py (`make`) or by itself:

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make_pdf.py DIR

Everything is written here byte by byte, so that each file is known: text in the
standard fonts and in one that lies in the file (Aileron, which Pillow brings),
scans as JPEG, CCITT and JBIG2, a drawing, pages turned, cut and of many sizes,
500 pages, files with passwords, and some that lie. `check_pages.py` has pdfium draw them, to compare.
"""
import hashlib
import io
import os
import random
import struct
import sys
import zlib

WORDS = ("the scan of a letter is read line by line and what the line above has shown is most of what there is to "
         "say about the next one while a page of plain text has some three thousand letters on it in one or two "
         "fonts and is drawn again for every zoom so it has to be quick").split()


def rc4(key, data):
    s, j = list(range(256)), 0
    for i in range(256):
        j = (j + s[i] + key[i % len(key)]) & 255
        s[i], s[j] = s[j], s[i]
    out, i, j = bytearray(len(data)), 0, 0
    for n, b in enumerate(data):
        i = (i + 1) & 255
        j = (j + s[i]) & 255
        s[i], s[j] = s[j], s[i]
        out[n] = b ^ s[(s[i] + s[j]) & 255]
    return bytes(out)


PAD = bytes.fromhex("28BF4E5E4E758A4164004E56FFFA01082E2E00B6D0683E802F0CA9FE6453697A")


class Pdf:
    """A file written object by object. `password`: that of the reader ("" opens by itself)."""

    def __init__(self, password=None, modern=False):
        self.objects = [None, None]                                     # catalogue, pages
        self.pages, self.modern, self.key, self.extra = [], modern, None, ""
        if password is not None:                                        # (RC4 of 128 bits: V 2, R 3)
            ident, user = b"0123456789abcdef", (password.encode() + PAD)[:32]
            owner = hashlib.md5((b"owner" + PAD)[:32]).digest()
            for _ in range(50):
                owner = hashlib.md5(owner).digest()
            o = user
            for i in range(20):
                o = rc4(bytes(b ^ i for b in owner), o)
            key = hashlib.md5(user + o + struct.pack("<i", -4) + ident).digest()
            for _ in range(50):
                key = hashlib.md5(key).digest()
            u = hashlib.md5(PAD + ident).digest()
            for i in range(20):
                u = rc4(bytes(b ^ i for b in key), u)
            self.key = key
            self.locks = (f"/Encrypt << /Filter /Standard /V 2 /R 3 /Length 128 /P -4 /O <{o.hex()}> /U <{(u + bytes(16)).hex()}> >> "
                          f"/ID [<{ident.hex()}> <{ident.hex()}>]")

    def add(self, said, data=None, pack=False):
        if data is not None:
            if pack:
                data, said = zlib.compress(data), said + " /Filter /FlateDecode"
            if self.key:
                n = len(self.objects) + 1
                data = rc4(hashlib.md5(self.key + struct.pack("<I", n)[:3] + b"\0\0").digest(), data)
            said = f"<< {said} /Length {len(data)} >>\nstream\n".encode() + data + b"\nendstream"
        self.objects.append(said if isinstance(said, bytes) else said.encode())
        return len(self.objects)

    def page(self, w, h, content, resources="", more="", pack=True):
        drawing = self.add("", content.encode() if isinstance(content, str) else content, pack)
        self.pages.append(self.add(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents {drawing} 0 R "
                                   f"/Resources << {resources} >> {more} >>"))

    def end(self):
        self.objects[0] = f"<< /Type /Catalog /Pages 2 0 R {self.extra} >>".encode()
        kids = " ".join(f"{p} 0 R" for p in self.pages)
        self.objects[1] = f"<< /Type /Pages /Count {len(self.pages)} /Kids [{kids}] >>".encode()
        if self.modern:
            return self.packed()
        out, places = bytearray(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n"), []
        for n, o in enumerate(self.objects, 1):
            places.append(len(out))
            out += b"%d 0 obj\n" % n + o + b"\nendobj\n"
        table = len(out)
        out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(places) + 1)
        for p in places:
            out += b"%010d 00000 n \n" % p
        locks = self.locks.encode() if self.key else b""
        return bytes(out + b"trailer\n<< /Size %d /Root 1 0 R %s >>\nstartxref\n%d\n%%%%EOF\n" % (len(places) + 1, locks, table))

    def packed(self):
        """Objects in streams of objects, and the table a stream too (PDF 1.5)."""
        out, places, small = bytearray(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n"), {}, []
        for n, o in enumerate(self.objects, 1):
            if b"stream\n" in o:
                places[n] = (1, len(out), 0)
                out += b"%d 0 obj\n" % n + o + b"\nendobj\n"
            else:
                small.append((n, o))
        number = len(self.objects)
        for at in range(0, len(small), 100):
            part, number = small[at:at + 100], number + 1
            head, body = b"", b""
            for i, (n, o) in enumerate(part):
                head += b"%d %d " % (n, len(body))
                body += o + b"\n"
                places[n] = (2, number, i)
            data = zlib.compress(head + body)
            places[number] = (1, len(out), 0)
            out += b"%d 0 obj\n<< /Type /ObjStm /N %d /First %d /Filter /FlateDecode /Length %d >>\nstream\n" % (
                number, len(part), len(head), len(data)) + data + b"\nendstream\nendobj\n"
        number, table = number + 1, len(out)
        places[number] = (1, table, 0)
        rows = zlib.compress(bytes(8) + b"".join(struct.pack(">BIHx", *places[n]) for n in range(1, number + 1)))
        out += b"%d 0 obj\n<< /Type /XRef /Size %d /W [1 4 3] /Root 1 0 R /Filter /FlateDecode /Length %d >>\nstream\n" % (
            number, number + 1, len(rows)) + rows + b"\nendstream\nendobj\nstartxref\n%d\n%%%%EOF\n" % table
        return bytes(out)


def standard(names=("Helvetica", "Times-Roman", "Courier", "Helvetica-Bold", "Times-Italic", "Symbol", "ZapfDingbats")):
    return "/Font << " + " ".join(f"/F{i} << /Type /Font /Subtype /Type1 /BaseFont /{n} "
                                  + ("/Encoding /WinAnsiEncoding" if n not in ("Symbol", "ZapfDingbats") else "") + " >>"
                                  for i, n in enumerate(names)) + " >>"


def text(seed, fonts=4, size=10, top=760, lines=58, number=None):
    rng = random.Random(seed)
    out = ["BT", f"/F0 18 Tf 60 {top} Td (Page {number or seed} of a plain report) Tj", "0 -10 Td"]
    for i in range(lines):
        line = " ".join(rng.choice(WORDS) for _ in range(15))[:92].capitalize()
        out.append(f"/F{(i // 12) % fonts} {size} Tf 0 -12 Td ({line}) Tj")
    return "\n".join(out + ["ET"])


def font_file():
    from PIL import ImageFont
    return ImageFont.load_default(12).font_bytes


def glyphs(font):
    """The glyph of each character of Latin 1, and each glyph's width (the font's cmap, format 4, and hmtx)."""
    tables = {font[12 + 16 * i:16 + 16 * i]: struct.unpack(">II", font[20 + 16 * i:28 + 16 * i])
              for i in range(struct.unpack(">H", font[4:6])[0])}
    units = struct.unpack(">H", font[tables[b"head"][0] + 18:][:2])[0]
    many = struct.unpack(">H", font[tables[b"hhea"][0] + 34:][:2])[0]
    cmap, found = tables[b"cmap"][0], {}
    for i in range(struct.unpack(">H", font[cmap + 2:cmap + 4])[0]):
        kind, _, at = struct.unpack(">HHI", font[cmap + 4 + 8 * i:cmap + 12 + 8 * i])
        at += cmap
        if kind != 3 or struct.unpack(">H", font[at:at + 2])[0] != 4:
            continue
        n = struct.unpack(">H", font[at + 6:at + 8])[0] // 2
        row = lambda k, sign="H": struct.unpack(f">{n}{sign}", font[at + 14 + 2 * n * k + (2 if k else 0):][:2 * n])
        ends, starts, deltas, offsets = row(0), row(1), row(2), row(3)
        for c in range(32, 256):
            k = next(k for k in range(n) if ends[k] >= c)
            if starts[k] <= c:
                g = c if not offsets[k] else struct.unpack(">H", font[at + 16 + 6 * n + 2 * k + offsets[k] + 2 * (c - starts[k]):][:2])[0]
                found[c] = (g + deltas[k]) & 0xFFFF
    width = lambda g: struct.unpack(">H", font[tables[b"hmtx"][0] + 4 * min(g, many - 1):][:2])[0] * 1000 // units
    return found, width


def embedded(pdf, font):
    """The font as a simple one (F0, F2) and by the numbers of its glyphs (F1, F3)."""
    found, width = glyphs(font)
    file = pdf.add(f"/Length1 {len(font)}", font, pack=True)
    about = pdf.add(f"<< /Type /FontDescriptor /FontName /ABCDEF+Own /Flags 32 /FontBBox [-600 -300 2000 1000] /ItalicAngle 0 "
                    f"/Ascent 905 /Descent -212 /CapHeight 716 /StemV 80 /FontFile2 {file} 0 R >>")
    widths = " ".join(str(width(found.get(c, 0))) for c in range(32, 256))
    simple = pdf.add(f"<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Own /FirstChar 32 /LastChar 255 /Widths [{widths}] "
                     f"/Encoding /WinAnsiEncoding /FontDescriptor {about} 0 R >>")
    each = " ".join(f"{g} [{width(g)}]" for g in sorted(set(found.values())))
    below = pdf.add(f"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+Own /CIDSystemInfo << /Registry (Adobe) /Ordering "
                    f"(Identity) /Supplement 0 >> /CIDToGIDMap /Identity /W [{each}] /FontDescriptor {about} 0 R >>")
    wide = pdf.add(f"<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+Own /Encoding /Identity-H /DescendantFonts [{below} 0 R] >>")
    return f"/Font << /F0 {simple} 0 R /F1 {wide} 0 R /F2 {simple} 0 R /F3 {wide} 0 R >>", found


def by_glyph(content, found):
    """The lines in F1 and F3 as numbers of glyphs."""
    out = []
    for line in content.split("\n"):
        if line.startswith(("/F1", "/F3")):
            head, words = line.split("(", 1)
            words = words.rsplit(")", 1)[0]
            line = head + "<" + "".join("%04X" % found.get(ord(c), 0) for c in words) + "> Tj"
        out.append(line)
    return "\n".join(out)


def jbig2(np, black):
    """One generic region, coded with the arithmetic coder (template 0), as a PDF holds it."""
    QE = [(0x5601, 1, 1, 1), (0x3401, 2, 6, 0), (0x1801, 3, 9, 0), (0x0AC1, 4, 12, 0), (0x0521, 5, 29, 0), (0x0221, 38, 33, 0),
          (0x5601, 7, 6, 1), (0x5401, 8, 14, 0), (0x4801, 9, 14, 0), (0x3801, 10, 14, 0), (0x3001, 11, 17, 0), (0x2401, 12, 18, 0),
          (0x1C01, 13, 20, 0), (0x1601, 29, 21, 0), (0x5601, 15, 14, 1), (0x5401, 16, 14, 0), (0x5101, 17, 15, 0), (0x4801, 18, 16, 0),
          (0x3801, 19, 17, 0), (0x3401, 20, 18, 0), (0x3001, 21, 19, 0), (0x2801, 22, 19, 0), (0x2401, 23, 20, 0), (0x2201, 24, 21, 0),
          (0x1C01, 25, 22, 0), (0x1801, 26, 23, 0), (0x1601, 27, 24, 0), (0x1401, 28, 25, 0), (0x1201, 29, 26, 0), (0x1101, 30, 27, 0),
          (0x0AC1, 31, 28, 0), (0x09C1, 32, 29, 0), (0x08A1, 33, 30, 0), (0x0521, 34, 31, 0), (0x0441, 35, 32, 0), (0x02A1, 36, 33, 0),
          (0x0221, 37, 34, 0), (0x0141, 38, 35, 0), (0x0111, 39, 36, 0), (0x0085, 40, 37, 0), (0x0049, 41, 38, 0), (0x0025, 42, 39, 0),
          (0x0015, 43, 40, 0), (0x0009, 44, 41, 0), (0x0005, 45, 42, 0), (0x0001, 45, 43, 0), (0x5601, 46, 46, 0)]
    h, w = black.shape
    px = np.zeros((h + 2, w + 8), np.uint8)
    px[2:, 4:4 + w] = black
    rows = [r.tolist() for r in px]
    index, mps = [0] * 65536, [0] * 65536
    a, c, ct, out = 0x8000, 0, 12, bytearray([0])

    def byte_out(c):
        if out[-1] == 0xFF:
            out.append(c >> 20)
            return c & 0xFFFFF, 7
        if c >= 0x8000000:
            out[-1] += 1
            if out[-1] == 0xFF:
                c &= 0x7FFFFFF
                out.append(c >> 20)
                return c & 0xFFFFF, 7
        out.append((c >> 19) & 0xFF)
        return c & 0x7FFFF, 8

    for y in range(2, h + 2):
        two, one, now = rows[y - 2], rows[y - 1], rows[y]
        for x in range(4, w + 4):
            # (The pixels around, in the standard's order: 4 of this row, 3 + 4 above, 5 and more two above, with the usual four.)
            cx = (now[x - 4] << 3 | now[x - 3] << 2 | now[x - 2] << 1 | now[x - 1]
                  | (one[x + 3] if x + 3 < w + 8 else 0) << 4 | one[x + 2] << 5 | one[x + 1] << 6 | one[x] << 7 | one[x - 1] << 8 | one[x - 2] << 9
                  | one[x - 3] << 10 | two[x + 2] << 11 | two[x + 1] << 12 | two[x] << 13 | two[x - 1] << 14 | two[x - 2] << 15)
            bit, i = now[x], index[cx]
            qe, nmps, nlps, switch = QE[i]
            a -= qe
            if bit == mps[cx]:
                if a & 0x8000:
                    c += qe
                    continue
                if a < qe:
                    a = qe
                else:
                    c += qe
                index[cx] = nmps
            else:
                if a < qe:
                    c += qe
                else:
                    a = qe
                if switch:
                    mps[cx] ^= 1
                index[cx] = nlps
            while not a & 0x8000:
                a, c, ct = a << 1, c << 1, ct - 1
                if ct == 0:
                    c, ct = byte_out(c)
    t = c + a
    c |= 0xFFFF
    if c >= t:
        c -= 0x8000
    c <<= ct
    c, ct = byte_out(c)
    c <<= ct
    c, ct = byte_out(c)
    if out[-1] != 0xFF:
        out.append(0xFF)
    out.append(0xAC)
    data = bytes(out[1:])
    # The usual four pixels of the template: (3, -1), (-3, -1), (2, -2), (-2, -2).
    region = struct.pack(">IIIIB", w, h, 0, 0, 0) + b"\0" + struct.pack("bbbbbbbb", 3, -1, -3, -1, 2, -2, -2, -2) + data
    page = struct.pack(">IIIIBH", w, h, 0, 0, 0, 0)
    seg = lambda n, kind, body: struct.pack(">IBBBI", n, kind, 0, 1, len(body)) + body
    return seg(0, 48, page) + seg(1, 38, region)


def scan(np, w=1654, h=2339):
    """A letter as a scanner sees it, black (True) on white."""
    import make_fax
    return make_fax.text(np, w, h, 34)


def strip4(np, black):
    from PIL import Image
    h, w = black.shape
    f = io.BytesIO()
    # (Pillow's white is 1 and goes into the fax as black.)
    Image.fromarray(black).convert("1").save(f, "TIFF", compression="group4", tiffinfo={278: h})
    f.seek(0)
    im = Image.open(f)
    (at,), (n,) = im.tag_v2[273], im.tag_v2[279]
    return f.getvalue()[at:at + n]


DRAWING = """
q 0.9 0.95 1 rg 0 0 400 300 re f Q
q 40 40 120 90 re W n /S0 sh Q
q 1 0 0 1 280 200 cm 0 70 m 38.66 70 70 38.66 70 0 c 70 -38.66 38.66 -70 0 -70 c -38.66 -70 -70 -38.66 -70 0 c -70 38.66 -38.66 70 0 70 c W n
/S1 sh Q
q /G0 gs 0.8 0.1 0.1 rg 60 150 110 110 re f 0.1 0.6 0.2 rg 110 180 110 90 re f Q
q /G1 gs 0.2 0.3 0.9 rg 200 60 90 90 re f Q
q /G2 gs 0 0 0 rg 300 20 80 80 re f Q
q 3 w [12 6] 0 d 1 J 1 j 0 0.3 0.5 RG 20 20 m 380 20 l 380 280 l 20 280 l s Q
q /Pattern cs /P0 scn 20 100 m 60 145 l 95 95 l h f Q
q 0.5 w 0 G 200 285 m 260 220 350 300 390 230 c S Q
q 0 0.8 0.9 0.1 k 330 110 40 60 re f 1 0 0 0 k 350 130 40 60 re f Q
q 7 Tr 40 0 0 40 210 160 Tm BT /F0 60 Tf 210 160 Td (Clip) Tj ET /S0 sh Q
"""


def drawing(pdf):
    ramp = "<< /FunctionType 2 /Domain [0 1] /C0 [{}] /C1 [{}] /N 1 >>"
    mask = pdf.add("/Type /XObject /Subtype /Form /BBox [300 20 380 100] /Group << /S /Transparency /CS /DeviceGray >> "
                   "/Resources << /Shading << /S << /ShadingType 2 /ColorSpace /DeviceGray /Coords [300 0 380 0] /Extend [true true] /Function "
                   + ramp.format(0, 1) + " >> >> >>", b"/S sh")
    tile = pdf.add("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 8 8] /XStep 8 /YStep 8 /Resources << >>",
                   b"0.9 0.5 0 rg 0 0 4 4 re f 0 0.4 0.4 rg 4 4 4 4 re f")
    return (standard(("Helvetica-Bold",)) + f"""
/ExtGState << /G0 << /ca 0.5 >> /G1 << /BM /Multiply /ca 0.8 >> /G2 << /SMask << /S /Luminosity /G {mask} 0 R >> >> >>
/Pattern << /P0 {tile} 0 R >>
/Shading << /S0 << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [40 40 160 130] /Extend [true true] /Function {ramp.format("1 0.8 0", "0.1 0 0.6")} >>
/S1 << /ShadingType 3 /ColorSpace /DeviceRGB /Coords [-20 20 5 0 0 70] /Extend [true true] /Function {ramp.format("1 1 1", "0.7 0 0.2")} >> >>""")


def image(pdf, said, data, pack=False):
    return pdf.add(f"/Type /XObject /Subtype /Image {said}", data, pack)


def files(np, Image, picture):
    """(name, bytes) of each. `picture`: an RGB photo as an array."""
    out = {}

    def one(name, w, h, content, resources="", more="", **how):
        pdf = Pdf(**how)
        pdf.page(w, h, content, resources(pdf) if callable(resources) else resources, more)
        out[name] = pdf.end()

    one("text_standard.pdf", 612, 792, text(1), standard())
    pdf = Pdf(modern=True)
    said, found = embedded(pdf, font_file())
    for i in range(3):
        pdf.page(595, 842, by_glyph(text(i + 2, top=790), found), said)
    out["text_embedded.pdf"] = pdf.end()

    ph, pw = picture.shape[:2]
    f = io.BytesIO()
    Image.fromarray(picture).save(f, "JPEG", quality=88)
    jpeg = f.getvalue()
    photo = f"/Width {pw} /Height {ph} /BitsPerComponent 8 /ColorSpace /DeviceRGB"
    whole = lambda w, h: f"q {w} 0 0 {h} 0 0 cm /I Do Q"
    of = lambda n: f"/XObject << /I {n} 0 R >>"
    size = (pw * 72 / 200, ph * 72 / 200)
    one("scan_jpeg.pdf", *size, whole(*size), lambda p: of(image(p, photo + " /Filter /DCTDecode", jpeg)))
    out["scan_jpeg.jpg"] = jpeg

    black = scan(np)
    h, w = black.shape
    a4 = (w * 72 / 200, h * 72 / 200)
    bits = f"/Width {w} /Height {h} /BitsPerComponent 1 /ColorSpace /DeviceGray"
    one("scan_ccitt.pdf", *a4, whole(*a4), lambda p: of(image(
        p, bits + f" /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {w} /Rows {h} /BlackIs1 false >>", strip4(np, black))))
    one("scan_jbig2.pdf", *a4, whole(*a4), lambda p: of(image(p, bits + " /Filter /JBIG2Decode", jbig2(np, black))))
    out["scan.bits"] = struct.pack("<II", w, h) + np.packbits(black, axis=1).tobytes()

    one("drawing.pdf", 400, 300, DRAWING, drawing)
    one("rotated.pdf", 612, 792, text(5), standard(), "/Rotate 90")
    one("cropped.pdf", 612, 792, text(6), standard(), "/CropBox [40 380 420 790]")
    pdf = Pdf()
    for i, (w, h) in enumerate([(612, 792), (200, 200), (1191, 842), (300, 900), (90, 40)]):
        pdf.page(w, h, f"q 0.{i + 2} 0.6 0.9 rg 5 5 {w - 10} {h - 10} re f Q BT /F0 {min(w, h) // 4} Tf 10 {h // 2} Td ({i + 1}) Tj ET", standard())
    out["sizes.pdf"] = pdf.end()
    pdf = Pdf(modern=True)
    for i in range(500):
        pdf.page(612, 792, text(i, lines=40, number=i + 1), standard())
    out["pages500.pdf"] = pdf.end()
    one("locked_empty.pdf", 612, 792, text(7), standard(), password="")
    one("locked.pdf", 612, 792, text(8), standard(), password="secret")

    # Pages that are one picture, each its own way: "<name>.rgb" is what must come out.
    small = picture[:97, :131]
    h, w = small.shape[:2]
    pages = {
        "one_flate.pdf": (f"/Width {w} /Height {h} /BitsPerComponent 8 /ColorSpace /DeviceRGB", small.tobytes(), small),
        "one_grey.pdf": (f"/Width {w} /Height {h} /BitsPerComponent 8 /ColorSpace /DeviceGray", small[..., 1].tobytes(), small[..., [1, 1, 1]]),
        "one_grey_inverted.pdf": (f"/Width {w} /Height {h} /BitsPerComponent 8 /ColorSpace /DeviceGray /Decode [1 0]", small[..., 1].tobytes(),
                                  255 - small[..., [1, 1, 1]]),
    }
    four = small[..., 0] >> 4
    pack4 = np.pad(four, ((0, 0), (0, w % 2)))
    table = np.asarray([[i * 16, 255 - i * 9, i * i] for i in range(16)], np.uint8)
    pages["one_table.pdf"] = (f"/Width {w} /Height {h} /BitsPerComponent 4 /ColorSpace [/Indexed /DeviceRGB 15 <{table.tobytes().hex()}>]",
                              (pack4[:, ::2] << 4 | pack4[:, 1::2]).tobytes(), table[four])
    for name, (said, data, want) in pages.items():
        one(name, w, h, whole(w, h), lambda p: of(image(p, said, data, pack=True)))
        out[name + ".rgb"] = struct.pack("<II", want.shape[1], want.shape[0]) + want.astype(np.uint8).tobytes()
    for turn, cm in ((90, f"{w} 0 0 {h} 0 0"), (180, f"{w} 0 0 {h} 0 0"), (270, f"{w} 0 0 {h} 0 0"), (0, f"0 {w} {-h} 0 {h} 0")):
        name = f"one_turned{turn}.pdf"
        page = (w, h) if turn else (h, w)
        one(name, *page, f"q {cm} cm /I Do Q", lambda p: of(image(p, pages["one_flate.pdf"][0], small.tobytes(), pack=True)), f"/Rotate {turn}")
        want = np.rot90(small, -(turn // 90)) if turn else np.rot90(small, 1)
        out[name + ".rgb"] = struct.pack("<II", want.shape[1], want.shape[0]) + want.tobytes()

    # What isn't one photo over the page: a border, a second thing, a picture in the middle.
    for name, page, content in (("not_one_border.pdf", (w + 20, h + 20), f"q {w} 0 0 {h} 10 10 cm /I Do Q"),
                                ("not_one_text.pdf", (w, h), whole(w, h) + " BT /F0 20 Tf 10 10 Td (Hello) Tj ET"),
                                ("not_one_skewed.pdf", (w, h), f"q {w} 9 0 {h} 0 0 cm /I Do Q")):
        one(name, *page, content, lambda p: of(image(p, pages["one_flate.pdf"][0], small.tobytes(), pack=True)) + standard())

    notes = Pdf()
    look = notes.add("/Type /XObject /Subtype /Form /BBox [0 0 100 30]", b"1 1 0 rg 0 0 100 30 re f 0 0 1 RG 2 w 1 1 98 28 re S")
    field = notes.add("/Type /XObject /Subtype /Form /BBox [0 0 100 30] /Resources << " + standard(("Helvetica",)) + " >>",
                      b"BT /F0 14 Tf 5 8 Td (Filled in) Tj ET")
    notes.page(300, 200, "0.9 g 0 0 300 200 re f", "", f"""/Annots [
<< /Type /Annot /Subtype /Square /Rect [20 120 120 150] /AP << /N {look} 0 R >> >>
<< /Type /Annot /Subtype /Widget /FT /Tx /Rect [150 120 250 150] /AP << /N {field} 0 R >> >>
<< /Type /Annot /Subtype /Link /Rect [20 20 120 60] /A << /S /URI /URI (http://example.invalid/) >> >>
<< /Type /Annot /Subtype /Square /F 2 /Rect [150 20 250 60] /AP << /N {look} 0 R >> >> ]""")
    notes.extra = "/OpenAction << /S /JavaScript /JS (app.alert\\(1\\)) >>"
    out["notes.pdf"] = notes.end()

    pdf = Pdf()
    asian = lambda name, order, cmap: (f"<< /Type /Font /Subtype /Type0 /BaseFont /{name} /Encoding /{cmap} /DescendantFonts [<< /Type /Font "
                                       f"/Subtype /CIDFontType0 /BaseFont /{name} /CIDSystemInfo << /Registry (Adobe) /Ordering ({order}) /Supplement 2 >> >>] >>")
    content = "BT /F0 40 Tf 20 130 Td <65E5672C8A9E306E6587> Tj /F1 40 Tf 0 -50 Td <4E2D658778018BD5> Tj /F2 40 Tf 0 -50 Td <D55CAE00> Tj ET"
    pdf.page(300, 200, content, "/Font << /F0 " + asian("HeiseiMin-W3", "Japan1", "UniJIS-UCS2-H") + " /F1 " + asian("STSong-Light", "GB1", "UniGB-UCS2-H")
             + " /F2 " + asian("HYSMyeongJo-Medium", "Korea1", "UniKS-UCS2-H") + " >>")
    out["asian.pdf"] = pdf.end()

    # The table of objects is broken in these two; the pages are there.
    good = out["text_standard.pdf"]
    out["broken_table.pdf"] = good[:good.rindex(b"startxref")] + b"startxref\n77\n%%EOF\n"
    out["no_table.pdf"] = good[:good.rindex(b"xref\n0 ")]
    return out


def make(folder, np, Image):
    y, x = np.mgrid[:1200, :1600].astype(np.float32)
    rng = np.random.default_rng(18)
    picture = np.stack([128 + 100 * np.sin(x / 90 + y / 200), 128 + 90 * np.cos(y / 70), 110 + 80 * np.sin((x - y) / 130)], -1)
    picture = np.clip(picture + rng.normal(0, 4, picture.shape), 0, 255).astype(np.uint8)
    there = os.path.join(folder, "pdf")
    os.makedirs(there, exist_ok=True)
    for name, data in files(np, Image, picture).items():
        with open(os.path.join(there, name), "wb") as f:
            f.write(data)


if __name__ == "__main__":
    import numpy
    from PIL import Image as Pillow
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    make(sys.argv[1], numpy, Pillow)
