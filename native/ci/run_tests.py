"""Builds and runs the tests of our own crates (CRATES), and says how
many passed, failed and were skipped, and why (native.yml, PHASE6_DESIGN 7.2).

    python3 native/ci/run_tests.py build     builds them; what is built stands in target/quick/tests.json
    python3 native/ci/run_tests.py run       runs those; exit code 1 when one fails
    python3 native/ci/run_tests.py pack DIR  copies them where another machine finds them

`build` makes them for the target in CARGO_BUILD_TARGET, if that is set (Windows on Arm's are
made on x86-64, native.yml). `run` takes --report FILE: the same as JSON, for report.py; and --part 1 or 2, for
a slow machine: the few that take as long as all others together, or those others
(two machines then share the work). Without the fat LTO of the program that
ships: on 50 test programs that takes half an hour.

A test that finds no corpus, codec, font or service says so in a line of its own
that ends in "skipped" (or begins with "skipped:"): only so it isn't counted as passed;
one that is for a person or for another test is `#[ignore = "why"]`. A line that begins
with "told: " is shown whether the test passes or not.
"""
import argparse
import collections
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

NATIVE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
QUICK = os.path.join(NATIVE, "target", "quick")
LIST = os.path.join(QUICK, "tests.json")
CRATES = ("dfv_core", "dfv_engine", "dfv_jobs", "dfv_app", "dfv_server", "dfv_lib", "dfv_thumbs")
# The library we changed that has code of its own for each kind of processor.
CHANGED = ["-p", "flashraw", "--lib"]
LIMIT = 900         # seconds for one program; one of LONG and big_tiles have twice that (`big` on Windows on Arm: 760, and once more than 900)

# Half of the time of all: part 1. (Run 51839090514, minutes on the Intel Mac: 40 of 86, on Windows on Arm 33 of 76;
# with the first three alone part 2 had 73 there after 21 of building, and was cut off at its 90.)
LONG = {"dfv_engine/export_save", "dfv_engine/jp2_life", "dfv_engine/colour", "dfv_engine/big", "dfv_engine/export_rich",
        "dfv_engine/export_piece", "dfv_engine/export_details"}

# Ignored tests that only want to be alone in their process.
ALONE = [("dfv_engine/unix_memory", "what_is_left_is_not_an_old_answer")]

# Tests whose marks on time are for a quiet machine: each in a process of its own after the
# others of its program. (Beside 25 others, on four slower cores, they took 3 to 10 times what
# they take on the PC their marks are from.) With a system where only that one has it.
QUIET = [("dfv_engine/meta", "crafted_files"), ("dfv_engine/meta", "crafted_packets"),
         ("dfv_engine/export_extra", "cancel_in_a_long_run"),
         # (Beside ten others that save: 0.2 to 1.3 s on an Intel Mac of four cores, 2027-01-02, where its mark is 50 ms.)
         ("dfv_engine/export_extra", "cancel_and_progress"),
         ("dfv_engine/jp2_life", "a_look_comes_before_the_picture"),
         ("dfv_engine/jp2_life", "damaged_codestreams_end_in_a_picture_or_an_error"),
         ("dfv_engine/jp2_life", "small_files_that_ask_for_much_are_refused_at_once"),
         # (These need much memory, and that nobody beside them is refused memory: that stops all work.
         # On a Mac of 7 GB something was, 2026-12-28.)
         ("dfv_engine/dfv_engine (inside)", "pdf::tests::a_page_with_little_free_memory_is_the_same_page"),
         ("dfv_engine/dfv_engine (inside)", "pdf::tests::what_is_large_opens_with_little_memory_too"),
         ("dfv_engine/dfv_engine (inside)", "pdf::tests::a_page_in_parts_is_the_same_page"),
         ("dfv_app/dfv_app (inside)", "viewer::tools::player::tests::a_slow_reader"),
         ("dfv_app/dfv_app (inside)", "viewer::os::dialogs::panels::tests::the_panels_can_be_made", "darwin")]
