"""Undoes one rule of the fresh read at a time and has its test turn red for that
rule, and takes out the line no test needs, which must leave its tests green: run
from desktop/, with the PipeWire daemon and sinks of the live tests."""
import re
import subprocess
import sys

SOURCE = "src/audio/pipewire/registry.rs"
TESTS = "audio::pipewire::live_tests::"
ROWS = [
    ("(a) asks at the first look",
     "looks == Mismatch::SeenOnce", "looks == Mismatch::Unseen",
     "a_notice_between_two_looks_leaves_nothing_to_ask", r"left: \(false, \(0, 0\), 1\)$"),
    ("(b) asks again at every look",
     "looks == Mismatch::SeenOnce", "looks != Mismatch::Unseen",
     "a_lasting_mismatch_is_asked_about_once_until_the_next_write", r"left: \(\(0, 19\), "),
    ("(c) the answer doesn't end with the read",
     "|asked| asked.seq == seq)", "|asked| asked.seq == seq && asked.seen.get())",
     "a_read_without_a_default_ends_at_once_and_changes_nothing", r"^2\d\d(\.\d+)?ms$"),
    ("(d) the old binding dropped when the bind fails",
     "    let Some(followed) = follow_defaults(&held.registry,", "    defaults.held = None;\n    let Some(followed) = follow_defaults(&held.registry,",
     "a_failed_read_leaves_the_defaults_followed", r'left: Some\("as-[ab]"\)$'),
    ("(A) a value told again opens a new episode",
     "if sinks(&graph) != before {", "if key.is_some() || sinks(&graph) != before {",
     "values_told_after_the_read_ended_open_no_new_episode", r"left: \(0, 0, ([2-9]|1\d)\)$"),
    ("(f) no fresh read inside the wait",
     "if written.elapsed() >= READ_AFRESH_AFTER", "if written.elapsed() >= Duration::MAX",
     "a_default_set_that_is_never_told_is_read_afresh_once",
     r'^\["lost in on, true: on", .*"lost in on, false: on", .*"lost in stopped, true: stopped".*"lost in stopped, false: stopped"'),
]
# The notice of the written value opens the episode, and the same value is never written twice.
NEEDLESS = ("(e) write() opens no episode by itself",
            "        *locked(&self.shared.mismatch) = Mismatch::Unseen;\n", "",
            ["a_lasting_mismatch_is_asked_about_once_until_the_next_write", "fifty_fresh_reads_all_bring_the_default"])


# Printed with the line and without it: the same rows mean no scene needs it.
GIVEN_BACK = "a_give_back_whose_notice_is_lost_after_a_spent_ask"


def undone(green, rule, code, instead, test, why):
    """What is wrong with this row, or None."""
    said = played(green, code, instead, test)
    if not re.search(rf"^test {TESTS}{test} \.\.\. (.*\n)*?.*FAILED$", said, re.M):
        return f"{test} didn't turn red"
    if not re.search(why, said, re.M):
        return f"{test} is red for another reason than {why}"
    return None


def played(green, code, instead, *tests):
    """What the tests say with `instead` in place of `code`."""
    if green.count(code) != 1:
        sys.exit(f"the patch doesn't apply, {green.count(code)} of {code!r}")
    with open(SOURCE, "w") as file:
        file.write(green.replace(code, instead))
    done = subprocess.run(["cargo", "test", "--locked", "--", "--ignored", "--show-output", "--test-threads", "1", "--exact",
                           *(TESTS + test for test in tests)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    print(done.stdout, flush=True)
    return done.stdout


with open(SOURCE) as file:
    green = file.read()
said = []
try:
    for rule, *patch in ROWS:
        print(f"\n-- undone: {rule}", flush=True)
        wrong = undone(green, rule, *patch)
        said.append((wrong, f"UNDONE {rule}: " + (f"WRONG, {wrong}" if wrong else f"{patch[2]} turns red")))
    rule, code, instead, tests = NEEDLESS
    print(f"\n-- taken out: {rule}", flush=True)
    passed = f"test result: ok. {len(tests)} passed" in played(green, code, instead, *tests)
    said.append((not passed, f"TAKEN OUT {rule}: " + (f"{len(tests)} tests stay green" if passed else "WRONG, a test needs it")))
    rows = []
    for at, now in [("with the line", code), ("with the line out", instead)]:
        print(f"\n-- a give-back whose notice is lost, {at}", flush=True)
        told = played(green, code, now, GIVEN_BACK)
        rows.append(re.findall(r"^ROW .*$", told, re.M) if "test result: ok. 1 passed" in told else [])
        said.append((len(rows[-1]) != 20, f"GIVEN BACK {at}: {len(rows[-1])} of 20 rows"))
    for ours, out in zip(*rows):
        said.append((ours != out, "SAME " + ours if ours == out else f"DIFFERS with the line: {ours}\n        line out:      {out}"))
finally:
    with open(SOURCE, "w") as file:
        file.write(green)
print("\n".join(line for _, line in said))
sys.exit(any(wrong for wrong, _ in said))
