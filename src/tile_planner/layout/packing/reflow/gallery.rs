//! Plans one tiny timeline per tile transition and fails unless the planner's trace shows
//! the transitions the scenario declares; `write_transition_gallery` draws them as a page.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Value, json};

use super::{Layout, Tile, construct::Motion, paced::Program};
use crate::tile_planner::model::framing;
use crate::tile_planner::{MotionOptions, RepositoryExit, Service, Services, Timeline};

/// Ticks a jump scenario holds its second count row, long enough for any route.
const HOLD_TICKS: usize = 900;
/// Ticks each commit's rays take to land.
const COMMIT_TICKS: usize = 12;
/// Ticks of still frames kept before the first motion and after the last.
const MARGIN_TICKS: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Transition {
    InitialBirth,
    RowBirth,
    ColumnBirth,
    ArchiveFade,
    RowCollapse,
    ColumnCollapse,
    FieldEmptying,
    ShareResize,
    WithinColumnSwap,
    CrossColumnSwap,
    LiquidSwap,
    AlignedCrossColumnSwap,
    TransferAssistedSwap,
    ParallelSwaps,
    SeamBatch,
    Transfer,
    ColumnOpen,
    ColumnClose,
    SameColumnInsert,
    CrossColumnInsert,
}

struct Scenario {
    slug: &'static str,
    title: &'static str,
    summary: &'static str,
    /// Every transition the trace must show, the named one first.
    shows: &'static [Transition],
    rows: Vec<Vec<f32>>,
    births: Vec<(usize, usize)>,
    archives: Vec<Option<RepositoryExit>>,
    planning_time: Option<Duration>,
    /// Title floors in pixels, one per repository; empty for the 16 px floor.
    heads: Vec<glam::Vec2>,
    /// The least area ratio, larger over smaller, that the most unequal swap must reach.
    swap_area_ratio: f32,
    /// Commits the planner must serve, each casting rays to its repository.
    commits: Vec<Service>,
    max_reorder_lag: u32,
}

impl Scenario {
    /// Repositories present from the first tick whose counts change once, at tick 1.
    fn jump(from: &[f32], to: &[f32]) -> Self {
        let mut rows = vec![from.to_vec()];
        rows.extend(std::iter::repeat_n(to.to_vec(), HOLD_TICKS));
        Self::steady(rows)
    }

    fn steady(rows: Vec<Vec<f32>>) -> Self {
        let repositories = rows[0].len();
        Self {
            slug: "",
            title: "",
            summary: "",
            shows: &[],
            rows,
            births: vec![(0, 0); repositories],
            archives: vec![None; repositories],
            planning_time: None,
            heads: Vec::new(),
            swap_area_ratio: 1.0,
            commits: Vec::new(),
            max_reorder_lag: 0,
        }
    }

    fn named(
        self,
        slug: &'static str,
        title: &'static str,
        summary: &'static str,
        shows: &'static [Transition],
    ) -> Self {
        Self {
            slug,
            title,
            summary,
            shows,
            ..self
        }
    }

    fn plan(&self) -> Program {
        crate::tile_planner::plan_with_head_sizes(
            Timeline {
                live_items: &self.rows,
                births: &self.births,
                archives: &self.archives,
            },
            4.0,
            128 << 20,
            self.planning_time,
            Services {
                commits: &self.commits,
                lifetime: COMMIT_TICKS,
                flight: COMMIT_TICKS,
            },
            &self.heads,
            MotionOptions {
                max_reorder_lag: self.max_reorder_lag,
                ..MotionOptions::default()
            },
        )
        .expect("gallery timelines are valid")
        .plan
    }
}

fn exit(start: u64) -> RepositoryExit {
    RepositoryExit {
        start,
        end: start + 1,
    }
}

fn scenarios() -> Vec<Scenario> {
    let mut scenarios = lifecycle_scenarios();
    scenarios.extend(swap_scenarios());
    scenarios.extend(reorder_scenarios());
    scenarios.extend(admission_scenarios());
    scenarios.extend(goal_scenarios());
    scenarios
}

