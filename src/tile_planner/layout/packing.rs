use crate::tile_planner::model::{caption, framing};
use glam::Vec2;
#[cfg(test)]
pub(crate) const BOUND: f32 = 3.5;
pub(crate) const MIN_TILE_SIDE_PX: f32 = 16.0;

#[cfg(test)]
pub fn minimum_tile_span(cross_px: f32) -> f32 {
    (cross_px / BOUND).max(MIN_TILE_SIDE_PX)
}
pub(crate) const MAX_REBALANCE_TILES: usize = 128;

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
    #[cfg(test)]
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
#[path = "packing/reflow.rs"]
pub(crate) mod reflow;
#[path = "packing/timing.rs"]
pub(crate) mod timing;

pub(crate) fn plan(
    timeline: crate::tile_planner::Timeline<'_>,
    gutter: f32,
    memory_limit: u128,
    planning_time: Option<std::time::Duration>,
    services: crate::tile_planner::Services<'_>,
    minimum_heads: &[Vec2],
) -> Result<crate::tile_planner::Planned, crate::tile_planner::Error> {
    use crate::tile_planner::{Error, Planned};
    let repositories = timeline.births.len();
    if (!minimum_heads.is_empty() && minimum_heads.len() != repositories)
        || minimum_heads
            .iter()
            .any(|size| !size.is_finite() || size.min_element() < 0.0)
    {
        return Err(Error::InvalidTimeline(
            "minimum head sizes must match repositories and be finite and nonnegative",
        ));
    }
    if services
        .commits
        .windows(2)
        .any(|pair| pair[0].tick > pair[1].tick)
        || services.commits.iter().any(|service| {
            service.repository >= repositories
                || service.tick >= timeline.live_files.len()
        })
    {
        return Err(Error::InvalidTimeline(
            "services must be ordered and belong to the count history",
        ));
    }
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
    Ok(Planned {
        plan: crate::tile_planner::MotionPlan::compile_with_head_sizes(
            timeline,
            Space::new(gutter, growth),
            memory_limit,
            planning_time,
            services,
            &minimum_heads
                .iter()
                .map(|size| *size * growth)
                .collect::<Vec<_>>(),
        )?,
        growth,
    })
}
