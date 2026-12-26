"""Times every contributor window of the eighty repositories as it is planned.

`windows.py start BINARY WORK` plans until done or out of time; `windows.py wait WORK
MINUTES` prints what is there by then.
"""

import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

from planning import capture

LIMIT_SECONDS = 300 * 60
PEAK = re.compile(r"VmHWM:\s+(\d+)")
RESIDENT = re.compile(r"VmRSS:\s+(\d+)")


def start(binary: Path, work: Path) -> None:
    logs = work / "logs"
    manifest = capture("eighty", work)
    command = [binary, "layout-quality", "/dev/null", "--repositories-file", manifest]
    environment = os.environ | {
        "BENCH_ALL_WINDOWS": "1",
        "CODESTRAND_TRACE_PLANNING": "1",
    }
    log = logs / "plan.err"
    seen, tick, state, peak, resident = 0.0, 0, "running", 0, 0
    with (
        log.open("w", encoding="utf-8") as errors,
        log.open(encoding="utf-8") as reader,
        (logs / "windows.jsonl").open("w", encoding="utf-8", buffering=1) as out,
    ):
        began = time.monotonic()
        process = subprocess.Popen(command, stderr=errors, env=environment)
        part = ""
        while state == "running":
            time.sleep(0.2)
            ended = process.poll() is not None
            if not ended:
                status = Path(f"/proc/{process.pid}/status").read_text(encoding="utf-8")
                if found := PEAK.search(status):
                    peak = int(found[1])
                if found := RESIDENT.search(status):
                    resident = int(found[1])
            now = time.monotonic() - began
            *lines, part = (part + reader.read()).split("\n")
            for line in lines:
                row = {"at_s": round(now, 1), "peak_mib": peak // 1024}
                row["resident_mib"] = resident // 1024
                if found := re.match(r"global_plan_seconds=([\d.]+)", line):
                    row["global_plan_s"] = float(found[1])
                elif found := re.match(r"directory_plan_seconds=([\d.]+)", line):
                    row["directory_plan_s"] = float(found[1])
                elif found := re.match(r"travel_window end=(\S+).*tick=(\d+)", line):
                    history, boundary = float(found[1]), int(found[2])
                    row |= {"history_s": history, "playback_s": boundary / 60}
                    row["window_playback_s"] = (boundary - tick) / 60
                    tick = boundary
                elif found := re.match(r"window_plan_seconds=([\d.]+)", line):
                    seen += float(found[1])
                    row |= {"window_plan_s": float(found[1]), "windows_plan_s": seen}
                elif line.startswith("load_plan_seconds="):
                    state = "done"
                else:
                    continue
                out.write(json.dumps(row) + "\n")
            if state == "running" and ended:
                state = f"exit {process.returncode}"
            elif state == "running" and now > LIMIT_SECONDS:
                state = "out of time"
        process.kill()
        process.wait()
        end = {"state": state, "at_s": round(now, 1), "peak_mib": peak // 1024}
        out.write(json.dumps(end) + "\n")


def wait(work: Path, minutes: float) -> None:
    file = work / "logs/windows.jsonl"
    until = time.monotonic() + minutes * 60
    text = ""
    while time.monotonic() < until:
        text = file.read_text(encoding="utf-8") if file.exists() else ""
        if '"state"' in text:
            break
        time.sleep(5)
    print(text)
    print((work / "windows.out").read_text(encoding="utf-8")[-2000:])


if __name__ == "__main__":
    if sys.argv[1] == "start":
        start(Path(sys.argv[2]), Path(sys.argv[3]))
    else:
        wait(Path(sys.argv[2]), float(sys.argv[3]))
