"""Undoes one rule of the fresh read at a time and has its test turn red for that
rule: run from desktop/, with the PipeWire daemon and sinks of the live tests."""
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
    ("(e) the app's own write opens no new episode",
     "        *locked(&self.shared.mismatch) = Mismatch::Unseen;\n", "",
     "a_lasting_mismatch_is_asked_about_once_until_the_next_write", r"left: \(Ok\(\(\)\), \(0, 0\)\)$"),
    ("(A) a value told again opens a new episode",
     "if sinks(&graph) != before {", "if key.is_some() || sinks(&graph) != before {",
     "values_told_after_the_read_ended_open_no_new_episode", r"left: \(0, 0, ([2-9]|1\d)\)$"),
]


def undone(green, rule, code, instead, test, why):
    """What is wrong with this row, or None."""
    if green.count(code) != 1:
        return f"the patch doesn't apply, {green.count(code)} of {code!r}"
    with open(SOURCE, "w") as file:
        file.write(green.replace(code, instead))
    done = subprocess.run(["cargo", "test", "--locked", "--", "--ignored", "--test-threads", "1", "--exact", TESTS + test],
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    print(done.stdout, flush=True)
    if not re.search(rf"^test {TESTS}{test} \.\.\. (.*\n)*?.*FAILED$", done.stdout, re.M):
        return f"{test} didn't turn red"
    if not re.search(why, done.stdout, re.M):
        return f"{test} is red for another reason than {why}"
    return None


with open(SOURCE) as file:
    green = file.read()
said = []
try:
    for rule, *patch in ROWS:
        print(f"\n-- undone: {rule}", flush=True)
        wrong = undone(green, rule, *patch)
        said.append((wrong, f"UNDONE {rule}: " + (f"WRONG, {wrong}" if wrong else f"{patch[2]} turns red")))
finally:
    with open(SOURCE, "w") as file:
        file.write(green)
print("\n".join(line for _, line in said))
sys.exit(any(wrong for wrong, _ in said))
