#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2027 Lilmill2000
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Does a server keep the rules of API version 1 that the app's tests rest on?

    DFV_SERVER_TOKEN=... python rules.py http://127.0.0.1:8790 PICTURE.jpg

For the stand-in (is it as strict as it has to be?) and for the real server (do both say the same?).
"""
import json
import os
import socket
import sys
import urllib.parse

ADDRESS, PICTURE = urllib.parse.urlparse(sys.argv[1]), open(sys.argv[2], "rb").read()
TOKEN = {"Authorization": "Bearer " + os.environ.get("DFV_SERVER_TOKEN", "")}
T, C = "/v1/thumbnail?", "/v1/convert?"
BOX = T + "width=64&height=64"


def ask(method, path, headers=None, body=b"", length=True):
    """Status, headers and body of the last answer, or None if none came."""
    head = {"Host": ADDRESS.hostname, **(TOKEN if headers is None else headers)}
    if length and method == "POST" and "Transfer-Encoding" not in head:
        head.setdefault("Content-Length", str(len(body)))
    with socket.create_connection((ADDRESS.hostname, ADDRESS.port), timeout=60) as s:
        try:
            s.sendall(f"{method} {path} HTTP/1.1\r\n".encode() + b"".join(f"{k}: {v}\r\n".encode() for k, v in head.items()) + b"\r\n" + body)
            s.shutdown(socket.SHUT_WR)
        except OSError:
            pass  # refused before the body: the answer is there
        data = b""
        try:
            while part := s.recv(1 << 16):
                data += part
        except OSError:
            pass
    while data.startswith(b"HTTP/1.1 100"):
        data = data.partition(b"\r\n\r\n")[2]
    top, _, rest = data.partition(b"\r\n\r\n")
    lines = top.decode("latin-1").split("\r\n")
    if len(lines[0].split()) < 2:
        return None, {}, b""
    return int(lines[0].split()[1]), {k.lower(): v.strip() for k, _, v in (line.partition(":") for line in lines[1:])}, rest


def post(path, **more):
    return ask("POST", path, body=more.pop("body", PICTURE), **more)


GOOD = [
    ("health without a token", lambda: ask("GET", "/health", {})),
    ("status", lambda: ask("GET", "/v1/status")),
    ("formats", lambda: ask("GET", "/v1/formats")),
    ("thumbnail", lambda: post(BOX)),
    ("width alone", lambda: post(T + "width=64")),
    ("every option of a thumbnail", lambda: post(BOX + "&fit=cover&format=auto&quality=80&page=1&name=a%20b.jpg")),
    ("a quality with format=png in a thumbnail is passed over", lambda: post(BOX + "&format=png&quality=80")),
    ("webp", lambda: post(BOX + "&format=webp")),
    ("convert", lambda: post(C + "format=png")),
    ("convert, stretched", lambda: post(C + "format=jpeg&width=50&height=60&fit=stretch&quality=70")),
    ("convert, cropped and turned", lambda: post(C + "format=jpeg&crop=10,10,100,80&angle=90&metadata=none")),
    ("info", lambda: post("/v1/info")),
    ("a body in chunks", lambda: post(BOX, headers=TOKEN | {"Transfer-Encoding": "chunked"}, body=b"%x\r\n%s\r\n0\r\n\r\n" % (len(PICTURE), PICTURE))),
    ("Expect: 100-continue", lambda: post(BOX, headers=TOKEN | {"Expect": "100-continue"})),
]
BAD = [
    (401, "no token", lambda: post(BOX, headers={})),
    (401, "a wrong token", lambda: post(BOX, headers={"Authorization": "Bearer nonsense"})),
    (403, "a web page", lambda: post(BOX, headers=TOKEN | {"Origin": "http://example.com"})),
    (404, "no such address", lambda: post("/v1/nothing")),
    (405, "GET where POST belongs", lambda: ask("GET", BOX)),
    (405, "POST where GET belongs", lambda: post("/v1/status")),
    (411, "no length", lambda: ask("POST", BOX, length=False)),
    (400, "length and chunks", lambda: post(BOX, headers=TOKEN | {"Transfer-Encoding": "chunked", "Content-Length": "5"}, body=b"0\r\n\r\n")),
    (413, "too large, told by its length", lambda: post(BOX, headers=TOKEN | {"Content-Length": str(1 << 40)}, body=b"x")),
    (415, "no picture", lambda: post(BOX, body=b"this is no picture at all " * 50)),
    (422, "no such page", lambda: post(BOX + "&page=7")),
    *[(400, query, lambda query=query: post(query)) for query in (
        T, T + "fit=inside", BOX + "&typ=jpeg", BOX + "&type=jpeg", BOX + "&width=65", T + "width=0", T + "width=32769", T + "width=-5", T + "width=abc", T + "width=",
        T + "width=64&fit=cover", BOX + "&fit=stretch", BOX + "&fit=outside", BOX + "&enlarge=true", BOX + "&raw=preview", BOX + "&crop=0,0,5,5", BOX + "&metadata=none",
        BOX + "&lossless=true", BOX + "&format=tiff", BOX + "&format=pam", BOX + "&format=JPEG", BOX + "&quality=0", BOX + "&quality=101", BOX + "&quality=8.5", BOX + "&page=0",
        C, C + "format=nonsense", C + "format=pam", C + "to=image/png", C + "format=png&quality=80", C + "format=jpeg&width=5&fit=stretch", C + "format=jpeg&angle=5", C + "format=jpeg&raw=yes",
        C + "format=jpeg&format=png", "/v1/info?width=5")],
    (400, "options where there are none", lambda: ask("GET", "/v1/status?x=1")),
]


def main():
    failed = 0
    for what, do in GOOD:
        status, headers, body = do()
        fine = status == 200 and headers.get("connection", "").lower() == "close" and int(headers.get("content-length", -1)) == len(body)
        failed += not fine
        print("ok    " if fine else "FAILED", 200, what, "" if fine else (status, headers, body[:200]))
    for want, what, do in BAD:
        status, headers, body = do()
        try:
            told = json.loads(body)
            fine = status == want == told["status"] and told["error"]["code"] and told["error"]["message"]
        except (ValueError, KeyError, TypeError):
            fine = False
        failed += not fine
        print("ok    " if fine else "FAILED", want, what, "" if fine else (status, headers, body[:200]))
    print(f"{len(GOOD) + len(BAD) - failed} passed, {failed} failed")
    return failed > 0


if __name__ == "__main__":
    sys.exit(main())
