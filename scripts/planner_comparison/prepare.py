"""Build locked snapshots and capture the inputs to the ten-minute export."""

import filecmp
import hashlib
import json
import os
import re
import shutil
import subprocess
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Final

from exceptions import ComparisonError

HERE: Final = Path(__file__).resolve().parent
ROOT: Final = Path(os.environ["RUNNER_TEMP"]) / "comparison"
BASE: Final = "d9bc3a4a0200e68fb43d326d87a8ab9c8dceef5d"
PACKING: Final = Path("src/tile_planner/layout/packing/reflow")
REVISIONS: Final[dict[str, str]] = dict(
    line.split() for line in (HERE / "revisions.txt").read_text().splitlines()
)


@dataclass(frozen=True, kw_only=True)
class _Pin:
    label: str
    archived: bool
    url: str
    sha: str


def _pins() -> list[_Pin]:
    pins = []
    for group in ("active", "archived"):
        for line in (HERE / f"{group}.pins").read_text().splitlines():
            url, sha = line.split()
            origin = re.fullmatch(r"https://github\.com/beeware/([\w.-]+)\.git", url)
            if (
                not origin
                or origin[1] in {".", ".."}
                or not re.fullmatch("[0-9a-f]{40}", sha)
            ):
                raise ComparisonError("Invalid repository or pin")
            pins.append(
                _Pin(label=origin[1], archived=group == "archived", url=url, sha=sha)
            )
    if len(pins) != 80 or len({p.label.casefold() for p in pins}) != 80:
        raise ComparisonError("Expected 80 distinct repositories")
    return sorted(pins, key=lambda pin: pin.label.casefold())


def _fetch(pin: _Pin) -> str:
    repo = ROOT / "repos" / pin.label
    subprocess.run(["git", "init", "--bare", "-q", repo], check=True, timeout=20)
    subprocess.run(
        [
            "git",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            pin.url,
            f"{pin.sha}:refs/heads/pinned",
        ],
        cwd=repo,
        timeout=300,
        check=True,
    )
    subprocess.run(
        ["git", "symbolic-ref", "HEAD", "refs/heads/pinned"],
        cwd=repo,
        check=True,
        timeout=20,
    )
    tip = subprocess.check_output(
        ["git", "rev-parse", "--verify", "HEAD^{commit}"],
        cwd=repo,
        timeout=20,
        text=True,
    ).strip()
    if tip != pin.sha:
        raise ComparisonError(f"Incorrect pin for {pin.label}")
    return (
        f'[[repositories]]\npath = "repos/{pin.label}"\nlabel = "{pin.label}"\n'
        f"archived = {str(pin.archived).lower()}\n"
    )


def _extract(name: str) -> Path:
    sha = REVISIONS[name]
    if not re.fullmatch("[0-9a-f]{40}", sha):
        raise ComparisonError("Expected a full source revision")
    source = ROOT / name
    source.mkdir()
    archive = ROOT / "source.tar"
    subprocess.run(["git", "archive", "-o", archive, sha], timeout=60, check=True)
    subprocess.run(["tar", "-xf", archive, "-C", source], timeout=60, check=True)
    return source


def _replace(*, file: Path, old: str, new: str) -> None:
    text = file.read_text()
    if text.count(old) != 1:
        raise ComparisonError(f"Unexpected source at {file.name}")
    file.write_text(text.replace(old, new))


def _append(*, file: Path, addition: str) -> None:
    with file.open("a") as output:
        output.write("\n" + (HERE / addition).read_text())


def _build_driver(name: str) -> None:
    print("Building planner", name, REVISIONS[name], flush=True)
    source = _extract(name)
    project = source / "crates/tile-planner-tests"
    _append(file=source / PACKING / "paced.rs", addition="wire.rs")
    shutil.copyfile(HERE / "driver.rs", project / "src/main.rs")
    manifest = project / "Cargo.toml"
    _replace(file=manifest, old="[dev-dependencies]", new="")
    _replace(file=manifest, old="proptest = ", new="[dev-dependencies]\nproptest = ")
    package = tomllib.loads((source / "Cargo.toml").read_text())
    release = package["profile"]["release"]
    with manifest.open("a") as cargo:
        cargo.write("\n[profile.release]\n")
        for key, value in release.items():
            cargo.write(f"{key} = {json.dumps(value)}\n")
        cargo.write('\n\n[[bin]]\nname = "plan"\npath = "src/main.rs"\n')
    target = source / "driver-target"
    subprocess.run(
        ["cargo", "build", "--bin", "plan", "--release", "--locked", "-j", "4"],
        cwd=project,
        env=os.environ | {"CARGO_TARGET_DIR": str(target)},
        check=True,
        timeout=1200,
    )
    shutil.copy2(target / "release/plan", source / "plan")


