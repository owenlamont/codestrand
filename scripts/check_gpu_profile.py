# /// script
# requires-python = ">=3.15"
# ///

"""Check that nextest's ``gpu`` profile selects every runnable graphics-adapter test.

A test is a graphics-adapter test when its ``#[ignore]`` reason mentions a graphics
adapter. One whose reason also names a fixture needs local input and must stay out.
Exits 1 and lists the differences when the profile and the sources disagree.
"""

import re
import sys
import tomllib
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Final

ROOT: Final = Path(__file__).resolve().parents[1]
_IGNORED_TEST: Final = re.compile(
    r'#\[ignore = "(?P<reason>[^"]*)"\]\s*(?:#\[[^\]]*\]\s*)*fn (?P<name>\w+)'
)
_FILTER_TEST: Final = re.compile(r"test\(=(?:\w+::)*(?P<name>\w+)\)")
_FILTER_BINARY: Final = re.compile(r"binary\((?P<name>\w+)\)")


@dataclass(frozen=True, slots=True, kw_only=True)
class _AdapterTest:
    name: str
    needs_fixture: bool


def _adapter_tests(path: Path) -> Iterator[_AdapterTest]:
    for match in _IGNORED_TEST.finditer(path.read_text(encoding="utf-8")):
        reason = match["reason"]
        if "graphics adapter" in reason:
            yield _AdapterTest(name=match["name"], needs_fixture="fixture" in reason)


def main() -> int:
    """Compares the profile's filter with the ignore reasons in the sources."""
    config = tomllib.loads((ROOT / ".config/nextest.toml").read_text("utf-8"))
    selection = config["profile"]["gpu"]["default-filter"]
    selected = set(_FILTER_TEST.findall(selection))
    for binary in _FILTER_BINARY.findall(selection):
        selected |= {test.name for test in _adapter_tests(ROOT / f"tests/{binary}.rs")}
    wanted: set[str] = set()
    excluded: set[str] = set()
    for path in [*ROOT.glob("src/**/*.rs"), *ROOT.glob("tests/*.rs")]:
        for test in _adapter_tests(path):
            (excluded if test.needs_fixture else wanted).add(test.name)
    problems = [
        *(f"missing from the gpu profile: {name}" for name in wanted - selected),
        *(f"needs a fixture: {name}" for name in selected & excluded),
        *(f"not an adapter test: {name}" for name in selected - wanted - excluded),
    ]
    for problem in sorted(problems):
        print(problem, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