fn lifecycle_scenarios() -> Vec<Scenario> {
    use Transition::{
        ArchiveFade, ColumnBirth, ColumnCollapse, ColumnOpen, FieldEmptying,
        InitialBirth, RowBirth, RowCollapse,
    };
    let lone_birth = Scenario {
        births: vec![(30, 120)],
        ..Scenario::steady(vec![vec![4.0]; 241])
    };
    let row_birth = Scenario {
        births: vec![(0, 0), (60, 150)],
        ..Scenario::steady(vec![vec![4.0, 3.0]; 301])
    };
    let column_birth = Scenario {
        births: vec![(0, 0), (0, 0), (110, 200)],
        ..Scenario::steady(vec![vec![60.0, 50.0, 40.0]; 401])
    };
    let row_collapse = Scenario {
        archives: vec![Some(exit(29)), None],
        ..Scenario::steady(vec![vec![4.0, 3.0]; 301])
    };
    let column_collapse = Scenario {
        archives: vec![None, Some(exit(29))],
        ..Scenario::steady(vec![vec![70.0, 25.0]; 301])
    };
    let field_emptying = Scenario {
        archives: vec![Some(exit(29))],
        ..Scenario::steady(vec![vec![4.0]; 301])
    };
    vec![
        lone_birth.named(
            "initial-birth",
            "Initial birth",
            "An empty field gains its first tile.",
            &[InitialBirth],
        ),
        row_birth.named(
            "row-birth",
            "Row birth",
            "A late repository joins the existing column as a new row.",
            &[RowBirth],
        ),
        column_birth.named(
            "column-birth",
            "Column-opening birth",
            "A late repository gets a column of its own; first the stack's end tile pivots out \
             beside it to make room.",
            &[ColumnBirth, ColumnOpen],
        ),
        row_collapse.named(
            "row-collapse",
            "Archive fade and row collapse",
            "The top tile of a column fades in place, then its neighbour closes the gap.",
            &[ArchiveFade, RowCollapse],
        ),
        column_collapse.named(
            "column-collapse",
            "Archive fade and column collapse",
            "A tile alone in its column fades, then the column closes.",
            &[ArchiveFade, ColumnCollapse],
        ),
        field_emptying.named(
            "field-emptying",
            "Archive fade and field emptying",
            "The last tile fades and the field empties.",
            &[ArchiveFade, FieldEmptying],
        ),
    ]
}

