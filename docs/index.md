# Codestrand

![Codestrand logo](assets/codestrand.svg)

Watch a Git repository take shape over time. Contributors glide above the directory
tree and send changes to files. The tree rearranges as it grows or shrinks to keep
files easy to see. Animated diff fragments show additions and removals.

![Codestrand playing Git histories in seven themes: repositories appear, grow and are archived, contributors send beams to changed files, and the camera flies in behind an avatar](assets/montage.webp)

Watch the [feature tour on YouTube](https://youtu.be/gmueXAHnvAE).

Repositories share a fixed field. Their tiles resize as the number of files and
directories changes. Titles lie on the tiles beneath the files. Codestrand offers
seven themes and contributor portraits.
Preview and export share a repeatable simulation. Export writes PNG frames or streams
video to your installed FFmpeg.

## Start here

1. [Install Codestrand](getting-started/installation.md).
2. [Play your repository](getting-started/quickstart.md).
3. Adjust [playback and camera controls](playback.md).
4. [Export frames](export.md) or set up [contributors and avatars](contributors.md).

Use [Git history import](history.md) for revisions and cache behaviour, and
[troubleshooting](troubleshooting.md) for platform and configuration problems.

## Acknowledgements

Codestrand is licensed MIT OR Apache-2.0. Thanks to
[Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme)
for file icons (MIT), [Bevy](https://bevy.org/) for rendering,
[resvg](https://github.com/linebender/resvg) for SVG rasterisation,
[gix](https://github.com/GitoxideLabs/gitoxide) for Git access and
[Gource](https://gource.io/) for inspiration.
