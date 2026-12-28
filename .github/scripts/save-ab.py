"""Measurement only: one table for each pass of the runs that save-ab.sh made."""
import pathlib
import re
import sys

out = pathlib.Path(sys.argv[1])
ONE_SESSION = 50
ROW = re.compile(r"^\| match_settings_save \| (\d+) \| (\d+) \| (\S+) \| (\S+) \| (\S+) \|", re.M)


def wal(samples, low, high):
    """The WAL from the last look at version `low` to the first look at version `high`."""
    before = [s for s in samples if s[1] <= low]
    after = [s for s in samples if s[1] >= high]
    if high <= low or not before or not after:
        return ["?"] * 5
    delta = [b - a for a, b in zip(before[-1], after[0])]
    saves = high - low
    return [f"{saves:.0f}", f"{delta[4] / 1024 / saves:.1f}", f"{delta[2] / saves:.0f}",
            f"{delta[5] / saves:.2f}", f"{delta[6] / max(delta[5], 1):.2f}"]


def probe(text, name):
    row = re.search(rf"^\| match_settings_save \| {name} \|(.*)\|$", text, re.M)
    cells = [cell.strip() for cell in row.group(1).split("|")] if row else []
    # Requests, p50, p95, CPU of the API, PostgreSQL and the load tool, share, running, lock.
    return [cells[4], cells[8]] if len(cells) > 8 else ["?", "?"]


paced, free, single = [], [], []
for summary in sorted(out.glob("*.md")):
    run, text = summary.stem, summary.read_text()
    judged, _, rest = text.partition("### Without a pause")
    first, second = ROW.search(judged), ROW.search(rest)
    samples = []
    for line in (out / f"{run}.wal.csv").read_text().splitlines():
        parts = line.split(",")
        if len(parts) == 7:
            samples.append([float(part) for part in parts])
    saved = [int(m[1]) - int(m[2]) if m else 0 for m in (first, second)]
    # Each answered save is one version. The passes are the last thing a run does.
    last = samples[-1][1] if samples else 0
    middle = last - ONE_SESSION - saved[1]
    walls = [wal(samples, middle - saved[0], middle), wal(samples, middle, middle + saved[1])]
    sync = re.search(r"^\s+fdatasync\s+(.*)$", (out / f"{run}.fsync.txt").read_text(), re.M)
    speed = sync.group(1).strip() if sync else "?"
    for rows, match, columns, extra in ((paced, first, walls[0], []),
                                        (free, second, walls[1], probe(text, "without a pause"))):
        times = [match[2], *match.groups()[2:]] if match else ["?"] * 4
        rows.append([run, *times, *columns, *extra, speed])
    one = re.search(r"^\| match_settings_save \| one session \| \d+ \| (\S+) \| (\S+) \|", text, re.M)
    single.append([run, *(one.groups() if one else "??"), *probe(text, "one session")])

common = ["Run", "Errors", "p50 ms", "p95 ms", "p99 ms", "Saves", "WAL kB per save",
          "Records per save", "Syncs per save", "ms per sync"]
extra = ["PostgreSQL CPU ms", "Lock ms"]
for title, head, rows in (
    ("Paced, 50 people", [*common, "fdatasync probe"], paced),
    ("Without a pause, 50 sessions", [*common, *extra, "fdatasync probe"], free),
    ("One session", ["Run", "p50 ms", "p95 ms", *extra], single),
):
    print(f"\n### {title}\n\n| " + " | ".join(head) + " |\n|" + " --- |" * len(head))
    for row in rows:
        print("| " + " | ".join(row) + " |")
