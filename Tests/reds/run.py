#!/usr/bin/env python3
"""Shows each fix's red tests failing on the code from before that fix.

manifest.json names, per tree, a commit of this branch whose tests are in and
whose fix is not, and the tests (Rust) or checks (Swift) it brings: "red" is
the commit the tests were written in, "fix" the one that made them pass.
Every tree is checked out next to this repository and only its own tests run,
so nothing here is rewritten to make a test fail. "repair" says what was
changed in a tree that didn't compile, or in a test that stood beside its
fault, and why.

    run.py rust --set desktop|crates --shard 1/5 --work DIR --out FILE
    run.py swift --shard 1/3 --work DIR --out FILE
    run.py summary DIR --of rust|swift

One line per test: RED (it ran and failed, with where and why), PASSED (it
can't show the fault), COMPILE (it names something only the fix adds, with
the compiler's words), ABSENT (not built on this system), NONE (no result).
A test function the compiler refuses is taken out and the rest of its tree
runs without it.
"""
import argparse
import json
import os
import platform
import re
import signal
import subprocess
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
OS = {"Darwin": "macOS"}.get(platform.system(), platform.system())
CARGO = os.environ.get("REDS_CARGO", "cargo")
BUILD_LIMIT = 45 * 60
RUN_LIMIT = 10 * 60
ALONE_LIMIT = 4 * 60
ROUNDS = 10
# The version that has every fix of 22 December; a test written since keeps its first text.
FIXED = "8d1765426"
PACKAGES = {
    "core": "audiosync-core",
    "airplay": "audiosync-airplay",
    "cast": "audiosync-cast",
    "remote": "audiosync-remote",
    "desktop": "audiosync-desktop",
}

RESULT = re.compile(r"^test (\S+)(?: - should panic)? \.\.\. (ok|FAILED|ignored)", re.M)
LISTED = re.compile(r"^(\S+): test$", re.M)
SECTION = re.compile(r"^---- (\S+) stdout ----\n(.*?)(?=^---- \S+ stdout ----$|^failures:$|\Z)", re.M | re.S)
RUST_ERROR = re.compile(r"^error(\[E\d+\])?: ([^\n]*)\n(?:\s*\n)*\s*--> ([^\n]+?):(\d+):\d+", re.M)
FN = re.compile(r"^(\s*)(?:pub(?:\([^)]*\))? )?(?:const )?(?:async )?(?:unsafe )?fn (\w+)")
SWIFT_ERROR = re.compile(r"main\.swift:(\d+):\d+: error: ([^\n]*)")
SWIFT_RESULT = re.compile(r"^(?:✅ PASS|❌ FAIL)  (.*)$", re.M)


def say(line):
    print(line, flush=True)


def git(where, *args):
    subprocess.run(["git", "-C", where, *args], check=True, stdout=subprocess.DEVNULL)


def tree_id(where, spec):
    done = subprocess.run(["git", "-C", where, "rev-parse", spec], capture_output=True, text=True)
    return done.stdout.strip() if done.returncode == 0 else None


def run(command, where, limit, env=None):
    """(exit code or None after the limit, output)"""
    group = {} if os.name == "nt" else {"start_new_session": True}
    child = subprocess.Popen(
        command, cwd=where, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, **group
    )
    late = threading.Event()

    def stop():
        late.set()
        if os.name == "nt":
            subprocess.run(["taskkill", "/PID", str(child.pid), "/T", "/F"], capture_output=True)
        else:
            os.killpg(child.pid, signal.SIGKILL)

    timer = threading.Timer(limit, stop)
    timer.start()
    out = child.communicate()[0].decode("utf-8", "replace").replace("\r\n", "\n")
    timer.cancel()
    return (None if late.is_set() else child.returncode), out


def checkout(work, commit):
    if not os.path.isdir(work):
        git(ROOT, "worktree", "add", "--detach", "--force", work, commit)
    git(work, "checkout", "--quiet", "--force", "--detach", commit)


