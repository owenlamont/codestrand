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
  [repositories file](playback.md#multiple-repositories) format, including
  [playback date corrections](playback.md#correct-playback-dates).
  A file holding them cannot also set `repositories-file`.
- Unknown keys and invalid values are errors that name the key.
- The export directory is a positional argument and stays on the command line.

Codestrand reads a config file only when `--config` names it. A file can enable avatar
fetching or choose the FFmpeg executable, so treat one from elsewhere like a script.

## Tile motion

`max-reorder-lag` lets commits proceed while a tile waits to reach its place.
It accepts 0 through 4294967295 displayed commits, inclusive, and defaults to
4294967295, which never forces a reorder. Set it to 0 to reorder eagerly.
At a finite deadline a reorder can pause commits. A planning limit hit can extend the
wait.

`min-tile-order-hold` sets the minimum time to keep a settled tile order. It accepts
0 through 86400 seconds inclusive and defaults to 3. Set
`min-tile-order-hold = 0` to allow another reorder as soon as the last one finishes.

For example, `overdue-tile-commits = 25`, `min-stable-rank-commits = 100` and
`max-overdue-tile-pause = 0.5` give each overdue move half a second after 26
consecutive misplaced commits if the new rank will hold for at least 100 more.
At a budget of 1/60 second or more, a commit can wait longer than the budget.

`tile-motion-speed` multiplies the speed of tile moves. It accepts 0.25 through 2,
inclusive, and defaults to 1. Doubling it halves every tile move's duration while
preserving the settled hold and archive fade durations.

## Advanced settings

`--max-planning-time` sets a separate time allowance for each tile event and for
each change to a repository’s directory layout. One allowance covers a change’s new
layout and the move to it. The default is 5 seconds. The accepted range is
0.01 through 86,400, both endpoints inclusive. Choosing a target and finding a legal
layout can take longer. Codestrand uses remaining time to improve the result.
Repositories with quick changes share the machine. A layout change that hits the limit
while sharing is planned again alone, with a new allowance.
When the limit binds, the result can vary between machines.

Directory layouts also share a fixed amount of work, about a tenth of the playback’s
length. A layout gets more of it the longer it shows and the larger its tile is.
Each layout gets a small minimum, so a history with very many layouts takes longer.

For tile moves, Codestrand reports each limit hit, the move count, the lower bound
and the gap. For directory layouts, Codestrand reports how many it made, how often
there was too little playback time to move and how often the limit applied. It lists
by number each repository that shows a layout it had no time to improve.
The current arrangement remains available throughout the search.

`--max-memory` optionally caps planner memory in MiB. The accepted range is 1 through
1,048,576, both endpoints inclusive. The effective limit is the smaller of the cap and
the available physical RAM; unset, it is the available RAM. Search stops improving when
the limit is reached. Planning stops before it starts when its memory estimate exceeds
the limit, and later if a legal baseline cannot fit; both report the limit and the
memory needed.
Both settings also work as keys in the TOML file.
