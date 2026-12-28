"""Measurement only: one table of the runs that save-ab.sh made."""
import pathlib
import re
import sys

out = pathlib.Path(sys.argv[1])
print("| Run | p50 ms | p95 ms | p99 ms | Saves | WAL kB per save | Records per save "
      "| Syncs per save | ms per sync | fdatasync probe |")
print("| :-- | --: | --: | --: | --: | --: | --: | --: | --: | :-- |")
for summary in sorted(out.glob("*.md")):
    run = summary.stem
    row = re.search(r"^\| match_settings_save \| \d+ \| \d+ \| (\S+) \| (\S+) \| (\S+) \|",
                    summary.read_text(), re.M)
    times = row.groups() if row else ("?", "?", "?")
    samples = []
    for line in (out / f"{run}.wal.csv").read_text().splitlines():
        parts = line.split(",")
        if len(parts) == 7:
            samples.append([float(part) for part in parts])
    wal = ["?"] * 5
    if samples:
        # The paced pass is 500 saves, each one version higher: from the last look before the
        # first save to the first look after the last one. The seed's own jobs lie before that.
        high = samples[-1][1]
        low = min(s[1] for s in samples if high - s[1] <= 500)
        base = [s for s in samples if s[1] == low][-1]
        end = [s for s in samples if s[1] == high][0]
        saves = high - low
        if saves > 0:
            delta = [b - a for a, b in zip(base, end)]
            wal = [f"{saves:.0f}", f"{delta[4] / 1024 / saves:.1f}", f"{delta[2] / saves:.0f}",
                   f"{delta[5] / saves:.2f}", f"{delta[6] / max(delta[5], 1):.2f}"]
    probe = re.search(r"^\s+fdatasync\s+(.*)$", (out / f"{run}.fsync.txt").read_text(), re.M)
    print("| " + " | ".join([run, *times, *wal, probe.group(1).strip() if probe else "?"]) + " |")
