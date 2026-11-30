# Count-only tile planner

This test crate compiles the application's canonical `src/tile_planner` module.
Its normal dependencies are `glam` and `anyhow`; it does not load Git, Bevy or
directory layouts.

`plan(Timeline, gutter)` accepts live-file counts at each 60 Hz tick, repository
birth intervals and optional archive intervals. Every valid timeline produces a
schedule. Certified search has a 250 ms cooperative budget. A fixed-column fallback
preserves cover, non-overlap, finite geometry and survivor minimum tile size.
~~Fallback lifecycle changes are atomic.~~ Shared seams now move continuously, with
weighted targets constrained by geometry where feasible. Presentation birth overrides
keep arriving tiles hidden until their displayed birth begins.
Each generated case reports fallback reason, planning time, aspect, entitlement,
speed, survivor jumps and timing losses separately.

Run the small property suite from the repository root:

```sh
cargo nextest run --locked --manifest-path crates/tile-planner/Cargo.toml --lib
```

Both modes start with at most four repositories. Set `CODESTRAND_TILE_SOAK=1`
for 512 generated cases. After static and changing histories pass at one rung,
set `CODESTRAND_TILE_REPOSITORIES` to the next: 4, 8, 16, 32, 64, 128 or 256.
Fix every shrunk failure before advancing.
Each generated case runs in a subprocess with a 10-second timeout by default,
or 60 seconds in soak mode. Shrinking uses 16 iterations by default or 256 in
soak mode. Keep an outer timeout on unattended runs.

Full application tests remain necessary for glyphs, rays and rendering.
