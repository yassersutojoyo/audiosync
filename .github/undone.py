"""Undoes one rule of the fresh read at a time, and the count of the computer's own
output as a speaker, and has its test turn red for that rule: run from desktop/, with the PipeWire daemon and sinks of the live tests."""
import re
import subprocess
import sys

READ = "src/audio/pipewire/registry.rs", "audio::pipewire::live_tests::"
SPEAKERS = "src/adapter.rs", "adapter::tests::"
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
     r'^\["lost in on: on", .*"lost in stopped: stopped"'),
    ("(f) no fresh read inside the wait, after a spent ask",
     "if written.elapsed() >= READ_AFRESH_AFTER", "if written.elapsed() >= Duration::MAX",
     "a_give_back_whose_notice_is_lost_after_a_spent_ask", r"failed: a Stop, given back$"),
    ("the computer's own output isn't a speaker",
     "output.enabled && (output.playing || output.plays_original))\n            || self", "output.enabled && output.playing)\n            || self",
     "the_last_off_ends_a_session_whose_only_speaker_was_the_computers_own_output", r"left: \[true, true\]$", SPEAKERS),
    ("the computer's own output isn't a speaker, On then Off at once",
     "output.enabled && (output.playing || output.plays_original))\n            || self", "output.enabled && output.playing)\n            || self",
     "on_then_off_at_once_ends_the_session", r"left: \[false, true\]$", SPEAKERS),
]


def undone(rule, code, instead, test, why, where=READ):
    """What is wrong with this row, or None."""
    said = played(where, code, instead, test)
    if not re.search(rf"^test {where[1]}{test} \.\.\. (.*\n)*?.*FAILED$", said, re.M):
        return f"{test} didn't turn red"
    if not re.search(why, said, re.M):
        return f"{test} is red for another reason than {why}"
    return None


def played(where, code, instead, test):
    """What the test says with `instead` in place of `code`."""
    source, tests = where
    with open(source) as file:
        green = file.read()
    if green.count(code) != 1:
        sys.exit(f"the patch doesn't apply, {green.count(code)} of {code!r}")
    try:
        with open(source, "w") as file:
            file.write(green.replace(code, instead))
        done = subprocess.run(["cargo", "test", "--locked", "--", "--include-ignored", "--show-output", "--test-threads", "1",
                               "--exact", tests + test], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    finally:
        with open(source, "w") as file:
            file.write(green)
    print(done.stdout, flush=True)
    return done.stdout


said = []
for rule, *patch in ROWS:
    print(f"\n-- undone: {rule}", flush=True)
    wrong = undone(rule, *patch)
    said.append((wrong, f"UNDONE {rule}: " + (f"WRONG, {wrong}" if wrong else f"{patch[2]} turns red")))
print("\n".join(line for _, line in said))
sys.exit(any(wrong for wrong, _ in said))
