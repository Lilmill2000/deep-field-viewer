"""Write src/colour/cmyk.icc: libvips' built-in CMYK profile, cut down to what the engine reads.

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make_cmyk_profile.py

libvips brings a CMYK picture without a usable profile of its own to sRGB by a
profile it carries (libvips/colour/profiles/cmyk.icm, `profile_load("cmyk")`),
962 KB, most of it the measurements it was made from and the tables from colours
back to inks. The engine embeds its header, its name, its copyright and its one
table from inks to colours (the same data under A2B0, A2B1 and A2B2; here A2B1):
54 KB, the table's bytes as they are.

Licence: the profile's own copyright tag says "Created by Graeme W. Gill. Released
into the public domain. No Warranty, Use at your own risk." This script stops if a
later libvips carries another profile.
"""
import hashlib
import os
import struct
import sys

import pyvips

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "..", "src", "colour", "cmyk.icc")
KEEP = (b"desc", b"cprt", b"A2B1")


def tag_table(icc):
    count = struct.unpack(">I", icc[128:132])[0]
    return {icc[132 + 12 * i:136 + 12 * i]: struct.unpack(">II", icc[136 + 12 * i:144 + 12 * i]) for i in range(count)}


def main():
    icc = bytes(pyvips.Operation.call("profile_load", "cmyk"))
    print(f"libvips {pyvips.version(0)}.{pyvips.version(1)}.{pyvips.version(2)}: {len(icc):,} bytes, "
          f"sha256 {hashlib.sha256(icc).hexdigest()}")
    tags = tag_table(icc)
    data = {sig: icc[tags[sig][0]:sum(tags[sig])] for sig in KEEP}
    print("copyright:", data[b"cprt"][8:].rstrip(b"\0").decode("ascii"))
    if b"Released into the public domain" not in data[b"cprt"]:
        raise SystemExit("make_cmyk_profile.py: not the public-domain profile; nothing written")
    table, body, offset = b"", b"", 132 + 12 * len(KEEP)
    for sig in KEEP:
        table += sig + struct.pack(">II", offset + len(body), len(data[sig]))
        body += data[sig] + b"\0" * (-len(data[sig]) % 4)
    out = struct.pack(">I", offset + len(body)) + icc[4:128] + struct.pack(">I", len(KEEP)) + table + body
    with open(OUT, "wb") as fh:
        fh.write(out)
    print(f"cmyk.icc: {len(out):,} bytes, sha256 {hashlib.sha256(out).hexdigest()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
