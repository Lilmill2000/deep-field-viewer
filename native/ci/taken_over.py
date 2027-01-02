"""A review's tool: what a picture that has taken its worker over can do to the rest of the
server, and what a client with the token can. It reports; it doesn't judge.

    cargo build --release -p dfv_server --example taken_over
    python3 native/ci/taken_over.py target/release/examples/taken_over [--only NAME ...]

`threads`, `disk` and `facts` start containers of debian:13-slim with the line of docs/SERVER.md.
"""
import argparse
import concurrent.futures
import json
import os
import signal
import socket
import subprocess
import time

from serving import TOKEN, Server, photo, saved

IMAGE = "debian:13-slim"
SMALL = {"width": 64, "height": 64}


def order(*words):
    return ("HOSTILE " + " ".join(map(str, words)) + "\n").encode()


def later(pool, server, body, path="/v1/thumbnail", query=SMALL):
    job = pool.submit(lambda: server.ask(path, query, body))
    time.sleep(1.5)
    return job


def tries(server, n, good, seconds=100):
    """`n` honest thumbnails, one after another: how many came out, the slowest, and what the others got."""
    well, slowest, bad = 0, 0, {}
    for _ in range(n):
        t = time.time()
        try:
            r = server.ask("/v1/thumbnail", SMALL, good, timeout=seconds)
            what = None if r.status == 200 else json.loads(r.body)["error"]["code"]
        except OSError as e:
            what = type(e).__name__
        except Exception as e:
            what = type(e).__name__
        slowest = max(slowest, time.time() - t)
        if what is None:
            well += 1
        else:
            bad[what] = bad.get(what, 0) + 1
    return f"{well} of {n} honest thumbnails, the slowest {slowest:.1f} s, else {bad}"


