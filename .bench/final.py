"""Alternates two builds up to one point: `final.py DATA WINDOWS ROUNDS WORK`.

Stops after WINDOWS contributor windows, or before the first where WINDOWS is 0.
"""

import os
import re
import subprocess
import sys
import time
from pathlib import Path

from planning import RANGES, capture, most, total

LIMIT_SECONDS = 100 * 60


def measure(binary: Path, source: list[str], log: Path, windows: int) -> str:
    command = [binary, "layout-quality", "/dev/null", *source]
    environment = os.environ | {
        "BENCH_ALL_WINDOWS": "1",
        "CODESTRAND_TRACE_PLANNING": "1",
    }
    last = f"\nplanning_trace window={windows - 1 if windows else 'global'} "
    peak, wall = 0, 0.0
    with log.open("w", encoding="utf-8") as errors:
        started = time.monotonic()
        process = subprocess.Popen(command, stderr=errors, env=environment)
        done = False
        while not done and process.poll() is None and wall < LIMIT_SECONDS:
            time.sleep(0.1)
            wall = time.monotonic() - started
            status = Path(f"/proc/{process.pid}/status").read_text(encoding="utf-8")
            if found := re.search(r"VmHWM:\s+(\d+)", status):
                peak = int(found[1]) // 1024
            done = last in log.read_text(encoding="utf-8")
        time.sleep(0.5)
        process.kill()
        process.wait()
    text = log.read_text(encoding="utf-8")
    if not done:
        return f"UNFINISHED rc={process.returncode} {text[-1500:]}"
    lines = text.splitlines()
    drawing, moves = (
        sum(float(line.split()[at]) for line in lines if line.startswith(tag))
        for tag, at in (("DRAW ", 7), ("MOVE ", 5))
    )
    window = [line for line in lines if re.match(r"planning_trace window=\d", line)]
    contributors = sum(total(line, "total_s") for line in window)
    ticks = sum(total(line, r"\S*ticks_replayed") for line in window)
    layout = total(text, r"build\.scheduled_layout_s")
    parts = {
        "import_s": total(text, "import_seconds"),
        "tiles_s": total(text, r"build\.plan_repositories\.plan_tiles_s"),
        "directories_s": layout + total(text, "directory_plan_seconds"),
        "contributors_s": contributors,
    }
    fields = {
        "wall_s": wall,
        **parts,
        "rest_s": wall - sum(parts.values()),
        "drawing_s": drawing,
        "moves_s": moves,
        "drawings": total(text, "drawings"),
        "directory_limit_hits": total(text, "time_limits"),
        "worst_directory_change_s": most(text, "slowest_change_s"),
        "tile_limit_hits": total(text, "limit_hits"),
        "us_per_tick": 1e6 * contributors / ticks if ticks else 0.0,
        "ticks": ticks,
        "peak_mib": peak,
    }
    return " ".join(f"{name}={value:.2f}" for name, value in fields.items())


def main() -> None:
    data, work = sys.argv[1], Path(sys.argv[4])
    windows, rounds = map(int, sys.argv[2:4])
    logs = work / "logs"
    logs.mkdir()
    source = ["--repositories-file", str(capture(data, work)), *RANGES.get(data, [])]
    with (logs / "results.txt").open("w", encoding="utf-8") as out:
        for index in range(rounds):
            for build in ("base", "head") if index % 2 == 0 else ("head", "base"):
                log = logs / f"{index}-{build}.err"
                row = measure(work / f"codestrand-{build}", source, log, windows)
                line = f"RESULT {data} windows={windows} round={index} {build} {row}"
                print(line, flush=True)
                print(line, file=out, flush=True)


if __name__ == "__main__":
    main()