/// One pair trading places, within a column, across a seam, and at the fallback.
fn swap_scenarios() -> Vec<Scenario> {
    use Transition::{
        AlignedCrossColumnSwap, CrossColumnSwap, LiquidSwap, WithinColumnSwap,
    };
    let baseline_only = Scenario {
        planning_time: Some(Duration::ZERO),
        ..Scenario::jump(&[51.0, 35.0, 33.0], &[51.0, 33.0, 35.0])
    };
    vec![
        Scenario::jump(&[10.0, 11.0], &[11.0, 10.0]).named(
            "within-column-swap",
            "Within-column swap",
            "Two stacked tiles trade places.",
            &[WithinColumnSwap],
        ),
        Scenario::jump(&[20.0, 12.0, 10.0, 8.0], &[20.0, 10.0, 12.0, 8.0]).named(
            "cross-column-swap",
            "Cross-column liquid swap",
            "Two tiles that share part of the seam flow past each other in two lanes and \
             land in each other's cells. Their neighbours stay still.",
            &[CrossColumnSwap, LiquidSwap],
        ),
        Scenario {
            heads: vec![glam::Vec2::new(16.0, 115.0); 4],
            ..Scenario::jump(&[20.0, 12.0, 10.0, 8.0], &[20.0, 10.0, 12.0, 8.0])
        }
        .named(
            "threshold-overlap-swap",
            "Staggered swap at the overlap threshold",
            "Titles 115 px tall, the tallest that still fit: the staggered pair flows past \
             each other without aligning rows first. One pixel taller and the rows align.",
            &[CrossColumnSwap, LiquidSwap],
        ),
        Scenario {
            heads: vec![glam::Vec2::new(16.0, 130.0); 4],
            ..Scenario::jump(&[20.0, 12.0, 10.0, 8.0], &[20.0, 10.0, 12.0, 8.0])
        }
        .named(
            "short-overlap-swap",
            "Short-overlap swap (fallback)",
            "Titles 130 px tall leave the shared edge too short for both heads to pass, so \
             the rows align first, the pair flows past each other, and the rows settle.",
            &[AlignedCrossColumnSwap, CrossColumnSwap, LiquidSwap],
        ),
        Scenario {
            swap_area_ratio: 6.0,
            ..Scenario::jump(
                &[6000.0, 5000.0, 4000.0, 3000.0, 500.0, 400.0],
                &[6000.0, 5000.0, 4000.0, 500.0, 3000.0, 400.0],
            )
        }
        .named(
            "unequal-within-column-swap",
            "Unequal within-column swap",
            "A tile six times the area of its stack neighbour rolls past it, and each lands \
             in the other's cell.",
            &[WithinColumnSwap],
        ),
        Scenario {
            swap_area_ratio: 6.0,
            ..Scenario::jump(&[6000.0, 830.0, 5000.0, 800.0], &[6000.0, 5000.0, 830.0, 800.0])
        }
        .named(
            "unequal-cross-column-swap",
            "Unequal cross-column swap",
            "A tile six times the area of its neighbour across the seam flows past it; both \
             move at once.",
            &[CrossColumnSwap, LiquidSwap],
        ),
        baseline_only.named(
            "singleton-swap",
            "Singleton swap",
            "The baseline route, planned with no improvement time: a tile swaps with the \
             singleton column beside it in one liquid swap while the third tile stays still.",
            &[CrossColumnSwap, LiquidSwap],
        ),
    ]
}

