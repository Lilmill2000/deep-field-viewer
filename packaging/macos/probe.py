"""A question to macOS, for one run: which way of naming its types leaves the defaults alone? GitHub's machines only."""
import os, plistlib, shutil, subprocess, sys, tempfile, time
from pathlib import Path
if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
    sys.exit("on GitHub's machines only")
import try_dmg as T
import json
real = plistlib.loads((T.HERE / "Info.plist").read_bytes())
ends = [e for t in real["CFBundleDocumentTypes"] for e in t["CFBundleTypeExtensions"]]
tmp = Path(tempfile.mkdtemp()).resolve()
(tmp / "t.swift").write_text('''import Foundation
import UniformTypeIdentifiers
for e in CommandLine.arguments.dropFirst() { let t = UTType(filenameExtension: e)
 print(e, t?.identifier ?? "-", t?.isDeclared ?? false, t?.isPublic ?? false, t?.conforms(to: .rawImage) ?? false) }''')
env = {k: v for k, v in os.environ.items() if k != "MACOSX_DEPLOYMENT_TARGET"}
r = subprocess.run(["swift", str(tmp / "t.swift"), *ends], capture_output=True, text=True, env=env)
print(r.stdout, r.stderr[-800:])
kinds = {l.split()[0]: l.split()[1:] for l in r.stdout.splitlines() if len(l.split()) == 5}
declared = {e for e, k in kinds.items() if k[1] == "true"}
raws = {e for e, k in kinds.items() if k[3] == "true"}
before = T.offered(ends, tmp)
for e in ("dng", "cr2", "cr3", "kdc", "png", "tiff", "heic"):
    print("before", e, before[e])
first = before["dng"][0]
if first:
    for t in plistlib.loads((Path(first) / "Contents/Info.plist").read_bytes()).get("CFBundleDocumentTypes", []):
        print("  its", json.dumps({k: v for k, v in t.items() if "Icon" not in k}))
def types(how):
    out = []
    for t in real["CFBundleDocumentTypes"]:
        t = dict(t); es = t["CFBundleTypeExtensions"]
        some = {"types": declared, "rawtypes": raws, "rawnone": raws, "group": raws}.get(how, set())
        mine, rest = [e for e in es if e in some], [e for e in es if e not in some]
        if rest:
            out.append({**t, "CFBundleTypeExtensions": rest})
        if mine and how == "rawnone":
            out.append({**t, "CFBundleTypeExtensions": mine, "LSHandlerRank": "None"})
        elif mine and how != "group":
            out.append({"CFBundleTypeName": t["CFBundleTypeName"], "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Alternate",
                        "LSItemContentTypes": sorted({kinds[e][0] for e in mine})})
    if how == "group":
        out.append({"CFBundleTypeName": "Camera RAW", "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Alternate", "LSItemContentTypes": ["public.camera-raw-image"]})
    if how == "nomime":
        for t in out: t.pop("CFBundleTypeMIMETypes", None)
    if how == "norank":
        for t in out: t.pop("LSHandlerRank", None)
    return out
for how in ("as it is", "types", "rawtypes", "group", "nomime", "rawnone", "norank", "as it is"):
    app = Path("/Applications/Deep Field Viewer.app")
    (app / "Contents/MacOS").mkdir(parents=True)
    exe = app / "Contents/MacOS" / real["CFBundleExecutable"]
    exe.write_text("#!/bin/sh\nexit 0\n"); exe.chmod(0o755)
    (app / "Contents/Info.plist").write_bytes(plistlib.dumps({**real, "CFBundleDocumentTypes": types(how)}))
    subprocess.run([T.LSREGISTER, "-f", str(app)], check=True)
    for wait in (3, 12):
        time.sleep(wait)
        after = T.offered(ends, tmp)
        lacks = [e for e in ends if str(app) not in after[e][1]]
        taken = [e for e in ends if before[e][0] and after[e][0] != before[e][0]]
        print(f"== {how}, after {wait} s: not offered {lacks}; taken {[(e, after[e][0].split('/')[-1]) for e in taken]}", flush=True)
    subprocess.run([T.LSREGISTER, "-u", str(app)]); shutil.rmtree(app); time.sleep(3)
    gone = T.offered(ends, tmp)
    print("   gone again:", all(str(app) not in gone[e][1] for e in ends), "as before:", all(gone[e][0] == before[e][0] for e in ends))
