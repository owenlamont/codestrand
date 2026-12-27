"""Arranges one capture: `measure.py CAPTURE BINARY WORK LIMIT_SECONDS [ARGS...]`.

CAPTURE is `all`, or labels joined by commas. Stops once directories are arranged.
"""

import os
import re
import subprocess
import sys
import time
from pathlib import Path


def fetch(name: str, sha: str, path: Path) -> None:
    url = f"https://github.com/beeware/{name}"
    pinned = "refs/heads/pinned"
    for command in (
        ["init", "-q", "--bare", str(path)],
        ["-C", str(path), "fetch", "-q", "--no-tags", url, f"{sha}:{pinned}"],
        ["-C", str(path), "symbolic-ref", "HEAD", pinned],
    ):
        subprocess.run(["git", *command], check=True)


def capture(names: str, work: Path) -> tuple[Path, list[str]]:
    listed = Path(__file__).with_name("beeware.txt").read_text(encoding="utf-8")
    rows = [line.split() for line in listed.splitlines()]
    if names != "all":
        rows = [row for row in rows if row[0] in names.split(",")]
    text = []
    for name, sha, state in rows:
        path = work / "repos" / name
        if not path.exists():
            fetch(name, sha, path)
        archived = str(state == "archived").lower()
        text.append(
            f'[[repositories]]\npath = "{path}"\nlabel = "{name}"\n'
            f"archived = {archived}\n"
        )
    manifest = work / "capture.toml"
    manifest.write_text("\n".join(text), encoding="utf-8")
    return manifest, [row[0] for row in rows]


def main() -> None:
    names, binary, work, limit = sys.argv[1:5]
    work = Path(work)
    manifest, labels = capture(names, work)
    log = work / "measure.err"
    command = [binary, "layout-quality", "/dev/null", "--no-cache"]
    command += ["--repositories-file", str(manifest), *sys.argv[5:]]
    environment = os.environ | {"CODESTRAND_TRACE_PLANNING": "1"}
    peak, done, seen = 0, False, 0
    started = time.monotonic()
    with log.open("w", encoding="utf-8") as errors:
        process = subprocess.Popen(command, stderr=errors, env=environment)
        while not done and process.poll() is None:
            if time.monotonic() - started > float(limit):
                break
            time.sleep(1)
            status = Path(f"/proc/{process.pid}/status").read_text(encoding="utf-8")
            if found := re.search(r"VmHWM:\s+(\d+)", status):
                peak = int(found[1]) // 1024
            lines = log.read_text(encoding="utf-8").splitlines(keepends=True)
            lines = [line for line in lines if line.endswith("\n")]
            for line in lines[seen:]:
                if line.startswith(("PROBE", "directory epochs")):
                    print(f"{time.monotonic() - started:.0f}s {line}", end="")
                    sys.stdout.flush()
            seen = len(lines)
            done = any(line.startswith("PROBE stage=arrange") for line in lines)
        process.kill()
        process.wait()
    text = log.read_text(encoding="utf-8")
    rows = []
    pattern = r"PROBE repo=(\d+) .*timed=(\d+) slowest=(\S+).* wall=(\S+) cpu=(\S+)"
    for repo, timed, slowest, wall, cpu in re.findall(pattern, text):
        rows.append((float(wall), float(cpu), int(timed), float(slowest), int(repo)))
    whole = sum(row[0] for row in rows) or 1.0
    print(
        f"SUMMARY done={done} repositories={len(rows)} wall={whole:.1f} "
        f"cpu={sum(row[1] for row in rows):.1f} hits={sum(row[2] for row in rows)} "
        f"peak_mib={peak} threads={os.cpu_count()}"
    )
    for wall, cpu, timed, slowest, repo in sorted(rows, reverse=True):
        print(
            f"ROW {labels[repo]} wall={wall:.1f} share={wall / whole:.3f} "
            f"cores={cpu / max(wall, 1e-3):.2f} hits={timed} slowest={slowest}"
        )
    if not done:
        print("\n".join(text.splitlines()[-20:]))


if __name__ == "__main__":
    main()
