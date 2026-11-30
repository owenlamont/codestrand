#![forbid(unsafe_code)]
#[path = "tile_planner/budget.rs"]
mod budget;
#[path = "tile_planner/layout.rs"]
mod layout;
#[path = "tile_planner/model.rs"]
mod model;

#[cfg(test)]
#[path = "tile_planner/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tile_planner/diagnostics.rs"]
pub(crate) mod diagnostics;

pub use layout::packing::reflow::{Layout, lifecycle::Program as Plan};
pub use layout::packing::{Space, Tile};
pub use model::RepositoryExit;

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
    pub plan: Plan,
    pub growth: f32,
    pub fallback: Option<FallbackReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    SearchBudget,
    NoCertificate,
    MinimumSide,
}

#[derive(Debug)]
pub enum Error {
    InvalidTimeline(&'static str),
    #[cfg(test)]
    Captured,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTimeline(reason) => formatter.write_str(reason),
            #[cfg(test)]
            Self::Captured => formatter.write_str("count timeline captured"),
        }
    }
}

impl std::error::Error for Error {}

pub fn plan(timeline: Timeline<'_>, gutter: f32) -> Result<Planned, Error> {
    #[cfg(test)]
    if diagnostics::record(timeline, gutter) {
        return Err(Error::Captured);
    }
    layout::packing::plan(timeline, gutter)
}
