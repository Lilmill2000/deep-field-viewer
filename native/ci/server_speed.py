"""How fast and how small `dfv-server` is, beside the real Imaginary: the goals G1 to G6
of ENGINE_DESIGN 2, in 10 minutes at most.

    python3 native/ci/server_speed.py PROGRAM [--cpus 2,4] [--minutes 10] [--only G1 ...]

Needs Docker, Pillow and numpy. Both run in containers held to the same 2 CPUs and 2 GB,
warm, and get the same requests by turns (Imaginary's own addresses, JPEG at quality 80
unless said); the client runs on other CPUs. What is compared is the median; the least is
told too. The pictures are made here, the same each time. Ends with 1 when a goal isn't
reached. HEIC isn't measured: there is none without a decoder, and no claim.
"""
import argparse
import collections
import concurrent.futures
import json
import os
import statistics
import sys
import time

from PIL import Image

from serving import Imaginary, Report, Server, photo, saved

SYSTEM = "debian:13-slim"
MB = 1 << 20


def fit(side, kind="jpeg", turned=False):
    """As Nextcloud's provider asks."""
    last = {"operation": "fit", "params": {"width": side, "height": side, "stripmeta": "true", "type": kind, "norotation": "true", "quality": "80"}}
    return {"operations": json.dumps([{"operation": "autorotate"}] * turned + [last])}


def table():
    """(name, file, whether it lies on its side)"""
    camera = photo(5202, 3464, 11)
    phone = camera.resize((4032, 3024), Image.BICUBIC)
    web = camera.resize((2400, 1600), Image.LANCZOS)
    return [
        ("JPEG", saved(camera), False),
        ("JPEG, phone", saved(phone, quality=85), False),
        ("JPEG, turned", saved(camera, turn=6), True),
        ("JPEG, progressive", saved(phone, progressive=True), False),
        ("PNG", saved(phone, "PNG", compress_level=6), False),
        ("GIF", saved(phone.quantize(256), "GIF"), False),
        ("TIFF", saved(phone, "TIFF", compression="tiff_lzw"), False),
        ("WebP", saved(phone, "WEBP", quality=85, method=2), False),
        ("JPEG, small", saved(web, quality=85), False),
    ]