fn reorder_scenarios() -> Vec<Scenario> {
    use Transition::{
        ColumnClose, ColumnOpen, CrossColumnInsert, CrossColumnSwap, LiquidSwap,
        ParallelSwaps, SameColumnInsert, SeamBatch, ShareResize, Transfer,
        WithinColumnSwap,
    };
    vec![
        Scenario::jump(&[10.0, 5.0], &[10.0, 8.0]).named(
            "share-resize",
            "Share resize",
            "One count grows without changing the order; both tiles resize.",
            &[ShareResize],
        ),
        Scenario::jump(&[12.0, 11.0, 10.0, 9.0], &[11.0, 12.0, 9.0, 10.0]).named(
            "parallel-swaps",
            "Parallel swaps",
            "Both columns of a 2×2 grid swap their pairs at the same time.",
            &[ParallelSwaps, WithinColumnSwap],
        ),
        Scenario::jump(&[12.0, 11.0, 10.0, 9.0], &[9.0, 10.0, 11.0, 12.0]).named(
            "seam-batch",
            "Seam batch",
            "Both rows of a 2×2 grid flow past each other across the seam in one move.",
            &[SeamBatch, CrossColumnSwap, LiquidSwap],
        ),
        Scenario::jump(
            &[12.0, 11.0, 10.0, 9.0, 8.0, 7.0],
            &[7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
        )
        .named(
            "full-seam-batch",
            "Full two-column batch",
            "Every row of a 3×2 grid crosses the seam: the rows align, all six tiles flow \
             past each other in one move, and the rows settle.",
            &[SeamBatch, CrossColumnSwap, LiquidSwap],
        ),
        Scenario::jump(&[51.0, 35.0, 33.0], &[77.0, 36.0, 33.0]).named(
            "transfer",
            "Transfer",
            "The bottom tile of the first column slides whole into the bottom of the next. Its \
             neighbour fills in behind it and the next column's end tile gives way.",
            &[Transfer],
        ),
        Scenario::jump(&[10.0, 9.0], &[70.0, 25.0]).named(
            "column-open",
            "Column open",
            "The end tile of a stacked pair pivots out to stand beside it in a new column.",
            &[ColumnOpen],
        ),
        Scenario::jump(&[62.0, 46.0, 44.0], &[80.0, 30.0, 20.0]).named(
            "column-close",
            "Column close",
            "A singleton column pivots into the end of its neighbour's stack, leaving two \
             columns.",
            &[ColumnClose],
        ),
        Scenario::jump(
            &[12.0, 11.0, 10.0, 9.0, 8.0, 7.0],
            &[12.0, 11.0, 13.0, 9.0, 8.0, 7.0],
        )
        .named(
            "same-column-insert",
            "Same-column insert",
            "The bottom tile of a column moves past both stack neighbours to the top.",
            &[SameColumnInsert],
        ),
        Scenario::jump(
            &[12.0, 11.0, 10.0, 9.0, 8.0],
            &[12.0, 11.0, 10.0, 8.0, 13.0],
        )
        .named(
            "cross-column-insert",
            "Cross-column insert",
            "The top tile of the last column crosses the seam to the top of the first.",
            &[CrossColumnInsert],
        ),
    ]
}

/// Discretionary reorders at unlimited lag while one repository keeps receiving commits.
fn goal_scenarios() -> Vec<Scenario> {
    use Transition::{CrossColumnInsert, WithinColumnSwap};
    vec![
        Scenario::jump(&[6.0, 20.0, 15.0, 12.0], &[30.0, 20.0, 15.0, 12.0]).named(
            "largest-tile-leads-the-snake",
            "Largest tile leads the snake",
            "A grows from smallest to largest, though still smaller than B, C and D \
             together. It rises to the top left and B follows it, so the columns narrow \
             and the areas shrink along the snake: A, B, then C and D.",
            &[CrossColumnInsert],
        ),
        Scenario::jump(&[6.0, 20.0, 15.0, 12.0, 10.0], &[30.0, 20.0, 15.0, 12.0, 10.0])
            .named(
                "largest-tile-leads-five",
                "Largest tile leads five",
                "With five tiles, A rising to the top left takes the wide column with B; C \
                 joins D and E in the narrow column, still in descending area.",
                &[CrossColumnInsert],
            ),
        Scenario {
            heads: vec![
                glam::Vec2::splat(16.0),
                glam::Vec2::splat(16.0),
                glam::Vec2::new(1000.0, 16.0),
            ],
            ..Scenario::jump(&[20.0, 30.0, 50.0], &[50.0, 30.0, 20.0])
        }
        .named(
            "wide-title-breaks-snake-order",
            "Wide title breaks snake order",
            "C has the fewest files but a 1000 px title. No column order that narrows to \
             the right fits it within the aspect caps, so C takes the wide column alone \
             and the planner logs snake_order_fallback.",
            &[WithinColumnSwap],
        ),
    ]
}

fn admission_scenarios() -> Vec<Scenario> {
    use Transition::{
        CrossColumnInsert, ParallelSwaps, ShareResize, Transfer, WithinColumnSwap,
    };
    let busy = |first: &[f32], counts: &[f32], last_commit: usize| {
        let mut rows = vec![counts.to_vec(); HOLD_TICKS];
        rows[0] = first.to_vec();
        Scenario {
            commits: (1..=last_commit)
                .step_by(10)
                .map(|tick| Service {
                    tick,
                    repository: 0,
                })
                .collect(),
            max_reorder_lag: u32::MAX,
            ..Scenario::steady(rows)
        }
    };
    vec![
        busy(
            &[30.0, 12.0, 13.0, 10.0, 11.0],
            &[30.0, 13.0, 12.0, 11.0, 10.0],
            391,
        )
        .named(
            "disjoint-moves-during-cast",
            "Disjoint moves during an unrelated cast",
            "While commits land on A, both other columns swap their pairs at once: neither \
             move touches A, so no commit waits.",
            &[ParallelSwaps, WithinColumnSwap],
        ),
        busy(&[30.0, 6.0, 5.0], &[10.0, 12.0, 11.0], 291)
            .named(
                "wide-right-fixed-when-quiet",
                "Wide right column fixed when quiet",
                "B and C grow until their column is wider than A's, but the fix moves A, which \
                 is receiving commits; it starts the tick A's last rays land.",
                &[CrossColumnInsert, ShareResize, Transfer],
            ),
    ]
}

fn present(cell: Option<Tile>) -> bool {
    cell.is_some_and(|cell| cell.high.cmpgt(cell.low).all())
}

fn live(layout: &Layout) -> usize {
    layout.tiles.iter().filter(|tile| tile.is_some()).count()
}

fn alone(layout: &Layout, id: usize) -> bool {
    layout
        .columns
        .iter()
        .any(|column| column.members().eq([id]))
}

fn same_column(a: Tile, b: Tile) -> bool {
    (a.low.x - b.low.x).abs() < 1e-5 && (a.high.x - b.high.x).abs() < 1e-5
}

fn same_row(a: Tile, b: Tile) -> bool {
    (a.low.y - b.low.y).abs() < 1e-5 && (a.high.y - b.high.y).abs() < 1e-5
}

/// Columns the members' cells span, counted from their distinct horizontal extents.
fn columns(layout: &Layout, members: &[usize]) -> usize {
    let mut extents: Vec<Tile> = members
        .iter()
        .map(|&id| layout.gutters[id])
        .filter(|&cell| present(cell))
        .flatten()
        .collect();
    extents.sort_by(|a, b| a.low.x.total_cmp(&b.low.x));
    extents.dedup_by(|a, b| same_column(*a, *b));
    extents.len()
}

/// One scheduled primitive, at absolute layout ticks.
struct Traced<'a> {
    start: usize,
    end: usize,
    members: &'a [usize],
    motion: &'a Motion,
    /// Cells at the motion's start, by repository.
    cells: Layout,
    /// Cells at the motion's end, by repository.
    settled: Layout,
}

