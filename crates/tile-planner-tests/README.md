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

Both modes start with at most four repositories. Set `CODESTRAND_TILE_SOAK=1` for 512
generated cases, or `CODESTRAND_TILE_CASES` for another count. One property plans every
history with a one-nanosecond planning time. After static and changing histories pass at
one rung, set `CODESTRAND_TILE_REPOSITORIES` to the next: 4, 8, 16, 32 or 64. The 128-
and 256-repository rungs remain optional diagnostics. Fix every shrunk failure before
advancing. Each generated case runs in a subprocess with a 10-second timeout by default,
or 60 seconds in soak mode. Shrinking uses 16 iterations by default or 256 in soak mode.
Keep an outer timeout on unattended runs.

Full application tests remain necessary for glyphs, rays and rendering.
