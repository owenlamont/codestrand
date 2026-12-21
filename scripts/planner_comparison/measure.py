"""Compare release planner builds on one runner, with setup outside the clock."""

import filecmp
import hashlib
import json
import statistics
import subprocess
import tempfile
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Final

from exceptions import ComparisonError
from prepare import REVISIONS, ROOT

REPORT: Final = ROOT / "results"
INPUT: Final = ROOT / "main/capture/inputs.jsonl"
PAIRS: Final = 8


@dataclass(frozen=True, kw_only=True)
class _Run:
    seconds: float
    peak_kib: int
    retained_bytes: int
    searches: int
    expanded: int
    limit_hits: int
    worst_event_seconds: float


@dataclass(frozen=True, kw_only=True)
class _Pair:
    main_first: bool
    main: _Run
    candidate: _Run


def _run(*, name: str, extent: str, warm: bool) -> _Run:
    reference = ROOT / f"reference-{extent}"
    with tempfile.TemporaryDirectory(dir=ROOT) as tmp:
        path = Path(tmp)
        command = [ROOT / name / "plan", INPUT, extent, path]
        if warm:
            command.append("proof")
        result = subprocess.run(
            command,
            capture_output=True,
            text=True,
            check=False,
            timeout=480,
        )
        if result.returncode:
            print(result.stderr[-1800:], flush=True)
            result.check_returncode()
        stat = json.loads(result.stdout)
        if stat["limit_hits"] or stat["threads"] != 4:
            raise ComparisonError(f"Invalid run {name}, {stat}")
        if warm and name == "main":
            reference.mkdir()
            (REPORT / f"{extent}-input.json").write_text(json.dumps(stat, indent=2))
        files = ["schedule.bin"]
        if warm:
            files.append("frames-10m.bin")
        for file in files:
            target = reference / file
            if warm and name == "main":
                (path / file).rename(target)
            elif not filecmp.cmp(path / file, target, shallow=False):
                raise ComparisonError(f"{extent} {name} differs from main in {file}")
        return _Run(
            seconds=stat["plan_ns"] / 1e9,
            peak_kib=stat["peak_kib"],
            retained_bytes=stat["retained_bytes"],
            searches=stat["searches"],
            expanded=stat["expanded"],
            limit_hits=stat["limit_hits"],
            worst_event_seconds=stat["worst_event_seconds"],
        )


def _pair(*, name: str, extent: str, main_first: bool) -> _Pair:
    order = ["main", name] if main_first else [name, "main"]
    runs = [_run(name=build, extent=extent, warm=False) for build in order]
    if not main_first:
        runs.reverse()
    return _Pair(main_first=main_first, main=runs[0], candidate=runs[1])


def _range(values: list[float]) -> str:
    mid = statistics.median(values)
    return f"{mid:.4f} [{min(values):.4f}, {max(values):.4f}]"


def _summary(samples: dict[str, list[_Pair]]) -> str:
    lines = [
        "| Change | Main s | Candidate s | Paired saving % | Main first % |"
        " Candidate first % |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for name, pairs in samples.items():
        main = _range([p.main.seconds for p in pairs])
        candidate = _range([p.candidate.seconds for p in pairs])
        gains = [100.0 * (1.0 - p.candidate.seconds / p.main.seconds) for p in pairs]
        main_first = statistics.median(gains[::2])
        candidate_first = statistics.median(gains[1::2])
        lines.append(
            f"| {name} | {main} | {candidate} | {_range(gains)} |"
            f" {main_first:.2f} | {candidate_first:.2f} |"
        )
    return "\n".join(lines)


def _digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _measure(extent: str) -> str:
    for name in REVISIONS:
        print("Warmup and byte comparison", extent, name, flush=True)
        _run(name=name, extent=extent, warm=True)
    proof = {
        file.name: {
            "sha256": _digest(file),
            "bytes": file.stat().st_size,
        }
        for file in sorted((ROOT / f"reference-{extent}").iterdir())
    }
    print("All schedules and 36,000 samples match", extent, proof, flush=True)
    samples: dict[str, list[_Pair]] = {name: [] for name in REVISIONS}
    for number in range(PAIRS):
        names = list(REVISIONS)
        if number % 2:
            names.reverse()
        for name in names:
            print(extent, "pair", number + 1, name, flush=True)
            pair = _pair(name=name, extent=extent, main_first=number % 2 == 0)
            samples[name].append(pair)
            print(
                f"{pair.main.seconds:.5f} vs {pair.candidate.seconds:.5f}", flush=True
            )
        data = {
            "commits": REVISIONS,
            "proof": proof,
            "pairs": {
                name: [asdict(sample) for sample in pairs]
                for name, pairs in samples.items()
            },
        }
        (REPORT / f"{extent}.json").write_text(json.dumps(data, indent=2))
    return _summary(samples)


def _main() -> None:
    REPORT.mkdir()
    application = (ROOT / "application.json").read_text()
    (REPORT / "application.json").write_text(application)
    print("The control runs main twice. Each pair reverses run order.", flush=True)
    full = _measure("full")
    prefix = _measure("prefix")
    text = (
        "# Pinned BeeWare planning\n\n"
        "All schedules and 36,000 geometry samples matched main byte for byte. "
        "Application playback and displayed commit times matched for ten minutes.\n\n"
        "Times cover the release tile planner only. Each row shows eight pairs, "
        "median [min, max]. Positive savings favour the candidate. "
        "The main row compares the same binary twice. Shared runners can be noisy.\n\n"
        "## Full plan used by the ten-minute export\n\n"
        f"{full}\n\n"
        "## Additional check on the first 36,000 source ticks\n\n"
        f"{prefix}\n"
    )
    (REPORT / "result.md").write_text(text)
    print(text)


if __name__ == "__main__":
    _main()
