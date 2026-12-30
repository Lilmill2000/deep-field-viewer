"""A copy of a program that has Windows' newer heap ("segment heap"), as every program has on
GitHub's Windows on Arm, as we conclude from what fails there (no_memory_many prints which it is):

    python segment_heap.py no_memory_many-1234.exe copy.exe

What Windows on Arm did to the tests that have no memory left it does with such a copy on x86-64 too
(P6-N3i, PHASE6_DESIGN 7.5). Only for a program built with MinGW's gcc, which puts a manifest of
its own into every program that has none: that text is replaced by one of the same length.
"""
import sys

MANIFEST = (b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">'
            b'<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>'
            b'<heapType xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">SegmentHeap</heapType>'
            b'</windowsSettings></application></assembly>')


def main(source, copy):
    data = bytearray(open(source, "rb").read())
    # (The resources come last in the file; a text like it in the program itself comes before.)
    end = data.rfind(b"</assembly>") + len(b"</assembly>")
    start = data.rfind(b"<assembly", 0, end)
    if start < 0 or b"requestedExecutionLevel" not in data[start:end] or end - start < len(MANIFEST):
        sys.exit(f"{source}: no manifest of MinGW's in it")
    data[start:end] = MANIFEST.ljust(end - start)
    with open(copy, "wb") as f:
        f.write(data)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
