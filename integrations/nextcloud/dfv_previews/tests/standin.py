#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2027 Lilmill2000
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Stand-in for dfv-server in the app's tests: the rules of API version 1 (docs/ENGINE_DESIGN.md,
section 3) in front of the command line `dfv`, which does the work.

    DFV_SERVER_TOKEN=... python standin.py DFV_PROGRAM [PORT]

It refuses what the real server refuses: a wrong token, unknown, repeated and impossible options,
a quality for a format that has none, web pages (Origin), bodies without a length, too long or too
short ones. Each request is one line of JSON on standard output: what came, and what it got.
No sandbox and no queue: for tests only.

A file that begins with "STANDIN 507" is answered with that status: some can't be had on demand.
"""
import hmac
import http.server
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

DFV, PORT = sys.argv[1], int((sys.argv[2:] or [8790])[0])
TOKEN = os.environ.get("DFV_SERVER_TOKEN", "")
MAX_BODY = int(os.environ.get("DFV_SERVER_MAX_BODY", 256 << 20))
MAX_PIXELS = 1_000_000_000
START = time.time()
done = {"done": 0, "failed": 0}
lock = threading.Lock()

CODES = {400: "bad_request", 401: "unauthorized", 403: "forbidden", 404: "no_such_address", 405: "bad_method", 408: "too_slow", 411: "length_required",
         413: "too_large", 415: "unsupported", 422: "damaged", 431: "headers_too_large", 500: "crashed", 501: "not_available", 503: "busy", 504: "timeout",
         507: "no_memory"}


class Refused(Exception):
    def __init__(self, status, message, code=None):
        super().__init__(message)
        self.status, self.code = status, code or CODES[status]


def dfv(*args):
    return subprocess.run([DFV, *args], capture_output=True, text=True, encoding="utf-8", stdin=subprocess.DEVNULL, timeout=300)


FORMATS = json.loads(dfv("formats", "--json").stdout)
VERSION = re.search(r"\d+\.\d+\.\d+", dfv("--version").stdout)[0]
WRITTEN = {s["format"] for k in FORMATS["kinds"] for s in k["saves"] if s["written"]} - {"pam"}
MIME = {k["kind"]: k["mime"] for k in FORMATS["kinds"]}
TYPES = {"jpeg": "image/jpeg", "png": "image/png", "webp": "image/webp", "avif": "image/avif", "tiff": "image/tiff", "jxl": "image/jxl"}


# --- Options (3.3) -----------------------------------------------------------
def whole(low, high):
    def read(name, value):
        if not re.fullmatch(r"\d{1,9}", value) or not low <= int(value) <= high:
            raise Refused(400, f"{name} must be a whole number from {low} to {high}, not '{value}'")
        return int(value)
    return read


def one_of(*words):
    def read(name, value):
        if value not in words:
            raise Refused(400, f"{name} must be one of {', '.join(words)}, not '{value}'")
        return value
    return read


def like(pattern):
    def read(name, value):
        if not re.fullmatch(pattern, value):
            raise Refused(400, f"{name} can't be '{value}'")
        return value
    return read


SIZE, YES = whole(1, 32768), one_of("true", "false")
BOTH = {"width": SIZE, "height": SIZE, "quality": whole(1, 100), "page": whole(1, 999_999_999), "name": like(r"[^/\\\x00-\x1f]{1,255}")}
OPTIONS = {
    "/v1/info": {"name": BOTH["name"]},
    "/v1/thumbnail": {**BOTH, "fit": one_of("inside", "cover"), "format": one_of("auto", "jpeg", "png", "webp", "avif")},
    "/v1/convert": {**BOTH, "fit": one_of("inside", "cover", "stretch"), "format": one_of(*sorted(WRITTEN)), "enlarge": YES, "raw": one_of("sensor", "preview"),
                    "crop": like(r"\d+,\d+,\d+,\d+"), "angle": like(r"-?\d+(\.\d+)?"), "lossless": YES, "subsampling": one_of("444", "422", "420"),
                    "depth": one_of("8"), "colour": one_of("auto", "srgb"), "ppi": like(r"\d+(\.\d+)?"), "metadata": one_of("keep", "no-location", "none")},
}


def options(path, query):
    try:
        pairs = urllib.parse.parse_qsl(query, keep_blank_values=True, strict_parsing=bool(query), errors="strict")
    except ValueError:
        raise Refused(400, "the options can't be read") from None
    got = {}
    for name, value in pairs:
        if name not in OPTIONS[path]:
            raise Refused(400, f"there is no option '{name}' here")
        if name in got:
            raise Refused(400, f"{name} is given twice")
        got[name] = OPTIONS[path][name](name, value)
    if path == "/v1/thumbnail" and not {"width", "height"} & set(got):
        raise Refused(400, "width or height is needed")
    if path == "/v1/convert" and "format" not in got:
        raise Refused(400, "format is needed")
    if got.get("fit") in ("cover", "stretch") and not {"width", "height"} <= set(got):
        raise Refused(400, f"fit={got['fit']} needs width and height")
    if "angle" in got and "crop" not in got:
        raise Refused(400, "angle needs crop")
    return got


# --- The work ----------------------------------------------------------------
def look(file):
    """What `info` says of it, or why it can't be read."""
    told = json.loads(dfv("info", file, "--json").stdout)
    if "error" in told:
        unknown = "isn't a picture" in told["error"] or "needs" in told["error"]
        raise Refused(415 if unknown else 422, told["error"].split("\n")[0])
    if told["width"] * told["height"] > MAX_PIXELS:
        raise Refused(422, "the picture has too many pixels", "too_many_pixels")
    return told


