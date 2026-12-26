"""Logs one kind of directory plan: `curves.py CAPTURE KIND ONLY BINARY WORK`."""

import os
import subprocess
import sys
import time
from pathlib import Path

LIMIT_SECONDS = 280 * 60
RUFF = {"ruff": ["ec86a4e960199b527b6645c40c7c4e7a56f70e6c", False]}
EIGHT = (
    "batavia",
    "beeware-docs-tools",
    "beeware.github.io",
    "briefcase",
    "colosseum",
    "ouroboros",
    "travertino",
    "voc",
)
KINDS = {
    "quick": {"BENCH_QUICK": "1"},
    "curves": {"BENCH_EXTRA_S": "16.5", "BENCH_LEAST": "400"},
    "first": {"BENCH_EXTRA_S": "56.5", "BENCH_LEAST": "1"},
    "cores": {"BENCH_CORES": "1"},
    "today": {},
}


def rows(capture: str) -> tuple[str, dict[str, list]]:
    if capture == "ruff":
        return "astral-sh", RUFF
    file = Path(__file__).with_name("beeware.txt")
    beeware = {}
    for line in file.read_text(encoding="utf-8").splitlines():
        name, sha, state = line.split()
        beeware[name] = [sha, state == "archived"]
    names = {"eight": EIGHT, "eighty": tuple(beeware)}.get(capture, (capture,))
    return "beeware", {name: beeware[name] for name in names}


def fetch(owner: str, name: str, sha: str, path: Path) -> None:
    url = f"https://github.com/{owner}/{name}"
    pinned = "refs/heads/pinned"
    for command in (
        ["init", "-q", "--bare", str(path)],
        ["-C", str(path), "fetch", "-q", "--no-tags", url, f"{sha}:{pinned}"],
        ["-C", str(path), "symbolic-ref", "HEAD", pinned],
    ):
        subprocess.run(["git", *command], check=True)


def main() -> None:
    capture, kind, only = sys.argv[1:4]
    binary, work = Path(sys.argv[4]), Path(sys.argv[5])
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
    log = logs / f"{capture}-{kind}-{only or 'all'}.err"
    environment = os.environ | KINDS[kind]
    if only:
        shard, _, shards = only.partition("of")
        mine = range(int(shard), len(repositories), int(shards)) if shards else None
        chosen = map(str, mine) if mine else only.split("-")
        environment["BENCH_ONLY"] = ",".join(chosen)
    command = [binary, "layout-quality", "/dev/null", "--repositories-file", manifest]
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
        if not line.startswith(("CURVE", "FLY", "planning_memory", "streaming")):
            print(line[:300])
    curves = sum(line.startswith("CURVE") for line in lines)
    seconds = time.monotonic() - started
    print(f"DONE done={done} curves={curves} seconds={seconds:.0f}")
    sys.exit(not done)


if __name__ == "__main__":
    main()
