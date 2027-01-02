# Contributing

Use a feature branch and pull request. Releases and merges require Owen's approval.
Keep Git import, rendering and export changes separately scoped. Research and proof
reports belong on issues; `docs/` holds user-facing documentation.

## Development

Install [rustup](https://rustup.rs/),
[uv](https://docs.astral.sh/uv/getting-started/installation/),
[prek](https://prek.j178.dev/), [pixi](https://pixi.sh/) and
[cargo-nextest](https://nexte.st/).
Rust 1.100.1, rustfmt and Clippy are pinned in `rust-toolchain.toml`.

```sh
prek install --install-hooks --overwrite
cargo run --locked -- --help
prek run --all-files
cargo nextest run --locked --all-targets
```

Property tests check whole-playback invariants over a few small generated histories
by default. Setting `PROPTEST_CASES` raises the case count of every property, and the
generated histories grow with it: more repositories, commits, tree depth and longer
names. A long run can take hours; 32 cases of the whole-playback property take about
four minutes:

```sh
PROPTEST_CASES=32 cargo nextest run --locked -E 'test(generated_histories)'
```

CPU tests do not create a renderer. Before any merge, run the graphics-adapter tests
locally; CI's CPU jobs have no adapter. Rendering changes also need a local export and
visual inspection.

```sh
cargo nextest run --locked --profile gpu --run-ignored only
```

The `gpu` profile in `.config/nextest.toml` selects every adapter test that needs no
local fixture, and CI checks it selects every one. Tests whose ignore reason names a
fixture read it from the environment variables in that reason.

CI runs the CPU tests on Linux, macOS and Windows, and a separate Ubuntu job runs the
ignored `render_export` tests on Mesa's lavapipe software Vulkan adapter. On pull
requests, another job counts the tile planner's instructions under Valgrind and fails
when the branch runs more than 2% over its base.
A coverage job comments the `cargo llvm-cov` summary on pull requests from this
repository that change Rust inputs; no coverage threshold gates a merge.
The multilingual export regression also needs Devanagari and CJK fonts. On Ubuntu,
install `fonts-noto-core` and `fonts-noto-cjk`; the CI jobs install both packages.

Before tagging, set the same version in `Cargo.toml`, `pyproject.toml` and
`package.json`. Add the release to `CHANGELOG.md` and update the version in the
installation and troubleshooting guides. Refresh both lockfiles and regenerate
the notices even if no dependency changed. They include Codestrand's own version.

```sh
cargo update --workspace
uv lock
uv run --script scripts/licenses.py
uv run --script scripts/gen_llms_txt.py
uv run --script scripts/changelog.py extract "v$(uv version --short)"
```

Dependabot groups Cargo requirement and GitHub Actions updates into one weekly PR.
The weekly update workflow separately refreshes Cargo.lock, third-party notices and
prek hook pins.

## Documentation

Zensical renders `docs/` using `zensical.toml`. Follow the locked `docs` dependency
group without building the Rust/PyPI package:

```sh
uv run --locked --only-group docs zensical build --clean --strict
uv run --locked --only-group docs zensical serve
```

Open the local address printed by the server. Check navigation and changed pages.
Generated `site/` and `.venv/` directories are ignored. Update the navigation when
adding pages, wrap Markdown prose at 88 characters and verify CLI examples against
the current binary's help and behaviour. Stage new files before running prek.
Prek runs the strict build and lychee link checks; CI runs the same hooks.
`docs/llms.txt` and `docs/llms-full.txt` are generated from the pages: after a docs
change, run `uv run --script scripts/gen_llms_txt.py`, and prek checks they are current.
The agent skill in `skills/codestrand/` is tested against the CLI's help and parser.

Cloudflare Pages deploys `main` to <https://codestrand.pages.dev/> through its Git
integration, so the repository holds no deployment credentials or workflow. The
Cloudflare build installs the latest Zensical rather than the locked version:
`pip install zensical && zensical build --clean --strict`, output directory `site`.

### README montage

`docs/assets/montage.webp` appears in the README and on the docs home page. It is
excluded from the crate, PyPI and npm packages. Regenerate it with a release build,
FFmpeg with libwebp, and complete clones at the commits pinned in the script:

```sh
uv run --script scripts/readme_montage.py target/release/codestrand /path/to/clones /path/to/new-output --fetch github
cp /path/to/new-output/montage.webp docs/assets/montage.webp
```

Shots, themes, pacing and trims are in `scripts/readme_montage.py`; camera paths and
the contributor manifest are in `scripts/readme_montage/`. Portraits are fetched live
from GitHub and are not committed, so faces can differ between runs. Inspect the
exported frames before replacing the image.
