# Tile planner test harness

This crate only runs the tile planner's tests without Bevy or Git, and is never
published. It compiles the application's canonical `src/tile_planner` module; its normal
dependencies are `glam` and `rayon`.

`plan(Timeline, gutter, memory_limit, planning_time)` accepts live file and
directory counts at each 60 Hz tick, birth intervals and optional archive intervals.
Valid timelines produce a playable schedule within the memory limit, with one
exception: planning stops with an error when a kept order leaves the field no room for
another repository column at the minimum tile side.

A legal route finishes before budgeted improvement. The application defaults to five
seconds per event; a baseline can exceed that budget. Search reports the achieved move
count, lower bound and unproven gap. Swaps, transfers, inserts and lifecycle changes
preserve cover and move edges at up to 12 reference pixels per tick. Outstanding rays
drain before their tiles move; unaffected services advance with history.

`plan_with_head_sizes` accepts title-sized head floors. If the candidates cannot fit
them, planning preserves cover and the 16 px geometry floor, logs the title shortfall,
and retries the requested title floors at later endpoints.

Run the small property suite from the repository root:

```sh
cargo nextest run --locked --manifest-path crates/tile-planner-tests/Cargo.toml --lib
```

By default the count-timeline property runs 32 cases of at most four repositories, and
two-row timelines of up to eight tiles. `PROPTEST_CASES` is the one knob: raising it raises
the case count, the most repositories per timeline, up to 64, and the largest two-row
timeline, up to 256 tiles at 1024 cases. A 256-tile case plans in about four minutes, so
set `PROPTEST_TIMEOUT=300000` there. One branch plans every history with a
one-nanosecond planning time. Fix every shrunk failure before raising the knob further.
Each generated case runs in a subprocess with a 10-second timeout, and shrinking stops
after 16 steps unless `PROPTEST_MAX_SHRINK_ITERS` sets another limit. Keep an outer
timeout on unattended runs.

Full application tests remain necessary for glyphs, rays and rendering.

## Transition gallery

The gallery plans one tiny timeline per transition with the real planner and draws every
tick as scrubbable SVG. A scenario fails unless the planner's trace shows its transitions.
Write the page to `crates/tile-planner-tests/target/transition-gallery/index.html`:

```sh
cargo test --locked --manifest-path crates/tile-planner-tests/Cargo.toml --lib \
  write_transition_gallery -- --ignored
```

Open it from disk or serve the directory locally. The page also shows the proposed liquid
seam swap, drawn from mock geometry rather than planner output.
