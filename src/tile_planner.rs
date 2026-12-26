#![forbid(unsafe_code)]
#[path = "tile_planner/layout.rs"]
mod layout;
#[path = "tile_planner/model.rs"]
mod model;
#[path = "tile_planner/pacing.rs"]
mod pacing;

#[cfg(test)]
#[path = "tile_planner/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tile_planner/diagnostics.rs"]
pub(crate) mod diagnostics;

pub use layout::packing::reflow::Layout;
#[cfg(test)]
pub(crate) use layout::packing::reflow::motion_checks::PlaybackAudit;
#[cfg(test)]
pub(crate) use layout::packing::reflow::motion_checks::verify as verify_cover;
pub use layout::packing::reflow::paced::Program as MotionPlan;
#[cfg(test)]
pub(crate) use layout::packing::reflow::paced::events_visited;
pub use layout::packing::{Space, Tile};
pub use model::RepositoryExit;
pub use pacing::Pacing;

pub(crate) const TICK_RATE: u32 = 60;
pub const REPOSITORY_FADE_TICKS: u64 = 150;

/// Proptest settings for an invariant property: `default_cases` generated cases, or
/// the count in `PROPTEST_CASES` when set, and no regression files.
#[cfg(test)]
pub(crate) fn property_config(default_cases: u32) -> proptest::test_runner::Config {
    let defaults = proptest::test_runner::Config::default();
    let cases = if std::env::var_os("PROPTEST_CASES").is_some() {
        defaults.cases
    } else {
        default_cases
    };
    proptest::test_runner::Config {
        cases,
        failure_persistence: None,
        ..defaults
    }
}

/// The largest input a property generates: `short` at its `default_cases`, growing with
/// the square root of the multiple `PROPTEST_CASES` asks for, up to `full` (inclusive).
#[cfg(test)]
pub(crate) fn property_size(default_cases: u32, short: usize, full: usize) -> usize {
    property_size_for_cases(
        property_config(default_cases).cases,
        default_cases,
        short,
        full,
    )
}

#[cfg(test)]
pub(crate) fn property_size_for_cases(
    requested_cases: u32,
    default_cases: u32,
    short: usize,
    full: usize,
) -> usize {
    let cases = |count: u32| usize::try_from(count).expect("case counts fit usize");
    (short * short * cases(requested_cases) / cases(default_cases))
        .isqrt()
        .clamp(short, full)
}

pub(crate) use layout::packing::{MAX_REBALANCE_TILES, timing};
#[cfg(test)]
pub(crate) use layout::packing::{MIN_TILE_SIDE_PX, minimum_tile_span};

#[derive(Clone, Copy)]
pub struct Timeline<'a> {
    pub live_items: &'a [Vec<f32>],
    pub births: &'a [(usize, usize)],
    pub archives: &'a [Option<RepositoryExit>],
}

#[derive(Clone, Copy, Debug)]
pub struct Service {
    pub tick: usize,
    pub repository: usize,
}

#[derive(Clone, Copy, Default)]
pub struct Services<'a> {
    pub commits: &'a [Service],
    pub lifetime: usize,
    pub flight: usize,
}

/// How fast tiles move, as a multiple of the default; every move's duration divides by
/// it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionSpeed(pub f32);

impl Default for MotionSpeed {
    fn default() -> Self {
        Self(1.0)
    }
}

impl MotionSpeed {
    /// Ticks a move of `kind` takes at this speed: at least one.
    pub(crate) fn ticks(self, kind: timing::Move) -> usize {
        let ticks = (model::count(kind.default_ticks()) / self.0).round();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a table entry divided by a speed of at least 0.25"
        )]
        let ticks = ticks.clamp(1.0, 1e6) as usize;
        ticks
    }

    /// Reference pixels no edge moves in one tick unless it jumps: twice the viewport's
    /// width over the shortest move in the duration table.
    pub(crate) fn jump_px(self) -> f32 {
        2.0 * model::framing::VIEWPORT.x
            / model::count(self.ticks(timing::Move::Resize))
    }
}

pub const DEFAULT_ORDER_HOLD_SECONDS: u16 = 3;

#[derive(Clone, Copy, Debug)]
pub struct MotionOptions {
    pub speed: MotionSpeed,
    pub max_reorder_lag: u32,
    pub order_hold_ticks: usize,
    pub overdue_commits: usize,
    pub stable_commits: u64,
    pub pause_ticks: usize,
}

impl Default for MotionOptions {
    fn default() -> Self {
        Self {
            speed: MotionSpeed::default(),
            max_reorder_lag: 0,
            order_hold_ticks: usize::from(DEFAULT_ORDER_HOLD_SECONDS)
                * TICK_RATE as usize,
            overdue_commits: 0,
            stable_commits: 0,
            pause_ticks: 0,
        }
    }
}

pub struct Planned {
    pub plan: MotionPlan,
    pub growth: f32,
}

#[derive(Debug)]
pub enum Error {
    InvalidTimeline(&'static str),
    MemoryLimit {
        source_tick: usize,
        retained: u128,
        limit: u128,
    },
    WorkingMemory {
        needed: u128,
        limit: u128,
    },
    #[cfg(test)]
    Captured,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTimeline(reason) => formatter.write_str(reason),
            Self::MemoryLimit {
                source_tick,
                retained,
                limit,
            } => write!(
                formatter,
                "planning stopped at source tick {source_tick}: retained motion plan {retained} bytes exceeds remaining RAM budget {limit} bytes"
            ),
            Self::WorkingMemory { needed, limit } => write!(
                formatter,
                "drawing the directories needs {needed} bytes of working memory, which exceeds remaining RAM budget {limit} bytes"
            ),
            #[cfg(test)]
            Self::Captured => formatter.write_str("count timeline captured"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
pub fn plan(
    timeline: Timeline<'_>,
    gutter: f32,
    memory_limit: u128,
    planning_time: Option<std::time::Duration>,
) -> Result<Planned, Error> {
    plan_with_services(
        timeline,
        gutter,
        memory_limit,
        planning_time,
        Services::default(),
    )
}

#[cfg(test)]
pub fn plan_with_services(
    timeline: Timeline<'_>,
    gutter: f32,
    memory_limit: u128,
    planning_time: Option<std::time::Duration>,
    services: Services<'_>,
) -> Result<Planned, Error> {
    plan_with_options(
        timeline,
        gutter,
        memory_limit,
        planning_time,
        services,
        MotionOptions::default(),
    )
}

pub fn plan_with_options(
    timeline: Timeline<'_>,
    gutter: f32,
    memory_limit: u128,
    planning_time: Option<std::time::Duration>,
    services: Services<'_>,
    motion: MotionOptions,
) -> Result<Planned, Error> {
    #[cfg(test)]
    if diagnostics::record(timeline, gutter) {
        return Err(Error::Captured);
    }
    layout::packing::plan(
        timeline,
        gutter,
        memory_limit,
        planning_time,
        services,
        motion,
    )
}
