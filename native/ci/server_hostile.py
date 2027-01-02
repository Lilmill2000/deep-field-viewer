"""What a hostile or a broken client and hostile files do to `dfv-server` (ENGINE_DESIGN
G7 and 10): bombs, cut and changed fixtures, slow and vanishing clients, short bodies,
500 connections, a full disk, 512 MB.

    python3 native/ci/server_hostile.py PROGRAM [--image debian:13-slim] [--tries 600] [--only NAME ...] [--keep FOLDER]

After each part the server must be there, answer the next picture, have nobody at work
and nothing left in its work folder. The same each time (`--seed`). `--keep`: where the
files are put that ended a worker. The parts `disk` and `memory` need Docker.
DFV_FIXTURES: where the fixtures are, if not in native/target/fixtures.
"""
import argparse
import concurrent.futures
import contextlib
import json
import os
import random
import socket
import struct
import sys
import time
import zlib

from serving import TOKEN, Report, Server, photo, saved

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.abspath(os.environ.get("DFV_FIXTURES") or os.path.join(HERE, "..", "target", "fixtures"))
# A picture, or a word that there is none. Not 500: a worker that broke.
FINE = (200, 413, 415, 422, 501, 503, 504, 507)
SMALL = {"width": 64, "height": 64}


def png(width, height, bits, colour, data, *more):
    def chunk(name, body):
        return struct.pack(">I", len(body)) + name + body + struct.pack(">I", zlib.crc32(name + body))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, bits, colour, 0, 0, 0)) + b"".join(chunk(*m) for m in more) + chunk(b"IDAT", data) + chunk(b"IEND", b"")


def zeros(n):
    """`n` zeros, as zlib packs them."""
    z, out = zlib.compressobj(9), []
    block = bytes(1 << 24)
    while n > 0:
        out.append(z.compress(block[:n]))
        n -= len(block)
    return b"".join(out) + z.flush()


