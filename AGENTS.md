# Codestrand

Git history visualisation experiment, public and licensed MIT OR Apache-2.0.
The README separates the rendering probe from future goals. Keep Git import,
rendering and export work in separately scoped issues.
Reserve `docs/` for user-facing documentation rendered to HTML; keep research and
proof reports on issues.

## Workflow

- Use a feature branch and PR for changes; never merge without Owen's approval.
- Publish a release only with Owen's approval.
- Use the installed engineering, Rust, docs and review skills as applicable.
- Review a PR before requesting merge approval, including the adversarial round.
- Stay near current stable Bevy releases; handle upgrades in feature branches.
- Read the [historical rendering reference](https://github.com/owenlamont/codestrand/issues/12#issuecomment-6628967300)
  and upstream examples matching the current Bevy dependency before changing renderer code.

## Checks

Zensical renders user documentation from `docs/` with `zensical.toml`.
Build: `uv run --locked --only-group docs zensical build --clean --strict`.
Preview: `uv run --locked --only-group docs zensical serve`.
The docs group in `pyproject.toml` and `uv.lock` avoids building the Rust package.
Prek and CI validate the strict build and links with lychee. Keep new pages in
navigation and verify CLI examples against current help and behaviour.
See [Contributing](CONTRIBUTING.md#documentation) for the build and hosting setup.

Keep fixtures small and readable; build inline instead of committing recorded history.

```sh
prek install --install-hooks --overwrite
prek run --all-files
cargo nextest run --locked --all-targets
cargo run --locked -- --help
```

Before any merge, run the graphics-adapter tests locally, since CI has no adapter:
`cargo nextest run --locked --profile gpu --run-ignored only`.

Rust 1.100.1 is pinned with rustfmt and Clippy. Hook commands are shared with CI;
Cargo configuration and toolchain changes must trigger the Rust checks too.
Markdown prose wraps at 88 characters. CPU tests run without a GPU. Renderer changes
need a local export and visual inspection.

For changes that affect playback visuals, export matched before-and-after frames or
clips with the same inputs and viewing settings. Contributors and reviewers should
inspect the renders at their intended viewing size. Agents with vision should
compare the renders and share their observations. Discuss differences in visual
judgement during review.

## Who Codestrand is for, as far as known

Owen is the first user and speaks for himself, not for other users.
He runs Codestrand on work repositories whose code must stay on his machine.
Large histories across many repositories should play without tuning the planner.
Options describe simple, observable properties of the result.
Advanced settings may bound planning time per event and maximum planner memory.
Always finish a legal baseline, even when it exceeds the time budget; use remaining
time to improve it. Report limit hits and the gap to the proven lower bound.
Results may vary between machines only when a limit binds.
A feature needs a precedent in a comparable tool; Gource is the nearest reference.
Every range bound says whether it is inclusive or exclusive.
Revise this model when real user feedback supplies better evidence.
Check each new option or default against this question: does it help Owen get the
history he wants to watch without exposing planner implementation details?

## Priorities

When qualities conflict, earlier wins; a later one still counts in a lesser form.

1. **Security.** A hostile repository, contributors file, cache or network response
   never executes code, writes outside the cache and the chosen output, follows a
   symlink out of them, or grows memory or time without bound. Network access needs
   an explicit opt-in. Analysis that hits a bound stops and reports less.
2. **Viewing experience.** Playback stays clear and comfortable to watch, judged by how
   well exported videos meet the [layout targets](#layout-targets) and
   [motion budget](#motion-budget): glyphs as large as those rules allow, readable
   structure and smooth motion. Speed never buys a less legible, more distracting or
   nauseating animation.
3. **Runtime speed.** A speed claim names its baseline, workload and run-to-run
   variance on a release build; added code must buy more speed than it adds.
4. **Low peak memory.** When speed wins, report the memory cost.
5. **Simple, idiomatic code.** Less code and fewer branches wherever the above hold.
6. **Fast CI and local feedback.**

ryl's [priorities](https://github.com/owenlamont/ryl/blob/main/docs/design/decisions.md#priorities)
are the fuller model this follows.

## Design constraints

Preserve file identity and spatial continuity across commits. Treat every commit
as one coordinated event connecting a developer to all affected files. Keep the
scene mostly planar with avatars above it. Drive export from explicit frame times,
not wall-clock rendering speed. Prototype visual readability before expanding scope.
Explore steady neon glow without strobing; visual effects must preserve readability.

### Layout targets

These rules govern tiles, files and directories. Hard rules hold in every frame of the
whole playback, including transitions, unless an exemption applies. Earlier rows win.
Assert causes and report measurements without inventing thresholds.

| Rank | Rule | Kind |
| --- | --- | --- |
| 1 | Full cover apart from gutters, disjoint tiles and connected gutters | Hard |
| 2 | Settled tiles at most 5:1 wide or 2:1 tall; every side at least 16 px | Hard |
| 3 | Settled drawings: straight, noncrossing edges clear of unrelated files | Hard |
| 4 | Settled area per live file or dir within ±20% of mean, floor-clamped | Target |
| 5 | Largest glyphs the tile allows, with bounded look-ahead growth | Target |
| — | Glyph coverage spread across settled tiles above their floor | Reported |
| — | Glyph width spread, mean and median px, floor-bound share | Reported |

In the default overview, background may appear only in tile gutters, or inside an
archived tile's frozen rectangle while it fades and while the gap closes. An archived
tile greys as its glass, floor, contents and title fade together over 2.5 s with
geometry frozen; closure starts when the fade ends. An empty field may remain empty
until a repository or commit arrives. Births and tile motions leave no uncovered
non-gutter area; whole-playback checks allow only floating-point rounding tolerance.
Cover counts heads and tails.

Columns aim to descend in width from the left and tile areas along the snake, so a tile
in a later column is smaller than every tile before it. With positive reorder lag tiles
may hold order while commits run. Shares follow live file and directory counts within
rank 2, and titles never constrain tile size; the two-tile solver minimises the worst
relative deviation. Rank 4 is best effort, never a reason to refuse.
The generated rank 4 check is currently ignored. Report coverage spread across
settled tiles above their floor. Coverage is the sum of squared live file glyph
widths divided by tile area. Layouts never reserve space for a lifetime peak.

Use one square glyph size per tile, also while its tree moves. In a settled drawing,
every corner of a file's floor slot must be strictly closer to its own directory node
than to any other live node in that repository. This includes the slots of arriving and
fading files. Straight edges may pass through other Voronoi cells if they keep positive
clearance from those cells' file squares. Siblings may take any order.

One planner draws every tree and one mover carries it, whatever its size. A drawing
seats everything its span of history shows. The planner splits history into spans to
lose the least size over time, and each move costs as much as two seconds at a factor e
below the best size. Prefer fewer moves where the size gain is small: constant motion is
worse than files slightly below their best size. Keep the old drawing where a new one
gains too little.

While a tree moves, its edges may cross and files may briefly cover each other. The
mover keeps both short. A file holds its slot ID and its seat until it has gone, and
rays end on the moving slot. A renamed file glides from its old directory to its new
one, and both places hold until it lands. The glide and the tree's move each keep
within the speed limit. An emptied directory's edge and name fade with its last file,
and its room is free once that file has gone.

Settled files must stay distinct. Files may overlap only while repositioning within a
tile. Keep their full local width as
they pass each other. A shared limit once made tiles that stayed too large for
their contents easy to spot. Tiles now resize soon enough that a dense repository
need not shrink the files on every other tile.

Every valid count timeline produces a playable schedule. Each layout event builds a
legal route first, then improves it within `--max-planning-time`. Log each limit hit
with the route's move count, lower bound and gap. If no route to the sorted layout is
found within the work bound, the event keeps the current order, logged; its new tiles
join after the survivors unless maximum lag admits a birth near its forecast rank.
A later layout event retries the reorder. Planning stops
with an error in two cases only. `retained motion plan …` and `drawing the directories
needs … bytes of working memory` report the memory limit that planning cannot fit. `the
field cannot fit another repository column at the minimum tile side` means a kept order
has no room for a new tile. Full cover, disjoint finite geometry and the minimum side
stay hard. No tile appears before its displayed birth begins.

Tiles change place only by swap, transfer or insert; births, archives and share changes
resize them. Every swap lands both tiles directly in their final cells. A share change
that follows a swap, slide or insert rides along with it: the moving tiles land in their
resized cells while the other tiles resize alongside. Two tiles sharing a column seam
swap as a liquid: each head shrinks only to pass, crosses into its own lane and grows
into the other cell, never shrinking once grown. When the shared edge is shorter than
both heads plus gutters, the rows align first. Crossed rows at one seam swap together. A
transfer slides its tile whole across the seam; the neighbour behind fills in and the
next column's end tile gives way. A column opens or closes by pivoting its end tile.
Each move kind has one fixed duration, divided by `--tile-motion-speed`; at default, in
ticks: resize 16, birth or archive closure 20, transfer 48, swap or pivot 60, insert 72,
liquid swap 80. Phases split it by travel. History advances during motion. The first
commit needing a moving tile waits for it. Rays can land while a tile resizes in place
or another tile is born by resizing. Rays land on a tile before it changes place. At
maximum lag, tiles that only resize around a swap, transfer or insert keep taking rays,
so a busy tile never holds up its neighbours. At lower lag settings every affected ray
lands first, before an archive fades too. At maximum lag, an archive reserves its swept
area and adjacent tiles while distant survivors can serve commits. A settled order holds
for at least `--min-tile-order-hold` seconds (default 3, 0 disables the hold). With
positive lag, births, archive closures and share changes can use that hold when they
only resize tiles. A discretionary move that touches a departing tile must land by the
start of its fade. Other tiles can move during the fade. At maximum lag, existing tiles
can also start a cast during an in-place resize. With no pause budget, a discretionary
reorder may start at once or during service to unaffected repositories only when it
delays no commit. When a commit would start later than in the lifecycle-only schedule,
retry with moves held for 600 then 1,200 ticks before it. If neither helps, the sorted
order itself causes the wait, such as a busy tile beside an archive: keep the order,
accept the wait and log it. Plan around at most 16 late commits. A budget of at least
one tick disables the comparison with the lifecycle-only schedule and bounds only the
pause per overdue move. At finite lag, check the hold and any resize it postpones before
admitting the move.

Discretionary moves include swaps across a shared column seam even when the tiles are
not consecutive along the snake. The target is the best layout for the current counts.
Compare moves and routes place by place, largest first: how many columns the tile
bound for that place is from its target column, then how far the tile filling it is from
its range of ranks tied on count. A gain can push lower ranks away. Break ties by
inversion counts, then action order. If widths prevent exact order, keep the route as a
fallback.

At maximum lag, opening or folding the last column in one event goes first if it can
start now. Otherwise a lesser move and its hold must end before a better one that has to
wait can start, and no move or route ends with a new column and a worse share miss,
except after the last commit. Width order, then shares, choose a birth's place from the
columns that suit its count, trying the shallowest one tied on count. A new column fits
if the target has more columns and it is at most 1 px wider than the target's last. One
that fits goes first if joining would deepen the deepest, and otherwise competes with
those places; one that does not fit is a fallback.

During motion, content and title stay in a head that keeps the minimum side; tails are
plain tile background.
Rank 2's aspect caps apply to settled tiles, and its minimum side is waived only while
a tile enters or leaves.

A title shows from birth whenever its ink is at least 4 px from the current camera and
hides otherwise. Exclude births and moved tiles from rank 4 and coverage comparisons
until they settle, with a 10 s backstop. Directories may move smoothly within the
motion speed limits, but they never jump.

### Motion budget

These rules govern contributor appearance, motion and rays. Rules 1 and 2 are hard;
rules 3 and 4 are soft. Apply them in order.

1. Keep planning bounded and rays local. Every arriving file and directory travels
   on a visible ray for its whole flight. In world coordinates, the contributor is
   beside the target repository and the ray crosses no other tile. Keep the
   contributor visible and anchored to the same spot on its tile until its last
   arrival lands. The anchor moves with the tile edge during resizing. Report the
   limiting event if the hard constraints cannot fit within the planning bounds.
   A co-author circle casts only at full radius and holds it until its last ray
   finishes. Prefer the closest visible point on the circle that keeps the ray local.
2. Keep motion smooth and within the configured speed. A directory takes 2.5 s to
   cross its whole tile, however large its tree. Never teleport between
   consecutive commits to the same repository. Avoid fast reversals,
   repeated seat swaps and jitter. Keep names and titles steady and whole-view
   motion slow and rare.
   Schedule history-driven changes as they happen within the motion limits, and
   defer discretionary rearrangements when they compete.
3. Move avatars to serve commits. Prefer the shortest usable gutter route, progress
   once underway and little added playback delay. An extra walk around a tile or
   a delayed departure can make room for requirements with higher priority.
4. Spread contributors around the repository and avoid sustained overlap between
   seated avatars where space permits. Brief overlap as one avatar passes another
   is acceptable. Avoid covering avatars or labels when that can be done without
   compromising smoother motion.

Spend most motion on rays, heat and file changes. Check new motion in an exported
movie alongside the metrics.
Export defaults to a static overview; `--camera-path` scripts the camera. There is no
camera tracking or follow mode. Preview
camera pitch stays within ±90°, with no roll and the eye above the file plane.