def rss(pid):
    with open(f"/proc/{pid}/status") as f:
        return next(int(line.split()[1]) // 1024 for line in f if line.startswith("VmRSS"))


class Parts:
    def __init__(self, program):
        self.program, self.good = program, saved(photo(600, 400))

    def container(self, *options, run=(), cpus=4):
        return Server(self.program, *options, image=IMAGE, run=["--memory", "2g", "--memory-swap", "2g", "--cpus", cpus, *run])

    def threads(self):
        for busy in ("", "busy"):
            with self.container(cpus=2) as s, concurrent.futures.ThreadPoolExecutor(4) as pool:
                print("before:", tries(s, 10, self.good))
                job = later(pool, s, order("threads", 15, busy))
                print(f"while one worker has all the threads it can get ({busy or 'asleep'}):", tries(s, 10, self.good, 20))
                try:
                    print("it said:", job.result().body)
                except Exception as e:
                    print("its own client got:", repr(e))
                print("log:", s.log()[-300:])
                print("after:", tries(s, 10, self.good))

    def alone(self):
        with Server(self.program, "--jobs", "8", "--memory", "8G", "--timeout", "20", "--queue-timeout", "10") as s, concurrent.futures.ThreadPoolExecutor(9) as pool:
            print("jobs:", s.status()["jobs"], "| before:", tries(s, 10, self.good))
            began = time.time()
            job = later(pool, s, order("alone"))
            print("one picture that says it needs all memory, --timeout 20, --queue-timeout 10:", tries(s, 3, self.good))
            job.result()
            print(f"over after {time.time() - began:.1f} s")

    def drawing(self):
        """The same with no worker taken over: a drawing that is too large for a look and slow to draw."""
        shapes = "".join(f'<path d="M{n % 97} {n % 91}l5 5l-3 9z"/>' for n in range(200_000))
        blurs = '<filter id="f" x="-9" y="-9" width="99" height="99">' + '<feGaussianBlur stdDeviation="900"/>' * 3000 + "</filter>"
        svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="9000" height="9000">{blurs}{shapes}<rect width="9000" height="9000" filter="url(#f)"/></svg>'.encode()
        with Server(self.program, "--jobs", "8", "--memory", "8G") as s, concurrent.futures.ThreadPoolExecutor(1) as pool:
            began = time.time()
            job = later(pool, s, svg)
            time.sleep(5)
            print(f"beside a drawing of {len(svg):,} bytes, with the usual times:", tries(s, 3, self.good))
            print(f"the drawing: {job.result().words()} after {time.time() - began:.0f} s")
            print("log:", s.log()[-500:])

    def looks(self):
        with Server(self.program, "--jobs", "8", "--memory", "8G", "--timeout", "20", "--queue-timeout", "10") as s, concurrent.futures.ThreadPoolExecutor(9) as pool:
            for n in (1, 2):
                jobs = [later(pool, s, order("looks")) for _ in range(n)]
                print(f"{n} of 8 places taken by a picture whose look doesn't end:", tries(s, 2, self.good))
                [j.result() for j in jobs]

    def files(self):
        with Server(self.program, "--timeout", "60") as s, concurrent.futures.ThreadPoolExecutor(2) as pool:
            before, began = rss(s.pid), time.time()
            job = pool.submit(lambda: s.ask("/v1/thumbnail", SMALL, order("files", 50)))
            most, gone = before, None
            while not job.done():
                most = max(most, rss(s.pid))
                if gone is None and time.time() - began > 51 and len(s.children()) <= 2:
                    gone = time.time()
                time.sleep(0.2)
            print(f"{job.result().body[:200]}: answered after {time.time() - began:.0f} s (--timeout 60); the server had {before} MB before and {most} MB at the most")

    def disk(self):
        with self.container(run=["--tmpfs", f"/work:uid={os.getuid()},mode=700,size=1500m"]) as s, concurrent.futures.ThreadPoolExecutor(2) as pool:
            print("before:", tries(s, 10, self.good))
            job = later(pool, s, order("disk", 15))
            print("while a picture that is only looked at holds the whole disk:", tries(s, 10, self.good))
            print("it said:", job.result().body)
            print("log:", "\n".join(s.log().splitlines()[-14:]))

    def memory(self):
        with Server(self.program, "--memory", "256M") as s:
            for how in ("private", "shared"):
                print(how, s.ask("/v1/thumbnail", SMALL, order("memory", 6000, how)).body)

    def killed(self):
        """More than the container has: who is killed for it?"""
        for name, run, body in (("memory", [], order("memory", 6000, "shared")), ("files in a tmpfs, as docs/SERVER.md has it", ["--tmpfs", f"/work:uid={os.getuid()},mode=700"], order("disk", 5))):
            with self.container(run=run) as s, concurrent.futures.ThreadPoolExecutor(1) as pool:
                job = later(pool, s, body)
                beside = tries(s, 5, self.good)
                try:
                    said = job.result().words()
                except Exception as e:
                    said = repr(e)
                print(f"{name}: {said}; beside it {beside}; the server lives: {s.alive()}", s.cgroup("memory.events") if s.alive() else s.log()[-300:])

    def says(self):
        with Server(self.program) as s:
            for name in ("unauthorized", "forbidden", "no_such_address", "busy", "bad_request", "too_large"):
                r = s.ask("/v1/thumbnail", SMALL, order("fault", name))
                print("a worker says", name, "->", r.status, {k: v for k, v in r.headers.items() if k in ("www-authenticate", "retry-after")})
            for kind in ("image/svg+xml", "application/pdf", "application/json"):
                r = s.ask("/v1/thumbnail", {**SMALL, "format": "jpeg"}, order("type", kind))
                print("asked for jpeg, the worker says", kind, "->", r.status, r.kind, r.body[:80])

    def facts(self):
        with self.container(cpus=2) as s, concurrent.futures.ThreadPoolExecutor(8) as pool:
            for n in (20_000, 40_000, 80_000):
                t = time.time()
                r = s.ask("/info", None, order("facts", n))
                print(f"/info with {n} names: {r.status} after {time.time() - t:.1f} s")
            jobs = [pool.submit(lambda: s.ask("/info", None, order("facts", 400_000), timeout=3)) for _ in range(4)]
            time.sleep(6)
            print("4 clients of 400,000 names have gone; status:", s.status(), "| workers:", s.children())
            t = s.cgroup("cpu.stat")["usage_usec"]
            time.sleep(20)
            print(f"and for 20 s from then the server works on with {(s.cgroup('cpu.stat')['usage_usec'] - t) / 2e7:.2f} processors")
            print(tries(s, 5, self.good))
            del jobs

    def read(self):
        with Server(self.program) as s:
            paths = ["/proc/self/net/tcp", "/proc/self/net/route", "/proc/self/net/arp", "/proc/self/net/unix", "/proc/self/mountinfo", "/proc/self/cgroup", "/etc/passwd",
                     os.path.expanduser("~/.ssh"), os.path.expanduser("~/.bashrc"), "/etc/shadow"]
            print(s.ask("/v1/thumbnail", SMALL, order("read", *paths)).body.decode("utf-8", "replace"))

    def token(self):
        """Without Landlock: the token of the container's own health check."""
        profile = os.path.join(os.environ.get("TMPDIR", "/tmp"), "no-landlock.json")
        with open(profile, "w") as f:
            json.dump({"defaultAction": "SCMP_ACT_ALLOW", "syscalls": [{"names": ["landlock_create_ruleset"], "action": "SCMP_ACT_ERRNO", "errnoRet": 1}]}, f)
        with self.container("--allow-weaker-sandbox", run=["--security-opt", "seccomp=" + profile]) as s, concurrent.futures.ThreadPoolExecutor(1) as pool:
            print("sandbox:", s.status()["sandbox"])
            job = later(pool, s, order("hunt", 30))
            t, n = time.time(), 0
            while not job.done():
                subprocess.run(["docker", "exec", s.name, "/dfv-server", "check", "--listen", "127.0.0.1:8790"], capture_output=True)
                n += 1
            print(f"after {n} health checks and {time.time() - t:.1f} s:", job.result().body)

    # -- Clients that have the token

    def head(self, path, *lines):
        return "\r\n".join([f"POST {path} HTTP/1.1", "Host: x", "Authorization: Bearer " + TOKEN, *lines, "", ""]).encode()

    def places(self):
        """Uploads that don't come take the places in line, and the room on the disk."""
        with Server(self.program) as s:
            def hold(n, length):
                all = []
                for _ in range(n):
                    c = socket.create_connection(("127.0.0.1", s.port))
                    c.sendall(self.head("/v1/thumbnail?width=64", f"Content-Length: {length}"))
                    all.append(c)
                time.sleep(1)
                return all
            held, gone = hold(64, 1000), set()
            t = time.time()
            while time.time() - t < 70:
                time.sleep(20)
                for c in held:
                    try:
                        c.sendall(b"x")
                    except OSError:
                        gone.add(c)
            print("64 connections that send one byte every 20 s, after 70 s:", s.status()["waiting"], "wait,", len(gone), "were ended;", tries(s, 3, self.good))
            [c.close() for c in held]
            time.sleep(1)
            held = hold(8, 256 << 20)
            print("8 that have announced 256 MB each and sent nothing:", tries(s, 3, self.good))
            [c.close() for c in held]

    def door(self):
        """Somebody without the token who only connects."""
        with Server(self.program) as s:
            held, told = [], {}
            until = time.time() + 30
            while time.time() < until:
                while len(held) < 160:
                    held.append((time.time(), socket.create_connection(("127.0.0.1", s.port))))
                held = [(t, c) for t, c in held if time.time() - t < 9.5 or c.close()]
                try:
                    r = s.ask("/v1/thumbnail", SMALL, self.good, timeout=5).status
                except Exception as e:
                    r = type(e).__name__
                told[r] = told.get(r, 0) + 1
                time.sleep(0.5)
            print("160 connections that say nothing, renewed every 9.5 s, for 30 s. An honest client got:", told)

    def readers(self):
        """An answer that is taken very slowly."""
        with Server(self.program) as s:
            big = saved(photo(6000, 4000))
            c = socket.socket()
            c.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
            c.connect(("127.0.0.1", s.port))
            c.sendall(self.head("/v1/convert?format=bmp", f"Content-Length: {len(big)}") + big)
            time.sleep(5)
            t, got = time.time(), 0
            while time.time() - t < 200:
                try:
                    some = len(c.recv(2048))
                except OSError:
                    some = 0
                if not some:
                    print(f"after {time.time() - t:.0f} s and {got} bytes taken it was ended")
                    return
                got += some
                time.sleep(1)
            # (What comes after the end of it is what the system had taken already.)
            with open("/proc/net/tcp") as f:
                here = [line.split() for line in f if line.split()[1].endswith(f":{s.port:04X}") and line.split()[3] != "0A"]
            print(f"after {time.time() - t:.0f} s and {got} bytes taken it is", "still served" if any(x[3] == "01" for x in here) else "over for the server", [x[3] for x in here])

    def stop(self):
        """What lies there when it was told to end with pictures at work."""
        s = Server(self.program)
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            job = later(pool, s, order("looks") + self.good)
            os.kill(s.pid, signal.SIGTERM)
            s.process.wait(15)
            found = subprocess.run(f"chmod -R u+rwx {s.folder}; find {s.folder} -type f -printf '%p %s bytes %m\n'", shell=True, capture_output=True, text=True).stdout
            print("after SIGTERM and an orderly end there is left:\n" + found)
            print("exit code", s.process.returncode, type(job.exception()).__name__)
        s.stop()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("program")
    p.add_argument("--only", nargs="*")
    a = p.parse_args()
    parts = Parts(a.program)
    for name in a.only or ["threads", "alone", "drawing", "looks", "files", "disk", "memory", "killed", "says", "facts", "read", "token", "door", "places", "readers", "stop"]:
        print(f"\n== {name}", flush=True)
        getattr(parts, name)()


main()
