# /// script
# requires-python = ">=3.15"
# dependencies = ["pytest>=9"]
# ///

import sys
from pathlib import Path
from typing import Final

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

from check_gpu_profile import Kind, ListedTest, ignore_reasons, listed_ignored, problems

_BINARY: Final = "codestrand::bin/codestrand"
_THEME: Final = "export::tests::live_theme_switch_export"


def _test(path: str, *, selected: bool) -> ListedTest:
    return ListedTest(binary_id=_BINARY, path=path, selected=selected)


def test_a_selected_adapter_test_passes() -> None:
    reasons = {"live_theme_switch_export": {Kind.ADAPTER}}
    assert problems([_test(_THEME, selected=True)], reasons) == []


def test_a_filter_naming_the_wrong_module_leaves_the_test_out() -> None:
    reasons = {"live_theme_switch_export": {Kind.ADAPTER}}
    assert problems([_test(_THEME, selected=False)], reasons) == [
        f"missing from the gpu profile: {_BINARY} {_THEME}"
    ]


def test_a_second_adapter_test_with_the_same_name_must_be_selected_too() -> None:
    reasons = {"live_theme_switch_export": {Kind.ADAPTER}}
    copy = "scene::tests::live_theme_switch_export"
    tests = [_test(_THEME, selected=True), _test(copy, selected=False)]
    assert problems(tests, reasons) == [
        f"missing from the gpu profile: {_BINARY} {copy}"
    ]


def test_same_named_tests_with_different_reasons_are_reported() -> None:
    reasons = {"live_theme_switch_export": {Kind.ADAPTER, Kind.OTHER}}
    assert problems([_test(_THEME, selected=True)], reasons) == [
        f"cannot tell the ignore reason apart: {_BINARY} {_THEME}"
    ]


@pytest.mark.parametrize("kind", [Kind.FIXTURE, Kind.OTHER])
def test_a_selected_test_needs_a_runnable_adapter_reason(kind: Kind) -> None:
    reasons = {"live_theme_switch_export": {kind}}
    assert problems([_test(_THEME, selected=True)], reasons) == [
        f"selected without a runnable adapter reason: {_BINARY} {_THEME}"
    ]


def test_reasons_and_listing_are_read_from_their_sources(tmp_path: Path) -> None:
    source = tmp_path / "export.rs"
    source.write_text(
        "#[test]\n"
        '#[ignore = "requires a graphics adapter"]\n'
        "fn live_theme_switch_export() {}\n"
        "#[test]\n"
        '#[ignore = "requires a graphics adapter and a CODESTRAND_X fixture"]\n'
        "fn sample() {}\n",
        encoding="utf-8",
    )
    listing = {
        "rust-suites": {
            _BINARY: {
                "testcases": {
                    _THEME: {"ignored": True, "filter-match": {"status": "matches"}},
                    "export::tests::fast": {
                        "ignored": False,
                        "filter-match": {"status": "mismatch"},
                    },
                }
            }
        }
    }
    assert ignore_reasons([source]) == {
        "live_theme_switch_export": {Kind.ADAPTER},
        "sample": {Kind.FIXTURE},
    }
    assert list(listed_ignored(listing)) == [_test(_THEME, selected=True)]


if __name__ == "__main__":
    raise SystemExit(pytest.main([__file__, "-q"]))
