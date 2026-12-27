"""Counts what changes per tick in the two layout replays: `count.py CAPTURE WORK`."""

import os
import subprocess
import sys
import time
from pathlib import Path

from measure import capture

LIMIT_SECONDS = 2_400


def main() -> None:
    work = Path(sys.argv[2])
    manifest, _ = capture(sys.argv[1], work)
    log = work / "count.err"
    command = [str(work / "codestrand-count"), "layout-quality", "/dev/null"]
    command += ["--no-cache", "--repositories-file", str(manifest)]
    environment = os.environ | {"CODESTRAND_TRACE_PLANNING": "1"}
    started = time.monotonic()
    with log.open("w", encoding="utf-8") as errors:
        process = subprocess.Popen(command, stderr=errors, env=environment)
        while process.poll() is None and time.monotonic() - started < LIMIT_SECONDS:
            if "PROBE stage=second_replay" in log.read_text(encoding="utf-8"):
                break
            time.sleep(1)
        process.kill()
        process.wait()
    lines = log.read_text(encoding="utf-8").splitlines()
    wanted = [line for line in lines if line.startswith(("COUNT", "PROBE stage"))]
    print("\n".join(wanted or lines[-20:]))


if __name__ == "__main__":
    main()
