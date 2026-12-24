"""What a stress run found (scripts/container/stress.sh), for its log and the job
summary: each test that failed with its rate and where, what each block ran, and
the wall-clock gates missed under the load, apart, as they say nothing there.

Reads DIR/blocks.tsv and DIR/block-*.xml, and the summaries of earlier nights
under PRIOR when it is given (any `*.md` below it); writes DIR/summary.md, adds it
to $GITHUB_STEP_SUMMARY and names each failure in an annotation under
GITHUB_ACTIONS.
Exits 1 when a test failed RED_AT times or more, or twice and also twice or more on
one of the earlier nights, or other than by its own panic (a crash, a timeout), or a
block didn't run or no test ran, so a run that never happened can't pass as a clean
one. A test that panicked once in the night is a WARN with its rate, and so is one
that panicked twice for the first time in those nights: at this load a long night
always has a failure somewhere and now and then the same one twice, and a night red
for that is a night nobody reads (decisions.md robustness, nightly-green). Self-test: scripts/container/test-stress-summary.sh
"""

import csv
import glob
import os
import re
import sys
import xml.etree.ElementTree as ElementTree

# How many panics of one test in one night make the night red by themselves. Two
# do only with two or more on an earlier night (PRIOR): ten tests each failed one
# to three runs in about 240 over ten nights of this load, a test runs about 24
# times a night, and at those rates one of them fails twice in a night about one
# night in ten, while the same one twice tonight and on one of seven nights before
# is about one night in fifty. The faults this job found failed twice or more on
# a night in five to eight (decisions.md nightly-green).
RED_AT = 3
# A row of the "Failed" table of a summary: the test and how often it failed.
FAILED_ROW = re.compile(r"^\| `([^`]+)` \| (\d+)/\d+ ")


def earlier_repeats(prior):
    """The tests ("binary name") that failed twice or more on a night under `prior`."""
    names = set()
    for path in glob.glob(os.path.join(prior, "**", "*.md"), recursive=True):
        table = False
        with open(path, encoding="utf-8", errors="replace") as f:
            for line in f:
                if line.startswith("**"):
                    table = line.startswith("**Failed**")
                row = FAILED_ROW.match(line) if table else None
                if row and int(row.group(2)) >= 2:
                    names.add(row.group(1))
    return names

GATE_MARK = "timing gate missed"


def is_gate_miss(text):
    """Every panic in the failure's output carries the gate marker, and there is
    one: as gate-misses.sh judges a log, so a crash or a timeout is no miss."""
    lines = text.splitlines()
    panics = [i for i, line in enumerate(lines) if re.match(r"thread .* panicked at ", line)]
    return bool(panics) and all(
        i + 1 < len(lines) and lines[i + 1].startswith(GATE_MARK) for i in panics
    )


def is_own_panic(text):
    """The test failed by its own panic, and nothing killed it or ran it out of
    nextest's time (a test's own "timed out waiting" is its own panic)."""
    return bool(re.search(r"^thread .* panicked at ", text, re.M)) and not re.search(
        r"aborted with signal|\btest timed out\b|\bTIMEOUT\b", text
    )


def read(directory):
    """Returns ({(binary, test): record}, blocks, runs in total)."""
    with open(os.path.join(directory, "blocks.tsv"), encoding="utf-8") as f:
        blocks = {row["block"]: row for row in csv.DictReader(f, delimiter="\t")}
    tests = {}
    runs = 0
    for path in sorted(glob.glob(os.path.join(directory, "block-*.xml"))):
        block = re.search(r"block-(\d+)-", os.path.basename(path)).group(1)
        load = blocks.get(block, {})
        where = f"-j {load.get('jobs', '?')} beside {load.get('spinners', '?')}"
        for suite in ElementTree.parse(path).getroot().findall("testsuite"):
            binary = re.sub(r"@stress-\d+$", "", suite.get("name"))
            for case in suite.findall("testcase"):
                runs += 1
                record = tests.setdefault(
                    (binary, case.get("name")),
                    {"ran": 0, "failed": 0, "panics": 0, "gates": 0, "where": {}, "first": ""},
                )
                record["ran"] += 1
                bad = case.find("failure")
                if bad is None:
                    bad = case.find("error")
                if bad is None:
                    continue
                text = "\n".join((bad.get("message") or "", bad.text or ""))
                if is_gate_miss(bad.text or ""):
                    record["gates"] += 1
                    continue
                record["failed"] += 1
                record["panics"] += is_own_panic(text)
                record["where"][where] = record["where"].get(where, 0) + 1
                if not record["first"]:
                    record["first"] = " ".join(text.split())[:300]
    return tests, blocks, runs


