"""Has a build print each fresh read of the default, each new mismatch and the ms of each
read in a wait on its standard error, for the storm's count: count_asks.py <registry.rs>."""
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
for code, prints in [
    ("let _ = self.commands.send(Command::AskDefaults { reply });\n",
     'eprintln!("READ {}", written.elapsed().as_millis());\n'),
    ("std::thread::sleep(Duration::from_millis(20));\n        }\n",
     'if untold.is_none() {\neprintln!("WAITED {}", written.elapsed().as_millis());\n}\n'),
]:
    if text.count(code) != 1:
        sys.exit(f"{text.count(code)} of {code}")
    text = text.replace(code, code + prints)
with open(path, "w") as file:
    file.write(text)
