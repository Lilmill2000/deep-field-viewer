"""A preview from dfv-server, with Python's standard library alone:  python3 thumbnail.py PICTURE OUT.jpg

DFV_SERVER (http://127.0.0.1:8790) is its address, DFV_SERVER_TOKEN its token, if it has one.
"""
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request


def thumbnail(path, width, height, server, token=None):
    """(the picture's bytes, its MIME type, its width, its height), or RuntimeError with the server's words."""
    options = {"width": width, "height": height, "format": "jpeg"}
    # Only a few kinds need their ending to be known (TGA, some camera RAW files). The rest of the name stays here.
    ending = os.path.splitext(path)[1]
    if ending:
        options["name"] = "picture" + ending
    headers = {"Content-Type": "application/octet-stream", "Content-Length": str(os.path.getsize(path))}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    with open(path, "rb") as picture:
        request = urllib.request.Request(f"{server}/v1/thumbnail?{urllib.parse.urlencode(options)}", picture, headers)
        try:
            with urllib.request.urlopen(request, timeout=120) as answer:
                h = answer.headers
                return answer.read(), h["Content-Type"], int(h["Image-Width"]), int(h["Image-Height"])
        except urllib.error.HTTPError as e:
            raise RuntimeError(json.load(e)["error"]["message"]) from None


if __name__ == "__main__":
    data, kind, width, height = thumbnail(sys.argv[1], 256, 256, os.environ.get("DFV_SERVER", "http://127.0.0.1:8790"),
                                          os.environ.get("DFV_SERVER_TOKEN"))
    with open(sys.argv[2], "wb") as out:
        out.write(data)
    print(f"{sys.argv[2]}: {kind}, {width} x {height}")
