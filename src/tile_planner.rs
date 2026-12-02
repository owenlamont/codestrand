#![forbid(unsafe_code)]
#[cfg(test)]
#[path = "tile_planner/budget.rs"]
mod budget;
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
pub use layout::packing::reflow::paced::Program as MotionPlan;
pub use layout::packing::{Space, Tile};
pub use model::RepositoryExit;
pub use pacing::Pacing;

#[cfg(test)]
pub(crate) use layout::packing::{BOUND, MIN_TILE_SIDE_PX, minimum_tile_span};
pub(crate) use layout::packing::{MAX_REBALANCE_TILES, timing};

#[derive(Clone, Copy)]
pub struct Timeline<'a> {
    pub live_files: &'a [Vec<f32>],
    pub births: &'a [(usize, usize)],
    pub archives: &'a [Option<RepositoryExit>],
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
                "tile planning stopped at source tick {source_tick}: retained motion plan {retained} bytes exceeds remaining RAM budget {limit} bytes"
            ),
            #[cfg(test)]
            Self::Captured => formatter.write_str("count timeline captured"),
        }
    }
}

impl std::error::Error for Error {}

pub fn plan(
    timeline: Timeline<'_>,
    gutter: f32,
    memory_limit: u128,
    planning_time: Option<std::time::Duration>,
) -> Result<Planned, Error> {
    #[cfg(test)]
    if diagnostics::record(timeline, gutter) {
        return Err(Error::Captured);
    }
    layout::packing::plan(timeline, gutter, memory_limit, planning_time)
}
