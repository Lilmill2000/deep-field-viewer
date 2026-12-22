"""Files with EXIF, XMP and IPTC in them, written by other programs' libraries:
Pillow, OpenCV, tifffile, libvips and brotli (P6-M1).

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make_meta.py

They go to native/target/meta-made, with list.txt saying what each holds;
tests/meta.rs (`other_writers`) reads them. What a library can't write here is
left out, and said. The three blocks say the same in every file: maker, date,
"An Artist", "A bridge", and a place in Newtown.
"""
import io
import os
import shutil
import struct
import zlib

import cv2
import imagecodecs
import numpy as np
import pyvips
import tifffile
from PIL import Image, PngImagePlugin

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "target", "meta-made")

XMP = """<?xpacket begin="\ufeff" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/"
 xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/" tiff:Orientation="6" tiff:Artist="An Artist"
 exif:GPSLatitude="51,8.968N" exif:GPSLongitude="10,2.939W" photoshop:City="Newtown"/>
</rdf:RDF></x:xmpmeta>
<?xpacket end="w"?>""".encode()


def records():
    def one(number, value):
        return struct.pack(">BBBH", 0x1C, 2, number, len(value)) + value
    return one(0, b"\0\4") + one(5, b"A bridge") + one(90, b"Newtown") + one(101, b"USA") + one(120, b"In the evening")


def resources():
    r = records()
    return b"8BIM\x04\x04\0\0" + struct.pack(">I", len(r)) + r + b"\0" * (len(r) % 2)


def exif():
    e = Image.Exif()
    e[0x010F], e[0x0110], e[0x0112] = "Maker", "Model", 6
    e.get_ifd(0x8769).update({0x9003: "2026:06:01 20:15:30", 0x829A: 0.004, 0xA002: 60, 0xA003: 40})
    e.get_ifd(0x8825).update({1: "N", 2: (51.0, 8.0, 58.1234), 3: "W", 4: (10.0, 2.0, 56.3412)})
    return e


