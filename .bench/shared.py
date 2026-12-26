"""Plans with and without sharing: `shared.py CAPTURE KINDS BINARY WORK`.

KINDS lists the runs in order, as in `shared-unshared`.
"""

import os
import subprocess
import sys
import time
from pathlib import Path

from curves import fetch, rows

LIMIT_SECONDS = 90 * 60


def main() -> None:
    capture, kinds = sys.argv[1:3]
    binary, work = Path(sys.argv[3]), Path(sys.argv[4])
    owner, repositories = rows(capture)
    text = []
    for name, (sha, archived) in repositories.items():
        path = work / "repos" / name
        fetch(owner, name, sha, path)
        text.append(
            f'[[repositories]]\npath = "{path}"\nlabel = "{name}"\n'
            f"archived = {str(archived).lower()}\n"
        )
    manifest = work / "capture.toml"
    manifest.write_text("\n".join(text), encoding="utf-8")
    logs = work / "logs"
    logs.mkdir()
    command = [binary, "layout-quality", "/dev/null", "--repositories-file", manifest]
    complete = True
    for turn, kind in enumerate(kinds.split("-")):
        environment = dict(os.environ)
        if kind == "unshared":
            environment["BENCH_UNSHARED"] = "1"
        log = logs / f"{capture}-{turn}-{kind}.err"
        started = time.monotonic()
        with log.open("w", encoding="utf-8") as errors:
            process = subprocess.Popen(command, stderr=errors, env=environment)
            done = False
            while not done and time.monotonic() - started < LIMIT_SECONDS:
                ended = process.poll() is not None
                done = "directory_plan_seconds=" in log.read_text(encoding="utf-8")
                if ended:
                    break
                time.sleep(1)
            process.kill()
            process.wait()
        lines = log.read_text(encoding="utf-8").splitlines()
        for line in lines:
            if line.startswith(("directory", "error", "Error")):
                print(line[:300])
        drawing, moves = (
            sum(float(line.split()[at]) for line in lines if line.startswith(name))
            for name, at in (("DRAW ", 7), ("MOVE ", 5))
        )
        print(f"DONE {kind} done={done} drawing={drawing:.1f} moves={moves:.1f}")
        complete &= done
    sys.exit(not complete)


if __name__ == "__main__":
    main()