impl Traced<'_> {
    fn detail(&self) -> Value {
        match self.motion {
            Motion::Exchange(swap) => swap.inspect(self.members),
            Motion::Insert(insert) => insert.inspect(self.members, 0),
            Motion::Across(insert) => insert.inspect(self.members),
            Motion::Resize { before, after, .. } => {
                let changed = |keep: fn(bool, bool) -> bool| {
                    self.members
                        .iter()
                        .enumerate()
                        .filter(|&(local, _)| {
                            keep(
                                present(before.gutters[local]),
                                present(after.gutters[local]),
                            )
                        })
                        .map(|(_, &id)| id)
                        .collect::<Vec<_>>()
                };
                json!({
                    "births": changed(|before, after| !before && after),
                    "archives": changed(|before, after| before && !after),
                })
            }
        }
    }

    fn pairs(&self) -> Vec<[usize; 2]> {
        serde_json::from_value(self.detail()["swaps"].clone()).unwrap_or_default()
    }

    /// Whether each pair flows through a column seam as a liquid, in `pairs` order.
    fn liquid(&self) -> Vec<bool> {
        serde_json::from_value(self.detail()["liquid"].clone()).unwrap_or_default()
    }

    fn transfer_guest(&self) -> Option<usize> {
        serde_json::from_value(self.detail()["transfer"].clone()).ok()
    }

    /// The guest of a transfer that swaps nothing.
    fn lone_transfer(&self) -> Option<usize> {
        self.transfer_guest().filter(|_| self.pairs().is_empty())
    }

    /// Each pair's cell areas at the motion's start, larger over smaller.
    fn area_ratios(&self) -> Vec<f32> {
        let area = |id: usize| self.cells.gutters[id].map_or(0.0, Tile::area);
        self.pairs()
            .into_iter()
            .map(|[a, b]| area(a).max(area(b)) / area(a).min(area(b)))
            .collect()
    }

    fn swap_transition(&self, pair: [usize; 2]) -> Transition {
        if self.within_column(pair) {
            Transition::WithinColumnSwap
        } else {
            Transition::CrossColumnSwap
        }
    }

    fn primitive(&self) -> &'static str {
        match self.motion {
            Motion::Resize { .. } => "resize",
            Motion::Exchange(_) if self.pairs().is_empty() => "transfer",
            Motion::Exchange(_) => "swap",
            Motion::Insert(_) => "insert",
            Motion::Across(_) => "cross-column insert",
        }
    }

    fn within_column(&self, [a, b]: [usize; 2]) -> bool {
        matches!(
            (self.cells.gutters[a], self.cells.gutters[b]),
            (Some(a), Some(b)) if same_column(a, b)
        )
    }

    fn row_aligned(layout: &Layout, [a, b]: [usize; 2]) -> bool {
        matches!(
            (layout.gutters[a], layout.gutters[b]),
            (Some(a), Some(b)) if same_row(a, b)
        )
    }

    /// A resize over both of the pair that brings them into one row.
    fn aligns(&self, pair: [usize; 2]) -> bool {
        matches!(self.motion, Motion::Resize { .. })
            && !Self::row_aligned(&self.cells, pair)
            && Self::row_aligned(&self.settled, pair)
    }

    /// Whether a transfer opens or closes a column between its own endpoints.
    fn transfer_transition(&self) -> Transition {
        let span = |layout| columns(layout, self.members);
        match span(&self.settled).cmp(&span(&self.cells)) {
            std::cmp::Ordering::Greater => Transition::ColumnOpen,
            std::cmp::Ordering::Less => Transition::ColumnClose,
            std::cmp::Ordering::Equal => Transition::Transfer,
        }
    }
}

