"""Alternates the test suites of two checkouts: `suite.py WORK`."""

import os
import shutil
import statistics
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

ROUNDS = 3


def main() -> None:
    work = Path(sys.argv[1])
    logs = work / "logs"
    logs.mkdir()
    config = work / "nextest.toml"
    config.write_text('[profile.default.junit]\npath = "junit.xml"\n', encoding="utf-8")
    target = work / "target"
    environment = os.environ | {"CARGO_TARGET_DIR": str(target)}
    command = ["cargo", "nextest", "run", "--locked", "--all-targets", "--all-features"]
    for build in ("base", "head"):
        subprocess.run(
            [*command, "--no-run"], cwd=work / build, env=environment, check=True
        )
    totals: dict[str, list[float]] = {"base": [], "head": []}
    tests: dict[str, dict[str, list[float]]] = {"base": {}, "head": {}}
    options = ["--no-fail-fast", "--config-file", str(config), "--status-level", "fail"]
    for index in range(ROUNDS):
        for build in ("base", "head") if index % 2 == 0 else ("head", "base"):
            finished = subprocess.run(
                [*command, *options], cwd=work / build, env=environment, check=False
            )
            report = logs / f"{index}-{build}.xml"
            shutil.copy(target / "nextest/default/junit.xml", report)
            root = ET.parse(report).getroot()
            totals[build].append(float(root.attrib["time"]))
            for case in root.iter("testcase"):
                name = f"{case.attrib['classname']} {case.attrib['name']}"
                tests[build].setdefault(name, []).append(float(case.attrib["time"]))
            print(
                f"RESULT round={index} build={build} rc={finished.returncode} "
                f"tests={root.attrib['tests']} failures={root.attrib['failures']} "
                f"wall_s={totals[build][-1]:.2f}"
            )
    for build, values in totals.items():
        print(
            f"SUMMARY build={build} runs={len(values)} "
            f"median_wall_s={statistics.median(values):.2f} "
            f"range={min(values):.2f}-{max(values):.2f}"
        )
        medians = {name: statistics.median(v) for name, v in tests[build].items()}
        for name in sorted(medians, key=medians.__getitem__, reverse=True)[:10]:
            low, high = min(tests[build][name]), max(tests[build][name])
            print(f"SLOW {build} {medians[name]:.2f}s ({low:.2f}-{high:.2f}) {name}")


if __name__ == "__main__":
    main()
