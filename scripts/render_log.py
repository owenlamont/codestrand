import subprocess
from collections.abc import Sequence
from pathlib import Path

import typer


def run_logged(
    *, command: Sequence[str | Path], log: Path, timeout_seconds: int
) -> None:
    typer.echo(f"Running {log.stem}, writing to {log}")
    with log.open("wb") as stream:
        subprocess.run(
            command,
            check=True,
            timeout=timeout_seconds,
            stdin=subprocess.DEVNULL,
            stdout=stream,
            stderr=subprocess.STDOUT,
        )