fn trace(plan: &Program) -> Vec<Vec<Traced<'_>>> {
    plan.events
        .iter()
        .map(|event| {
            let mut motions: Vec<_> = event
                .sequence
                .motions
                .iter()
                .map(|scheduled| Traced {
                    start: event.start + scheduled.start,
                    end: event.start + scheduled.end,
                    members: &scheduled.members,
                    motion: &scheduled.motion,
                    cells: event.sequence.sample(scheduled.start),
                    settled: event.sequence.sample(scheduled.end),
                })
                .collect();
            motions.sort_by_key(|motion| (motion.start, motion.end));
            motions
        })
        .collect()
}

fn transitions(plan: &Program) -> BTreeSet<Transition> {
    let fade = usize::try_from(crate::tile_planner::REPOSITORY_FADE_TICKS)
        .expect("bounded fade");
    let mut shown = BTreeSet::new();
    for (event, motions) in plan.events.iter().zip(trace(plan)) {
        let (before, after) = (&event.sequence.before, &event.sequence.after);
        let changed = |from: &Layout, to: &Layout| -> Vec<usize> {
            (0..from.tiles.len())
                .filter(|&id| from.tiles[id].is_some() && to.tiles[id].is_none())
                .collect()
        };
        let (born, archived) = (changed(after, before), changed(before, after));
        for &id in &born {
            shown.insert(if live(before) == 0 {
                Transition::InitialBirth
            } else if alone(after, id) {
                Transition::ColumnBirth
            } else {
                Transition::RowBirth
            });
        }
        for &id in &archived {
            let begins = event.start.saturating_sub(fade);
            let ramps = plan.archive_fade(begins, id) == Some(0.0)
                && plan
                    .archive_fade(begins + fade / 2, id)
                    .is_some_and(|half| 0.0 < half && half < 1.0)
                && plan.archive_fade(event.start, id) == Some(1.0);
            let frozen =
                plan.sample(begins).tiles[id] == plan.sample(event.start).tiles[id];
            if ramps && frozen {
                shown.insert(Transition::ArchiveFade);
            }
            shown.insert(if live(after) == 0 {
                Transition::FieldEmptying
            } else if alone(before, id) {
                Transition::ColumnCollapse
            } else {
                Transition::RowCollapse
            });
        }
        if born.is_empty()
            && archived.is_empty()
            && motions
                .iter()
                .all(|motion| matches!(motion.motion, Motion::Resize { .. }))
        {
            shown.insert(Transition::ShareResize);
        }
        for motion in &motions {
            match motion.motion {
                Motion::Resize { .. } => {}
                Motion::Exchange(_) if motion.pairs().is_empty() => {
                    shown.insert(motion.transfer_transition());
                }
                Motion::Exchange(_) => {
                    shown.extend(
                        motion
                            .pairs()
                            .into_iter()
                            .map(|pair| motion.swap_transition(pair)),
                    );
                    if motion.liquid().contains(&true) {
                        shown.insert(Transition::LiquidSwap);
                    }
                    let pairs = motion.pairs();
                    if pairs.len() > 1
                        && pairs.iter().all(|&pair| !motion.within_column(pair))
                    {
                        shown.insert(Transition::SeamBatch);
                    }
                }
                Motion::Insert(_) => {
                    shown.insert(Transition::SameColumnInsert);
                }
                Motion::Across(_) => {
                    shown.insert(Transition::CrossColumnInsert);
                }
            }
        }
        shown.extend(compound(&motions));
    }
    shown
}