class Speed:
    def __init__(self, a, report):
        self.a, self.report, self.ends = a, report, time.time() + a.minutes * 60 - 20
        self.held = ["--cpuset-cpus", a.cpus, "--memory", "2g", "--memory-swap", "2g"]
        self.results = []

    def goal(self, name, value, most, unit="x", told=""):
        right = value <= most
        self.results.append((name, value, most, unit, right, told))
        self.report.check(right, f"{name}: {value:.2f} {unit}, the goal is {most} {told}")

    def turns(self, work, runs, seconds):
        """`work(server)` by turns on ours and the real one: how long each took, in ms.
        At least 3 runs, then until `runs` or the time for it is up."""
        took = {self.ours: [], self.real: []}
        for server in took:
            work(server)        # (once to warm up)
        until = min(time.time() + seconds, self.ends)
        while len(took[self.real]) < runs and (time.time() < until or len(took[self.real]) < 3):
            pair = list(took)
            for server in pair if len(took[self.real]) % 2 else pair[::-1]:
                began = time.perf_counter()
                work(server)
                took[server].append((time.perf_counter() - began) * 1e3)
        ours, real = (took[s] for s in (self.ours, self.real))
        ratio = statistics.median(ours) / statistics.median(real)
        told = f"{statistics.median(ours):7.1f} ms, Imaginary {statistics.median(real):7.1f} (least {min(ours):.1f} and {min(real):.1f}, {len(ours)} runs)"
        return ratio, told

    def post(self, server, query, body):
        r = server.ask("/pipeline", query, body)
        if r.status != 200:
            raise SystemExit(f"{type(server).__name__}: {r.words()}")
        return r

    def many(self, photos, side, clients, runs, seconds):
        def work(server):
            with concurrent.futures.ThreadPoolExecutor(clients) as pool:
                list(pool.map(lambda body: self.post(server, fit(side), body), photos))
        return self.turns(work, runs, seconds)

    def compared(self, want):
        if not want & {"G1", "G2", "G3", "G4"}:
            return
        with Server(self.a.program, image=SYSTEM, run=self.held) as self.ours, Imaginary(run=self.held) as self.real:
            photos = [saved(photo(5202, 3464, seed)) for seed in range(20, 24)] * 5
            print(f"20 photos of 18 megapixels, {sum(map(len, photos)) / 20e6:.1f} MB each", flush=True)
            for clients in (2, 4):
                if "G1" in want:
                    ratio, told = self.many(photos, 256, clients, 9, 30)
                    print(f"  to 256, {clients} clients: {ratio:.2f} x  {told}", flush=True)
                    self.goal(f"G1, 20 photos to 256 px, {clients} clients", ratio, 0.9)
            if "G3" in want:
                ratio, told = self.many(photos, 2048, 4, 9, 50)
                print(f"  to 2048, 4 clients: {ratio:.2f} x  {told}", flush=True)
                self.goal("G3, 20 photos to 2048 px, 4 clients", ratio, 1.05)
            files = table()
            for goal, side, kind, most in (("G2", 2048, "jpeg", 0.75), ("G4", 256, "jpeg", 1.1), ("G4", 256, "webp", 1.1)):
                if goal not in want:
                    continue
                print(f"{goal}: to {side} px as {kind}", flush=True)
                for name, body, turned in files:
                    if goal == "G2" and name not in ("JPEG", "JPEG, turned", "PNG", "GIF", "TIFF", "WebP"):
                        continue
                    query = fit(side, kind, turned)
                    sizes = [self.post(s, query, body) for s in (self.ours, self.real)]
                    self.report.check(sizes[0].size == sizes[1].size, f"{name}: {sizes[0].size} and {sizes[1].size}")
                    ratio, told = self.turns(lambda server: self.post(server, query, body), 9, 12)
                    print(f"  {name:18} {ratio:.2f} x  {told}, {len(sizes[0].body):,} and {len(sizes[1].body):,} bytes", flush=True)
                    # (Section 14: WebP to WebP may be at 1.2.)
                    self.goal(f"{goal}, {name} to {side} px, {kind}", ratio, 1.2 if (name, kind) == ("WebP", "webp") else most)

    def overhead(self):
        """G5: what a request costs beside the engine's own work."""
        body = saved(photo(64, 64))
        with Server(self.a.program, image=SYSTEM, run=self.held) as server:
            took, whole = [], []
            for _ in range(60):
                r = server.ask("/v1/thumbnail", {"width": 32, "height": 32}, body)
                times = {part.split(";")[0].strip(): float(part.split("dur=")[1]) for part in r.headers["server-timing"].split(",")}
                whole.append(r.ms)
                took.append(r.ms - times.get("look", 0) - times.get("work", 0))
                time.sleep(0.03)    # (the next worker starts in the meantime, as between two people's requests)
            quick = []
            for _ in range(60):
                quick.append(server.ask("/v1/thumbnail", {"width": 32, "height": 32}, body).ms)
        print(f"G5: 64 x 64 JPEG: whole {statistics.median(whole):.2f} ms, without the engine {statistics.median(took):.2f} (least {min(took):.2f}); one right after the other {statistics.median(quick):.2f}")
        self.goal("G5, a request beside the engine's work", statistics.median(took), 3, "ms")

    def memory(self):
        """G6: idle; and 512 MB for 200 requests."""
        with Server(self.a.program, image=SYSTEM, run=self.held) as server:
            for _ in range(5):
                server.ask("/v1/thumbnail", {"width": 99}, saved(photo(900, 600)))
            server.quiet()
            time.sleep(1.5)
            # (Without the files that the kernel keeps in memory as long as there is room.)
            stat = server.cgroup("memory.stat")
            own = (stat["anon"] + stat["kernel"] + stat["shmem"]) / MB
            print(f"G6: idle {own:.1f} MB ({stat['anon'] / MB:.1f} of its own, {stat['kernel'] / MB:.1f} the kernel's for it; files kept {stat['file'] / MB:.1f})")
            self.goal("G6, idle", own, 40, "MB")
        bodies = [body for _, body, _ in table()]
        mixed = []
        for n in range(200):
            body = bodies[n % len(bodies)]
            mixed.append([("/v1/thumbnail", {"width": 256, "height": 256}), ("/v1/thumbnail", {"width": 2048, "height": 2048, "format": "webp"}), ("/v1/info", {}),
                          ("/v1/thumbnail", {"width": 512, "height": 512, "fit": "cover"}), ("/v1/convert", {"format": "jpeg", "width": 3000})][n % 5] + (body,))
        small = ["--cpuset-cpus", self.a.cpus, "--memory", "512m", "--memory-swap", "512m"]
        with Server(self.a.program, image=SYSTEM, run=small) as server:
            def one(request):
                route, query, body = request
                try:
                    return server.ask(route, query, body).status
                except OSError:
                    return 0
            for clients, requests, fine in ((8, mixed, {200}), (64, mixed[:64], {200, 503})):
                began = time.time()
                with concurrent.futures.ThreadPoolExecutor(clients) as pool:
                    told = collections.Counter(pool.map(one, requests))
                events = server.cgroup("memory.events")
                print(f"G6: 512 MB, {len(requests)} requests of {clients} clients: {dict(told)} in {time.time() - began:.1f} s, most {server.cgroup('memory.peak') / MB:.0f} MB, killed {events['oom_kill']}", flush=True)
                self.report.check(set(told) <= fine, f"G6: {clients} clients with 512 MB: {dict(told)}")
                self.report.check(not events["oom_kill"] and server.alive(), f"G6: {clients} clients with 512 MB: the system killed {events['oom_kill']}")


