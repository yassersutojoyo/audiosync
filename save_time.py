import os, sys, time, statistics, tempfile
d = sys.argv[1]
data = b"x" * 16384
path = os.path.join(d, "whole-first-start-sync.json")
def once(n):
    new = path + ".tmp"
    t = time.perf_counter()
    with open(new, "wb") as f:
        f.write(data); f.flush(); os.fsync(f.fileno())
    os.replace(new, path)
    return (time.perf_counter() - t) * 1000
runs = []
for n in range(60):
    runs.append(once(n)); time.sleep(0.05)
runs.sort()
print(f"{sys.platform}: median {statistics.median(runs):.1f} ms, 95% {runs[56]:.1f}, max {runs[-1]:.1f}")
os.remove(path)