def main():
    shutil.rmtree(OUT, ignore_errors=True)
    os.makedirs(OUT)
    rng = np.random.default_rng(1)
    pixels = rng.integers(0, 255, (40, 60, 3), np.uint8)
    pic = Image.fromarray(pixels)
    said = []

    def put(name, holds, make):
        try:
            data = make()
        except Exception as e:  # noqa: BLE001 - a library without this format
            print(f"{name}: not made ({type(e).__name__}: {str(e).strip()[:100]})")
            return
        with open(os.path.join(OUT, name), "wb") as f:
            f.write(data)
        said.append(f"{name}\t{holds}")

    def pillow(form, **kw):
        out = io.BytesIO()
        pic.save(out, form, **kw)
        return out.getvalue()

    block = exif().tobytes()
    bare = block[6:] if block.startswith(b"Exif\0\0") else block
    put("pillow.jpg", "exif xmp", lambda: pillow("JPEG", exif=block, xmp=XMP))
    put("pillow.webp", "exif xmp", lambda: pillow("WEBP", exif=block, xmp=XMP))
    put("pillow_lossless.webp", "exif xmp", lambda: pillow("WEBP", exif=block, xmp=XMP, lossless=True))
    put("pillow.avif", "exif xmp", lambda: pillow("AVIF", exif=block, xmp=XMP))
    texts = PngImagePlugin.PngInfo()
    texts.add_itxt("XML:com.adobe.xmp", XMP.decode(), zip=True)
    texts.add_text("Raw profile type iptc", f"\niptc\n{len(resources()):8d}\n{resources().hex()}\n", zip=True)
    put("pillow.png", "exif xmp iptc", lambda: pillow("PNG", exif=block, pnginfo=texts))
    put("pillow.tif", "exif", lambda: pillow("TIFF", exif=block))  # (compressed ones it writes without the EXIF directory)

    def tiff(**kw):
        out = io.BytesIO()
        tags = [(0x010F, 2, None, "Maker", True), (0x02BC, 1, len(XMP), XMP, True), (0x83BB, 7, len(records()), records(), True)]
        tifffile.imwrite(out, pixels, photometric="rgb", extratags=tags[1:], metadata=None, software=False, **kw)
        return out.getvalue()
    put("tifffile.tif", "xmp iptc", lambda: tiff(byteorder="<"))
    put("tifffile_mm.tif", "xmp iptc", lambda: tiff(byteorder=">"))
    put("tifffile_big.tif", "xmp iptc", lambda: tiff(bigtiff=True))
    put("tifffile_shaped.tif", "", lambda: imagecodecs_shaped(pixels))

    def vips(end, **kw):
        im = pyvips.Image.new_from_array(pixels).copy(interpretation="srgb")
        for name, value in [("exif-data", b"Exif\0\0" + bare), ("xmp-data", XMP), ("iptc-data", b"Photoshop 3.0\0" + resources())]:
            im.set_type(pyvips.GValue.blob_type, name, value)
        return im.write_to_buffer(end, **kw)
    put("vips.jpg", "exif xmp iptc", lambda: vips(".jpg"))
    put("vips.png", "exif xmp", lambda: vips(".png"))
    put("vips.webp", "exif xmp", lambda: vips(".webp"))
    put("vips.tif", "xmp iptc", lambda: vips(".tif"))
    put("vips_big.tif", "xmp iptc", lambda: vips(".tif", bigtiff=True))
    put("vips.avif", "exif xmp", lambda: vips(".avif", effort=1))
    put("vips.heic", "exif xmp", lambda: vips(".heic", effort=1))

    def opencv(end):
        kinds, blocks = [cv2.IMAGE_METADATA_EXIF, cv2.IMAGE_METADATA_XMP], [np.frombuffer(b, np.uint8) for b in (bare, XMP)]
        ok, data = cv2.imencodeWithMetadata(end, pixels, kinds, blocks)
        assert ok
        return data.tobytes()
    for end in (".jpg", ".png", ".webp", ".avif"):
        put("opencv" + end, "exif xmp", lambda end=end: opencv(end))

    def box(name, body):
        return struct.pack(">I", len(body) + 8) + name + body
    still = imagecodecs.jpegxl_encode(pixels, usecontainer=True)
    # (libjxl's own container, then the boxes, packed by brotli itself.)
    put("libjxl_brotli.jxl", "exif xmp", lambda: still + box(b"brob", b"Exif" + imagecodecs.brotli_encode(b"\0\0\0\0" + bare))
        + box(b"brob", b"xml " + imagecodecs.brotli_encode(XMP)))
    put("libjxl.jxl", "exif xmp", lambda: still + box(b"Exif", b"\0\0\0\0" + bare) + box(b"xml ", XMP))
    jp2 = imagecodecs.jpeg2k_encode(pixels, codecformat="jp2", level=0)
    put("openjpeg.jp2", "exif xmp iptc", lambda: jp2 + box(b"uuid", b"JpgTiffExif->JP2" + bare)
        + box(b"uuid", bytes.fromhex("BE7ACFCB97A942E89C71999491E3AFAC") + XMP) + box(b"uuid", bytes.fromhex("33C7A4D2B81D4723A0BAF1A3E097AD38") + records()))
    put("pillow.gif", "xmp", lambda: gif(pillow("GIF")))

    def magick(name, body):
        lines = "\n".join(body.hex()[i:i + 72] for i in range(0, 2 * len(body), 72))
        text = f"\n{name}\n{len(body):8d}\n{lines}\n".encode()
        data = b"zTXt" + f"Raw profile type {name}".encode() + b"\0\0" + zlib.compress(text, 9)
        return struct.pack(">I", len(data) - 4) + data + struct.pack(">I", zlib.crc32(data))
    plain = pillow("PNG")
    put("magick.png", "exif xmp iptc", lambda: plain[:33] + magick("exif", b"Exif\0\0" + bare) + magick("xmp", XMP) + magick("iptc", resources()) + plain[33:])

    with open(os.path.join(OUT, "list.txt"), "w", encoding="utf-8", newline="\n") as f:
        f.write("".join(s + "\n" for s in said))
    print(f"{len(said)} files in {os.path.normpath(OUT)}")


def imagecodecs_shaped(pixels):
    out = io.BytesIO()
    tifffile.imwrite(out, pixels, software=False)  # (its own description of the array, no more)
    return out.getvalue()


def gif(data):
    """XMP before the end, as Adobe's specification puts it."""
    return data[:-1] + b"\x21\xFF\x0BXMP DataXMP" + XMP + b"\x01" + bytes(range(255, -1, -1)) + b"\0;"


if __name__ == "__main__":
    main()
