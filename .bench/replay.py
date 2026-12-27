"""Samples the two layout replays of one capture separately.

`replay.py CAPTURE WORK`: needs `codestrand-base` in WORK and `perf` on the path.
"""

import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path

from measure import capture

LIMIT_SECONDS = 1_500
ENDS = {"replay": "PROBE stage=replay", "second": "PROBE stage=second_replay"}
REPORTS = {
    "self-main": ["--no-children", "-g", "none", "--tid"],
    "inclusive-main": ["--children", "-g", "none", "--tid"],
    "callers-main": ["--no-children", "-g", "caller,2,callee", "--tid"],
}


def record(name: str, pid: int, logs: Path) -> subprocess.Popen[bytes]:
    data = str(logs / f"{name}.data")
    command = ["perf", "record", "-q", "-e", "cpu-clock", "-F", "149", "-g"]
    return subprocess.Popen([*command, "-o", data, "-p", str(pid)])


def report(name: str, pid: int, logs: Path) -> None:
    data = str(logs / f"{name}.data")
    base = ["perf", "report", "--stdio", "--no-inline", "-i", data]
    wanted = {kind: [*args, str(pid)] for kind, args in REPORTS.items()}
    wanted["threads"] = ["--no-children", "-g", "none", "--sort", "comm,tid"]
    wanted["self-all"] = ["--no-children", "-g", "none", "--sort", "comm,symbol"]
    for kind, args in wanted.items():
        command = [*base, "--percent-limit", "0.5", *args]
        done = subprocess.run(command, capture_output=True, text=True, check=False)
        (logs / f"{name}.{kind}.txt").write_text(done.stdout, encoding="utf-8")
        shown = [x for x in done.stdout.splitlines() if x and not x.startswith("#")]
        print(f"== {name} {kind} rc={done.returncode}")
        if kind != "callers-main":
            print("\n".join(line[:180] for line in shown[:45]), flush=True)
        if done.returncode:
            print(done.stderr[-600:])


def main() -> None:
    work = Path(sys.argv[2])
    manifest, _ = capture(sys.argv[1], work)
    logs = work / "logs"
    logs.mkdir()
    log = logs / "run.err"
    command = [str(work / "codestrand-base"), "layout-quality", "/dev/null"]
    command += ["--no-cache", "--repositories-file", str(manifest)]
    environment = os.environ | {"CODESTRAND_TRACE_PLANNING": "1"}
    started = time.monotonic()
    with log.open("w", encoding="utf-8") as errors:
        process = subprocess.Popen(command, stderr=errors, env=environment)
        for name, end in ENDS.items():
            sampler = record(name, process.pid, logs)
            while process.poll() is None and end not in log.read_text(encoding="utf-8"):
                if time.monotonic() - started > LIMIT_SECONDS:
                    break
                time.sleep(0.2)
            sampler.send_signal(signal.SIGINT)
            sampler.wait(timeout=120)
        process.kill()
        process.wait()
    text = log.read_text(encoding="utf-8")
    print("\n".join(re.findall(r"^PROBE stage.*", text, re.MULTILINE)))
    for name in ENDS:
        report(name, process.pid, logs)


if __name__ == "__main__":
    main()
