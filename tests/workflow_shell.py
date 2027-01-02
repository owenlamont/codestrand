import os
import shutil
import subprocess
from functools import cache
from pathlib import Path


@cache
def workflow_bash() -> Path:
    if os.name == "nt":
        shell = subprocess.check_output(
            ["git", "var", "GIT_SHELL_PATH"], text=True, timeout=10
        )
        return Path(shell.strip()).parents[2] / "bin" / "bash.exe"
    bash = shutil.which("bash")
    assert bash is not None
    return Path(bash)
