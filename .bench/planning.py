"""Alternates two builds planning one capture: `planning.py eight|toga|ruff WORK`."""

import os
import re
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROUNDS = 5
BUDGET_SECONDS = 180 * 60
RUN_SECONDS = 40 * 60
EIGHT = {
    "batavia": ("ecbdc21dc7e002415e6c0ea8654d2b8a8c7a85fa", True),
    "beeware-docs-tools": ("d7529d7cd032c0aa58e94758927aa293f2686339", False),
    "beeware.github.io": ("747a9fa9baee79a66b4112f12d3c48b6e7f05e6f", False),
    "briefcase": ("5c0fbaab592cdc3a753edfe76db4c77cb559a712", False),
    "colosseum": ("191d742dae03801da728d541b8f61c784ad98e26", False),
    "ouroboros": ("7e3b21d428569660b4f57d768107f1546046cfaf", True),
    "travertino": ("4371d7586eaef929c519e80f4bdaacff40dd71d5", True),
    "voc": ("dd9f15a7d56d00d8c9e501a57194694e601ea401", True),
}
RUFF = {"ruff": ("ec86a4e960199b527b6645c40c7c4e7a56f70e6c", False)}
CAPTURES = {
    "eight": ("beeware", EIGHT),
    "toga": ("beeware", {"toga": ("0bcd8e3aa47e6daa3620e08805f3b97b42b11fa6", False)}),
    "ruff": ("astral-sh", RUFF),
    "ruff-2022": ("astral-sh", RUFF),
}
RANGES = {"ruff-2022": ["--end-date", "2022-12-11"]}
NUMBER = r"=([0-9.]+)"


def capture(data: str, work: Path) -> Path:
    owner, repositories = CAPTURES[data]
    rows = []
    for name, (sha, archived) in repositories.items():
        path = work / "repos" / name
        url = f"https://github.com/{owner}/{name}"
        subprocess.run(["git", "clone", "-q", url, path], check=True)
        checkout = ["git", "-C", path, "checkout", "-q", "--detach", sha]
        subprocess.run(checkout, check=True)
        rows.append(
            f'[[repositories]]\npath = "{path}"\nlabel = "{name}"\n'
            f"archived = {str(archived).lower()}\n"
        )
    file = work / f"{data}.toml"
    file.write_text("\n".join(rows), encoding="utf-8")
    return file


def total(text: str, field: str) -> float:
    return sum(float(value) for value in re.findall(rf"\b{field}{NUMBER}", text))


def most(text: str, field: str) -> float:
    values = re.findall(rf"\b{field}{NUMBER}", text)
    return max(map(float, values), default=0.0)


def measure(binary: Path, source: list[str], log: Path) -> dict[str, float] | None:
    """Plans the whole playback, then stops the process before it replays anything."""
    command = [binary, "layout-quality", "/dev/null", *source]
    environment = os.environ | {
        "BENCH_ALL_WINDOWS": "1",
        "CODESTRAND_TRACE_PLANNING": "1",
    }
    peak = 0.0
    done = False
    with log.open("w+", encoding="utf-8") as errors:
        started = time.monotonic()
        process = subprocess.Popen(command, stderr=errors, env=environment)
        while process.poll() is None and time.monotonic() - started < RUN_SECONDS:
            status = Path(f"/proc/{process.pid}/status").read_text(encoding="utf-8")
            if found := re.search(r"VmHWM:\s+(\d+)", status):
                peak = int(found[1]) / 1024
            if "load_plan_seconds=" in log.read_text(encoding="utf-8"):
                done = True
                break
            time.sleep(0.05)
        process.kill()
        process.wait()
    text = log.read_text(encoding="utf-8")
    if not done:
        print(f"UNFINISHED {log.name} rc={process.returncode}\n{text[-3000:]}")
        return None
    layout = r"build\.scheduled_layout_s"
    return {
        "plan_s": total(text, "total_s"),
        "contributor_windows": len(re.findall(r"window=\d+ commits", text)),
        "contributors_s": total(text, r"window=\d+ commits=\d+ passes=\d+ total_s"),
        "with_import_s": total(text, "load_plan_seconds"),
        "tiles_s": total(text, r"build\.plan_repositories\.plan_tiles_s"),
        "directories_s": total(text, layout) + total(text, "directory_plan_seconds"),
        "worst_tile_event_s": most(text, "worst_event_ms") / 1000,
        "worst_directory_change_s": most(text, "slowest_change_s"),
        "tile_limit_hits": total(text, "limit_hits"),
        "directory_limit_hits": total(text, "time_limits"),
        "directory_drawings": total(text, "drawings"),
        "peak_mib": peak,
    }


def main() -> None:
    data, work = sys.argv[1], Path(sys.argv[2])
    logs = work / "logs"
    logs.mkdir()
    source = ["--repositories-file", str(capture(data, work)), *RANGES.get(data, [])]
    results: dict[str, list[dict[str, float]]] = {"base": [], "head": []}
    began = time.monotonic()
    measure(work / "codestrand-base", source, logs / "warm-up.err")
    longest = 0.0
    for index in range(ROUNDS):
        spent = time.monotonic() - began
        if spent + longest > BUDGET_SECONDS:
            print(f"STOPPED after {index} rounds")
            break
        for build in ("base", "head") if index % 2 == 0 else ("head", "base"):
            log = logs / f"{index}-{build}.err"
            result = measure(work / f"codestrand-{build}", source, log)
            fields = " ".join(f"{k}={v:.3f}" for k, v in (result or {}).items())
            print(f"RESULT data={data} round={index} build={build} {fields}")
            if result:
                results[build].append(result)
        longest = max(longest, time.monotonic() - began - spent)
    for build, rows in results.items():
        for field in rows[0] if rows else ():
            values = [row[field] for row in rows]
            print(
                f"SUMMARY data={data} build={build} runs={len(values)} {field} "
                f"median={statistics.median(values):.3f} "
                f"range={min(values):.3f}-{max(values):.3f}"
            )


if __name__ == "__main__":
    main()
