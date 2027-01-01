"""The reports of all machines side by side, as Markdown (native.yml).

    python3 native/ci/report.py FOLDER

FOLDER has a folder report-MACHINE for each, with run_tests.py's tests.json and
sweep.py's sweep.json; report-MACHINE-1 and -2 where two of a kind shared the
tests, and -3 where a third swept. Ends with 1 when a machine's report is missing.
"""
import collections
import json
import os
import sys

MACHINES = ("windows-2025", "windows-11-arm", "macos-26", "macos-26-intel", "ubuntu-24.04", "ubuntu-24.04-arm",
            "ubuntu-24.04-glibc-2.28", "ubuntu-24.04-arm-glibc-2.28")
SHARED = ("windows-2025", "windows-11-arm", "macos-26-intel")


def table(head, rows):
    print("| " + " | ".join(head) + " |\n|" + "---|" * len(head))
    for row in rows:
        print("| " + " | ".join(str(c) for c in row) + " |")
    print()


def main():
    tests, sweeps, missing = {}, {}, []
    for machine in MACHINES:
        parts = ("-1", "-2") if machine in SHARED else ("",)
        # (Which of the two swept is native.yml's to say.)
        swept = next((p for p in (*parts, "-3") if os.path.exists(os.path.join(sys.argv[1], f"report-{machine}{p}", "sweep.json"))), parts[-1])
        for name, part, to in (*(("tests.json", part, tests) for part in parts), ("sweep.json", swept, sweeps)):
            path = os.path.join(sys.argv[1], f"report-{machine}{part}", name)
            if os.path.exists(path):
                with open(path, encoding="utf-8") as fh:
                    to.setdefault(machine, {}).update(json.load(fh))
            else:
                missing.append(f"{name} of {machine}{part}")

    print("## Tests\n")
    states = ("passed", "failed", "known", "skipped", "ignored")
    table(("machine", *("failed for a known reason" if s == "known" else s for s in states)), ((m, *(sum(s == state for s, _ in t.values()) for state in states)) for m, t in tests.items()))
    failed = [(m, name, why) for m, t in tests.items() for name, (state, why) in t.items() if state in ("failed", "known")]
    if failed:
        table(("failed on", "test", "known"), failed)
    whys = collections.defaultdict(collections.Counter)
    for m, t in tests.items():
        for state, why in t.values():
            if state in ("skipped", "ignored"):
                whys[state, why][m] += 1
    table(("why not run (skipped: in whole or in part)", *tests), ((f"{state}: {why}", *(n[m] or "" for m in tests)) for (state, why), n in sorted(whys.items())))
    whose = [(name, ", ".join(m for m, t in tests.items() if name not in t)) for name in sorted({n for t in tests.values() for n in t})]
    print(f"<details><summary>Tests that only some machines have</summary>\n")
    table(("test", "not on"), (row for row in whose if row[1]))
    print("</details>\n\n## The program over the fixtures\n")

    print("Files that open / largest difference from Windows' pixels, in levels:\n")
    kinds = sorted({k for s in sweeps.values() for k in s["kinds"]})

    def cell(row):
        return f"{row['open']} / {row['largest']}" if row and row["open"] else "-"
    table(("kind", *sweeps), ((k, *(cell(s["kinds"].get(k)) for s in sweeps.values())) for k in kinds))
    print("What a system can't read yet (files here):\n")
    table(("kind", *sweeps), ((k, *((s["kinds"].get(k) or {}).get("not_yet") or "" for s in sweeps.values()))
                              for k in kinds if any((s["kinds"].get(k) or {}).get("not_yet") for s in sweeps.values())))
    print("Saved and read back (mean difference in levels):\n")
    table(("format", *sweeps), ((f, *(s["formats"].get(f, "") for s in sweeps.values()))
                                for f in dict.fromkeys(f for s in sweeps.values() for f in s["formats"])))
    faults = [(m, f.replace("|", "/").replace("\n", " ")) for m, s in sweeps.items() for f in s["faults"]]
    if faults:
        table(("machine", "fault"), faults)
    if missing:
        print("Missing: " + ", ".join(missing))
    return 1 if missing else 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.exit(main())