def size(ask, width, height):
    """The size of the result, and the part of the picture that it is made of."""
    want_w, want_h = ask.get("width"), ask.get("height")
    if want_w is None and want_h is None:
        return (width, height), None
    fit, part = ask.get("fit", "inside"), None
    if fit == "stretch":
        return (want_w, want_h), None
    ratios = [want / have for want, have in ((want_w, width), (want_h, height)) if want]
    scale = max(ratios) if fit == "cover" else min(ratios)
    if ask.get("enlarge") != "true":
        scale = min(scale, 1)
    new = (max(1, round(width * scale)), max(1, round(height * scale)))
    if fit == "cover":
        new = (min(new[0], want_w), min(new[1], want_h))
        w, h = min(width, round(new[0] / scale)), min(height, round(new[1] / scale))
        part = f"{(width - w) // 2},{(height - h) // 2},{w},{h}"
    return new, part


def has_transparency(file):
    """Asked of a small PNG of it: does its header say that it has a channel for transparency?"""
    with open(file, "rb") as f:
        return f.read(26)[25] in (4, 6)


def make(path, ask, file, folder):
    """Returns type, file, width, height."""
    told = look(file)
    (width, height), part = size(ask, told["width"], told["height"])
    thumbnail = path == "/v1/thumbnail"
    form, more = ask["format"] if "format" in ask else "auto", []
    if thumbnail:
        more += ["--colour", "srgb", "--depth", "8", "--remove-details", "--page", str(ask.get("page", 1))]
        if form == "auto":
            out = os.path.join(folder, "auto.png")
            run(["convert", file, out, "--size", f"{min(width, 64)}x{min(height, 64)}", "--page", str(ask.get("page", 1))])
            form = "png" if has_transparency(out) else "jpeg"
        if form == "jpeg":
            more += ["--subsampling", "420"]
        if form != "png":
            more += ["--quality", str(ask.get("quality", 80))]
    else:
        for name, flag in (("quality", "--quality"), ("page", "--page"), ("angle", "--angle"), ("subsampling", "--subsampling"), ("depth", "--depth"),
                           ("colour", "--colour"), ("ppi", "--ppi")):
            if name in ask:
                more += [flag, str(ask[name])]
        more += ["--lossless"] * (ask.get("lossless") == "true") + ["--raw", "preview"] * (ask.get("raw") == "preview")
        more += {"none": ["--remove-details"], "no-location": ["--remove-location"]}.get(ask.get("metadata"), [])
        part = ask.get("crop", part)
    if part:
        more += ["--crop", part]
    if (width, height) != (told["width"], told["height"]):
        more += ["--size", f"{width}x{height}"]
    out = os.path.join(folder, "out." + form)
    run(["convert", file, out, "--format", form, *more])
    return TYPES.get(form, "application/octet-stream"), out, width, height


def run(args):
    told = dfv(*args)
    if told.returncode == 2:
        raise Refused(400, told.stderr.strip().split("\n")[0])
    if told.returncode:
        said = told.stderr.strip()
        raise Refused(422, said.split("\n")[1] if "\n" in said else said, "no_such_page" if "has no page" in said else None)


