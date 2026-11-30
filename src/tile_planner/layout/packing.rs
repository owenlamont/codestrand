use crate::tile_planner::model::{caption, framing};
use glam::Vec2;
pub(crate) const BOUND: f32 = 3.5;
pub(crate) const MIN_TILE_SIDE_PX: f32 = 16.0;
pub(crate) const MAX_REBALANCE_TILES: usize = 128;
const TILE_SPAN_EPSILON_PX: f32 = 0.001;

pub fn minimum_tile_span(cross_px: f32) -> f32 {
    (cross_px / BOUND).max(MIN_TILE_SIDE_PX)
}

#[derive(Clone, Copy, Debug)]
pub struct Space {
    pub(crate) gap: f32,
    pub(crate) growth: f32,
}

impl Space {
    pub fn new(gap: f32, growth: f32) -> Self {
        Self { gap, growth }
    }

    pub fn field(self, margin: f32) -> Tile {
        let field = Tile::viewport();
        let center = field.low.midpoint(field.high);
        let field = Tile::inset(margin);
        Tile {
            low: field.low + (field.low - center) * (self.growth - 1.0),
            high: field.high + (field.high - center) * (self.growth - 1.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub low: Vec2,
    pub high: Vec2,
}

impl Tile {
    fn is_settled_shape(self) -> bool {
        const ASPECT_EPSILON: f32 = 1e-6;
        let aspects = (1.0 / BOUND - ASPECT_EPSILON)..=(BOUND + ASPECT_EPSILON);
        self.pixels().min_element() >= MIN_TILE_SIDE_PX
            && aspects.contains(&self.ground_aspect())
    }

    pub fn viewport() -> Self {
        Self::inset(framing::MARGIN)
    }

    /// The field between the caption bars, `margin` reference pixels inside each edge.
    pub fn inset(margin: f32) -> Self {
        let limit = Vec2::ONE - Vec2::splat(2.0 * margin) / framing::VIEWPORT;
        Self {
            low: Vec2::new(
                -limit.x,
                (caption::BOTTOM + margin) * 2.0 / framing::VIEWPORT.y,
            ),
            high: Vec2::new(
                limit.x,
                (caption::TOP - margin) * 2.0 / framing::VIEWPORT.y,
            ),
        }
    }

    pub fn area(self) -> f32 {
        (self.high - self.low).element_product() * 0.25
    }

    pub fn usable(self) -> Self {
        let size = self.high - self.low;
        let padding = (Vec2::splat(8.0) * 2.0 / framing::VIEWPORT).min(size * 0.2);
        Self {
            low: self.low + padding,
            high: self.high - padding,
        }
    }

    pub fn pixels(self) -> Vec2 {
        (self.high - self.low) * framing::VIEWPORT * 0.5
    }

    pub fn ground_aspect(self) -> f32 {
        let size = self.pixels();
        size.x / size.y
    }

    pub fn corners(self) -> [Vec2; 4] {
        [
            self.low,
            Vec2::new(self.high.x, self.low.y),
            self.high,
            Vec2::new(self.low.x, self.high.y),
        ]
    }

    pub fn ground(self) -> [Vec2; 4] {
        self.corners().map(framing::field_to_world)
    }
}

const GUTTER_MARGIN: f32 = 16.0;
fn log_density_error(tile: Tile, files: f32, density: f32) -> f32 {
    (tile.area() * density / files).ln().abs()
}
#[path = "packing/reflow.rs"]
pub(crate) mod reflow;
#[path = "packing/timing.rs"]
pub(crate) mod timing;
#[derive(Clone, Debug, Default)]
pub(crate) struct Packing {
    gutter_scale: f32,
    growth: f32,
    labels: Vec<String>,
    exits: Vec<Option<crate::tile_planner::model::RepositoryExit>>,
}
impl Packing {
    fn space(&self) -> Space {
        Space::new(self.gutter_scale, self.growth)
    }
}
fn birth_presence(elapsed: u64) -> f32 {
    timing::birth_ease(usize::try_from(elapsed).expect("bounded birth"), 90)
}

pub(crate) fn plan(
    timeline: crate::tile_planner::Timeline<'_>,
    gutter: f32,
) -> Result<crate::tile_planner::Planned, crate::tile_planner::Error> {
    use crate::tile_planner::{Error, Planned};
    use reflow::lifecycle::Program;

    let repositories = timeline.births.len();
    if !gutter.is_finite() || !(0.0..=20.0).contains(&gutter) {
        return Err(Error::InvalidTimeline(
            "gutter must be between zero and twenty pixels",
        ));
    }
    if timeline.live_files.is_empty()
        || timeline.archives.len() != repositories
        || timeline.live_files.iter().any(|row| {
            row.len() != repositories
                || row.iter().any(|count| !count.is_finite() || *count < 0.0)
        })
    {
        return Err(Error::InvalidTimeline(
            "count rows and lifecycle entries must match",
        ));
    }
    let ticks = timeline.live_files.len();
    if timeline.births.iter().any(|&(start, end)| {
        (start, end) != (usize::MAX, usize::MAX) && (start > end || end >= ticks)
    }) || timeline.archives.iter().flatten().any(|exit| {
        exit.start > exit.end
            || exit.end >= u64::try_from(ticks).expect("bounded ticks")
    }) {
        return Err(Error::InvalidTimeline(
            "lifecycle intervals must lie within the count history",
        ));
    }
    if repositories == 0 {
        return Ok(Planned {
            plan: Program::stationary(reflow::Layout::default()),
            growth: 1.0,
            fallback: None,
        });
    }
    let attempt = crate::tile_planner::budget::run(|| {
        #[cfg(test)]
        if crate::tile_planner::diagnostics::fallback_forced() {
            return Err(crate::tile_planner::FallbackReason::NoCertificate);
        }
        let result = certified(timeline, gutter);
        if crate::tile_planner::budget::available() {
            result
        } else {
            Err(crate::tile_planner::FallbackReason::SearchBudget)
        }
    });
    Ok(attempt.unwrap_or_else(|reason| {
        let (plan, growth) = reflow::fallback::plan(timeline, gutter);
        Planned {
            plan,
            growth,
            fallback: Some(reason),
        }
    }))
}

fn certified(
    timeline: crate::tile_planner::Timeline<'_>,
    gutter: f32,
) -> Result<crate::tile_planner::Planned, crate::tile_planner::FallbackReason> {
    use crate::tile_planner::{FallbackReason, Planned};
    use reflow::lifecycle::{Program, ReflowTimes};
    let repositories = timeline.births.len();
    if !timeline.births.iter().any(|&(_, end)| end == 0)
        || timeline
            .births
            .iter()
            .any(|&(start, end)| start == end && start != 0 && start != usize::MAX)
        || timeline
            .archives
            .iter()
            .flatten()
            .any(|exit| exit.start == exit.end)
    {
        return Err(FallbackReason::NoCertificate);
    }
    let peak = timeline
        .live_files
        .iter()
        .map(|row| row.iter().sum::<f32>())
        .fold(1.0, f32::max);
    let area = peak * 100.0
        + crate::tile_planner::model::count(repositories) * 96.0_f32.powi(2);
    let growth = (area / Tile::viewport().pixels().element_product())
        .sqrt()
        .max(1.0);
    let active: Vec<_> = timeline
        .births
        .iter()
        .map(|&(_, end)| if end == 0 { 0 } else { usize::MAX })
        .collect();
    let (opening, space) = reflow::opening::bands(
        Space::new(gutter, growth),
        &timeline.live_files[0],
        &active,
    )
    .map_err(|_| FallbackReason::NoCertificate)?;
    let packing = Packing {
        gutter_scale: gutter,
        growth: space.growth,
        labels: (0..repositories).map(|id| id.to_string()).collect(),
        exits: timeline.archives.to_vec(),
    };
    let plan = Program::plan(
        &packing,
        opening,
        timeline.births,
        ReflowTimes {
            live_files: timeline.live_files,
        },
    )
    .ok_or(FallbackReason::NoCertificate)?;
    let plan = plan.with_opening_start(
        timeline
            .births
            .iter()
            .map(|&(start, _)| start)
            .min()
            .unwrap_or(0),
    );
    if !plan.minimum_sides(timeline.live_files.len()) {
        return Err(FallbackReason::MinimumSide);
    }
    Ok(Planned {
        plan,
        growth: space.growth,
        fallback: None,
    })
}
