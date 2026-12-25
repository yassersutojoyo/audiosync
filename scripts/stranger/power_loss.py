"""What the two power-loss measurements share."""

import os
import random
import statistics
from pathlib import Path

# The desktop test that times AudioSync's volume writes. Its first write, to
# half way, comes right after its OUTPUT line and is followed by three quiet
# seconds; ended within them, it is one write by AudioSync's own driver.
TEST = "how_long_a_written_volume_takes_to_show"
FIRST_LEVEL = 0.5


def save_settings(path, order):
    """The steps of `data_folder::write_atomically`: a new file, flushed, then renamed over the old one."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".tmp")
    with open(temporary, "xb") as file:
        file.write(f'{{"order":"{order}","rest":"{" " * 4000}"}}\n'.encode())
        file.flush()
        os.fsync(file.fileno())
    os.replace(temporary, path)


def pause(shortest, longest):
    """A wait of any length, so the writes meet the system's timers at any point."""
    return random.uniform(shortest, longest)


def summary(log, title, name, times):
    known = sorted(time for time in times if time is not None)
    row = f"RESULT {title}: {name}: writes={len(times)}"
    if known:
        row += f" median_s={statistics.median(known):.2f} shortest_s={known[0]:.2f} longest_s={known[-1]:.2f}"
    row += f" never={len(times) - len(known)}"
    log(row)
    path = os.environ.get("GITHUB_STEP_SUMMARY")
    if path:
        with open(path, "a", encoding="utf-8") as file:
            file.write(f"- {row}\n")