/// Transitions that span several primitives of one event.
fn compound(motions: &[Traced<'_>]) -> Vec<Transition> {
    let mut shown = Vec::new();
    let resize_covers = |motion: &Traced<'_>, pair: [usize; 2]| {
        matches!(motion.motion, Motion::Resize { .. })
            && pair.iter().all(|id| motion.members.contains(id))
    };
    for (index, swap) in motions.iter().enumerate() {
        let pairs = swap.pairs();
        if let [pair] = pairs[..]
            && !swap.within_column(pair)
            && motions[..index]
                .iter()
                .any(|align| align.end == swap.start && align.aligns(pair))
            && motions[index + 1..]
                .iter()
                .any(|settle| settle.start == swap.end && resize_covers(settle, pair))
        {
            shown.push(Transition::AlignedCrossColumnSwap);
        }
        let assisted = pairs.first().is_some_and(|pair| {
            let joined = motions[..index]
                .iter()
                .filter_map(Traced::lone_transfer)
                .find(|guest| pair.contains(guest));
            joined.is_some_and(|joined| {
                motions[index + 1..]
                    .iter()
                    .filter_map(Traced::lone_transfer)
                    .any(|returned| returned != joined && pair.contains(&returned))
            })
        });
        if assisted {
            shown.push(Transition::TransferAssistedSwap);
        }
        let parallel = motions[index + 1..].iter().any(|other| {
            !pairs.is_empty()
                && !other.pairs().is_empty()
                && other.start < swap.end
                && swap.start < other.end
                && other.members.iter().all(|id| !swap.members.contains(id))
        });
        if parallel {
            shown.push(Transition::ParallelSwaps);
        }
    }
    shown
}

/// A rectangle in reference pixels, y down, rounded to hundredths.
fn pixels(tile: Tile) -> [f32; 4] {
    let scale = framing::VIEWPORT * 0.5;
    let round = |value: f32| (value * 100.0).round() / 100.0;
    [
        round(tile.low.x * scale.x),
        round(-tile.high.y * scale.y),
        round(tile.high.x * scale.x),
        round(-tile.low.y * scale.y),
    ]
}

fn frame(plan: &Program, tick: usize) -> Value {
    let layout = plan.sample(tick);
    let indexed = |cells: &[Option<Tile>]| {
        cells
            .iter()
            .enumerate()
            .filter_map(|(id, cell)| cell.map(|cell| json!([id, pixels(cell)])))
            .collect::<Vec<_>>()
    };
    json!({
        "heads": indexed(&layout.tiles),
        "cells": indexed(&layout.gutters),
        "tails": plan.trails(tick).into_iter().map(|(id, tail)| json!([id, pixels(tail)])).collect::<Vec<_>>(),
        "moving_cells": plan.gutter_cells(tick).into_iter().map(|(cell, padding)| {
            json!([pixels(cell), (padding * framing::VIEWPORT * 0.5).to_array()])
        }).collect::<Vec<_>>(),
        "fades": (0..layout.tiles.len()).filter_map(|id| {
            plan.archive_fade(tick, id).filter(|&fade| fade > 0.0).map(|fade| json!([id, fade]))
        }).collect::<Vec<_>>(),
    })
}