QUIET = [q[:2] for q in QUIET if len(q) == 2 or q[2] == sys.platform]

# Tests that may fail on these systems for a reason that is known and that another item
# mends: told as a warning and counted by themselves. The list is to be empty.
KNOWN = {}     # name: ((sys.platform, ...), why)

SKIPPED = re.compile(r"\bskipped$|^skipped:")
RESULT = re.compile(r"^test (\S+)(?: - should panic)? \.\.\. (ok|FAILED|ignored)(?:, (.*))?$", re.M)


def build():
    env = {**os.environ, "CARGO_PROFILE_RELEASE_LTO": "off", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16"}
    start, made = time.monotonic(), []
    # (dfv_core by itself: its C functions, a feature, would be built into all others, too.)
    for which in (["-p", "dfv_core"], [a for c in CRATES if c != "dfv_core" for a in ("-p", c)], CHANGED):
        args = ["cargo", "test", *which, "--release", "--locked", "--no-run", "--target-dir", QUICK,
                "--message-format", "json-render-diagnostics", *(["--offline"] if os.environ.get("DFV_OFFLINE") else [])]
        done = subprocess.run(args, cwd=NATIVE, env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8")
        if done.returncode:
            return done.returncode
        made += done.stdout.splitlines()
    tests, programs = [], []
    for line in made:
        m = json.loads(line) if line.startswith("{") else {}
        if m.get("reason") != "compiler-artifact" or not m.get("executable"):
            continue
        program = os.path.relpath(m["executable"], NATIVE).replace(os.sep, "/")
        folder = os.path.relpath(os.path.dirname(m["manifest_path"]), NATIVE).replace(os.sep, "/")
        if m["profile"]["test"]:
            crate = "dfv_core" if folder == "." else folder
            kind = "" if "test" in m["target"]["kind"] else " (inside)"
            tests.append({"name": f'{crate}/{m["target"]["name"]}{kind}', "program": program, "folder": folder})
        else:
            programs.append(program)
    tests.sort(key=lambda t: t["name"])
    with open(LIST, "w", encoding="utf-8") as fh:
        json.dump({"tests": tests, "programs": programs}, fh, indent=1)
    print(f"{len(tests)} test programs built in {time.monotonic() - start:.0f} s")
    return 0


def pack(folder):
    with open(LIST, encoding="utf-8") as fh:
        made = json.load(fh)
    size = 0
    for name in [*(t["program"] for t in made["tests"]), *made["programs"], os.path.relpath(LIST, NATIVE)]:
        to = os.path.join(folder, name)
        os.makedirs(os.path.dirname(to), exist_ok=True)
        shutil.copyfile(os.path.join(NATIVE, name), to)
        size += os.path.getsize(to)
    print(f"{len(made['tests'])} test programs and {len(made['programs'])} others, {size / 1e6:.0f} MB")
    return 0


def sections(text):
    """What each test that passed or failed said: {name: text}."""
    parts = re.split(r"^---- (\S+) stdout ----\n", text, flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def of_the_crash(program, since):
    """What macOS noted of a program that it ended: why, and where the thread stood."""
    folder, reports = os.path.expanduser("~/Library/Logs/DiagnosticReports"), []
    for _ in range(20 if sys.platform == "darwin" else 0):      # (It is written a few seconds later.)
        reports = [os.path.join(folder, f) for f in (os.listdir(folder) if os.path.isdir(folder) else ()) if f.startswith(os.path.basename(program)[:20])]
        reports = [r for r in reports if r.endswith(".ips") and os.path.getmtime(r) >= since]
        if reports:
            break
        time.sleep(1)
    if not reports:
        return ""
    try:
        with open(max(reports, key=os.path.getmtime), encoding="utf-8") as fh:
            fh.readline()
            told = json.load(fh)
        frames = told["threads"][told.get("faultingThread", 0)]["frames"]
        return "\n".join(["macOS says:", *(f"  {k}: {json.dumps(told[k])[:300]}" for k in ("exception", "termination", "asi", "vmSummary") if k in told),
                          *(f"  {told['usedImages'][f['imageIndex']].get('name')} {f.get('symbol', hex(f['imageOffset']))}" for f in frames[:30])]) + "\n"
    except (KeyError, IndexError, TypeError, ValueError) as e:
        return f"macOS' report can't be read: {e!r}\n"


def the_rest(test, results):
    """A program that ended in the middle says nothing of the tests it hadn't come to, nor why one
    before failed: each of those by itself. (more results, what to show)"""
    listed = subprocess.run([os.path.join(NATIVE, test["program"]), "--list", "--format", "terse"], cwd=os.path.join(NATIVE, test["folder"]),
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True, encoding="utf-8", timeout=60).stdout
    found, shows = {}, []
    for name in re.findall(r"^(\S+): test$", listed, re.M):
        if name in results and results[name][0] != "failed":
            continue
        alone, _, show, _ = run_one(test, ("--exact", name))
        state, why = alone.get(name, ("failed", ""))
        if "(the program)" in alone:
            state, why = "failed", alone["(the program)"][1]
            show = run_one(test, ("--exact", name, "--nocapture"))[2]       # (What it said before is lost otherwise.)
        print(f"  by itself: {name} {state} {why}", flush=True)
        shows += [show] if state == "failed" else []
        found[name] = ("failed", f"{state} by itself") if name in results else (state, why)
    return found, "\n".join(shows)


def run_one(test, more=()):
    """(results {test: (state, why)}, seconds, what to show when it failed, what tests tell in any case)."""
    start, clock = time.monotonic(), time.time()
    quiet = [n for t, n in QUIET if t == test["name"]]
    limit = LIMIT * (2 if test["name"] in {*LONG, "dfv_engine/big_tiles"} else 1)
    args = more or [*(["--exact"] if quiet else []), *(a for n in quiet for a in ("--skip", n))]
    with tempfile.TemporaryFile() as out:
        try:
            code = subprocess.run([os.path.join(NATIVE, test["program"]), "--show-output", *args], cwd=os.path.join(NATIVE, test["folder"]),
                                  stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT, timeout=limit).returncode
        except subprocess.TimeoutExpired:
            code = f"nothing after {limit} s"
        out.seek(0)
        text = out.read().decode("utf-8", "replace").replace("\r\n", "\n")
    results, said = {}, sections(text)
    for name, state, why in RESULT.findall(text):
        if state == "ok":
            skipped = sorted({line.strip() for line in said.get(name, "").splitlines() if SKIPPED.search(line.strip())})
            results[name] = ("skipped", "; ".join(skipped)) if skipped else ("passed", "")
        else:
            results[name] = ("failed", "") if state == "FAILED" else ("ignored", why or "no reason given")
    failed = [n for n, (state, _) in results.items() if state == "failed"]
    if code != 0 and not (failed and re.search(r"^test result: ", text, re.M)):
        # It ended in the middle: which test it was, only what it said can tell.
        # (All of it from where a test says that something never ends: the thread that waits may stand first.)
        lines = text.splitlines()
        never = next((i for i, line in enumerate(lines) if line.startswith("NEVER ENDS")), len(lines))
        show = "\n".join(lines[min(never, max(len(lines) - 60, 0)):][:1500]) + f"\nended with {code}\n" + of_the_crash(test["program"], clock)
        if not more:
            found, shows = the_rest(test, results)
            results.update(found)
            show += shows
        results["(the program)"] = ("failed", f"ended with {code}")
    else:
        # (A program that is its own harness has no such sections: what a test says stands before its line.)
        parts = RESULT.split(text)
        before = dict(zip(parts[1::4], parts[::4]))
        show = "\n".join(f"---- {n}\n{said.get(n, before.get(n, '')).strip()}" for n in failed)
    # (What a test that passed has measured: the lines of its that begin so.)
    told = [(n, line[6:]) for n, text in said.items() for line in text.splitlines() if line.startswith("told: ")]
    return results, time.monotonic() - start, show, told


def why_said(why):
    """The reasons of one kind as one: which file is missing doesn't matter, nor which test runs another."""
    if re.match(r"run (by|in a child)", why):
        return "run by another test, in a process of its own"
    if re.match(r"(a measurement|a timing run|by hand|prints times|writes (files|pictures))", why):
        return "a measurement, or material for people and other programs: run by hand"
    if re.search(r"(in the corpus|dfv-bench-data|corpus' JPEGs)", why):
        return "the bench corpus, or a part of it, isn't on this machine"
    if re.search(r"^no font (has|to) |HarfBuzz", why):
        return "no font with the letters, or no HarfBuzz to compare with, on this machine"
    if "Windows' own profile" in why:
        return "Windows' own colour profile isn't on this machine (it is Microsoft's: not sent there)"
    if "meta-made" in why:
        return "make_meta.py's files aren't on this machine (made by hand: they want OpenCV)"
    return why


def run(report, part):
    with open(LIST, encoding="utf-8") as fh:
        tests = json.load(fh)["tests"]
    for folder in {t["program"].rpartition("/release/")[0] for t in tests}:     # (CARGO_TARGET_TMPDIR; cargo isn't always there)
        os.makedirs(os.path.join(NATIVE, folder, "tmp"), exist_ok=True)
    everything, bad = {}, []
    assert LONG <= {t["name"] for t in tests}, "a test program in LONG has another name now"
    jobs = [(t, ()) for t in tests if not part or (t["name"] in LONG) == (part == 1)]
    for test, more in jobs:     # (It grows.)
        results, seconds, show, told = run_one(test, more)
        jobs += [(test, ("--ignored", "--exact", name)) for n, name in ALONE if n == test["name"] and not more and name in results]
        jobs += [(test, ("--exact", name)) for n, name in QUIET if n == test["name"] and not more]
        for name, (state, why) in results.items():
            whole = f'{test["name"]} {name}'
            systems, reason = KNOWN.get(whole, ((), ""))
            if state == "failed" and sys.platform in systems:
                results[name] = "known", reason
            everything[whole] = results[name]
        count = collections.Counter(state for state, _ in results.values())
        if not results and not more:
            continue        # (Nothing in it is for this system.)
        print(f'{test["name"]}: {", ".join(f"{n} {state}" for state, n in sorted(count.items()))} in {seconds:.1f} s', flush=True)
        for name, line in told:
            print(f"  {name}: {line}")
        nothing = more and not count["passed"] + count["skipped"]       # (It has another name now.)
        if count["failed"] or nothing or count["known"]:
            bad += [test["name"]] if count["failed"] or nothing else []
            print(f"::group::{test['name']} failed\n{show}\n::endgroup::", flush=True)
    total = collections.Counter(state for state, _ in everything.values())
    print(f"\n{total['passed']} passed, {total['failed']} failed, {total['skipped']} skipped in whole or in part, {total['ignored']} ignored, "
          f"{total['known']} failed for a known reason")
    for state in ("known", "skipped", "ignored"):
        for why, n in collections.Counter(why_said(w) for s, w in everything.values() if s == state).most_common():
            print(f"  {n} {state}: {why}")
    for name, (state, why) in everything.items():
        if state in ("failed", "known"):
            print(f"::{'error' if state == 'failed' else 'warning'}::{name} failed {why}")
    if report:
        os.makedirs(os.path.dirname(os.path.abspath(report)), exist_ok=True)
        with open(report, "w", encoding="utf-8") as fh:
            json.dump({n: [s, why_said(w)] for n, (s, w) in everything.items()}, fh, indent=0)
    return 1 if bad or total["failed"] or not total["passed"] else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("what", choices=("build", "run", "pack"))
    parser.add_argument("folder", nargs="?")
    parser.add_argument("--report")
    parser.add_argument("--part", type=int, choices=(0, 1, 2), default=0)
    a = parser.parse_args()
    return build() if a.what == "build" else pack(a.folder) if a.what == "pack" else run(a.report, a.part)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.exit(main())
