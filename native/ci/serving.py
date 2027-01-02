"""What the server's tests have in common (server_imaginary, _all, _hostile, _speed): a
`dfv-server` started as a program or in a container, requests to it, and made-up photos.

Linux. Python's own library; `photo` and who compares pixels need Pillow and numpy.
"""
import contextlib
import http.client
import io
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.parse

TOKEN = "only-for-the-tests"
IMAGINARY = "ghcr.io/nextcloud-releases/aio-imaginary:latest"


class Answer:
    """An answer: `status`, `headers` (names in small letters), `body`, `ms`."""

    def __init__(self, status, headers, body, ms):
        self.status, self.headers, self.body, self.ms = status, headers, body, ms

    @property
    def size(self):
        return int(self.headers.get("image-width", 0)), int(self.headers.get("image-height", 0))

    @property
    def kind(self):
        return self.headers.get("content-type", "").split(";")[0]

    def words(self):
        """In a line."""
        if self.status == 200:
            return f"200 {self.kind} {self.size[0]}x{self.size[1]} {len(self.body)} bytes"
        return f"{self.status} {self.body[:300].decode('utf-8', 'replace')}"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def ask(port, path, query=None, body=None, headers=None, method=None, timeout=400):
    """One request. `query`: a dict, pairs, or the text as it is to be sent."""
    if query and not isinstance(query, str):
        query = urllib.parse.urlencode(query)
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    began = time.perf_counter()
    try:
        c.connect()
        c.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            c.request(method or ("GET" if body is None else "POST"), path + ("?" + query if query else ""), body, headers or {})
        except (BrokenPipeError, ConnectionResetError):
            pass    # refused before all of it was sent: the answer is there
        r = c.getresponse()
        data = r.read()
        return Answer(r.status, {k.lower(): v for k, v in r.getheaders()}, data, (time.perf_counter() - began) * 1e3)
    finally:
        c.close()


def docker(*a, check=True):
    return subprocess.run(["docker", *a], check=check, capture_output=True, text=True).stdout.strip()


def remove(folder):
    """With what the server lets nobody list: its spool has mode 300."""
    for at, names, _ in os.walk(folder):
        for name in names:
            with contextlib.suppress(OSError):
                os.chmod(os.path.join(at, name), 0o700)
    shutil.rmtree(folder, ignore_errors=True)


class Running:
    """A server that runs: `port`, `pid` (its first process), `name` if in a container."""

    name = pid = process = folder = None
    token = TOKEN

    def ask(self, path, query=None, body=None, headers=None, **more):
        return ask(self.port, path, query, body, {"Authorization": "Bearer " + self.token, **(headers or {})}, **more)

    def wait(self, path="/health", seconds=30):
        until = time.time() + seconds
        while time.time() < until:
            if self.process and self.process.poll() is not None:
                break
            with contextlib.suppress(OSError, http.client.HTTPException):
                if self.ask(path, timeout=2).status == 200:
                    return self
            time.sleep(0.05)
        words = self.log()
        self.stop()
        raise SystemExit(f"The server doesn't answer. It said:\n{words}")

    def log(self):
        if self.name:
            r = subprocess.run(["docker", "logs", self.name], capture_output=True, text=True, errors="replace")
            return r.stdout + r.stderr
        with open(self.log_file, errors="replace") as f:
            return f.read()

    def alive(self):
        if self.name:
            return docker("inspect", "-f", "{{.State.Running}}", self.name, check=False) == "true"
        return self.process.poll() is None

    def children(self):
        """The workers there are."""
        r = subprocess.run(["ps", "-o", "pid=", "--ppid", str(self.pid)], capture_output=True, text=True)
        return [int(n) for n in r.stdout.split()]

    def cgroup(self, file):
        """One of the container's numbers, as a dict or one number."""
        with open(f"/proc/{self.pid}/cgroup") as f:
            where = f.read().strip().split("::")[1]
        with open(f"/sys/fs/cgroup{where}/{file}") as f:
            text = f.read().split()
        return int(text[0]) if len(text) == 1 else dict(zip(text[::2], map(int, text[1::2])))

    def left(self):
        """Files with something in them that lie in the work folder."""
        found = []
        for at, _, names in os.walk(self.folder):
            for name in names:
                with contextlib.suppress(OSError):
                    path = os.path.join(at, name)
                    if os.lstat(path).st_size:
                        found.append(os.path.relpath(path, self.folder))
        return found

    def stop(self):
        if self.name:
            docker("rm", "-f", "-v", self.name, check=False)
        elif self.process and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(12)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        if self.folder:
            remove(self.folder)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.stop()