fn export(scenario: &Scenario) -> Value {
    let plan = scenario.plan();
    let shown = transitions(&plan);
    assert!(
        shown
            .iter()
            .eq(scenario.shows.iter().collect::<BTreeSet<_>>()),
        "{} shows {shown:?}, not {:?}",
        scenario.slug,
        scenario.shows
    );
    let traced: Vec<_> = trace(&plan).into_iter().flatten().collect();
    let unequal = traced
        .iter()
        .flat_map(Traced::area_ratios)
        .fold(1.0, f32::max);
    assert!(
        unequal >= scenario.swap_area_ratio,
        "{} swaps at most {unequal}:1, not {}:1",
        scenario.slug,
        scenario.swap_area_ratio
    );
    let fade = usize::try_from(crate::tile_planner::REPOSITORY_FADE_TICKS)
        .expect("bounded fade");
    // Each event's span, starting where an archive it closes begins to fade.
    let spans: Vec<_> = plan
        .events
        .iter()
        .map(|event| {
            let (before, after) = (&event.sequence.before, &event.sequence.after);
            let archives = (0..before.tiles.len())
                .any(|id| before.tiles[id].is_some() && after.tiles[id].is_none());
            let lead = if archives { fade } else { 0 };
            (
                event.start.saturating_sub(lead),
                event.start + event.sequence.ticks,
            )
        })
        .collect();
    let first = spans
        .iter()
        .map(|span| span.0)
        .min()
        .unwrap_or(0)
        .saturating_sub(MARGIN_TICKS);
    let last = spans
        .iter()
        .map(|span| span.1)
        .max()
        .unwrap_or(0)
        .saturating_add(MARGIN_TICKS)
        .min(plan.last_tick());
    json!({
        "slug": scenario.slug,
        "title": scenario.title,
        "summary": scenario.summary,
        "shows": scenario.shows,
        "source": if scenario.planning_time == Some(Duration::ZERO) {
            "planner baseline route (no improvement time)"
        } else {
            "planner"
        },
        "field": pixels(plan.field()),
        "commit_ticks": COMMIT_TICKS,
        "commits": scenario.commits.iter().enumerate().map(|(index, service)| {
            json!([plan.pacing().service_tick(index, service.tick), service.repository])
        }).collect::<Vec<_>>(),
        "repositories": scenario.births.len(),
        "first_tick": first,
        "events": spans,
        "motions": traced.iter().map(|motion| json!({
            "start": motion.start,
            "end": motion.end,
            "members": motion.members,
            "primitive": motion.primitive(),
            "area_ratios": motion.area_ratios(),
            "detail": motion.detail(),
        })).collect::<Vec<_>>(),
        "frames": (first..=last).map(|tick| frame(&plan, tick)).collect::<Vec<_>>(),
    })
}

#[test]
fn every_gallery_scenario_shows_its_transitions() {
    for scenario in scenarios() {
        export(&scenario);
    }
}

#[test]
#[ignore = "writes the transition gallery page under target"]
fn write_transition_gallery() {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("transition-gallery");
    std::fs::create_dir_all(&directory).unwrap();
    let scenarios: Vec<_> = scenarios().iter().map(export).collect();
    let assets = [
        (
            "index.html",
            include_str!("../../../../../crates/tile-planner-tests/gallery/index.html"),
        ),
        (
            "gallery.js",
            include_str!("../../../../../crates/tile-planner-tests/gallery/gallery.js"),
        ),
    ];
    for (name, contents) in assets {
        std::fs::write(directory.join(name), contents).unwrap();
    }
    std::fs::write(
        directory.join("scenarios.js"),
        format!("const SCENARIOS = {};\n", Value::from(scenarios)),
    )
    .unwrap();
    println!("{}", directory.join("index.html").display());
}