# --- HTTP (3.1, 3.2, 3.4) ----------------------------------------------------
class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 30

    def log_message(self, *args):
        pass

    def handle_expect_100(self):
        return True  # answered in take(), after all that can be refused without the body

    def answer(self, status, body, headers=()):
        self.send_response_only(status)
        self.send_header("Connection", "close")
        for name, value in (*headers, ("Content-Length", str(len(body)))):
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)
        self.close_connection = True

    def any(self):
        line = {"method": self.command, "path": self.path.partition("?")[0], "query": dict(urllib.parse.parse_qsl(self.path.partition("?")[2])),
                "headers": {k: v for k, v in self.headers.items() if k.lower() != "authorization"},
                "token": "Authorization" in self.headers, "bytes": 0}
        picture = line["path"] in OPTIONS and self.command == "POST"
        self.got = 0
        try:
            status, body, headers = self.route(line["path"])
        except Refused as e:
            status, headers = e.status, [("Content-Type", "application/json")] + [("Retry-After", "5")] * (e.status == 503)
            body = json.dumps({"error": {"code": e.code, "message": str(e)}, "status": status}).encode()
            line["error"] = str(e)
        line |= {"status": status, "bytes": self.got}
        with lock:
            if picture:
                done["done" if status == 200 else "failed"] += 1
        print(json.dumps(line), flush=True)
        self.answer(status, body, headers)
        if status != 200:
            self.drop()

    do_GET = do_POST = do_PUT = do_HEAD = do_DELETE = do_OPTIONS = any

    def drop(self):
        """Takes what is still coming for 2 seconds, so that the client sees the answer."""
        try:
            self.wfile.flush()
            self.connection.shutdown(1)
            self.connection.settimeout(0.5)
            until = time.time() + 2
            while time.time() < until and self.connection.recv(1 << 16):
                pass
        except OSError:
            pass

    def route(self, path):
        text = [("Content-Type", "application/json")]
        lengths, codings = self.headers.get_all("Content-Length", []), self.headers.get_all("Transfer-Encoding", [])
        if len(str(self.headers)) > 16384:
            raise Refused(431, "the head is too large")
        if (lengths and codings) or len(lengths) > 1 or len(codings) > 1 or (codings and codings[0].lower() != "chunked") or \
                (lengths and not re.fullmatch(r"\d{1,18}", lengths[0])):
            raise Refused(400, "the length of the body can't be told")
        if "Origin" in self.headers:
            raise Refused(403, "web pages can't use this server")
        if path == "/health":
            self.must_be("GET")
            return 200, json.dumps({"status": "ok", "version": "1.0.0"}).encode(), text
        if TOKEN and not hmac.compare_digest(self.headers.get("Authorization", "").encode(), f"Bearer {TOKEN}".encode()):
            raise Refused(401, "the token is missing or wrong")
        query = self.path.partition("?")[2]
        if path in ("/v1/status", "/v1/formats"):
            self.must_be("GET")
            if query:
                raise Refused(400, "there are no options here")
            if path == "/v1/formats":
                return 200, json.dumps(FORMATS).encode(), text
            return 200, json.dumps({"version": "1.0.0", "engine": VERSION, "sandbox": os.environ.get("STANDIN_SANDBOX", "full"), "memory_mb": 2048, "jobs": 2,
                                    "working": 0, "waiting": 0, **done, "uptime_s": int(time.time() - START), "max_body": MAX_BODY,
                                    "max_pixels": MAX_PIXELS}).encode(), text
        if path not in OPTIONS:
            raise Refused(404, "there is no such address")
        self.must_be("POST")
        ask = options(path, query)
        if not lengths and not codings:
            raise Refused(411, "the length of the body is missing")
        if lengths and int(lengths[0]) > MAX_BODY:
            raise Refused(413, f"the file is larger than {MAX_BODY} bytes")
        with tempfile.TemporaryDirectory() as folder:
            known = {e for k in FORMATS["kinds"] for e in k["extensions"]}
            extension = os.path.splitext(ask.get("name", ""))[1].lower()
            file = os.path.join(folder, "in" + (extension if extension in known else ""))
            self.take(file, int(lengths[0]) if lengths else None)
            with open(file, "rb") as f:
                asked = re.match(rb"STANDIN (\d{3})", f.read(11))
            if asked:
                raise Refused(int(asked[1]), "as the file asks")
            if path == "/v1/info":
                told = look(file)
                del told["path"]
                return 200, json.dumps({"type": "picture", **told}).encode(), text
            kind, out, width, height = make(path, ask, file, folder)
            with open(out, "rb") as f:
                return 200, f.read(), [("Content-Type", kind), ("Image-Width", str(width)), ("Image-Height", str(height)), ("DFV-Pages", "1")]

    def must_be(self, method):
        if self.command != method:
            raise Refused(405, f"only {method} works here")

    def take(self, file, length):
        if self.headers.get("Expect", "").lower() == "100-continue":
            self.send_response_only(100)
            self.end_headers()
        with open(file, "wb") as f:
            while True:
                if length is None:
                    head = self.rfile.readline(64).split(b";")[0].strip()
                    if not re.fullmatch(rb"[0-9a-fA-F]{1,15}", head):
                        raise Refused(400, "the body is cut off")
                    want = int(head, 16)
                else:
                    want = min(length - self.got, 1 << 20)
                data = self.rfile.read(want)
                self.got += len(data)
                if len(data) < want:
                    raise Refused(400, "the body is cut off")
                if length is None:
                    self.rfile.readline(4)
                if self.got > MAX_BODY:
                    raise Refused(413, f"the file is larger than {MAX_BODY} bytes")
                if not want:
                    return
                f.write(data)


if __name__ == "__main__":
    http.server.ThreadingHTTPServer.daemon_threads = True
    http.server.ThreadingHTTPServer(("0.0.0.0", PORT), Handler).serve_forever()
