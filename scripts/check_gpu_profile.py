# /// script
# requires-python = ">=3.15"
# ///

"""Check that nextest's ``gpu`` profile selects every runnable graphics-adapter test.

A test is a graphics-adapter test when its ``#[ignore]`` reason mentions a graphics
adapter. One whose reason also names a fixture needs local input and must stay out.
Tests are compared by binary and full path from ``cargo nextest list``, so the test
binaries must be built. Exits 1 and lists the differences when they disagree.
"""

import json
import re
import subprocess
import sys
from collections.abc import Collection, Iterable, Iterator, Mapping
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Any, Final

ROOT: Final = Path(__file__).resolve().parents[1]
_IGNORED_TEST: Final = re.compile(
    r'#\[ignore = "(?P<reason>[^"]*)"\]\s*(?:#\[[^\]]*\]\s*)*fn (?P<name>\w+)'
)
_LIST: Final = (
    "cargo",
    "nextest",
    "list",
    "--locked",
    "--all-targets",
    "--all-features",
    "--profile",
    "gpu",
    "--run-ignored",
    "only",
    "--message-format",
    "json",
)


class Kind(StrEnum):
    ADAPTER = "graphics adapter"
    FIXTURE = "graphics adapter and fixture"
    OTHER = "other"


def kind(reason: str) -> Kind:
    """Classifies an ignore reason."""
    if "graphics adapter" not in reason:
        return Kind.OTHER
    return Kind.FIXTURE if "fixture" in reason else Kind.ADAPTER


@dataclass(frozen=True, slots=True, kw_only=True)
class ListedTest:
    binary_id: str
    path: str
    selected: bool


def listed_ignored(listing: Mapping[str, Any]) -> Iterator[ListedTest]:
    """Yields each ignored test in a ``cargo nextest list`` JSON document."""
    for binary_id, suite in listing["rust-suites"].items():
        for path, case in suite["testcases"].items():
            if case["ignored"]:
                yield ListedTest(
                    binary_id=binary_id,
                    path=path,
                    selected=case["filter-match"]["status"] == "matches",
                )


def ignore_reasons(sources: Iterable[Path]) -> dict[str, set[Kind]]:
    """Maps each ignored test function's name to the kinds of its ignore reasons."""
    kinds: dict[str, set[Kind]] = {}
    for source in sources:
        for match in _IGNORED_TEST.finditer(source.read_text(encoding="utf-8")):
            kinds.setdefault(match["name"], set()).add(kind(match["reason"]))
    return kinds


def problems(
    tests: Iterable[ListedTest], reasons: Mapping[str, Collection[Kind]]
) -> list[str]:
    """Lists every ignored test the profile wrongly selects or leaves out."""
    found = []
    for test in tests:
        name = f"{test.binary_id} {test.path}"
        kinds = reasons.get(test.path.rsplit("::", 1)[-1], ())
        if len(kinds) != 1:
            found.append(f"cannot tell the ignore reason apart: {name}")
        elif Kind.ADAPTER in kinds and not test.selected:
            found.append(f"missing from the gpu profile: {name}")
        elif Kind.ADAPTER not in kinds and test.selected:
            found.append(f"selected without a runnable adapter reason: {name}")
    return sorted(found)


def main() -> int:
    """Lists the gpu profile's tests and compares them with their ignore reasons."""
    listing = subprocess.run(
        _LIST, cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout
    sources = [*ROOT.glob("src/**/*.rs"), *ROOT.glob("tests/*.rs")]
    found = problems(listed_ignored(json.loads(listing)), ignore_reasons(sources))
    for problem in found:
        print(problem, file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