def bombs():
    """(name, file): little that says it is much."""
    yield "PNG 60000 x 60000, grey", png(60000, 60000, 1, 0, zeros(60000 * 7501))
    yield "PNG 31000 x 31000, RGB", png(31000, 31000, 8, 2, zeros(31000 * 93001))
    yield "PNG 2^31-1 wide", png(2**31 - 1, 2**31 - 1, 8, 6, zeros(1000))
    yield "PNG with a profile of 2 GB", png(8, 8, 8, 2, zlib.compress(bytes(8 * 25)), (b"iCCP", b"x\0\0" + zeros(2 << 30)))
    yield "PNG with text of 2 GB", png(8, 8, 8, 2, zlib.compress(bytes(8 * 25)), (b"zTXt", b"x\0\0" + zeros(2 << 30)))
    small = saved(photo(64, 64))
    at = small.index(b"\xff\xc0")
    yield "JPEG that says 65500 x 65500", small[:at + 5] + struct.pack(">HH", 65500, 65500) + small[at + 9:]
    yield "JPEG that says 30000 x 30000", small[:at + 5] + struct.pack(">HH", 30000, 30000) + small[at + 9:]
    scan = small.index(b"\xff\xda")
    yield "progressive JPEG of 20000 scans", saved(photo(2000, 2000), progressive=True)[:-2] + small[scan:scan + 20] * 20000 + b"\xff\xd9"
    gif = saved(photo(64, 64).quantize(64), "GIF")
    yield "GIF that says 65535 x 65535", gif[:6] + struct.pack("<HH", 65535, 65535) + gif[10:]
    def tiff(width, height, *more):
        entries = sorted([(256, 4, 1, width), (257, 4, 1, height), (258, 3, 1, 8), (259, 3, 1, 8), (262, 3, 1, 1), (273, 4, 1, 200), (277, 3, 1, 1), (278, 4, 1, height), (279, 4, 1, 1000), *more])
        ifd = struct.pack("<H", len(entries)) + b"".join(struct.pack("<HHII", *e) for e in entries) + bytes(4)
        return (b"II*\0\x08\0\0\0" + ifd).ljust(200, b"\0") + zeros(900_000_000 if width * height > 1 << 29 else 100)
    yield "TIFF 30000 x 30000 in one strip", tiff(30000, 30000)
    yield "TIFF 4294967295 x 4294967295", tiff(2**32 - 1, 2**32 - 1)
    yield "TIFF with 4294967295 strips", tiff(3000, 3000, (330, 4, 2**32 - 1, 8))
    # (A directory that names itself as the next one.)
    loop = bytearray(tiff(8, 8))
    loop[10 + 9 * 12:14 + 9 * 12] = struct.pack("<I", 8)
    yield "TIFF whose pages go in a circle", bytes(loop)
    head = '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{0}" height="{0}">'
    yield "SVG 1000000000 wide", (head.format(10**9) + '<rect width="9" height="9"/></svg>').encode()
    lines = "".join(f'<g id="a{n}">' + f'<use xlink:href="#a{n - 1}"/>' * 10 + "</g>" for n in range(1, 12))
    yield "SVG that uses itself ten billion times", (head.format(100) + '<defs><rect id="a0" width="9" height="9"/>' + lines + '</defs><use xlink:href="#a11"/></svg>').encode()
    # (No bomb, but it takes more memory to open than a look at a picture is given.)
    shapes = "".join(f'<path d="M{n % 97} {n % 91}l5 5l-3 9z"/>' for n in range(200000))
    yield "SVG of 200000 shapes", (head.format(100) + shapes + "</svg>").encode()
    names = "".join(f'<!ENTITY b{n} "{f"&b{n - 1};" * 10}">' for n in range(1, 12))
    yield "SVG with a billion laughs", f'<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY b0 "ha">{names}]>{head.format(100)}<text y="20">&b11;</text></svg>'.encode()
    yield "SVG 100000 deep", (head.format(100) + "<g>" * 100000 + "</g>" * 100000 + "</svg>").encode()
    yield "SVG that names a file", (head.format(100) + '<image xlink:href="file:///etc/passwd" width="99" height="99"/><image href="http://127.0.0.1:1/" width="9" height="9"/></svg>').encode()
    filters = '<filter id="f" x="-9" y="-9" width="99" height="99">' + '<feGaussianBlur stdDeviation="900"/>' * 300 + "</filter>"
    yield "SVG with 300 wide blurs", (head.format(9000) + filters + '<rect width="9000" height="9000" filter="url(#f)"/></svg>').encode()
    yield "PAM that says 4 billion wide", b"P7\nWIDTH 4294967295\nHEIGHT 4294967295\nDEPTH 4\nMAXVAL 65535\nTUPLTYPE RGB_ALPHA\nENDHDR\n" + bytes(100)
    yield "PPM 30000 x 30000 of nothing", b"P6 30000 30000 255\n" + bytes(1000)
    yield "FITS of 2^62 numbers", "".join(f"{k:8}= {v:>20}".ljust(80) for k, v in (("SIMPLE", "T"), ("BITPIX", "-64"), ("NAXIS", "2"), ("NAXIS1", 2**31), ("NAXIS2", 2**31))).encode() + b"END".ljust(2880 - 400) + bytes(2880)
    yield "BMP -2^31 high", b"BM" + struct.pack("<IHHIIiiHHIIiiII", 1000, 0, 0, 54, 40, 2**31 - 1, -2**31, 1, 32, 0, 0, 0, 0, 0, 0) + bytes(1000)


def changed(seed, tries):
    """(name, file): fixtures, cut and changed."""
    at = random.Random(seed)
    files = []
    for folder, folders, names in os.walk(FIXTURES):
        folders.sort()
        files += [os.path.join(folder, n) for n in sorted(names) if not n.endswith((".json", ".rgb", ".raw", ".txt", ".npy", ".bin"))]
    files = [f for f in files if 0 < os.path.getsize(f) < 3_000_000]
    if not files:
        raise SystemExit(f"No fixtures in {FIXTURES}")
    for n in range(tries):
        path = at.choice(files)
        with open(path, "rb") as f:
            data = bytearray(f.read())
        how = at.choice(("cut", "bytes", "head", "numbers", "moved", "twice"))
        if how == "cut":
            del data[at.randrange(len(data)):]
        elif how in ("bytes", "head"):
            upto = len(data) if how == "bytes" else min(len(data), 600)
            for _ in range(at.choice((1, 3, 20, 200))):
                data[at.randrange(upto)] = at.choice((0, 1, 127, 128, 255, at.randrange(256)))
        elif how == "numbers":
            for _ in range(at.choice((1, 4))):
                where = at.randrange(min(len(data), 2000))
                data[where:where + 4] = at.choice((b"\xff\xff\xff\xff", b"\x7f\xff\xff\xff", b"\0\0\0\0", b"\xff\xff\xff\x7f", b"\0\0\0\x80", b"\x80\0\0\0"))
        elif how == "moved":
            a, b = sorted((at.randrange(len(data)), at.randrange(len(data))))
            data = data[:a] + data[b:] + data[a:b]
        else:
            a = at.randrange(len(data))
            data = data[:a] + data[at.randrange(a + 1):]
        yield f"{n}-{how}-{os.path.basename(path)}", bytes(data)