def rate(part, whole):
    return f"{part}/{whole} ({100 * part / whole:.1f}%)"


def report(tests, blocks, runs, repeats=frozenset()):
    failed = sorted(
        ((k, r) for k, r in tests.items() if r["failed"]),
        key=lambda item: -item[1]["failed"] / item[1]["ran"],
    )
    again = {k for k, r in failed if r["failed"] >= 2 and " ".join(k) in repeats}
    red = [
        (k, r)
        for k, r in failed
        if r["failed"] >= RED_AT or k in again or r["panics"] < r["failed"]
    ]
    gates = sorted((k, r) for k, r in tests.items() if r["gates"])
    broken = [row for row in blocks.values() if row["status"] != "0"]
    seconds = sum(int(row["seconds"]) for row in blocks.values())
    out = [
        "### Stress run\n",
        f"{runs} test runs of {len(tests)} tests in {len(blocks)} blocks, "
        f"{seconds / 60:.0f} min: {len(failed)} tests failed ({len(red)} of them "
        f"fail the night), {len(gates)} missed a wall-clock gate.\n",
    ]
    if failed:
        out += [
            f"**Failed** ({RED_AT} times or more, twice and twice on an earlier night, or a "
            "crash or timeout: fails; once, or twice for the first time: WARN)\n",
            "| test | failed | under | first failure |",
            "|---|---|---|---|",
        ]
        for (binary, name), r in failed:
            under = ", ".join(f"{w}: {n}" for w, n in sorted(r["where"].items()))
            first = r["first"].replace("|", "\\|")
            rated = rate(r["failed"], r["ran"])
            if (binary, name) in again:
                rated += ", and twice or more on an earlier night"
            out.append(f"| `{binary} {name}` | {rated} | {under} | {first} |")
        out.append("")
    if gates:
        out += ["**Gates missed under the load (not failures)**\n", "| test | missed |", "|---|---|"]
        out += [f"| `{b} {n}` | {rate(r['gates'], r['ran'])} |" for (b, n), r in gates]
        out.append("")
    if broken:
        out += ["**Blocks that didn't run**\n"]
        out += [f"- block {row['block']}: nextest exited {row['status']}" for row in broken]
        out.append("")
    out += [
        "**Blocks**\n",
        "| block | tier | -j | spinners | partitions | seconds |",
        "|---|---|---|---|---|---|",
    ]
    out += [
        f"| {r['block']} | {r['tier']} | {r['jobs']} | {r['spinners']} | {r['partitions']} | {r['seconds']} |"
        for r in blocks.values()
    ]
    return "\n".join(out) + "\n", failed, red, broken


def main(directory, prior=None):
    tests, blocks, runs = read(directory)
    repeats = earlier_repeats(prior) if prior else frozenset()
    text, failed, red, broken = report(tests, blocks, runs, repeats)
    print(text)
    with open(os.path.join(directory, "summary.md"), "w", encoding="utf-8") as f:
        f.write(text)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as f:
            f.write(text)
    if os.environ.get("GITHUB_ACTIONS"):
        for (binary, name), r in failed:
            kind = "error" if ((binary, name), r) in red else "warning"
            print(f"::{kind} title=stress: {name}::{binary} {name} failed {rate(r['failed'], r['ran'])}")
    if not runs:
        print("stress: no test ran", file=sys.stderr)
    return 1 if red or broken or not runs else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:3]))
