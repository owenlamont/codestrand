# Config file

`--config FILE` reads `preview` and `export` options from a TOML file, so a run can be
kept and repeated as one file. Each key is a flag name without the leading dashes:

```toml
seconds-per-day = 2
start-date = "2025-01-01"
gutter = 8
caption-style = "chip"
no-diff-samples = true
fps = 60
video = "history.mp4"

[[repositories]]
path = "../first"
label = "First project"

[[repositories]]
path = "../second"
```

```sh
codestrand preview --config codestrand.toml
codestrand export frames --config codestrand.toml --start-date 2025-06-01
```

- Flags on the command line override the file. Passing `--repository` or
  `--repositories-file` replaces the whole repository list from the config file.
- One file serves both commands: an export option such as `fps` is checked but ignored
  by `preview`.
- Relative paths resolve beside the file, as repository paths do. `ffmpeg` is the
  exception, because a bare name is looked up on `PATH`.
- Switches such as `no-cache` take `true` or `false`. A switch set to `true` in the file
  cannot be turned off from the command line.
- Repeatable flags take a list, such as `repository = ["../first", "../second"]`.
- The `[[repositories]]` tables use the
  [repositories file](playback.md#multiple-repositories) format. A file holding them
  cannot also set `repositories-file`.
- Unknown keys and invalid values are errors that name the key.
- The export directory is a positional argument and stays on the command line.

Codestrand reads a config file only when `--config` names it. A file can enable avatar
fetching or choose the FFmpeg executable, so treat one from elsewhere like a script.

## Advanced settings

`--max-planning-time` sets the improvement budget for each layout event in seconds.
The default is 5; the accepted range is 0.01 through 86,400, inclusive. Target selection
and a legal baseline always finish, even if they exceed this budget. Remaining time
improves the route. When the limit binds, the result can vary between machines.
Codestrand reports each limit hit, the route's move count, its lower bound and the gap.

`--max-memory` optionally caps planner memory in MiB, including the limit itself.
Unset, planning uses available physical RAM. The accepted range is 1 through 1,048,576,
inclusive, further limited by available RAM. Search stops improving when the budget
is exhausted. If a legal baseline cannot fit, planning stops and reports the limit and
the memory the plan needs.
Both settings also work as keys in the TOML file.
