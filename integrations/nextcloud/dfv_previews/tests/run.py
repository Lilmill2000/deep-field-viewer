#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2027 Lilmill2000
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The app's tests, in Nextcloud containers of their own. Needs Docker and Python 3.11, nothing else.

With the stand-in for dfv-server (`--dfv`: the Linux program of Deep Field Viewer, which does its work):

    python run.py --pictures FOLDER --dfv PROGRAM

With a real dfv-server, whose address is the argument. The containers have to reach it: a server on
this machine is http://host.docker.internal:8790 if it listens on more than 127.0.0.1; for one in a
container say --join NAME, and it is http://NAME:8790.

    DFV_SERVER_TOKEN=... python run.py --pictures FOLDER http://host.docker.internal:8790

FOLDER comes from make_pictures.py. `--images` names the Nextcloud images (default: the newest 34 and
35 with Apache, and 35 with php-fpm and nginx, as AIO has it). `--viewer` also opens the pictures in a
browser without a window (a container with Playwright, about 2 GB to fetch). Everything that was started
is removed at the end, with its volumes; `--keep` leaves it. Exit code 1 if anything failed.
"""
import argparse
import json
import os
import re
import secrets
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from base64 import b64encode
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
APP = HERE.parent
RUN = "dfvtest-" + secrets.token_hex(3)
PLAYWRIGHT = "1.66.1"
TARGETS = {"jpg": "image/jpeg", "png": "image/png", "webp": "image/webp", "avif": "image/avif", "tiff": "image/tiff"}
COMMON = {"jpg", "png", "gif", "webp", "bmp", "tiff"}
NGINX = """events {}
http {
  include mime.types; types { text/javascript mjs; }
  server {
    listen 80; root /var/www/html; client_max_body_size 1G; index index.php;
    location ~ \\.php(?:$|/) {
      fastcgi_split_path_info ^(.+?\\.php)(/.*)$; set $p $fastcgi_path_info; try_files $fastcgi_script_name =404;
      include fastcgi_params; fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name; fastcgi_param PATH_INFO $p;
      fastcgi_param front_controller_active true; fastcgi_param modHeadersAvailable true; fastcgi_pass %s:9000; fastcgi_read_timeout 600;
    }
    location ~ \\.(?:css|js|mjs|svg|png|woff2?|json|map|wasm)$ { try_files $uri /index.php$request_uri; }
    location /remote { return 301 /remote.php$request_uri; }
    location / { rewrite ^/(?!index|remote|public|cron|core/ajax|status|ocs|updater) /index.php$request_uri; try_files $uri $uri/ /index.php$request_uri; }
  }
}
"""


def docker(*args, check=True, give=None):
    text = give is None or isinstance(give, str)
    done = subprocess.run(["docker", *args], capture_output=True, input=give, text=text, errors="replace" if text else None)
    if check and done.returncode:
        raise RuntimeError(f"docker {' '.join(args)[:200]}: {(done.stderr or done.stdout)[-1500:]}")
    return done.stdout if isinstance(done.stdout, str) else done.stdout.decode("utf-8", "replace")


def size_of(data):
    """Kind, width and height of a JPEG, PNG or WebP."""
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return "png", *struct.unpack(">II", data[16:24])
    if data[:2] == b"\xff\xd8":
        at = 2
        while at + 9 < len(data):
            kind, length = data[at + 1], struct.unpack(">H", data[at + 2:at + 4])[0]
            if 0xC0 <= kind <= 0xCF and kind not in (0xC4, 0xC8, 0xCC):
                height, width = struct.unpack(">HH", data[at + 5:at + 9])
                return "jpeg", width, height
            at += 2 + length
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        if data[12:16] == b"VP8 ":
            width, height = struct.unpack("<HH", data[26:30])
            return "webp", width & 0x3FFF, height & 0x3FFF
        if data[12:16] == b"VP8X":
            return "webp", 1 + int.from_bytes(data[24:27], "little"), 1 + int.from_bytes(data[27:30], "little")
        bits = int.from_bytes(data[21:25], "little")
        return "webp", 1 + (bits & 0x3FFF), 1 + (bits >> 14 & 0x3FFF)
    return "nothing known", 0, 0


class Server:
    """The dfv-server of one test run: the stand-in in a container, or the real one."""

    def __init__(self, args, name="standin", **env):
        self.real = args.server is not None
        self.token = os.environ.get("DFV_SERVER_TOKEN", "") if self.real else env.pop("token", secrets.token_hex(16))
        if self.real:
            self.url = args.server.rstrip("/")
            return
        self.name = f"{RUN}-{name}"
        self.url = f"http://{self.name}:8790"
        more = [x for k, v in env.items() for x in ("-e", f"{k}={v}") if k != "heic"]
        start = "exec python -u /standin.py /dfv"
        if env.get("heic"):
            start = "apt-get -qq update && apt-get -qq install -y libheif1 libheif-plugin-libde265 >/dev/null; " + start
        docker("create", "--name", self.name, "--label", RUN, "--network", RUN, "-e", f"DFV_SERVER_TOKEN={self.token}", *more, "python:3.13-slim", "sh", "-c", start)
        docker("cp", str(args.dfv), f"{self.name}:/dfv")
        docker("cp", str(HERE / "standin.py"), f"{self.name}:/standin.py")
        docker("start", self.name)

    def wait(self, nc):
        """Until it can be reached from Nextcloud."""
        for _ in range(60):
            if '"ok"' in nc.run("curl", "-s", "-m", "3", self.url + "/health", check=False):
                return
            time.sleep(1)
        raise RuntimeError(f"Nextcloud can't reach {self.url}")

    def seen(self):
        """What came in so far (the stand-in's only)."""
        return [json.loads(line) for line in docker("logs", self.name).splitlines() if line.startswith("{")]


class Nextcloud:
    def __init__(self, image, database):
        self.name = f"{RUN}-{re.sub(r'[^a-z0-9]+', '-', image)}"
        self.fpm = "fpm" in image
        self.password = secrets.token_hex(12)
        self.lines, self.failed, self.passed = [], 0, 0
        self.start(image, database)

    def start(self, image, database):
        env = {"NEXTCLOUD_ADMIN_USER": "admin", "NEXTCLOUD_ADMIN_PASSWORD": self.password, "NEXTCLOUD_TRUSTED_DOMAINS": f"localhost 127.0.0.1 {self.name} {self.name}-web"}
        secret = secrets.token_hex(12)
        if database == "sqlite":
            env["SQLITE_DATABASE"] = "nc"
        else:
            kind = {"postgres": "POSTGRES", "mariadb": "MYSQL"}[database]
            own = {f"{kind}_{k}": v for k, v in (("USER", "nc"), ("PASSWORD", secret), ("DB" if kind == "POSTGRES" else "DATABASE", "nc"))}
            extra = ["-e", "MARIADB_RANDOM_ROOT_PASSWORD=1"] if kind == "MYSQL" else []
            tag = {"postgres": "postgres:17-alpine", "mariadb": "mariadb:11.8"}[database]
            docker("run", "-d", "--name", f"{self.name}-db", "--label", RUN, "--network", RUN, *env_args(own), *extra, tag)
            env |= own | {f"{kind}_HOST": f"{self.name}-db"}
        ports = [] if self.fpm else ["-p", "127.0.0.1::80"]
        docker("run", "-d", "--name", self.name, "--label", RUN, "--network", RUN, "--add-host", "host.docker.internal:host-gateway", *ports, *env_args(env), f"nextcloud:{image}")
        web = self.name
        if self.fpm:
            web += "-web"
            docker("create", "--name", web, "--label", RUN, "--network", RUN, "-p", "127.0.0.1::80", "--volumes-from", self.name, "nginx:alpine")
            with tempfile.NamedTemporaryFile("w", suffix=".conf") as f:
                f.write(NGINX % self.name)
                f.flush()
                os.chmod(f.name, 0o644)
                docker("cp", f.name, f"{web}:/etc/nginx/nginx.conf")
            docker("start", web)
        self.web = web
        self.url = "http://127.0.0.1:" + docker("port", web, "80").split(":")[-1].strip()
        for _ in range(150):
            if "installed: true" in docker("exec", "-u", "www-data", self.name, "php", "occ", "status", check=False):
                break
            time.sleep(2)
        else:
            raise RuntimeError(f"{image} isn't installed after 5 minutes: " + docker("logs", "--tail", "20", self.name))
        self.occ("config:system:set", "loglevel", "--value=1", "--type=integer")
        self.occ("background:cron")
        if not self.soon(self.answers):
            raise RuntimeError(f"{image} is installed, but its web server doesn't answer")
        self.version = re.search(r"versionstring: (\S+)", self.occ("status"))[1]

    # --- doing things ---
    def answers(self):
        try:
            return self.http("GET", "/status.php", user=False, timeout=10)[0] == 200
        except OSError:  # Apache starts a moment after the installation is done
            return False

    def run(self, *args, check=True):
        return docker("exec", "-u", "www-data", self.name, *args, check=check)

    def occ(self, *args, check=True):
        return self.run("php", "occ", *args, check=check)

    def php(self, code):
        """Runs code inside Nextcloud, with $user (the admin's folder) and what it prints given back."""
        return self.run("php", "-d", "memory_limit=1G", "-r", "chdir('/var/www/html'); require 'lib/base.php'; \\OC_App::loadApps(); "
                        "\\OC::$server->get(\\OCP\\IUserSession::class)->setUser(\\OC::$server->get(\\OCP\\IUserManager::class)->get('admin')); "
                        "$user = \\OC::$server->get(\\OCP\\Files\\IRootFolder::class)->getUserFolder('admin'); " + code)

    def http(self, method, path, data=None, headers=(), user=True, timeout=300):
        """Status, headers, body, seconds."""
        ask = urllib.request.Request(self.url + path, data=data, method=method, headers={"OCS-APIRequest": "true", **dict(headers)})
        if user:
            ask.add_header("Authorization", "Basic " + b64encode(f"admin:{self.password}".encode()).decode())
        start = time.monotonic()
        try:
            with urllib.request.urlopen(ask, timeout=timeout) as r:
                return r.status, r.headers, r.read(), time.monotonic() - start
        except urllib.error.HTTPError as e:
            return e.code, e.headers, e.read(), time.monotonic() - start

    def ocs(self, method, address, **data):
        status, _, body, _ = self.http(method, f"/ocs/v2.php/{address}{'&' if '?' in address else '?'}format=json", json.dumps(data).encode() if data else None,
                                       {"Content-Type": "application/json"})
        return status, json.loads(body)["ocs"]

    def upload(self, name, data):
        status, _, body, _ = self.http("PUT", f"/remote.php/dav/files/admin/{urllib.parse.quote(name)}", data)
        if status not in (201, 204):
            raise RuntimeError(f"upload of {name}: {status} {body[:300]}")

    def about(self, name):
        """Type, whether it has a preview, file number."""
        ask = b'<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns" xmlns:oc="http://owncloud.org/ns"><d:prop><d:getcontenttype/><nc:has-preview/><oc:fileid/></d:prop></d:propfind>'
        _, _, body, _ = self.http("PROPFIND", f"/remote.php/dav/files/admin/{urllib.parse.quote(name)}", ask, {"Depth": "0"})
        tree = ET.fromstring(body)
        return [tree.findtext(f".//{tag}") for tag in ("{DAV:}getcontenttype", "{http://nextcloud.org/ns}has-preview", "{http://owncloud.org/ns}fileid")]

    def preview(self, name, x=256, y=256):
        status, _, body, seconds = self.http("GET", f"/index.php/core/preview.png?file=/{urllib.parse.quote(name)}&x={x}&y={y}&a=1")
        return status, body, seconds

    def setting(self, key, *value, app="dfv_previews"):
        """Sets or takes away a setting, and waits until Nextcloud has forgotten the old one (it keeps them in memory for 3 seconds)."""
        self.occ("config:app:set" if value else "config:app:delete", app, key, *(f"--value={v}" for v in value))
        time.sleep(4)

    def set_form(self, field, value):
        """As the settings page does it."""
        status = self.ocs("POST", "settings/api/declarative/value", app="dfv_previews", formId="server", fieldId=field, value=value)[0]
        time.sleep(4)
        return status

    def forget_code(self):
        """Has the web server read the PHP files again, which it keeps in memory for a minute."""
        docker("exec", self.name, "kill", "-USR2" if self.fpm else "-USR1", "1")
        time.sleep(3)

    def job(self):
        """Runs the background job, as cron would in the next minutes."""
        jobs = json.loads(self.occ("background-job:list", "--class=OCA\\DfvPreviews\\BackgroundJob\\AskServer", "--output=json"))
        told = self.occ("background-job:execute", "--force-execute", str(jobs[0]["id"]))
        time.sleep(4)
        return told

    def checked(self):
        told = json.loads(self.occ("setupchecks", "--output=json", check=False))
        return next(c for group in told.values() for k, c in group.items() if "EngineCheck" in k)

    def log(self):
        return self.run("cat", "data/nextcloud.log")

    # --- saying how it went ---
    def check(self, good, what, more=""):
        self.passed, self.failed = self.passed + bool(good), self.failed + (not good)
        self.lines.append(f"  {'ok    ' if good else 'FAILED'} {what}{'' if good else f'  [{str(more)[:600]}]'}")
        return good

    def soon(self, what):
        """What is true within 15 seconds: Nextcloud keeps settings in memory for a few."""
        for _ in range(15):
            if what():
                return True
            time.sleep(1)
        return what()

    def part(self, name):
        self.lines.append(name)


def env_args(env):
    return [x for k, v in env.items() for x in ("-e", f"{k}={v}")]


def counter(nc, server):
    """How many pictures were sent to the server so far."""
    told = json.loads(nc.run("curl", "-s", "-H", f"Authorization: Bearer {server.token}", server.url + "/v1/status"))
    return told["done"] + told["failed"]


# --- The tests. Each needs what the one before left. ---------------------------
def without_server(nc, server, pictures):
    nc.part("without a server")
    nc.occ("app:enable", "dfv_previews")
    nc.check(nc.checked()["severity"] == "info", "the overview says that there is no address yet", nc.checked())
    for name in ("camera.cr3", "made.jxl", "made.exr", "made.png", "scan.dcm"):
        nc.upload(name, pictures[name])
    nc.types_before = {name: nc.about(name) for name in ("camera.cr3", "made.jxl", "made.exr", "scan.dcm")}
    nc.check(all(kind[1] == "false" for kind in nc.types_before.values()), "no previews are promised", nc.types_before)
    nc.check(nc.preview("made.png")[0] == 200, "Nextcloud's own previews work")
    nc.check("EngineCheck" not in nc.job(), "the background job has nothing to do")


def settings(nc, server, pictures):
    nc.part("settings")
    nc.check(nc.set_form("url", "ftp://nonsense") == 200 and nc.checked()["severity"] == "error", "a wrong address is pointed out", nc.checked())
    nc.check(nc.set_form("url", server.url) == 200, "the address is saved")
    before = counter(nc, server)
    if server.token:
        told = nc.checked()
        nc.check(told["severity"] == "error" and "token" in told["description"], "without the token: the overview says so", told)
        nc.setting("token", "wrong-" + "x" * 20)
        nc.check("token" in nc.checked()["description"], "with a wrong one as well", nc.checked())
        nc.job()
        nc.check(nc.about("camera.cr3")[1] == "false", "until then no previews are promised")
        status = nc.set_form("token", server.token)
        if status == 200:
            nc.occ("config:app:delete", "dfv_previews", "token")
        status, _, body, _ = nc.http("POST", "/ocs/v2.php/settings/api/declarative/value-sensitive?format=json",
                                     json.dumps({"app": "dfv_previews", "formId": "server", "fieldId": "token", "value": server.token}).encode(), {"Content-Type": "application/json"})
        nc.check(status == 200, "the token is saved", body)
        row = nc.occ("config:list", "--private", "dfv_previews") + nc.php(
            "$q = \\OC::$server->get(\\OCP\\IDBConnection::class)->getQueryBuilder(); "
            "echo $q->select('configvalue')->from('appconfig')->where($q->expr()->eq('appid', $q->createNamedParameter('dfv_previews')))"
            "->andWhere($q->expr()->eq('configkey', $q->createNamedParameter('token')))->executeQuery()->fetchOne();")
        nc.check("$AppConfigEncryption$" in row, "it is encrypted in the database", row)
        _, forms = nc.ocs("GET", "settings/api/declarative/forms")
        nc.check("dummySecret" in json.dumps(forms) and server.token not in json.dumps(forms), "the settings page never gets to see it")
        nc.set_form("token", "dummySecret")
        nc.check(nc.run("php", "occ", "config:app:get", "dfv_previews", "token", check=False).strip() != "dummySecret", "what the page shows in its place isn't saved as the token")
    nc.check(counter(nc, server) == before, "no picture was sent so far")
    nc.job()
    for name, was in nc.types_before.items():
        nc.soon(lambda name=name: nc.about(name)[1] == "true")
        now = nc.about(name)
        nc.check(now[1] == "true" and now[0].startswith(("image/", "application/dicom")), f"{name}: {was[0]} became {now[0]}, with a preview", now)
    told = nc.checked()
    nc.check(told["severity"] == "success" if not server.real else told["severity"] in ("success", "warning"), f"the overview says: {told['description']}", told)
    _, forms = nc.ocs("GET", "settings/api/declarative/forms")
    form = next(f for f in forms["data"] if f["app"] == "dfv_previews")
    kept = json.loads(nc.occ("config:app:get", "dfv_previews", "server"))
    nc.check(kept["version"] in form["description"] and ("HEIC, the format" in form["description"]) != kept["heic"], "the settings page tells the version, and whether HEIC opens", form["description"])
    nc.check(("image/heic" in kept["always"]) == kept["heic"], f"HEIC is offered only if the server opens it (here: {kept['heic']})")
    for setting, short in (("common", False), ("common", True)):
        nc.occ("config:app:set", "dfv_previews", "common", f"--value={int(short)}", "--type=boolean")
        order = nc.php("foreach (array_keys(\\OC::$server->get(\\OCP\\IPreview::class)->getProviders()) as $p) echo $p, \"\\n\";").split("\n")
        nc.check(len(order[0]) > 92 and "dcraw" in order[0] and ("jpeg" in order[0]) == short, f"the app is asked first ({len(order[0])} characters), {'with' if short else 'without'} the common types", order[:3])
    nc.occ("config:app:set", "dfv_previews", "common", "--value=0", "--type=boolean")
    short = nc.php("$c = \\OC::$server->get(\\OCP\\IAppConfig::class); $k = $c->getValueArray('dfv_previews', 'server'); $c->setValueArray('dfv_previews', 'server', ['always' => ['image/jxl']] + $k); "
                   "echo strlen((new \\OCA\\DfvPreviews\\AppInfo\\Application())->getContainer()->get(\\OCA\\DfvPreviews\\Service\\Formats::class)->pattern()); $c->setValueArray('dfv_previews', 'server', $k);")
    nc.check(int(short) > 92 or int(short) == 0, f"also if the server opened one kind only ({short} characters)")
    nc.no_user = nc.http("GET", "/ocs/v2.php/settings/api/declarative/forms?format=json", user=False)[0]
    nc.check(nc.no_user in (401, 403), "the settings are for administrators", nc.no_user)


def previews(nc, server, pictures):
    nc.part("previews")
    heic = json.loads(nc.occ("config:app:get", "dfv_previews", "server"))["heic"]
    for name, data in pictures.items():
        if name not in nc.types_before and name != "made.png":
            nc.upload(name, data)
    for name in pictures:
        kind = name.rsplit(".", 1)[1]
        if name in ("broken.cr3", "cut.nef", "large.fits") or kind in COMMON or (kind == "heic" and not heic):
            continue
        before = counter(nc, server)
        status, body, seconds = nc.preview(name, 1024, 1024)
        form, width, height = size_of(body)
        fine = status == 200 and max(width, height) in (512, 600, 1024) and form == ("png" if name == "clear.jxl" else "jpeg") and counter(nc, server) == before + 1
        nc.check(fine, f"{name}: {form}, {width} x {height}, {seconds:.1f} s", (status, body[:200]))
        small = nc.preview(name, 64, 64)[0]
        nc.check(small == 200 and counter(nc, server) == before + 1, f"{name}: a smaller one is made of the first, the server isn't asked again", small)
    if not server.real:
        asked = [r for r in server.seen() if r["path"] == "/v1/thumbnail"]
        nc.check(all(r["status"] == 200 for r in asked), "the server took every request", [r for r in asked if r["status"] != 200][:3])
        nc.check(all(r["query"]["width"] == "4096" and re.fullmatch(r"picture\.\w+", r["query"]["name"]) for r in asked), "they ask for the largest size once, and don't tell the file's name", asked[:2])
        nc.check(all(int(r["headers"]["Content-Length"]) == r["bytes"] for r in asked), "each says the length of its body")
    nc.part("common types")
    before = counter(nc, server)
    nc.check(nc.preview("made.jpg")[0] == 200 and counter(nc, server) == before, "switch off: a JPEG stays with Nextcloud")
    nc.check(nc.set_form("common", 1) == 200, "the switch is saved")
    for name in ("turned.jpg", "made.gif", "made.webp", "made.bmp", "made.tiff", "clear.png"):
        before = counter(nc, server)
        status, body, _ = nc.preview(name, 1024, 1024)
        form, width, height = size_of(body)
        nc.check(status == 200 and counter(nc, server) == before + 1, f"switch on: {name}: {form}, {width} x {height}", (status, body[:200]))
        if name == "turned.jpg":
            nc.check(height > width, "the turned one is upright")
    nc.set_form("common", 0)
    nc.part("other settings of Nextcloud")
    nc.occ("config:system:set", "preview_format", "--value=webp")
    nc.upload("webp.exr", pictures["made.exr"])
    status, body, _ = nc.preview("webp.exr", 1024, 1024)
    nc.check(status == 200 and size_of(body)[0] == "webp", "preview_format webp", (status, body[:100]))
    nc.occ("config:system:delete", "preview_format")
    nc.setting("jpeg_quality", 30, app="preview")
    nc.upload("quality.exr", pictures["made.exr"])
    nc.check(nc.preview("quality.exr")[0] == 200, "jpeg_quality 30")
    if not server.real:
        nc.check([r for r in server.seen() if r["path"] == "/v1/thumbnail"][-1]["query"]["quality"] == "30", "that quality is asked for", server.seen()[-2:])
    nc.setting("jpeg_quality", app="preview")


def failures(nc, server, pictures):
    nc.part("files that can't be read")

    def asked(name, times=2):
        before, results = counter(nc, server), [nc.preview(name)[0] for _ in range(times)]
        return counter(nc, server) - before, results

    for name in ("broken.cr3", "cut.nef"):
        nc.check(asked(name) == (1, [404, 404]), f"{name}: no preview, and asked once", asked(name))
    nc.upload("broken.cr3", pictures["broken.cr3"] + b"more")
    nc.run("touch", "-d", "2026-01-01", "data/admin/files/broken.cr3")
    nc.occ("files:scan", "admin")
    nc.check(asked("broken.cr3")[0] == 1, "after the file was changed: once more")
    if not server.real:
        for status, again in ((415, 1), (422, 1), (500, 1), (501, 1), (504, 1), (507, 1), (408, 1), (503, 2)):
            nc.upload(f"s{status}.exr", b"STANDIN %d" % status)
            got = asked(f"s{status}.exr")
            nc.check(got == (again, [404, 404]), f"status {status}: asked {'once' if again == 1 else 'each time'}", got)
        nc.php("$q = \\OC::$server->get(\\OCP\\IDBConnection::class)->getQueryBuilder(); $q->update('dfv_previews_failures')->set('until', $q->createFunction($q->getColumnName('until') . ' - 3601'))->executeStatement();")
        nc.check(asked("s507.exr")[0] == 1 and asked("s415.exr")[0] == 0, "an hour later: asked again after 507, not after 415")
        nc.php("\\OC::$server->get(\\OCA\\DfvPreviews\\Service\\Failures::class)->forgetAll();")
    nc.part("sizes")
    nc.check(nc.set_form("max_mb", "1") == 200 and nc.about("camera.dng")[1] == "false", "above the app's limit: no preview is promised", nc.about("camera.dng"))
    nc.set_form("max_mb", "250")
    told = nc.php("$p = \\OC::$server->get(\\OCA\\DfvPreviews\\Preview\\DfvProvider::class); $f = $user->get('large.fits'); $before = memory_get_peak_usage(); "
                  "$i = $p->getThumbnail($f, 4096, 4096); echo json_encode([$f->getSize(), memory_get_peak_usage() - $before, max($i?->width(), $i?->height())]);")
    size, peak, side = json.loads(told)
    nc.check(side == 4096 and peak < 16e6, f"a file of {size / 1e6:.0f} MB takes {peak / 1e6:.1f} MB of PHP's memory", told)
    nc.check(nc.run("sh", "-c", "ls $(php -r 'echo sys_get_temp_dir();')/oc_tmp_* 2>/dev/null | wc -l").strip() == "0", "no temporary files are left")


def conversions(nc, server, pictures):
    nc.part("Save as")
    _, caps = nc.ocs("GET", "cloud/capabilities")
    offers = caps["data"]["capabilities"]["files"]["file_conversions"]
    offered = {(o["from"], o["to"]) for o in offers}
    nc.check({to for start, to in offered if start == "image/x-dcraw"} == set(TARGETS.values()), f"five targets are offered for camera files ({len(offers)} offers, {len(json.dumps(offers))} bytes)", offers[:5])
    number = nc.about("camera.cr3")[2]
    for ending, kind in TARGETS.items():
        status, told = nc.ocs("POST", "apps/files/api/v1/convert", fileId=int(number), targetMimeType=kind)
        path = (told.get("data") or {}).get("path", "")
        body = nc.http("GET", f"/remote.php/dav/files/admin{urllib.parse.quote(path)}")[2] if path else b""
        magic = {"jpg": body[:2] == b"\xff\xd8", "png": body[:4] == b"\x89PNG", "webp": body[8:12] == b"WEBP", "avif": body[4:12] == b"ftypavif", "tiff": body[:4] in (b"II*\0", b"MM\0*", b"II+\0")}
        nc.check(status == 201 and path.endswith("." + ending) and magic[ending], f"camera.cr3 as {path or ending}: {len(body):,} bytes", (status, told))
    status, told = nc.ocs("POST", "apps/files/api/v1/convert", fileId=int(nc.about("made.psd")[2]), targetMimeType="image/png", destination="/other name.png")
    nc.check(status == 201 and nc.about("other name.png")[0] == "image/png", "under another name", told)
    status, told = nc.ocs("POST", "apps/files/api/v1/convert", fileId=int(nc.about("broken.cr3")[2]), targetMimeType="image/jpeg")
    nc.check(status == 400 and "dfv-server" in told["meta"]["message"], f"a broken file: {told['meta']['message']}", (status, told))
    if not server.real:
        bad = [r for r in server.seen() if r["path"] == "/v1/convert" and r["status"] == 400]
        nc.check(not bad, "the server was asked for nothing impossible", bad[:3])


def server_gone(nc, server, pictures):
    nc.part("server not there")
    nc.occ("config:app:set", "dfv_previews", "common", "--value=1", "--type=boolean")
    for i in range(3):
        nc.upload(f"gone{i}.jpg", pictures["made.jpg"])
        nc.upload(f"gone{i}.exr", pictures["made.exr"])
    net = json.loads(docker("network", "inspect", RUN))[0]["IPAM"]["Config"][0]["Subnet"]
    nobody = ".".join(net.split("/")[0].split(".")[:3] + ["250"])
    for address, what in (("http://127.0.0.1:9", "nobody listens there"), (f"http://{nobody}:8790", "no such machine"), ("http://no-such-name.invalid", "no such name")):
        nc.php("\\OC::$server->get(\\OCA\\DfvPreviews\\Service\\Failures::class)->forgetAll();")
        nc.setting("url", address)
        i = ("http://127.0.0.1:9", f"http://{nobody}:8790").index(address) if "invalid" not in address else 2
        first, second = nc.preview(f"gone{i}.exr"), nc.preview(f"gone{(i + 1) % 3}.exr")
        nc.check(first[0] == second[0] == 404 and first[2] < 8 and second[2] < 1.5, f"{what}: no preview after {first[2]:.1f} s, for the next file {second[2]:.1f} s", (first[0], second[0]))
        status, body, seconds = nc.preview(f"gone{i}.jpg")
        nc.check(status == 200 and size_of(body)[0] in ("jpeg", "png"), f"{what}: Nextcloud's own provider takes over ({seconds:.1f} s)", status)
        told = nc.checked()
        nc.check(told["severity"] == "error", f"the overview says: {told['description']}", told)
    nc.setting("tried")
    nc.job()
    nc.check("could not be asked" in nc.log() and nc.about("camera.cr3")[1] == "true", "the background job notes it, and what was known stays")
    nc.setting("url", server.url)
    if not server.real:
        docker("stop", "-t", "1", server.name)
        nc.php("\\OC::$server->get(\\OCA\\DfvPreviews\\Service\\Failures::class)->forgetAll();")
        status, _, seconds = nc.preview("gone0.exr")
        nc.check(status == 404 and seconds < 8, f"the server is stopped: no preview after {seconds:.1f} s", status)
        docker("start", server.name)
        server.wait(nc)
        nc.check(nc.preview("gone0.exr")[0] == 404, "it is back: for 30 seconds it isn't asked")
    nc.check("sandbox" in nc.checked()["description"] and nc.preview("gone0.exr")[0] == 200, "after a look at the overview previews are made again", nc.checked())
    nc.occ("config:app:set", "dfv_previews", "common", "--value=0", "--type=boolean")


def off_and_on(nc, server, pictures):
    nc.part("app off and on again")
    nc.occ("app:disable", "dfv_previews")
    time.sleep(4)
    before = counter(nc, server)
    nc.upload("late.jxl", pictures["made.jxl"])
    was = nc.about("late.jxl")
    nc.check(nc.preview("late.jxl")[0] == 404 and nc.preview("camera.raf", 2000, 2000)[0] in (200, 404) and counter(nc, server) == before, "off: nothing is sent")
    nc.occ("app:enable", "dfv_previews")
    nc.soon(lambda: nc.about("late.jxl")[1] == "true")
    now = nc.about("late.jxl")
    nc.check(now[0] == "image/jxl" and now[1] == "true" and nc.preview("late.jxl")[0] == 200, f"on: what came meanwhile ({was[0]}) is {now[0]} and has a preview", now)
    if not server.real:
        again = Server(nc.args, f"open-{nc.name[len(RUN) + 1:]}", token="")
        again.wait(nc)
        nc.setting("url", again.url)
        nc.setting("token")
        told = nc.occ("dfv_previews:check")
        nc.upload("open.exr", pictures["made.exr"])
        nc.check("opens JPEG" in told and nc.preview("open.exr")[0] == 200 and not any(r["token"] for r in again.seen()), "a server without a token", told)
        nc.setting("url", server.url)
        nc.occ("config:app:set", "dfv_previews", "token", f"--value={server.token}", "--sensitive")
        nc.check("opens JPEG" in nc.occ("dfv_previews:check"), "occ dfv_previews:check")


def storages(nc, server, pictures):
    """Files that don't lie in the user's own folder."""
    nc.part("other storages")
    docker("exec", nc.name, "sh", "-c", "mkdir -p /srv/outside && chown www-data: /srv/outside")
    for name in ("camera.cr3", "made.exr"):
        docker("exec", "-i", "-u", "www-data", nc.name, "sh", "-c", f"cat > /srv/outside/{name}", give=pictures[name])
    nc.occ("app:enable", "files_external")
    nc.occ("files_external:create", "/outside", "local", "null::null", "-c", "datadir=/srv/outside")
    nc.soon(lambda: nc.http("PROPFIND", "/remote.php/dav/files/admin/outside", headers={"Depth": "1"})[2].count(b"<d:response>") == 3)
    places = ["outside"]
    if team_folders(nc):
        number = nc.occ("groupfolders:create", "team").strip()
        nc.occ("groupfolders:group", number, "admin", "read", "write", "share", "delete")
        for name in ("camera.cr3", "made.exr"):
            nc.upload("team/" + name, pictures[name])
        places.append("team")
    for place in places:
        for name in ("camera.cr3", "made.exr"):
            kind, promised, number = nc.about(f"{place}/{name}")
            before = counter(nc, server)
            status, body, _ = nc.preview(f"{place}/{name}", 1024, 1024)
            nc.check(kind.startswith("image/") and promised == "true" and status == 200 and size_of(body)[1] == 1024 and counter(nc, server) == before + 1,
                     f"{place}/{name}: {kind}, with a preview", (promised, status, body[:200]))
        status, told = nc.ocs("POST", "apps/files/api/v1/convert", fileId=int(number), targetMimeType="image/jpeg")
        nc.check(status == 201 and nc.about(f"{place}/made.jpg")[0] == "image/jpeg", f"{place}/made.exr: Save as JPEG, beside it", told)


def team_folders(nc):
    """Team folders, if the app store has them for this Nextcloud."""
    told = nc.occ("app:install", "groupfolders", check=False)
    good = "enabled" in told
    nc.lines.append(f"  {'ok    ' if good else 'not tried:'} team folders (app groupfolders){'' if good else ': ' + told.strip()[:200]}")
    return good


def encryption(nc, server, pictures):
    nc.part("server-side encryption")
    nc.occ("app:enable", "encryption")
    nc.occ("encryption:enable")
    nc.occ("encryption:enable-master-key", "--no-interaction", check=False)
    time.sleep(4)  # until then the web server may still write files as they are
    for name in ("camera.cr3", "scan.dcm"):
        nc.upload("secret-" + name, pictures[name])
        start = nc.run("head", "-c", "60", f"data/admin/files/secret-{name}")
        before = counter(nc, server)
        status, body, _ = nc.preview("secret-" + name, 1024, 1024)
        nc.check("HBEGIN" in start and status == 200 and size_of(body)[1] > 0 and counter(nc, server) == before + 1, f"{name}, encrypted on the disk: preview", (status, start[:60], body[:200]))
    status, told = nc.ocs("POST", "apps/files/api/v1/convert", fileId=int(nc.about("secret-camera.cr3")[2]), targetMimeType="image/jpeg")
    nc.check(status == 201, "Save as JPEG", told)


def put_app(nc, version=None):
    """The app's folder as it is unpacked over the one that is there, as another version if one is named."""
    docker("exec", nc.name, "mkdir", "-p", "/var/www/html/custom_apps")
    docker("cp", str(APP), f"{nc.name}:/var/www/html/custom_apps/")
    docker("exec", nc.name, "chown", "-R", "www-data:", "/var/www/html/custom_apps")
    if version:
        nc.run("sed", "-i", f"s~<version>.*</version>~<version>{version}</version>~", "custom_apps/dfv_previews/appinfo/info.xml")
    nc.forget_code()


def update(nc, server, pictures):
    nc.part("an update over itself")

    def works(name):
        nc.upload(name, pictures["made.jxl"])
        kind, promised, _ = nc.about(name)
        before = counter(nc, server)
        return kind == "image/jxl" and promised == "true" and nc.preview(name)[0] == 200 and counter(nc, server) == before + 1

    def kept():
        return json.loads(nc.occ("config:list", "--private", "--output=json", "dfv_previews"))["apps"]["dfv_previews"]

    was = kept()
    put_app(nc)
    nc.check("needsDbUpgrade: false" in nc.occ("status") and works("same.jxl"), "the same version again: nothing to do, and it works")
    put_app(nc, "1.0.99")
    nc.check("needsDbUpgrade: true" in nc.occ("status"), "a newer one: Nextcloud wants its update", nc.occ("status"))
    told = nc.occ("upgrade", check=False)
    now = kept()
    nc.check("dfv_previews" in told and "needsDbUpgrade: false" in nc.occ("status") and now["installed_version"] == "1.0.99", "occ upgrade", told)
    nc.check(all(now.get(key) == was[key] for key in ("url", "server", "enabled")) and len(now.get("token", "")) == len(was.get("token", "")), "the settings are kept", (was, now))
    nc.check(works("newer.jxl"), "and it works")


def removal(nc, server, pictures):
    nc.part("the app removed")
    before = counter(nc, server)
    told = nc.occ("app:remove", "dfv_previews", check=False)
    nc.check("Removed app" in told and nc.run("ls", "custom_apps/dfv_previews", check=False) == "", "occ app:remove", told)
    nc.forget_code()
    nc.check(nc.soon(nc.answers) and nc.http("GET", "/index.php/apps/files/files")[0] == 200, "Nextcloud's pages are there")
    nc.upload("after.jxl", pictures["made.jxl"])
    nc.upload("after.png", pictures["clear.png"])
    nc.check(nc.about("after.jxl")[1] == "false" and nc.preview("after.jxl")[0] == 404 and nc.preview("after.png")[0] == 200 and counter(nc, server) == before, "no previews of its kinds, Nextcloud's own work, nothing is sent", nc.about("after.jxl"))
    nc.check(nc.about("made.jxl")[0] == "image/jxl", "files keep their types", nc.about("made.jxl"))
    nc.check("EngineCheck" not in nc.occ("setupchecks", "--output=json", check=False) and "AskServer" not in nc.occ("background-job:list", "--limit=500"), "its check and its job are gone")
    put_app(nc)
    nc.occ("app:enable", "dfv_previews")
    nc.job()
    nc.soon(lambda: nc.about("after.jxl")[1] == "true")
    nc.check(nc.about("after.jxl")[:2] == ["image/jxl", "true"] and nc.preview("after.jxl")[0] == 200, "installed again: it works with the settings it had", nc.about("after.jxl"))


def end(nc, server, pictures):
    nc.part("the log")
    log = [json.loads(line) for line in nc.log().splitlines() if line.startswith("{")]
    ours = [e for e in log if "DfvPreviews" in json.dumps(e) or e.get("app") == "dfv_previews"]
    nc.check(not server.token or server.token not in nc.log(), "the token isn't in it")
    bad = [e for e in ours if e["level"] >= 3]
    nc.check(not bad, f"no errors of the app ({len(ours)} entries)", [e["message"] for e in bad][:3])
    old = [e["message"] for e in log if "deprecated" in e["message"].lower() and "dfv_previews" in e["message"]]
    nc.check(not old, "nothing outdated is used", old[:3])


TESTS = [without_server, settings, previews, failures, conversions, server_gone, off_and_on, storages, encryption]
LAST = [update, removal, end]  # after the browser


def viewer(nc, args, server, pictures):
    """The pictures in a browser: viewer.py, in a container with Playwright."""
    nc.part("in the browser")
    _, share = nc.ocs("POST", "apps/files_sharing/api/v1/shares", path="/shared", shareType=3)
    give = {"url": f"http://{nc.web}", "password": nc.password, "share": urllib.parse.urlparse(share["data"]["url"]).path, "heic": "more.heic" in pictures and json.loads(nc.occ("config:app:get", "dfv_previews", "server"))["heic"],
            "server": server.url, "token": server.token}
    name = f"{nc.name}-ui"
    docker("create", "--name", name, "--label", RUN, "--network", RUN, "--ipc=host", "-e", "GIVEN=" + json.dumps(give), f"mcr.microsoft.com/playwright/python:v{PLAYWRIGHT}-noble",
           "sh", "-c", f"mkdir -p /out; pip install -q playwright=={PLAYWRIGHT} --break-system-packages 2>/dev/null; python /viewer.py")
    docker("cp", str(HERE / "viewer.py"), f"{name}:/viewer.py")
    told = docker("start", "-a", name, check=False)
    for line in told.splitlines():
        if line.startswith("{"):
            one = json.loads(line)
            nc.check(one["good"], one["what"], one["more"])
    nc.check('"what": "done"' in told, "the browser got to the end", told[-1500:] + docker("logs", "--tail", "20", name))
    if args.out:
        docker("cp", f"{name}:/out", str(Path(args.out) / nc.name[len(RUN) + 1:]))


def one_image(args, pictures, image, database):
    nc = None
    try:
        nc = Nextcloud(image, database)
        nc.args = args
        server = Server(args, "standin-" + nc.name[len(RUN) + 1:], **({"heic": 1} if args.heic else {}))
        server.wait(nc)
        put_app(nc)

        def run(tests):
            for test in tests:
                try:
                    test(nc, server, pictures)
                except Exception as e:
                    nc.check(False, f"{test.__name__} came to its end", repr(e))

        run(TESTS)
        if args.viewer:
            nc.http("MKCOL", "/remote.php/dav/files/admin/shared")
            for name in ("made.exr", "made.jxl"):
                nc.upload("shared/" + name, pictures[name])
            viewer(nc, args, server, pictures)
        run(LAST)
        head = f"=== Nextcloud {nc.version} ({image}, {database}), {'dfv-server ' + args.server if server.real else 'stand-in' + ' with HEIC' * args.heic}"
        print("\n".join([head, *nc.lines, f"  {nc.passed} passed, {nc.failed} failed"]), flush=True)
        return nc.passed, nc.failed
    except Exception as e:
        print("\n".join([f"=== {image}", *(nc.lines if nc else []), f"  FAILED to run: {e!r}"]), flush=True)
        return (nc.passed if nc else 0), (nc.failed if nc else 0) + 1


def main():
    ask = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ask.add_argument("server", nargs="?", help="address of a real dfv-server; its token is taken from DFV_SERVER_TOKEN")
    ask.add_argument("--pictures", required=True)
    ask.add_argument("--dfv", help="the program behind the stand-in")
    ask.add_argument("--images", default="34-apache:sqlite,35-apache:mariadb,35-fpm-alpine:postgres")
    ask.add_argument("--join", help="a container (the server's) to take into the tests' network")
    ask.add_argument("--heic", action="store_true", help="give the stand-in a library that opens HEIC")
    ask.add_argument("--viewer", action="store_true")
    ask.add_argument("--out", help="a folder for the browser's pictures of its screen")
    ask.add_argument("--keep", action="store_true")
    args = ask.parse_args()
    if (args.server is None) == (args.dfv is None):
        ask.error("give the address of a dfv-server, or --dfv for the stand-in")
    pictures = {f.name: f.read_bytes() for f in sorted(Path(args.pictures).iterdir()) if f.is_file()}
    images = [i.partition(":")[::2] for i in args.images.split(",")]
    docker("network", "create", "--label", RUN, RUN)
    try:
        if args.join:
            docker("network", "connect", RUN, args.join)
        # (A real server is one for all, and its requests are counted: one Nextcloud after the other.)
        with ThreadPoolExecutor(1 if args.server else len(images)) as pool:
            sums = list(pool.map(lambda i: one_image(args, pictures, i[0], i[1] or "sqlite"), images))
    finally:
        if args.join:
            docker("network", "disconnect", RUN, args.join, check=False)
        if args.keep:
            print(f"kept: everything with the label {RUN}")
        else:
            ours = docker("ps", "-aq", "--filter", f"label={RUN}").split()
            if ours:
                docker("rm", "-f", "-v", *ours)
            docker("network", "rm", RUN, check=False)
    passed, failed = (sum(s) for s in zip(*sums))
    print(f"{passed} passed, {failed} failed")
    return failed > 0


if __name__ == "__main__":
    sys.exit(main())
