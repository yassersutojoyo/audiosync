"""Has a build print each fresh read of the default and each new mismatch on its
standard error, for the storm's count: count_asks.py <registry.rs>."""
import sys

LINES = [
    ("*locked(&self.shared.mismatch) = Mismatch::Unseen;", "a write"),
    ("*locked(&shared.mismatch) = Mismatch::Unseen;", "a notice"),
    ("let _ = self.commands.send(Command::AskDefaults { reply });", "in the wait"),
    ("let Some(followed) = follow_defaults(&held.registry,", "asked"),
]
path = sys.argv[1]
with open(path) as file:
    text = file.read()
for code, says in LINES:
    if text.count(code) != 1:
        sys.exit(f"{text.count(code)} of {code}")
    text = text.replace(code, f'eprintln!("MISMATCH {says}");\n{code}')
with open(path, "w") as file:
    file.write(text)