def two_cores():
    """Two CPUs that aren't halves of one core, not the first."""
    for n in range(2, os.cpu_count()):
        with open(f"/sys/devices/system/cpu/cpu{n}/topology/thread_siblings_list") as f:
            first = int(f.read().replace("-", ",").split(",")[0])
        if first == n:
            for m in range(n + 1, os.cpu_count()):
                with open(f"/sys/devices/system/cpu/cpu{m}/topology/thread_siblings_list") as f:
                    if int(f.read().replace("-", ",").split(",")[0]) == m:
                        return f"{n},{m}"
    return "0,1"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("program")
    p.add_argument("--cpus", default=two_cores(), help="the two that both are held to")
    p.add_argument("--minutes", type=float, default=10)
    p.add_argument("--only", nargs="+", default=["G1", "G2", "G3", "G4", "G5", "G6"])
    a = p.parse_args()
    held = {int(n) for n in a.cpus.split(",")}
    if len(others := os.sched_getaffinity(0) - held) >= 2:
        os.sched_setaffinity(0, others)
    began, report, want = time.time(), Report(), set(a.only)
    speed = Speed(a, report)
    with open("/proc/loadavg") as f:
        print(f"CPUs {a.cpus}; load {f.read().split()[0]} before")
    speed.compared(want)
    if "G5" in want:
        speed.overhead()
    if "G6" in want:
        speed.memory()
    print(f"\n{(time.time() - began) / 60:.1f} minutes, load {os.getloadavg()[0]:.1f}")
    for name, value, most, unit, right, _ in speed.results:
        print(f"  {'ok    ' if right else 'FAILED'} {name}: {value:.2f} {unit} (goal {most})")
    return report.end()


if __name__ == "__main__":
    sys.exit(main())