def shard(items, spec):
    part, parts = (int(n) for n in spec.split("/"))
    return items[(part - 1) * len(items) // parts : part * len(items) // parts]


class Report:
    def __init__(self, path):
        self.path = path
        self.rows = []

    def add(self, status, kind, name, tree, detail=""):
        detail = " ".join(detail.split())[:400]
        self.rows.append(
            dict(status=status, os=OS, kind=kind, name=name, red=tree["red"], detail=detail)
        )
        say(f"{status:8}{kind} {name}  [{tree['red']}, before {tree['fix']}]  {detail}")
        with open(self.path, "w", encoding="utf-8") as handle:
            json.dump(self.rows, handle, ensure_ascii=False, indent=0)


# Rust


def target(path):
    crate, rest = path.split("/", 1)
    if rest.startswith("tests/"):
        return ("--test", rest.split("/")[1].removesuffix(".rs"))
    return ("--bin", "audiosync") if crate == "desktop" else ("--lib",)


def test_code_from(path, lines):
    """The first line (from 0) of `path` that holds test code, or None."""
    if "/tests/" in path or path.endswith("tests.rs"):
        return 0
    for number, line in enumerate(lines):
        if re.match(r"\s*(?:pub(?:\([^)]*\))? )?mod \w*tests?\w* \{", line):
            return number
    return None


def enclosing_fn(lines, at, first):
    """(name, start, end) of the outermost function around line `at`, or None."""
    best = None
    for start in range(at, first - 1, -1):
        found = FN.match(lines[start])
        if not found:
            continue
        indent = found.group(1)
        end = start
        if not lines[start].rstrip().endswith("}"):
            end = next((n for n in range(start + 1, len(lines)) if lines[n].rstrip() == indent + "}"), None)
        if end is None or end < at:
            continue
        if best is None or len(indent) < len(best[3]):
            best = (found.group(2), start, end, indent)
    return best


def as_now(shown, name):
    """The test's text in the version that has every fix, or None."""
    done = subprocess.run(["git", "-C", ROOT, "show", f"{FIXED}:{shown}"], capture_output=True)
    lines = done.stdout.decode("utf-8", "replace").split("\n")
    at = next((n for n, line in enumerate(lines) if FN.match(line) and FN.match(line).group(2) == name), None)
    around = enclosing_fn(lines, at, at) if at is not None else None
    return lines[around[1] : around[2] + 1] if around else None


def drop_refused(work, crate, out, owed, swapped):
    """Takes out the test functions the compiler refuses. {name: why}, or None when it can't.

    An owed test the fix's author reworded later gets its present text first.
    """
    if f"could not compile `{PACKAGES[crate]}`" not in out:
        say(f"        another crate doesn't build: {out[-300:]}")
        return None
    dropped, cuts, edits = {}, {}, {}
    for code, message, path, number in RUST_ERROR.findall(out):
        path = path.replace("\\", "/")
        full = os.path.normpath(os.path.join(work, crate, path))
        if not os.path.isfile(full):
            full = os.path.normpath(os.path.join(work, path))
        if not os.path.isfile(full):
            continue
        shown = os.path.relpath(full, work).replace("\\", "/")
        with open(full, encoding="utf-8", newline="") as handle:
            lines = handle.read().split("\n")
        why, at = f"{code or 'error'}: {message} ({shown}:{number})", int(number) - 1
        first = test_code_from(shown, lines)
        if first is None or at < first:
            say(f"        the compiler refuses code outside the tests: {why}")
            return None
        around = enclosing_fn(lines, at, first)
        if around:
            name, start, end, _ = around
            now = as_now(shown, name) if name in owed and name not in swapped else None
            if now and now != lines[start : end + 1]:
                swapped[name] = why
                edits.setdefault(full, []).append((start, end, now))
                continue
            if name in swapped and any(start == s for s, _, _ in edits.get(full, ())):
                continue
            while start > first and re.match(r"\s*(#\[|//)", lines[start - 1]):
                start -= 1
            dropped.setdefault(name, why)
            cuts.setdefault(full, set()).update(range(start, end + 1))
            continue
        # An import only the fix adds: the tests that use it are refused in the next round.
        begin = next((n for n in range(at, first - 1, -1) if re.match(r"\s*(pub )?use ", lines[n])), None)
        if "unresolved import" not in message or begin is None:
            say(f"        no test function around it: {why}")
            return None
        finish = next(n for n in range(begin, len(lines)) if ";" in lines[n])
        cuts.setdefault(full, set())
        for wanted in re.findall(r"`([^`]+)`", message):
            word = wanted.split("::")[-1]
            text = "\n".join(lines[begin : finish + 1])
            fewer = re.sub(rf"(?<![\w:]){re.escape(word)}\b,?[ \t]*", "", text)
            if "{" not in text or fewer == text:
                cuts[full].update(range(begin, finish + 1))
            lines[begin : finish + 1] = fewer.split("\n")
        with open(full, "w", encoding="utf-8", newline="") as handle:
            handle.write("\n".join(lines))
    for full in {*cuts, *edits}:
        with open(full, encoding="utf-8", newline="") as handle:
            lines = handle.read().split("\n")
        for n in cuts.get(full, ()):
            lines[n] = None
        for start, end, now in edits.get(full, ()):
            lines[start : end + 1] = ["\n".join(now)] + [None] * (end - start)
        with open(full, "w", encoding="utf-8", newline="") as handle:
            handle.write("\n".join(line for line in lines if line is not None))
    return dropped if cuts or edits else None


def panic(section):
    found = re.search(r"panicked at ([^\n]+):\n?(.*?)(?=^note: |^stack backtrace|\Z)", section, re.M | re.S)
    if found:
        return f"{found.group(1)}: {found.group(2).strip()}"
    return section.strip()[-300:]


def rust_unit(work, unit, report):
    tree, crate = unit["tree"], unit["crate"]
    checkout(work, tree["tree"])
    say(f"\n{crate} at {tree['red']}, before {tree['fix']}: {tree['subject']}")
    if tree.get("repair"):
        say(f"        repaired: {tree['repair']}")
    where = os.path.join(work, crate)
    groups = {}
    for test in unit["tests"]:
        groups.setdefault(target(test["file"]), []).append(test["name"])
    for args, names in groups.items():
        command = [CARGO, "test", "--no-fail-fast", *args]
        left, why, built, swapped = list(names), {}, False, {}
        for _ in range(ROUNDS):
            code, out = run([*command, "--no-run"], where, BUILD_LIMIT)
            if "could not compile" not in out:
                built = code == 0
                break
            gone = drop_refused(work, crate, out, left, swapped)
            if gone is None:
                break
            why.update(gone)
            left = [name for name in left if name not in why]
            if not left:
                break
        for name in names:
            if name in why:
                report.add("COMPILE", crate, name, tree, why[name])
            elif name in swapped:
                say(f"        {name} runs with its present text; the first one: {swapped[name]}")
        if not left:
            continue
        if not built:
            errors = "; ".join(f"{c} {m} ({p}:{n})" for c, m, p, n in RUST_ERROR.findall(out)[:3])
            for name in left:
                report.add("COMPILE" if errors else "NONE", crate, name, tree, errors or out[-400:])
            continue
        out = run([*command, "--", "--include-ignored", *left], where, RUN_LIMIT)[1]
        rust_results(command, where, out, left, crate, tree, report)


def outside(where, name, detail):
    """Where a panic is when it isn't in the test's own function."""
    place = re.match(r"([^\n:]+\.rs):(\d+):", detail)
    path = os.path.join(where, place.group(1).replace("\\", "/")) if place else ""
    if not os.path.isfile(path):
        return " (not at a line of the test)" if detail else ""
    with open(path, encoding="utf-8") as handle:
        lines = handle.read().split("\n")
    around = enclosing_fn(lines, int(place.group(2)) - 1, 0)
    return "" if around and around[0] == name else f" (in {around[0] if around else place.group(1)}, not in the test)"


def rust_results(command, where, out, names, crate, tree, report):
    def read(text):
        found = {}
        sections = dict(SECTION.findall(text))
        for path, result in RESULT.findall(text):
            found[path.split("::")[-1]] = (result, panic(sections.get(path, "")))
        return found

    results, listed = read(out), None
    for name in names:
        result = results.get(name)
        if result is None:
            if listed is None:
                listing = run([*command, "--", "--list"], where, RUN_LIMIT)[1]
                listed = {path.split("::")[-1] for path in LISTED.findall(listing)}
            if name not in listed:
                report.add("ABSENT", crate, name, tree)
                continue
            # Its process ended before it could tell: alone, it takes no other test along.
            code, alone = run([*command, "--", "--include-ignored", name], where, ALONE_LIMIT)
            result = read(alone).get(name)
            if result is None:
                how = "it never ended" if code is None else f"its process ended with {code}"
                report.add("RED" if code is None or code else "NONE", crate, name, tree, f"{how}: {alone[-300:]}")
                continue
        if result[0] == "FAILED":
            report.add("RED", crate, name, tree, result[1] + outside(where, name, result[1]))
        else:
            report.add("PASSED" if result[0] == "ok" else "NONE", crate, name, tree)


# Swift


def swift_script(work):
    """The logic suite's own build line, without the checks and suites around it."""
    with open(os.path.join(work, "Tests", "run-tests.sh"), encoding="utf-8") as handle:
        head = handle.read().split("\nstatus=0\n")[0]
    path = os.path.join(work, "Tests", "reds-logic.sh")
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(
            head + '\nSWIFT_OPT=-Onone build logic Tests/logictest.swift "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}"'
            ' -- "${CORE[@]}"\nfinished=1\necho "▶ built"\n"$OUT/logic/run"\n'
        )
    return ["bash", path]


def drop_refused_swift(path, out):
    """Takes out the top-level blocks the compiler refuses. [(text, why)], or None when it can't."""
    with open(path, encoding="utf-8") as handle:
        lines = handle.read().split("\n")
    gone, cut = [], set()
    for number, message in SWIFT_ERROR.findall(out):
        at = int(number) - 1
        if at in cut:
            continue
        start = next((n for n in range(at, -1, -1) if lines[n] and not lines[n][0].isspace() and lines[n][0] not in "})/"), 0)
        end = start
        if lines[start].endswith("{"):
            end = next((n for n in range(start + 1, len(lines)) if lines[n].startswith("}")), start)
        else:
            while end + 1 < len(lines) and (lines[end + 1][:1].isspace() or lines[end + 1][:1] in ("}", ")")):
                end += 1
        if end < at:
            say(f"        no block around it: {message} (logictest.swift:{number})")
            return None
        gone.append(("\n".join(lines[start : end + 1]), f"{message} (Tests/logictest.swift:{number})"))
        cut.update(range(start, end + 1))
    if not cut:
        return None
    with open(path, "w", encoding="utf-8") as handle:
        handle.write("\n".join(line for n, line in enumerate(lines) if n not in cut))
    return gone


def spoken(name):
    return name.replace('\\"', '"').replace("\\\\", "\\")


def swift_unit(work, tree, report, built_core):
    checkout(work, tree["tree"])
    say(f"\nSwift at {tree['red']}, before {tree['fix']}: {tree['subject']}")
    names = tree["checks"]
    core = [tree_id(work, f"HEAD:{part}") for part in ("core", "airplay", "cast", "scripts/build_core.sh")]
    if core != built_core:
        code, out = run(["bash", "scripts/build_core.sh"], work, BUILD_LIMIT)
        if code != 0:
            for name in names:
                report.add("COMPILE", "swift", name, tree, "the core: " + out[-300:])
            return None
    logic = os.path.join(work, "Tests", "logictest.swift")
    left, why, out = list(names), {}, ""
    for _ in range(ROUNDS):
        code, out = run(swift_script(work), work, BUILD_LIMIT)
        if "▶ built" in out:
            break
        gone = drop_refused_swift(logic, out)
        if gone is None:
            break
        for name in list(left):
            text = next((reason for block, reason in gone if f'"{name}"' in block), None)
            if text:
                why[name] = text
                left.remove(name)
        if not left:
            break
    for name in names:
        if name in why:
            report.add("COMPILE", "swift", name, tree, why[name])
    lines = [(line.startswith("❌"), line.split("  ", 1)[1]) for line in out.splitlines() if line[:1] in "✅❌" and "  " in line]
    for name in left:
        if "▶ built" not in out:
            errors = "; ".join(f"{message} (logictest.swift:{n})" for n, message in SWIFT_ERROR.findall(out)[:3])
            report.add("COMPILE" if errors else "NONE", "swift", name, tree, errors or out[-400:])
            continue
        mine = [(failed, text) for failed, text in lines if text == spoken(name) or text.startswith(spoken(name) + "  — ")]
        failed = [text for bad, text in mine if bad]
        if failed:
            report.add("RED", "swift", name, tree, failed[0][len(spoken(name)) :].strip(" —") or "the check is false")
        elif mine:
            report.add("PASSED", "swift", name, tree)
        else:
            report.add("NONE", "swift", name, tree, "the suite ended before it: " + out[-300:])
    return core


# The three commands


def load():
    with open(os.path.join(HERE, "manifest.json"), encoding="utf-8") as handle:
        return json.load(handle)


def units(manifest, which):
    out = []
    for tree in manifest["rust"]:
        crates = {}
        for test in tree["tests"]:
            crates.setdefault(test["file"].split("/")[0], []).append(test)
        for crate, tests in crates.items():
            if (crate == "desktop") != (which == "desktop"):
                continue
            if OS != "Windows" and all(test.get("windows") for test in tests):
                continue
            if OS != "Linux" and all(test.get("linux") for test in tests):
                continue
            out.append(dict(tree=tree, crate=crate, tests=tests))
    # One crate's trees follow one another, so each builds on the one before.
    return sorted(out, key=lambda unit: unit["crate"])


def summary(folder, which):
    manifest, rows = load(), []
    for name in sorted(os.listdir(folder)):
        with open(os.path.join(folder, name), encoding="utf-8") as handle:
            rows += json.load(handle)
    seen = {}
    for row in rows:
        seen.setdefault((row["kind"], row["name"], row["red"]), {})[row["os"]] = row
    if which == "swift":
        owed = [("swift", name, tree) for tree in manifest["swift"] for name in tree["checks"]]
    else:
        owed = [(t["file"].split("/")[0], t["name"], tree) for tree in manifest["rust"] for t in tree["tests"]]
    kinds = {}
    for kind, name, tree in owed:
        got = seen.get((kind, name, tree["red"]), {})
        states = {row["status"] for row in got.values()}
        where = ", ".join(f"{system} {row['status']}" for system, row in sorted(got.items()))
        detail = next((r["detail"] for s in ("RED", "COMPILE", "NONE") for r in got.values() if r["status"] == s), "")
        if "RED" in states:
            verdict = "RED"
        elif "PASSED" in states:
            verdict = "NOT RED"
        elif "COMPILE" in states:
            verdict = "COMPILE"
        else:
            verdict = "NO RESULT"
        kinds.setdefault(verdict, []).append(kind)
        state = f"{tree['red']}{', repaired' if tree.get('repair') else ''}, before {tree['fix']}"
        say(f"{verdict:10}{kind} {name}  [{state}]  ({where or 'none'})  {detail}")
    count = {verdict: len(names) for verdict, names in kinds.items()}
    for verdict in sorted(kinds):
        say(f"{verdict}: " + ", ".join(f"{k} {kinds[verdict].count(k)}" for k in sorted(set(kinds[verdict]))))
    line = (
        f"REDS {which}: {count.get('RED', 0)} of {len(owed)} red, {count.get('COMPILE', 0)} can't compile without the fix, "
        f"{count.get('NOT RED', 0)} not red, {count.get('NO RESULT', 0)} without a result"
    )
    say(line)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as handle:
            handle.write(line + "\n")
    return 1 if count.get("NOT RED") or count.get("NO RESULT") else 0


def main():
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("what", choices=["rust", "swift", "summary"])
    parser.add_argument("folder", nargs="?")
    parser.add_argument("--set", choices=["desktop", "crates"], default="crates")
    parser.add_argument("--of", choices=["rust", "swift"], default="rust")
    parser.add_argument("--shard", default="1/1")
    parser.add_argument("--work", default=os.path.join(ROOT, "..", "red"))
    parser.add_argument("--out", default="reds.json")
    options = parser.parse_args()
    if options.what == "summary":
        return summary(options.folder, options.of)
    work, report, manifest = os.path.abspath(options.work), Report(options.out), load()
    if options.what == "rust":
        for unit in shard(units(manifest, options.set), options.shard):
            rust_unit(work, unit, report)
    else:
        core = None
        for tree in shard(manifest["swift"], options.shard):
            core = swift_unit(work, tree, report, core)
    counts = {}
    for row in report.rows:
        counts[row["status"]] = counts.get(row["status"], 0) + 1
    say("this job: " + ", ".join(f"{status} {n}" for status, n in sorted(counts.items())))
    return 0


if __name__ == "__main__":
    sys.exit(main())