def _record(name: str) -> None:
    print("Recording ten minutes of playback", name, flush=True)
    source = ROOT / name
    output = source / "capture"
    output.mkdir()
    _replace(
        file=source / "src/main.rs",
        old="            simulation.set_theme(theme.build());",
        new="""            simulation.set_theme(theme.build());
            if let Some(out) = std::env::var_os("OBSERVER") {
                return simulation.record_first_ten_minutes(std::path::Path::new(&out));
            }""",
    )
    _append(file=source / "src/model.rs", addition="app-schedule.rs")
    paced = source / PACKING / "paced.rs"
    # Use the unmodified planner in the application, with only an input tap.
    original = subprocess.check_output(
        ["git", "show", f"{REVISIONS[name]}:{PACKING.as_posix()}/paced.rs"], timeout=30
    )
    paced.write_bytes(original)
    _replace(
        file=paced,
        old="        let counts = landed_counts(timeline);",
        new="""        if let Some(dir) = std::env::var_os("OBSERVER") {
            let path = std::path::PathBuf::from(dir).join("inputs.jsonl");
            if !path.exists() {
                snapshot_release_inputs(path.into_os_string(), timeline, space,
                    look_ahead, memory_limit, services);
            }
        }
        let counts = landed_counts(timeline);""",
    )
    _append(file=paced, addition="capture-inputs.rs")
    target = ROOT / "observer-target"
    # Skip the full Bevy LTO link for the two untimed input captures only.
    subprocess.run(
        ["cargo", "build", "--locked", "--release", "--bin", "codestrand", "-j", "4"],
        cwd=source,
        check=True,
        timeout=5400,
        env=os.environ
        | {
            "CARGO_TARGET_DIR": str(target),
            "CARGO_PROFILE_RELEASE_LTO": "off",
            "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16",
        },
    )
    subprocess.run(
        [
            target / "release/codestrand",
            "export",
            output / "unused",
            "--repositories-file",
            ROOT / "pins.toml",
            "--resolution",
            "1280x720",
            "--fps",
            "30",
            "--frames",
            "18000",
            "--no-cache",
        ],
        env=os.environ | {"OBSERVER": str(output)},
        cwd=ROOT,
        check=True,
        timeout=4800,
    )
    with (output / "inputs.jsonl").open("rb") as data:
        header = json.loads(data.readline())
        del header["limit"]
        with (output / "normalized.jsonl").open("wb") as normalized:
            normalized.write(json.dumps(header, sort_keys=True).encode() + b"\n")
            shutil.copyfileobj(data, normalized)


def _prepare() -> None:
    if REVISIONS["main"] != BASE or len(set(REVISIONS.values())) != 6:
        raise ComparisonError("Expected main and five independent revisions")
    ROOT.mkdir()
    (ROOT / "repos").mkdir()
    (ROOT / "pins.toml").write_text("\n".join(_fetch(pin) for pin in _pins()))
    print("Verified all 80 public repository tips", flush=True)
    for name in REVISIONS:
        _build_driver(name)
    for name in ("main", "branch"):
        _record(name)
    main = ROOT / "main/capture"
    proof = {}
    for file in ("normalized.jsonl", "commits.csv", "playback.bin"):
        other = ROOT / "branch/capture" / file
        if not filecmp.cmp(main / file, other, shallow=False):
            raise ComparisonError(f"Application output differs in {file}")
        data = (main / file).read_bytes()
        proof[file] = {"sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}
    proof["displayed"] = len((main / "commits.csv").read_text().splitlines()) - 1
    print("Matched the 36,000-tick application window", proof, flush=True)
    (ROOT / "application.json").write_text(json.dumps(proof))


if __name__ == "__main__":
    _prepare()
