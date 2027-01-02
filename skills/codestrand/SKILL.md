---
name: codestrand
description: >-
  Animated Git history visualiser. Use when asked to play, preview, record or export a
  video or PNG frames of a local Git repository's history, to show several repositories
  on one timeline, or to inspect a repository's commit history as JSON. Covers preview,
  export, FFmpeg video, date ranges, repository lists, config files, contributor
  mapping, privacy and common failures.
license: MIT OR Apache-2.0
---

# Codestrand

Codestrand animates the committed history of local Git repositories. Contributors
send beams to the files they change. The directory tree rearranges to keep files
visible. `preview` opens a window and `export` writes PNG frames or video at explicit
frame times, so output does not depend on rendering speed.

Install with `uv tool install codestrand` or `npm install -g @owenlamont/codestrand`;
the [installation guide](https://codestrand.pages.dev/getting-started/installation/)
lists crates.io and release ZIPs too.

## Before running

- Pass the repository path explicitly. Codestrand reads a complete local clone, working
  or bare; it never clones, fetches or takes a URL. Shallow or partial clones can lack
  the commits import needs.
- `preview` and `export` need a working graphics adapter, and `preview` a desktop
  session. `inspect` needs neither, so use it to check a repository reads.
- Only committed history is shown; uncommitted edits are not.

## What leaves the machine

Nothing, by default: import, planning and rendering run locally and nothing is
uploaded. `--fetch github` is the only option that makes network requests, to find
contributor portraits, the GitHub accounts behind commit emails and which
repositories are archived. It can send:

- each repository's GitHub owner and name, and commit hashes, to `api.github.com`,
  authenticated with `GH_TOKEN` or `GITHUB_TOKEN` when set;
- GitHub account names or numeric IDs to GitHub's avatar servers;
- a request to any HTTPS image URL the contributors file sets.

It never sends an email address, email hash or author name.

Codestrand adds no source paths, contents or diffs to these requests; a configured URL
carries whatever its author put in it. Do not add `--fetch github` unless the user asked
for portraits or archived repositories; for a private or work repository, ask first. The
history cache in the user cache directory holds author names, emails, paths and sampled
source lines in plain text; `--no-cache` skips reading and writing it. Video export
starts the local FFmpeg executable.

## Inspect

```sh
codestrand inspect /path/to/repository --revision HEAD
```

Prints commits, authors and file changes as JSON on stdout. The schema is experimental.

## Preview

```sh
codestrand preview --repository /path/to/repository
codestrand preview --repository /path/to/repository --start-date 2026-05-01 --end-date 2026-05-31
codestrand preview --repository /path/to/first --repository /path/to/second --theme outrun
```

Preview loops until the window closes and reuses planned windows on loops or rewinds
while they fit in memory. Escape releases the mouse if captured. Press Escape with the
mouse free to close the window. F12 toggles the frame-rate counter.

Both date bounds are UTC and inclusive. `--end-date` includes the whole named day.
A start date opens on the tree of the preceding commit. Codestrand skips diffs
outside the range. `--seconds-per-day` and `--max-idle-seconds` set pacing.
`codestrand preview --help` lists the themes and defaults.

## Export

```sh
codestrand export frames --repository /path/to/repository --frames 60 --fps 30
codestrand export hd-frames --repository /path/to/repository --resolution 1920x1080 --frames 2
codestrand export clip --repository /path/to/repository --video history.mp4 --frames 300 --fps 30
```

- The first argument is a new output directory; an existing directory is refused.
- PNG export writes `frame-00000.png` onwards. Without `--frames` the whole playback is
  exported.
- `--video PATH` streams to an installed FFmpeg instead of writing PNGs. The video path
  is relative to the current directory and must not exist. FFmpeg comes from `PATH`,
  `CODESTRAND_FFMPEG` or `--ffmpeg`. The default is libx264 with limited-range
  BT.709 colour. Odd dimensions need PNGs or a suitable custom encoder.
  `--ffmpeg-arg` replaces all default encoding options, including the colour settings.
  Codestrand never downloads an encoder.
- Export defaults to a fixed overhead view sized for the whole field.
- `--camera-path camera.toml` scripts the export camera; see
  [export](https://codestrand.pages.dev/export/#scripted-camera).

### The frames.csv manifest

Every export directory gets `frames.csv`, one row per frame:

```text
frame,seconds,commit,files,avatars,beams,glyphs,missing_glyphs
```

`missing_glyphs` counts unavailable glyphs across all visible text blocks in the
frame. Install fonts covering the affected scripts and export again.

## Several repositories and config files

Repository titles fill their tiles with padding around the visible letters when there is
room. Titles use bundled IBM Plex Mono and replace unsupported characters with `?`.
They lie underneath files and directories and stay on the tile when the camera tilts.
`--repository-boundary none` hides the glass without hiding the title.
Repositories share a fixed field. Tiles resize as files and directories change.
New tiles can grow together just before their first commits, and neighbouring
tiles reclaim the space when a repository ends.

Repeat `--repository`, or list repositories in a TOML file:

```toml
# repositories.toml; relative paths resolve beside this file
[[repositories]]
path = "../first"
label = "First project"

[[repositories]]
path = "../second"
archived = true # ends after its last commit
```

With `--fetch github`, a repository archived on GitHub also ends after its last commit;
`ended = "YYYY-MM-DD"` or `archived = false` in the file overrides that.

```sh
codestrand preview --repositories-file repositories.toml
```

`--config codestrand.toml` reads preview or export options, keyed by flag name
without the leading dashes, plus a `[[repositories]]` list. Flags on the command line
override the file. Passing `--repository` or `--repositories-file` replaces its
repository list, including any playback date corrections.

```toml
# codestrand.toml; relative paths resolve beside this file
theme = "atlas"
seconds-per-day = 2
fps = 60

[[repositories]]
path = "../first"
```

```sh
codestrand export config-frames --config codestrand.toml --start-date 2026-05-10
```

Treat a config file from elsewhere like a script: it can enable avatar fetching or
choose the FFmpeg executable.

`--contributors contributors.toml` merges identities across email addresses and marks
bots; see [contributors](https://codestrand.pages.dev/contributors/).

## Common failures

- **History budget exhausted**: the error names the commit and a later `--start-date`
  that fits, or says none does; retry with that start date.
- **Export directory exists**: choose a new directory name.
- **FFmpeg missing or no libx264**: install FFmpeg, or export PNGs.
- **Revision or repository unreadable**: check the path is a local, complete clone and
  the revision exists locally; `codestrand inspect` reproduces it without a GPU.
- **Stale or damaged cache**: retry with `--no-cache`.
- **Caption date goes backwards**. Check the warning against `codestrand inspect`.
  To correct a day for playback, map the full lowercase commit ID to a quoted
  `YYYY-MM-DD` in [`repositories.playback-dates`][dates]. The UTC time of day and
  Git history stay unchanged.
- **Date range has no commits**: the error names the range and the history's last
  commit date; pick dates inside the history.
- **Option missing from `--help`**: the installed release is older; upgrade it.

[dates]: https://codestrand.pages.dev/playback/#correct-playback-dates

## Full documentation

- Docs: <https://codestrand.pages.dev/>
- Agent guide: <https://codestrand.pages.dev/ai-agents/>
- Whole docs for an LLM: <https://codestrand.pages.dev/llms-full.txt>
