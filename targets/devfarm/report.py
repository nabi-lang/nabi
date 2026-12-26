"""Summarizes a corpus run: a junit.xml (targets/android Corpus), an
xcodebuild test log (targets/ios Corpus.m, a method per case) or the log
of a device run (a method per group of cases, what `corpus:` lines say)
with the list of its cases:

    python3 report.py <junit.xml | xcodebuild.log | log.txt cases.txt>

prints "N of M cases ran, K failed", then each failing case with the
first line of what differed, each skipped one with its reason and those
that did not run. Exits 1 when a case failed or did not run.
"""

import re
import sys
import xml.etree.ElementTree as ET

RESULT = re.compile(r"^Test [Cc]ase '-\[\w+ test_(\w+)\]' (passed|failed|skipped)")
MESSAGE = re.compile(r"-\[\w+ test_(\w+)\] : (?:failed - |Test skipped - )(.*)")


def junit(path):
    suite = ET.parse(path).getroot()
    out = []
    for c in suite.iter("testcase"):
        f = c.find("failure")
        if f is None:
            f = c.find("error")
        s = c.find("skipped")
        if f is not None:
            out.append((c.get("name"), "failed", f.get("message") or ""))
        elif s is not None:
            out.append((c.get("name"), "skipped", s.get("message") or ""))
        else:
            out.append((c.get("name"), "passed", ""))
    return out


def xcodebuild(path):
    msgs, out = {}, []
    with open(path, errors="replace") as f:
        for line in f:
            r = RESULT.match(line)
            if r:
                out.append((r[1], r[2], msgs.get(r[1], "")))
                continue
            m = MESSAGE.search(line)
            if m and m[1] not in msgs:
                msgs[m[1]] = m[2].strip()
    return out


LINE = re.compile(r"corpus: (run|pass|skip|FAIL) (\w+)(?:: (.*))?$")
STATES = {"pass": "passed", "skip": "skipped", "FAIL": "failed"}


def device(path, cases):
    got = {}
    with open(path, errors="replace") as f:
        for line in f:
            m = LINE.search(line.rstrip())
            if not m:
                continue
            if m[1] == "run":
                got.setdefault(m[2], ("failed", "the app ended while it ran"))
            else:
                got[m[2]] = (STATES[m[1]], m[3] or "")
    with open(cases) as f:
        names = sorted(f.read().split())
    return [(n, *got.get(n, ("lost", ""))) for n in names]


def main():
    path = sys.argv[1]
    with open(path, "rb") as f:
        xml = f.read(64).lstrip().startswith(b"<")
    if xml:
        cases = junit(path)
    elif len(sys.argv) > 2:
        cases = device(path, sys.argv[2])
    else:
        cases = xcodebuild(path)
    failed = [(n, m) for n, st, m in cases if st == "failed"]
    lost = [n for n, st, _ in cases if st == "lost"]
    skipped = [(n, m) for n, st, m in cases if st == "skipped"]
    ran = len(cases) - len(skipped) - len(lost)
    print(f"{ran} of {len(cases)} cases ran, {len(failed)} failed")
    for name, msg in failed:
        print(f"  FAIL {name}: {msg}")
    for name, msg in skipped:
        print(f"  skip {name}: {msg}")
    if lost:
        print(f"  {len(lost)} did not run: {' '.join(lost)}")
    return 1 if failed or lost or not cases else 0


if __name__ == "__main__":
    sys.exit(main())
