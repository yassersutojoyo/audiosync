"""Whether slow output sets, or the version, decide if the next stream starts at once or waits as the source changes (this branch only).
Takes the log of a job with quick output sets and the log of the same job with slow ones, or one log alone, for where its versions first part."""
import collections
import re
import sys

SOURCE = re.compile(r"SOURCE (\S+) (.*?) \| to (\S+): (.*?), (\d+) ms for real, the next stream (starts at once|waits|is none)")


def changes(path):
    """By version, scene and turn: the outputs set, the ms for real and what the next stream did."""
    turns, found = collections.Counter(), {}
    with open(path, encoding="utf-8", errors="replace") as file:
        for line in file:
            if told := SOURCE.search(line):
                scene = told[1], told[2]
                found[(*scene, turns[scene])] = int(told[4].split(" ")[0]), int(told[5]), told[6], told[4]
                turns[scene] += 1
    return found


def first_apart(log):
    """The first change of each scene where the versions are on another side, and whether their work until then was equal."""
    said = collections.Counter()
    for _, name in sorted({change[:2] for change in log if change[0] == "0.9.4"}):
        equal = True
        for turn in range(sum(change[:2] == ("0.9.4", name) for change in log)):
            had, has = log.get(("0.9.4", name, turn)), log.get(("0.9.5", name, turn))
            if has is None:
                said["in one version alone"] += 1
                break
            equal = equal and had[3] == has[3]
            if had[2] != has[2]:
                said[f"first apart at change {turn + 1}, work until and in it {'equal' if equal else 'not equal'}"] += 1
                break
        else:
            said["never apart"] += 1
    for what, count in sorted(said.items()):
        print(f"FIRST {count} scenes: {what}")


if len(sys.argv) == 2:
    first_apart(changes(sys.argv[1]))
    sys.exit()
quick, slow = (changes(path) for path in sys.argv[1:3])
for version in ("0.9.4", "0.9.5"):
    both = sorted(change for change in quick.keys() & slow.keys() if change[0] == version)
    apart = [change for change in both if quick[change][2] != slow[change][2]]
    print(f"SIDES {version}: {len(both)} changes in both logs, {len(apart)} on another side with slow output sets, "
          f"{len({change for change in quick.keys() ^ slow.keys() if change[0] == version})} in one log alone")
    for change in apart:
        print(f"SIDE {version} turn {change[2]}: quick {quick[change][:3]}, slow {slow[change][:3]}: {change[1]}")
    for name, log in (("quick", quick), ("slow", slow)):
        kinds = collections.defaultdict(list)
        for change, (sets, ms, then, _) in log.items():
            if change[0] == version:
                kinds[then, sets].append(ms)
        for (then, sets), ms in sorted(kinds.items()):
            print(f"TIME {version} {name}: {len(ms)} changes, {sets} outputs set, the next stream {then}: {min(ms)}-{max(ms)} ms for real")
for name, log in (("quick", quick), ("slow", slow)):
    pairs = [(log[change], log[("0.9.5", *change[1:])]) for change in log if change[0] == "0.9.4" and ("0.9.5", *change[1:]) in log]
    print(f"VERSIONS {name}: {len(pairs)} changes in both versions, {sum(had[2] != has[2] for had, has in pairs)} on another side")