def head(path, *lines, method="POST"):
    return "\r\n".join([f"{method} {path} HTTP/1.1", "Host: x", "Authorization: Bearer " + TOKEN, *lines, "", ""]).encode()


def connected(server, timeout=60):
    s = socket.create_connection(("127.0.0.1", server.port), timeout)
    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return s


def answered(s):
    """The status of what comes, and when it ended; 0: the connection was closed without."""
    data = b""
    with contextlib.suppress(OSError):
        while more := s.recv(65536):
            data += more
    return int(data.split(b" ", 2)[1]) if data.startswith(b"HTTP/1.1 ") else 0


class Parts:
    def __init__(self, a, report):
        self.a, self.report = a, report
        self.good = saved(photo(1200, 800))

    def after(self, server, part):
        """It must be as if nothing had been."""
        check = self.report.check
        if not check(server.alive(), f"{part}: the server has ended:\n{server.log()[-2000:]}"):
            return
        check(server.quiet(90), f"{part}: somebody is still at work: {server.status()}")
        r = server.ask("/v1/thumbnail", SMALL, self.good)
        check(r.status == 200 and r.size == (64, 43), f"{part}: the next picture: {r.words()}")
        check(server.quiet(), f"{part}: somebody is still at work")
        time.sleep(0.3)
        check(not server.left(), f"{part}: left in the work folder: {server.left()[:5]}")
        check(len(server.children()) <= server.status()["jobs"] + 2, f"{part}: {len(server.children())} workers")

    def files(self, server, part, files, at_once=4):
        """`files` as they come: what each is answered."""
        def one(f):
            name, data = f
            which = zlib.crc32(name.encode()) % 4 if part == "changed" else 1
            route, query = ("/v1/info", {}) if which == 0 else ("/v1/thumbnail", {**SMALL, "fit": "cover"} if which == 3 else SMALL)
            began = time.time()
            try:
                r = server.ask(route, {**query, "name": name}, data)
            except OSError as e:
                return name, data, 0, f"no answer: {e}", time.time() - began
            return name, data, r.status, r.words(), time.time() - began
        told = {}
        with concurrent.futures.ThreadPoolExecutor(at_once) as pool:
            for name, data, status, words, seconds in pool.map(one, files):
                told[status] = told.get(status, 0) + 1
                if part == "bombs":
                    print(f"  {name} ({len(data):,} bytes): {words[:150]} ({seconds:.1f} s)", flush=True)
                if not self.report.check(status in FINE, f"{part}: {name}: {words}") and self.a.keep:
                    os.makedirs(self.a.keep, exist_ok=True)
                    with open(os.path.join(self.a.keep, name.replace(" ", "_").replace("/", "_")), "wb") as f:
                        f.write(data)
                self.report.check(seconds < 130, f"{part}: {name}: {seconds:.0f} s")
        print(f"{part}: {dict(sorted(told.items()))}", flush=True)

    def bombs(self, server):
        self.files(server, "bombs", bombs(), 2)

    def changed(self, server):
        self.files(server, "changed", changed(self.a.seed, self.a.tries))

    def clients(self, server):
        """Those that are slow, go away, or send something else than they said."""
        check, body = self.report.check, self.good
        long = f"Content-Length: {len(body)}"
        path = "/v1/thumbnail?width=64&height=64"

        def timed(what, send, statuses, least, most):
            """`send(s)` keeps the connection busy until it is closed."""
            s, began = connected(server, 120), time.time()
            with contextlib.suppress(OSError):
                send(s)
            status, took = answered(s), time.time() - began
            s.close()
            return status in statuses and least <= took <= most, f"{what}: {status} after {took:.1f} s"

        def dripping(data, every):
            def send(s):
                s.settimeout(every)
                for n in range(len(data)):
                    s.sendall(data[n:n + 1])
                    try:
                        if s.recv(1, socket.MSG_PEEK) is not None:
                            break       # answered, or closed
                    except TimeoutError:
                        pass
                s.settimeout(90)
            return send

        slow = [
            ("a head byte by byte", dripping(head(path, long), 0.5), (408,), 8, 15),
            ("no head at all", lambda s: None, (408, 0), 8, 15),
            ("a body that stops", lambda s: s.sendall(head(path, long) + body[:1000]), (408,), 25, 40),
            ("no body at all", lambda s: s.sendall(head(path, long)), (408,), 25, 40),
            ("a chunk that stops", lambda s: s.sendall(head(path, "Transfer-Encoding: chunked") + b"ffff\r\nabc"), (408,), 25, 40),
            ("a short body", lambda s: (s.sendall(head(path, long) + body[:1000]), s.shutdown(socket.SHUT_WR)), (400, 0), 0, 5),
            ("a short chunked body", lambda s: (s.sendall(head(path, "Transfer-Encoding: chunked") + b"5\r\nabcde\r\n"), s.shutdown(socket.SHUT_WR)), (400, 0), 0, 5),
            ("a head of 64 KB", lambda s: s.sendall(head(path, "X: " + "a" * 65536)), (431,), 0, 5),
            ("too long a body", lambda s: s.sendall(head(path, "Content-Length: 99999999999")), (413,), 0, 5),
            ("a length that is none", lambda s: s.sendall(head(path, "Content-Length: -1")), (400,), 0, 5),
            ("two lengths", lambda s: s.sendall(head(path, "Content-Length: 5", "Content-Length: 6") + b"abcdef"), (400,), 0, 5),
            ("a length and chunks", lambda s: s.sendall(head(path, "Content-Length: 5", "Transfer-Encoding: chunked") + b"0\r\n\r\n"), (400,), 0, 5),
            ("no length", lambda s: s.sendall(head(path)), (411,), 0, 5),
            ("a chunk of 2^64", lambda s: s.sendall(head(path, "Transfer-Encoding: chunked") + b"10000000000000000\r\n"), (400, 413), 0, 5),
            ("from a web page", lambda s: s.sendall(head(path, "Content-Length: 1", "Origin: https://example.invalid") + b"a"), (403,), 0, 5),
            ("no HTTP", lambda s: s.sendall(b"\x16\x03\x01\x02\0\x01\0\x01\xfc\x03\x03" + bytes(200) + b"\r\n\r\n"), (400, 0), 0, 15),
            ("garbage", lambda s: s.sendall(random.Random(5).randbytes(50000)), (400, 431, 0), 0, 15),
        ]
        with concurrent.futures.ThreadPoolExecutor(len(slow)) as pool:
            for good, what in pool.map(lambda one: timed(*one), slow):
                check(good, "clients: " + what)

        # Gone: at once, in the body, before the answer, in the middle of it.
        big = saved(photo(5000, 4000))
        slow_path = "/v1/convert?format=png"
        for n in range(40):
            s = connected(server)
            with contextlib.suppress(OSError):
                if n % 4 == 1:
                    s.sendall(head(path, long) + body[:n * 1000])
                elif n % 4 == 2:
                    s.sendall(head(slow_path, f"Content-Length: {len(big)}") + big)
                    time.sleep(0.02 * (n // 4))
                elif n % 4 == 3:
                    s.sendall(head(slow_path, long) + body)
                    s.recv(100)
            if n % 8 < 4:
                s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))      # (by a reset)
            s.close()
        began = time.time()
        check(server.quiet(30), f"clients: work went on for those that had gone: {server.status()}")
        print(f"clients: nobody at work {time.time() - began:.1f} s after the last had gone")
        # One that takes no answer: its connection is given up, and others are served.
        idle = []
        for _ in range(8):
            s = socket.socket()
            s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
            s.connect(("127.0.0.1", server.port))
            s.sendall(head(slow_path, f"Content-Length: {len(big)}") + big)
            idle.append(s)
        check(server.ask("/v1/thumbnail", SMALL, self.good).status == 200, "clients: eight that take no answer: another isn't served")
        time.sleep(45)
        check(server.quiet(60), "clients: eight that take no answer are still at work")
        for s in idle:
            s.close()

    def connections(self, server):
        """500 that do nothing; then 200 that all want something."""
        idle = []
        for _ in range(500):
            with contextlib.suppress(OSError):
                idle.append(connected(server, 5))
        began = time.time()
        r = None
        with contextlib.suppress(OSError):
            r = server.ask("/v1/thumbnail", SMALL, self.good, timeout=60)
        self.report.check(r is None or r.status in (200, 503), f"connections: with 500 idle: {r and r.words()}")
        print(f"connections: {len(idle)} idle, another: {r.status if r else 'closed'} after {time.time() - began:.1f} s")
        for s in idle:
            s.close()
        time.sleep(1)
        def one(_):
            try:
                return server.ask("/v1/thumbnail", SMALL, self.good).status
            except OSError:
                return 0
        with concurrent.futures.ThreadPoolExecutor(200) as pool:
            told = list(pool.map(one, range(200)))
        told = {s: told.count(s) for s in sorted(set(told))}
        print(f"connections: 200 at the same moment: {told}")
        self.report.check(set(told) <= {0, 200, 503} and told.get(200, 0) >= 64, f"connections: 200 at the same moment: {told}")

    def disk(self, _):
        """A work folder of 60 MB."""
        run = ["--tmpfs", f"/work:size=60m,mode=0700,uid={os.getuid()},gid={os.getgid()}"]
        with Server(self.a.program, image=self.a.image or "debian:13-slim", run=run) as server:
            told = {}
            noise = os.urandom(1 << 20) * 50
            for name, query, body in (("50 MB that are no picture", SMALL, noise), ("80 MB", SMALL, noise + noise[:30 << 20]), ("a picture", SMALL, self.good),
                                      ("100 megapixels as BMP", {"format": "bmp"}, saved(photo(1000, 1000).resize((10000, 9900)), quality=50))):
                r = server.ask("/v1/convert" if "format" in query else "/v1/thumbnail", query, body)
                told[name] = r.words()[:160]
                self.report.check(r.status == 200 if name == "a picture" else r.status in (415, 503, 507), f"disk: {name}: {r.words()}")
            print("disk:", json.dumps(told, indent=1))
            with concurrent.futures.ThreadPoolExecutor(8) as pool:
                many = [r.status for r in pool.map(lambda _: server.ask("/v1/thumbnail", SMALL, noise[:20 << 20]), range(16))]
            self.report.check(set(many) <= {415, 503, 507}, f"disk: 16 of 20 MB: {many}")
            self.after(server, "disk")

    def memory(self, _):
        """The bombs and some changed files with 512 MB and 2 CPUs."""
        run = ["--memory", "512m", "--memory-swap", "512m", "--cpus", "2"]
        with Server(self.a.program, image=self.a.image or "debian:13-slim", run=run) as server:
            self.files(server, "bombs", bombs(), 4)
            self.files(server, "changed", changed(self.a.seed + 1, self.a.tries // 4), 8)
            events = server.cgroup("memory.events")
            self.report.check(not events["oom_kill"], f"memory: the system has killed {events['oom_kill']}")
            print(f"memory: most {server.cgroup('memory.peak') / 1e6:.0f} MB, {events}")
            self.after(server, "memory")


PARTS = ("clients", "connections", "changed", "bombs", "disk", "memory")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("program")
    p.add_argument("--image", help="run the server in a container of this system")
    p.add_argument("--tries", type=int, default=600, help="how many changed fixtures")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--only", nargs="+", choices=PARTS, default=PARTS)
    p.add_argument("--keep", help="where files are put that broke something")
    a = p.parse_args()
    report = Report()
    parts = Parts(a, report)
    for part in a.only:
        print(f"== {part}", flush=True)
        if part in ("disk", "memory"):
            getattr(parts, part)(None)
            continue
        with Server(a.program, image=a.image) as server:
            getattr(parts, part)(server)
            parts.after(server, part)
    return report.end()


if __name__ == "__main__":
    sys.exit(main())
