"""Arranges one capture with several builds in turn.

`measure.py CAPTURE VARIANTS WORK [ARGS...]`: CAPTURE is `all`, labels joined by
commas, or `rest-0` to `rest-5` for a sixth of those not in HARD. A variant is `base`,
or how many repositories the changed build plans at once.
"""

import os
import re
import subprocess
import sys
import time
from pathlib import Path

LIMIT_SECONDS = 1_500
HARD = "toga colosseum ouroboros voc rubicon-objc cricket batavia".split()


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
    if names.startswith("rest-"):
        rows = [row for row in rows if row[0] not in HARD][int(names[5:]) :: 6]
    elif names != "all":
        rows = [row for row in rows if row[0] in names.split(",")]
    text = []
    for name, sha, state in rows:
        path = work / "repos" / name
        fetch(name, sha, path)
        archived = str(state == "archived").lower()
        text.append(
            f'[[repositories]]\npath = "{path}"\nlabel = "{name}"\n'
            f"archived = {archived}\n"
        )
    manifest = work / "capture.toml"
    manifest.write_text("\n".join(text), encoding="utf-8")
    return manifest, [row[0] for row in rows]


def measure(variant: str, manifest: Path, log: Path, extra: list[str]) -> str:
    build = "base" if variant == "base" else "head"
    binary = manifest.parent / f"codestrand-{build}"
    command = [binary, "layout-quality", "/dev/null", "--no-cache"]
    command += ["--repositories-file", str(manifest), *extra]
    environment = os.environ | {"CODESTRAND_TRACE_PLANNING": "1"}
    if variant != "base":
        environment["BENCH_TOGETHER"] = variant
    peak, done = 0, False
    started = time.monotonic()
    with log.open("w", encoding="utf-8") as errors:
        process = subprocess.Popen(command, stderr=errors, env=environment)
        while not done and process.poll() is None:
            if time.monotonic() - started > LIMIT_SECONDS:
                break
            time.sleep(0.5)
            status = Path(f"/proc/{process.pid}/status").read_text(encoding="utf-8")
            if found := re.search(r"VmHWM:\s+(\d+)", status):
                peak = int(found[1]) // 1024
            done = "\nPROBE stage=arrange" in log.read_text(encoding="utf-8")
        process.kill()
        process.wait()
    return f"done={done} peak_mib={peak}"


def main() -> None:
    names, variants, work = sys.argv[1], sys.argv[2].split(","), Path(sys.argv[3])
    manifest, labels = capture(names, work)
    logs = work / "logs"
    logs.mkdir()
    first: list[str] = []
    for index, variant in enumerate(variants):
        log = logs / f"{index}-{variant}.err"
        ended = measure(variant, manifest, log, sys.argv[4:])
        text = log.read_text(encoding="utf-8")
        arrange = re.findall(r"PROBE stage=arrange wall=(\S+) cpu=(\S+)", text)
        wall, cpu = map(float, arrange[0]) if arrange else (0.0, 0.0)
        pattern = r"PROBE repo=(\d+) .*?timed=(\d+) slowest=(\S+)"
        rows = [(int(r), int(t), float(s)) for r, t, s in re.findall(pattern, text)]
        digests = re.findall(r"^DIGEST .*", text, re.MULTILINE)
        first = first or digests
        differ = [
            labels[i]
            for i, pair in enumerate(zip(first, digests, strict=False))
            if pair[0] != pair[1]
        ]
        hits = {labels[r]: t for r, t, _ in rows if t}
        print(
            f"RESULT {variant} {ended} wall={wall:.1f} cpu={cpu:.1f} "
            f"cores={cpu / max(wall, 1e-3):.2f} hits={sum(hits.values())} "
            f"slowest={max((s for *_, s in rows), default=0.0)} "
            f"retries={text.count(chr(10) + 'RETRY ')} "
            f"digests={len(digests)} differ={differ} by_repository={hits}",
            flush=True,
        )
        if not arrange:
            print("\n".join(text.splitlines()[-20:]))


if __name__ == "__main__":
    main()