class Server(Running):
    """Ours: `program` with `options`. In a container if `image` is given: one that holds
    only a system, the program is put in. `run`: more for `docker run`."""

    def __init__(self, program, *options, image=None, run=(), env=None, where=None):
        self.port = free_port()
        self.folder = tempfile.mkdtemp(prefix="dfv-server-test-", dir=where or "/var/tmp")
        program = os.path.abspath(program)
        work = os.path.join(self.folder, "work")
        os.mkdir(work, 0o700)
        if image:
            self.name = f"dfv-server-test-{os.getpid()}-{self.port}"
            named = [x for k, v in (env or {}).items() for x in ("-e", f"{k}={v}")]
            mount = [] if any("/work" in str(a) for a in run) else ["-v", f"{work}:/work"]
            docker("run", "-d", "--name", self.name, "--user", f"{os.getuid()}:{os.getgid()}", "--read-only", "--cap-drop", "ALL",
                   "--security-opt", "no-new-privileges", "--pids-limit", "512", "-p", f"127.0.0.1:{self.port}:8790",
                   "-e", "DFV_SERVER_TOKEN=" + TOKEN, *named, *mount, *map(str, run), "-v", f"{program}:/dfv-server:ro",
                   "--entrypoint", "/dfv-server", image, "--listen", "0.0.0.0:8790", "--work", "/work", *map(str, options))
            self.pid = int(docker("inspect", "-f", "{{.State.Pid}}", self.name))
        else:
            self.log_file = os.path.join(self.folder, "log")
            with open(self.log_file, "wb") as log:
                self.process = subprocess.Popen([program, "--listen", f"127.0.0.1:{self.port}", "--work", work, *map(str, options)],
                                                env={**os.environ, "DFV_SERVER_TOKEN": TOKEN, **(env or {})}, stdout=log, stderr=log)
            self.pid = self.process.pid
        self.folder, self.above = (work, self.folder)
        self.wait()

    def status(self):
        return json.loads(self.ask("/v1/status").body)

    def quiet(self, seconds=15):
        """Waits until nobody is at work; whether that came."""
        until = time.time() + seconds
        while time.time() < until:
            s = self.status()
            if not s["working"] and not s["waiting"]:
                return True
            time.sleep(0.1)
        return False

    def stop(self):
        super().stop()
        if hasattr(self, "above"):
            remove(self.above)


class Imaginary(Running):
    """The real one, as Nextcloud AIO runs it."""

    def __init__(self, run=(), key=TOKEN):
        self.port, self.token = free_port(), key
        self.name = f"dfv-imaginary-test-{os.getpid()}-{self.port}"
        docker("run", "-d", "--name", self.name, "-e", f"IMAGINARY_SECRET={key}", "-p", f"127.0.0.1:{self.port}:9000", *map(str, run), IMAGINARY)
        self.pid = int(docker("inspect", "-f", "{{.State.Pid}}", self.name))
        self.wait()

    def ask(self, path, query=None, body=None, headers=None, **more):
        return ask(self.port, path, query, body, {"API-Key": self.token, **(headers or {})}, **more)


def photo(width, height, seed=1):
    """Something like a photo, the same each time: soft and sharp shapes, and noise."""
    import numpy as np
    from PIL import Image, ImageDraw
    at = np.random.default_rng(seed)
    small = Image.fromarray(at.integers(20, 236, (5, 7, 3), np.uint8)).resize((width // 4 + 1, height // 4 + 1), Image.BICUBIC)
    fine = Image.fromarray(at.integers(88, 168, (height // 12 + 1, width // 12 + 1, 3), np.uint8)).resize(small.size, Image.BICUBIC)
    a = np.asarray(small, np.int16) + (np.asarray(fine, np.int16) - 128)
    small = Image.fromarray(np.clip(a, 0, 255).astype(np.uint8))
    draw = ImageDraw.Draw(small)
    for _ in range(40):
        x, y, r = int(at.integers(0, small.width)), int(at.integers(0, small.height)), int(at.integers(2, max(3, small.width // 12)))
        colour = tuple(int(c) for c in at.integers(0, 256, 3))
        (draw.ellipse if at.integers(2) else draw.rectangle)((x - r, y - r // 2, x + r, y + r // 2), colour)
    picture = np.asarray(small.resize((width, height), Image.BICUBIC), np.int16)
    grain = at.integers(-5, 6, (height, width, 1), np.int8)
    return Image.fromarray(np.clip(picture + grain, 0, 255).astype(np.uint8))


def saved(picture, kind="JPEG", turn=None, **more):
    """Its bytes as a file. `turn`: the EXIF orientation that is written."""
    from PIL import Image
    if turn:
        exif = Image.Exif()
        exif[0x112] = turn
        more["exif"] = exif
    if kind == "JPEG":
        more = {"quality": 92, "subsampling": 2, **more}
    f = io.BytesIO()
    picture.save(f, kind, **more)
    return f.getvalue()


def decibels(a, b):
    """How near two pictures of one size are (PSNR of their RGB)."""
    import numpy as np
    a, b = (np.asarray(x.convert("RGB"), np.float32) for x in (a, b))
    error = float(((a - b) ** 2).mean())
    return 99.0 if error == 0 else float(10 * np.log10(65025 / error))


class Report:
    """Counts what was right and keeps what wasn't."""

    def __init__(self):
        self.good, self.bad = 0, []

    def check(self, right, what):
        if right:
            self.good += 1
        else:
            self.bad.append(what)
            print("FAILED", what, flush=True)
        return right

    def end(self):
        """What a program ends with."""
        print(f"{self.good} right, {len(self.bad)} wrong", flush=True)
        return 1 if self.bad else 0
