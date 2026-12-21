use std::{borrow::Cow, sync::Arc};

use bevy::math::Vec2;

use super::{RepositoryRegion, outline};
#[cfg(test)]
use crate::model::caption;
use crate::model::{BIRTH_TICKS, framing};
#[cfg(test)]
pub(crate) use crate::tile_planner::{MIN_TILE_SIDE_PX, minimum_tile_span};

mod aspect;
mod fit;
use crate::tile_planner::timing;

use crate::tile_planner::{self, Space};
pub(crate) use crate::tile_planner::{MAX_REBALANCE_TILES, Tile};
pub(crate) const DENSITY_TOLERANCE: f32 = 0.25;
#[cfg(test)]
/// Width of the gutter avatars travel along, in reference pixels.
pub(crate) const AVATAR_GUTTER: f32 = 16.0;

#[cfg(test)]
pub(crate) use crate::tile_planner::diagnostics::{capture, capturing, replay};

fn birth_presence(elapsed: u64) -> f32 {
    timing::birth_ease(
        usize::try_from(elapsed).expect("bounded birth"),
        usize::try_from(BIRTH_TICKS).expect("bounded birth"),
    )
}

fn exit_presence(tick: u64, exit: crate::model::RepositoryExit) -> f32 {
    if tick >= exit.end {
        return 0.0;
    }
    let elapsed =
        usize::try_from(tick.saturating_sub(exit.start)).expect("bounded exit");
    let duration = usize::try_from(exit.end - exit.start).expect("bounded exit");
    1.0 - timing::progress(elapsed, duration)
}

#[derive(Clone, Debug)]
struct Sample {
    items: Vec<f32>,
    presence: Vec<f32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TileLock {
    Moving,
    Contributor,
    Hold,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TileCount {
    pub id: usize,
    pub items: f32,
    pub lock: Option<TileLock>,
}

#[derive(Clone, Copy, Debug)]
struct Placement {
    tile: Option<Tile>,
    gutter: Option<Tile>,
    origin: Vec2,
    scale: f32,
    center: Vec2,
}

#[cfg(test)]
const GUTTER_MARGIN: f32 = 16.0;

#[derive(Clone, Debug, Default)]
pub(crate) struct Packing {
    gutter_scale: f32,
    growth: f32,
    lifecycle: Option<Arc<tile_planner::MotionPlan>>,
    labels: Arc<[String]>,
    inputs: Arc<[Vec<Input>]>,
    samples: Arc<[Sample]>,
    rotated: Vec<bool>,
    content_scales: Arc<[f32]>,
    center_jumps: Arc<[(usize, Vec2)]>,
    aspects: aspect::Plan,
    display_aspects: Option<aspect::Plan>,
    aspect_checkpoint: Option<aspect::Plan>,
    exits: Arc<[Option<crate::model::RepositoryExit>]>,
}

#[derive(Clone, Debug)]
struct Input {
    low: Vec2,
    high: Vec2,
    outline: Box<[Vec2]>,
    height: f32,
    live: bool,
}

impl From<RepositoryRegion> for Input {
    fn from(region: RepositoryRegion) -> Self {
        Self {
            low: region.low,
            high: region.high,
            outline: region.outline.into_boxed_slice(),
            height: region.height,
            live: region.live,
        }
    }
}

pub(crate) struct Inputs {
    labels: Vec<String>,
    rows: Vec<Vec<Input>>,
    items: Vec<Vec<f32>>,
}

impl Inputs {
    pub(crate) fn new(ticks: usize) -> Self {
        Self {
            labels: Vec::new(),
            rows: Vec::with_capacity(ticks),
            items: Vec::with_capacity(ticks),
        }
    }

    pub(crate) fn push(&mut self, regions: Vec<RepositoryRegion>) {
        if self.rows.is_empty() {
            self.labels = regions.iter().map(|region| region.label.clone()).collect();
        }
        let (rows, items) = regions
            .into_iter()
            .map(|region| {
                let items = region.items;
                (Input::from(region), items)
            })
            .unzip();
        self.rows.push(rows);
        self.items.push(items);
    }
}
impl Input {
    fn shape(&self, rotated: bool) -> Cow<'_, [Vec2]> {
        if rotated {
            Cow::Owned(self.outline.iter().map(|point| point.perp()).collect())
        } else {
            Cow::Borrowed(&self.outline)
        }
    }

    fn region(&self, label: &str) -> RepositoryRegion {
        RepositoryRegion {
            label: label.to_owned(),
            low: self.low,
            high: self.high,
            outline: self.outline.to_vec(),
            height: self.height,
            live: self.live,
            items: 0.0,
            tile: None,
            gutter: None,
            rotated: false,
            stretch: Vec2::ONE,
        }
    }
}

fn rotations(program: &tile_planner::MotionPlan, regions: &[Vec<Input>]) -> Vec<bool> {
    if regions[0].len() != 1 {
        return vec![false; regions[0].len()];
    }
    let mut scores = vec![[0.0; 2]; regions[0].len()];
    for tick in (0..regions.len()).step_by((regions.len() / 16).max(1)) {
        let placement = program.sample(program.layout_tick(tick)).tiles;
        for (i, tile) in placement
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.map(|t| (i, t)))
        {
            let r = &regions[tick][i];
            let turned: Vec<_> = r.outline.iter().map(|p| p.perp()).collect();
            scores[i][0] += tile.area() * fit::best(tile, &r.outline, r.height).fill;
            scores[i][1] += tile.area() * fit::best(tile, &turned, r.height).fill;
        }
    }
    // Keep the original orientation when the fit gain is small and docking can change.
    scores.into_iter().map(|s| s[1] > s[0] * 1.1).collect()
}

fn samples(
    items: Vec<Vec<f32>>,
    windows: &[(usize, usize)],
    births: &[usize],
    first: usize,
    exits: &[Option<crate::model::RepositoryExit>],
) -> Vec<Sample> {
    items
        .into_iter()
        .enumerate()
        .map(|(tick, items)| {
            let now = u64::try_from(tick).expect("bounded packing tick");
            let mut presence: Vec<_> = windows
                .iter()
                .enumerate()
                .map(|(repo, &(start, end))| {
                    if tick >= end {
                        f32::from(births[repo] != usize::MAX)
                    } else if tick <= start {
                        0.0
                    } else {
                        timing::birth_ease(tick - start, end - start)
                    }
                })
                .collect();
            if presence.iter().all(|&p| p == 0.0) {
                presence[first] = 1.0;
            }
            for (presence, exit) in presence.iter_mut().zip(exits.iter()) {
                if let Some(exit) = exit {
                    *presence *= exit_presence(now, *exit);
                }
            }
            Sample { items, presence }
        })
        .collect()
}

impl Packing {
    pub(crate) fn motion_bytes(&self) -> u128 {
        self.lifecycle
            .as_ref()
            .map_or(0, |program| program.retained_bytes())
    }
    #[cfg(test)]
    pub(crate) fn inspect_motion(&self, tick: u64) -> serde_json::Value {
        self.lifecycle
            .as_ref()
            .map_or(serde_json::Value::Null, |plan| {
                plan.inspect(usize::try_from(tick).expect("bounded layout tick"))
            })
    }
    pub(crate) fn pacing(&self) -> tile_planner::Pacing {
        self.lifecycle
            .as_ref()
            .map_or_else(tile_planner::Pacing::default, |program| program.pacing())
    }

    fn source_tick(&self, layout: u64) -> u64 {
        self.lifecycle.as_ref().map_or(layout, |program| {
            program.source_tick(usize::try_from(layout).expect("bounded layout tick"))
                as u64
        })
    }

    pub(crate) fn for_playback(&self) -> Self {
        Self {
            aspect_checkpoint: None,
            ..self.clone()
        }
    }

    pub(crate) fn replay_bytes(&self) -> u128 {
        use crate::model::checkpoint_memory::{buffer_bytes, retained_fields};

        let (rotated, aspects, display_aspects, aspect_checkpoint) = retained_fields!(self, Packing {
            rotated, aspects, display_aspects, aspect_checkpoint;
            gutter_scale, growth, lifecycle, labels, inputs, samples, exits, content_scales, center_jumps,
        });
        buffer_bytes::<bool>(rotated.capacity())
            + aspects.replay_bytes()
            + display_aspects
                .as_ref()
                .map_or(0, aspect::Plan::replay_bytes)
            + aspect_checkpoint
                .as_ref()
                .map_or(0, aspect::Plan::replay_bytes)
    }
    pub(crate) fn input_bytes() -> usize {
        std::mem::size_of::<Input>()
            + outline::NORMALS.len() * std::mem::size_of::<Vec2>()
            + 7 * std::mem::size_of::<f32>()
    }

    pub(crate) fn row_bytes() -> usize {
        std::mem::size_of::<Vec<Input>>()
            + std::mem::size_of::<Sample>()
            + 3 * std::mem::size_of::<Vec<f32>>()
    }

    pub(crate) fn conversion_bytes() -> usize {
        std::mem::size_of::<Sample>()
    }

    #[cfg(test)]
    pub(crate) fn before_service(regions: &[Vec<RepositoryRegion>]) -> Self {
        Self::with_gutter(regions, 4.0).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn with_gutter(
        regions: &[Vec<RepositoryRegion>],
        gutter_scale: f32,
    ) -> anyhow::Result<Self> {
        let mut inputs = Inputs::new(regions.len());
        for row in regions {
            inputs.push(row.clone());
        }
        Self::from_inputs(inputs, Arc::default(), gutter_scale)
    }

    /// Inputs and certified phases with floats printed exactly.
    #[cfg(test)]
    pub(crate) fn exact_state(&self) -> String {
        format!(
            "{:?}{:?}{:?}{:?}",
            self.inputs,
            self.samples,
            self.rotated,
            self.lifecycle.as_ref().map(|program| program.exact_state())
        )
    }

    #[cfg(test)]
    pub(crate) fn from_inputs(
        inputs: Inputs,
        exits: Arc<[Option<crate::model::RepositoryExit>]>,
        gutter_scale: f32,
    ) -> anyhow::Result<Self> {
        Self::from_services(
            inputs,
            exits,
            gutter_scale,
            tile_planner::Services::default(),
            2 * 1024 * 1024 * 1024,
            None,
            tile_planner::MotionOptions::default(),
        )
    }

    pub(crate) fn from_services(
        inputs: Inputs,
        exits: Arc<[Option<crate::model::RepositoryExit>]>,
        gutter_scale: f32,
        services: tile_planner::Services,
        memory_limit: u128,
        planning_time: Option<std::time::Duration>,
        motion: tile_planner::MotionOptions,
    ) -> anyhow::Result<Self> {
        let Inputs {
            labels,
            rows: regions,
            mut items,
        } = inputs;
        let Some(first) = regions.first().filter(|r| !r.is_empty()) else {
            return Ok(Self::default());
        };
        let archives: Vec<_> = (0..first.len())
            .map(|id| exits.get(id).copied().flatten())
            .collect();
        if archives
            .iter()
            .flatten()
            .any(|exit| exit.end == items.len() as u64)
        {
            items.push(items.last().expect("nonempty inputs").clone());
        }
        let births: Vec<_> = (0..first.len())
            .map(|i| regions.iter().position(|r| r[i].live).unwrap_or(usize::MAX))
            .collect();
        let mut order: Vec<_> = (0..first.len()).collect();
        order.sort_by_key(|&i| (births[i], i));
        let span = usize::try_from(BIRTH_TICKS).expect("bounded birth");
        let windows: Vec<_> = births
            .iter()
            .map(|&birth| {
                if birth == usize::MAX {
                    (birth, birth)
                } else {
                    let end = birth.saturating_sub(1);
                    (end.saturating_sub(span), end)
                }
            })
            .collect();
        let planned = tile_planner::plan_with_options(
            tile_planner::Timeline {
                live_items: &items,
                births: &windows,
                archives: &archives,
            },
            gutter_scale,
            memory_limit,
            planning_time,
            services,
            motion,
        )?;
        let growth = planned.growth;
        let program = planned.plan;
        let cost = program.search_cost;
        eprintln!(
            "tile planning worst_event_ms={:.3} searches={} expanded={} limit_hits={}",
            program.worst_planning.as_secs_f64() * 1000.0,
            cost.searches,
            cost.expanded,
            cost.limit_hits
        );
        items.truncate(regions.len());
        let samples = samples(items, &windows, &births, order[0], &exits);
        let rotated = vec![false; first.len()];
        let mut packing = Self {
            gutter_scale,
            growth,
            lifecycle: None,
            labels: labels.into(),
            inputs: regions.into(),
            samples: samples.into(),
            rotated,
            content_scales: Arc::default(),
            center_jumps: Arc::default(),
            aspects: aspect::Plan::default(),
            display_aspects: None,
            aspect_checkpoint: None,
            exits,
        };
        packing.rotated = rotations(&program, &packing.inputs);
        packing.lifecycle = Some(Arc::new(program));
        if let Some(program) = &packing.lifecycle {
            for (start, end, pair, peak, gap_ticks) in program.swap_gaps() {
                let repositories: Vec<_> = pair
                    .into_iter()
                    .map(|repo| crate::terminal_escape(&packing.labels[repo]))
                    .collect();
                let ticks = u64::try_from(gap_ticks).expect("bounded swap gap");
                let seconds = crate::model::tick_time(ticks).lossy_secs_f32();
                eprintln!(
                    "tile rebalance repositories={repositories:?} start_tick={start} end_tick={end} peak_gap={peak:.4} gap_seconds={seconds:.3}"
                );
            }
        }
        packing.center_jumps = packing.plan_center_jumps();
        packing.content_scales = packing.plan_content_scales();
        packing.aspects = packing.build_aspects(packing.motion_end(), None, |tick| {
            (tick, packing.source_tick(tick), Vec::new())
        });
        Ok(packing)
    }

    pub(crate) fn sample(
        &self,
        tick: u64,
    ) -> Option<(Vec<RepositoryRegion>, Vec<Vec2>, Vec<f32>)> {
        self.sample_rows(tick, self.source_tick(tick), &[], false, |_| true)
    }

    pub(crate) fn sample_repositories(
        &self,
        tick: u64,
        repositories: &[usize],
    ) -> Option<(Vec<RepositoryRegion>, Vec<Vec2>, Vec<f32>)> {
        self.sample_rows(tick, self.source_tick(tick), &[], false, |repo| {
            repositories.contains(&repo)
        })
    }
    pub(crate) fn sample_split(
        &self,
        tiles: u64,
        content: u64,
        births: &[(usize, u64)],
        repositories: Option<&[usize]>,
    ) -> Option<(Vec<RepositoryRegion>, Vec<Vec2>, Vec<f32>)> {
        self.sample_rows(tiles, content, births, true, |index| {
            repositories.is_none_or(|selected| selected.contains(&index))
        })
    }

    #[cfg(test)]
    pub(crate) fn independent_move_at(&self, tick: u64) -> bool {
        self.lifecycle.as_ref().is_some_and(|plan| {
            plan.independent_move_at(usize::try_from(tick).expect("bounded tick"))
        })
    }

    #[cfg(test)]
    pub(crate) fn exchange_count(&self) -> usize {
        self.lifecycle
            .as_deref()
            .map_or(0, |program| program.swap_gaps().count())
    }

    #[cfg(test)]
    pub(crate) fn strip_birth_count(&self) -> usize {
        self.lifecycle
            .as_ref()
            .map_or(0, |program| program.birth_intervals().len())
    }

    #[cfg(test)]
    pub(crate) fn birth_interval(&self, repository: usize) -> Option<(u64, u64)> {
        self.lifecycle
            .as_ref()?
            .birth_intervals()
            .into_iter()
            .find(|&(id, _, _)| id == repository)
            .map(|(_, start, end)| (start as u64, end as u64))
    }

    #[cfg(test)]
    pub(crate) fn exchanging(&self, tick: u64, repository: usize) -> bool {
        let tick = usize::try_from(tick).expect("bounded swap tick");
        self.lifecycle
            .as_ref()
            .is_some_and(|program| program.exchanges(tick, repository))
    }

    pub(crate) fn archive_fade(&self, tick: u64, repository: usize) -> Option<f32> {
        self.lifecycle.as_ref()?.archive_fade(
            usize::try_from(tick).expect("bounded layout tick"),
            repository,
        )
    }

    #[cfg(test)]
    pub(crate) fn archive_progress(&self, tick: u64, repository: usize) -> Option<f32> {
        self.lifecycle.as_ref()?.archive_progress(
            usize::try_from(tick).expect("bounded archive tick"),
            repository,
        )
    }

    pub(crate) fn rebalances(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.lifecycle.iter().flat_map(|program| {
            program
                .motion_intervals()
                .map(|(a, b)| (a as u64, b as u64))
        })
    }

    #[cfg(test)]
    pub(crate) fn lookups_match_scan(&self, tick: u64) -> bool {
        self.lifecycle.as_ref().is_none_or(|program| {
            program
                .lookups_match_scan(usize::try_from(tick).expect("bounded layout tick"))
        })
    }

    pub(crate) fn reflowing(&self, tick: u64) -> bool {
        let tick = usize::try_from(tick).expect("bounded shift tick");
        self.lifecycle
            .as_ref()
            .is_some_and(|program| program.shifting(tick))
    }

    pub(crate) fn tile_counts(
        &self,
        tiles: u64,
        content: u64,
        casting: impl Iterator<Item = usize>,
    ) -> Vec<TileCount> {
        let Some(plan) = &self.lifecycle else {
            return Vec::new();
        };
        let tick = usize::try_from(tiles).expect("bounded layout tick");
        let row = usize::try_from(content)
            .expect("bounded content tick")
            .min(self.samples.len() - 1);
        let items = &self.samples[row].items;
        let mut locks =
            vec![plan.order_held(tick).then_some(TileLock::Hold); items.len()];
        for id in casting {
            locks[id] = Some(TileLock::Contributor);
        }
        for id in plan.moving_members(tick) {
            locks[id] = Some(TileLock::Moving);
        }
        plan.displayed_order(tick)
            .into_iter()
            .filter(|&id| {
                self.inputs[row][id].live
                    && self
                        .exits
                        .get(id)
                        .copied()
                        .flatten()
                        .is_none_or(|exit| content < exit.start)
            })
            .map(|id| TileCount {
                id,
                items: items[id],
                lock: locks[id],
            })
            .collect()
    }

    pub(crate) fn trails(&self, tick: u64) -> Vec<(usize, Tile)> {
        self.lifecycle.as_ref().map_or_else(Vec::new, |program| {
            program.trails(usize::try_from(tick).unwrap_or(usize::MAX))
        })
    }
    pub(crate) fn motion_end(&self) -> u64 {
        self.lifecycle.as_ref().map_or(0, |program| {
            u64::try_from(program.last_tick()).expect("bounded layout ticks")
        })
    }

    fn sample_rows(
        &self,
        tiles: u64,
        tick: u64,
        births: &[(usize, u64)],

        presented: bool,
        selected: impl Fn(usize) -> bool,
    ) -> Option<(Vec<RepositoryRegion>, Vec<Vec2>, Vec<f32>)> {
        let tick = usize::try_from(tick)
            .unwrap_or(usize::MAX)
            .min(self.samples.len().checked_sub(1)?);
        let tiles = usize::try_from(tiles).unwrap_or(usize::MAX);
        let row =
            tiles.min(usize::try_from(self.motion_end()).expect("bounded motion tick"));
        let sample = &self.samples[tick];
        let placement = self.fit_rows(tiles, tick, births);
        let plan = if presented {
            self.display_aspects.as_ref().unwrap_or(&self.aspects)
        } else {
            &self.aspects
        };
        let aspect_tick = u64::try_from(row).expect("bounded tile row");
        let mut regions: Vec<_> = self.inputs[tick]
            .iter()
            .zip(self.labels.iter())
            .map(|(input, label)| input.region(label))
            .collect();
        let mut origins = Vec::with_capacity(regions.len());
        let mut scales = Vec::with_capacity(regions.len());
        for (i, r) in regions.iter_mut().enumerate() {
            let stretch = plan.sample(i, aspect_tick);
            let turn = |p: Vec2| (if self.rotated[i] { p.perp() } else { p }) * stretch;
            let tile = placement[i].tile.filter(|_| selected(i));
            let mut origin = if tile.is_some() {
                placement[i].origin
            } else {
                Vec2::ZERO
            };
            let mut scale = if tile.is_some() {
                placement[i].scale
            } else {
                0.0
            };
            let center = placement[i].center * stretch;
            if stretch != Vec2::ONE
                && let Some(tile) = tile
            {
                let shape: Vec<_> = r.outline.iter().copied().map(turn).collect();
                scale = scale.min(self.fit_scale(tile, &shape, r.height, center));
                origin = framing::field_to_world(tile.low.midpoint(tile.high))
                    - center * scale;
            }
            let low = turn(r.low);
            let high = turn(r.high);
            if self.center_jumps.is_empty() {
                r.low = low.min(high) * scale + origin;
                r.high = low.max(high) * scale + origin;
            } else {
                let radius = (low - center).abs().max((high - center).abs());
                r.low = (center - radius) * scale + origin;
                r.high = (center + radius) * scale + origin;
            }
            r.height *= scale;
            r.live &= tile.is_some();
            r.tile = tile;
            r.gutter = placement[i].gutter.filter(|_| selected(i));
            r.items = sample.items[i]
                * births
                    .iter()
                    .find(|&&(repository, _)| repository == i)
                    .map_or(sample.presence[i], |&(_, elapsed)| {
                        birth_presence(elapsed)
                    });
            r.rotated = self.rotated[i];
            r.stretch = stretch;
            for point in &mut r.outline {
                *point = turn(*point) * scale + origin;
            }
            origins.push(origin);
            scales.push(scale);
        }
        Some((regions, origins, scales))
    }

    fn space(&self) -> Space {
        Space::new(self.gutter_scale, self.overview_growth())
    }

    pub(crate) fn overview_growth(&self) -> f32 {
        self.growth.max(1.0)
    }

    pub(crate) fn field(&self) -> Tile {
        self.space().field(0.0)
    }

    #[cfg(test)]
    pub(crate) fn verify_tile_cover(&self) -> anyhow::Result<()> {
        let plan = self.lifecycle.as_ref().expect("nonempty packing schedule");
        tile_planner::verify_cover(
            plan,
            plan.field(),
            self.gutter_scale,
            0,
            plan.last_tick(),
        )
    }

    #[cfg(test)]
    pub(crate) fn audit_tick(
        &self,
        audit: &mut tile_planner::PlaybackAudit,
        tick: u64,
    ) -> anyhow::Result<()> {
        if let Some(plan) = &self.lifecycle {
            audit.tick(
                plan,
                plan.field(),
                self.gutter_scale,
                usize::try_from(tick)?,
            )
        } else {
            Ok(())
        }
    }

    #[cfg(test)]
    pub(crate) fn flat_lifecycle_counts(&self) -> (usize, usize) {
        self.lifecycle
            .as_ref()
            .map_or((0, 0), |program| program.counts())
    }

    #[cfg(test)]
    pub(crate) fn settled_glass_error_px(&self) -> f32 {
        self.lifecycle
            .as_ref()
            .map_or(0.0, |program| program.settled_glass_error_px(self.space()))
    }
    #[cfg(test)]
    pub(crate) fn gutter_field(&self) -> Tile {
        self.lifecycle.as_ref().map_or_else(
            || self.space().field(GUTTER_MARGIN),
            |program| program.field(),
        )
    }

    fn layout_at(&self, tick: usize, births: &[(usize, u64)]) -> tile_planner::Layout {
        let program = self.lifecycle.as_ref().expect("nonempty packing schedule");
        if births.is_empty() {
            return program.sample(tick);
        }
        let tick =
            program
                .birth_intervals()
                .iter()
                .fold(tick, |tick, &(id, start, end)| {
                    let Some(&(_, elapsed)) =
                        births.iter().find(|&&(repository, _)| repository == id)
                    else {
                        return tick;
                    };
                    let elapsed =
                        usize::try_from(elapsed).expect("bounded birth elapsed");
                    if tick < end && elapsed < end - start {
                        tick.min(start + elapsed)
                    } else {
                        tick
                    }
                });
        program.sample(tick)
    }
    fn fit_rows(
        &self,
        tile_tick: usize,
        tick: usize,
        births: &[(usize, u64)],
    ) -> Vec<Placement> {
        let layout = self.layout_at(tile_tick, births);
        let row = tile_tick
            .min(usize::try_from(self.motion_end()).expect("bounded motion tick"));
        let repositories = self.rotated.len();
        self.inputs[tick]
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let shape = r.shape(self.rotated[i]);
                let tile = layout.tiles[i];
                let center = self.content_center(tick, &shape);
                let (origin, scale) = tile.map_or((Vec2::ZERO, 0.0), |tile| {
                    let mut scale = self.content_scales[row * repositories + i];
                    if tile_tick != tick || !births.is_empty() {
                        scale =
                            scale.min(self.fit_scale(tile, &shape, r.height, center));
                    }
                    let origin = framing::field_to_world(tile.low.midpoint(tile.high))
                        - center * scale;
                    (origin, scale)
                });
                Placement {
                    tile,
                    gutter: layout.gutters[i],
                    origin,
                    scale,
                    center,
                }
            })
            .collect()
    }

    fn build_aspects(
        &self,
        end: u64,
        checkpoint: Option<&aspect::Plan>,
        mut rows: impl FnMut(u64) -> (u64, u64, Vec<(usize, u64)>),
    ) -> aspect::Plan {
        if self.rotated.len() < 2 || self.inputs.is_empty() {
            return aspect::Plan::default();
        }
        aspect::Plan::build(self.rotated.len(), end, checkpoint, |shown, tracks| {
            let (tiles, content, births) = rows(shown);
            let max = self.inputs.len() - 1;
            let tiles = usize::try_from(tiles)
                .unwrap_or(usize::MAX)
                .min(usize::try_from(self.motion_end()).expect("bounded motion tick"));
            let content = usize::try_from(content).unwrap_or(usize::MAX).min(max);
            let layout = self.layout_at(tiles, &births);
            let shared_field = layout.tiles.iter().flatten().nth(1).is_some();
            for (repo, (track, tile)) in tracks.iter_mut().zip(layout.tiles).enumerate()
            {
                track.observe(
                    u64::try_from(tiles).expect("bounded tile row"),
                    tile,
                    // A newly arrived repository can grow abruptly after its first idle gap.
                    shared_field && self.inputs[0][repo].live,
                    |tile| self.aspect_target(repo, tile, tiles, content),
                );
            }
        })
    }

    pub(crate) fn replan_display_aspects(
        &mut self,
        end: u64,
        rows: impl FnMut(u64) -> (u64, u64, Vec<(usize, u64)>),
    ) {
        self.display_aspects =
            Some(self.build_aspects(end, self.aspect_checkpoint.as_ref(), rows));
    }

    pub(crate) fn checkpoint_display_aspects(
        &mut self,
        boundary: u64,
        rows: impl FnMut(u64) -> (u64, u64, Vec<(usize, u64)>),
    ) {
        self.aspect_checkpoint =
            Some(self.build_aspects(boundary, self.aspect_checkpoint.as_ref(), rows));
    }

    fn aspect_target(
        &self,
        repo: usize,
        tile: Tile,
        tiles: usize,
        content: usize,
    ) -> Vec2 {
        let input = &self.inputs[content][repo];
        let shape = input.shape(self.rotated[repo]);
        let (low, high) = outline::bounds(&shape);
        let (tile_low, tile_high) = outline::bounds(&tile.usable().ground());
        let room = (tile_high - tile_low) / (high - low).max(Vec2::splat(1e-5));
        let desired = (room / room.min_element()).clamp(Vec2::ONE, Vec2::splat(4.0));
        let center = self.content_center(content, &shape);
        let scale = self.content_scales[tiles * self.rotated.len() + repo]
            .min(self.fit_scale(tile, &shape, input.height, center));
        let mut expanded = shape.to_vec();
        let mut fits = 0.0_f32;
        let mut fails = 1.0;
        for _ in 0..10 {
            let mix = fits.midpoint(fails);
            let stretch = Vec2::ONE.lerp(desired, mix);
            for (point, &original) in expanded.iter_mut().zip(shape.iter()) {
                *point = original * stretch;
            }
            if self.fit_scale(tile, &expanded, input.height, center * stretch) >= scale
            {
                fits = mix;
            } else {
                fails = mix;
            }
        }
        Vec2::ONE.lerp(desired, fits)
    }
    fn plan_center_jumps(&self) -> Arc<[(usize, Vec2)]> {
        // Keep the fit used by shared-gutter travel planning for multi-repository playback.
        if self.rotated.len() != 1 {
            return Arc::default();
        }
        self.inputs
            .windows(2)
            .enumerate()
            .filter_map(|(index, rows)| {
                let before = &rows[0][0];
                let after = &rows[1][0];
                let delta =
                    after.low.midpoint(after.high) - before.low.midpoint(before.high);
                let delta = if self.rotated[0] { delta.perp() } else { delta };
                (before.live
                    && after.live
                    && self.samples[index].items[0] > 1.0
                    && delta.length_squared() > 0.25)
                    .then_some((index + 1, delta))
            })
            .collect()
    }

    fn content_center(&self, tick: usize, shape: &[Vec2]) -> Vec2 {
        const TRANSITION: usize = 30;
        let (low, high) = outline::bounds(shape);
        let mut center = low.midpoint(high);
        let jumps = &self.center_jumps;
        let first = jumps.partition_point(|&(knot, _)| knot + TRANSITION <= tick);
        for &(knot, delta) in &jumps[first..] {
            let start = knot.saturating_sub(TRANSITION);
            if tick < start {
                break;
            }
            let span = u16::try_from(knot + TRANSITION - start)
                .expect("centre transition fits u16");
            let elapsed =
                u16::try_from(tick - start).expect("transition contains tick");
            let t = f32::from(elapsed) / f32::from(span);
            let eased = t * t * (3.0 - 2.0 * t);
            center += delta * (eased - f32::from(u8::from(tick >= knot)));
        }
        center
    }

    fn fit_scale(&self, tile: Tile, shape: &[Vec2], height: f32, center: Vec2) -> f32 {
        fit::anchored_at(
            tile.usable(),
            shape,
            height / self.overview_growth(),
            Vec2::splat(0.5),
            center,
        )
        .1
    }

    fn plan_content_scales(&self) -> Arc<[f32]> {
        let width = self.rotated.len();
        let count = width
            * (usize::try_from(self.motion_end()).expect("bounded motion tick") + 1);
        let mut scales = Vec::with_capacity(count);
        let mut areas = Vec::with_capacity(count);
        for tick in 0..=usize::try_from(self.motion_end()).expect("bounded motion tick")
        {
            let source = (usize::try_from(
                self.source_tick(u64::try_from(tick).expect("bounded tick")),
            )
            .expect("bounded source tick"))
            .min(self.inputs.len() - 1);
            let row = &self.inputs[source];
            let layout = self.layout_at(tick, &[]);
            for (i, (input, tile)) in row.iter().zip(layout.tiles).enumerate() {
                let live = tile.filter(|_| {
                    input.live
                        && self
                            .exits
                            .get(i)
                            .and_then(|exit| *exit)
                            .is_none_or(|exit| (source as u64) < exit.start)
                });
                areas.push(live.map_or(0.0, Tile::area));
                scales.push(tile.map_or(1.0, |tile| {
                    let shape = input.shape(self.rotated[i]);
                    self.fit_scale(
                        tile,
                        &shape,
                        input.height,
                        self.content_center(source, &shape),
                    )
                    .min(32.0)
                }));
            }
        }
        // Preview a tighter fit early enough to remain below it without reversing tile motion.
        let permitted = |from, to, scale: f32| {
            let (a, b) = (areas[from], areas[to]);
            (a > 0.0 && b > 0.0).then(|| {
                // A settled tile can recover between changes to its content.
                if b + 1e-6 >= a {
                    (scale * 0.005).clamp(0.002, 0.02)
                } else {
                    0.0
                }
            })
        };
        for index in (0..count - width).rev() {
            if let Some(step) = permitted(index + width, index, scales[index]) {
                scales[index] = scales[index].min(scales[index + width] + step);
            }
        }
        for index in width..count {
            if let Some(step) = permitted(index - width, index, scales[index]) {
                scales[index] = scales[index].min(scales[index - width] + step);
            }
        }
        scales.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_planner_coordinates_match_the_renderer() {
        let tile = Tile::viewport();
        let horizontal = 1.0 - 2.0 * framing::MARGIN / framing::VIEWPORT.x;
        assert_eq!(tile.low.x, -horizontal);
        assert_eq!(tile.high.x, horizontal);
        assert_eq!(
            tile.low.y,
            (caption::BOTTOM + framing::MARGIN) * 2.0 / framing::VIEWPORT.y
        );
        assert_eq!(
            tile.high.y,
            (caption::TOP - framing::MARGIN) * 2.0 / framing::VIEWPORT.y
        );
        for (point, world) in tile.corners().into_iter().zip(tile.ground()) {
            assert_eq!(world, framing::field_to_world(point));
        }
    }

    fn capacity_fixture() -> Vec<RepositoryRegion> {
        (0..128)
            .map(|i| RepositoryRegion {
                label: format!("Repository {i}"),
                low: -Vec2::ONE,
                high: Vec2::ONE,
                live: true,
                items: 1.0,
                tile: None,
                gutter: None,
                outline: outline::rectangle(-Vec2::ONE, Vec2::ONE),
                height: 0.105,
                rotated: false,
                stretch: Vec2::ONE,
            })
            .collect()
    }

    #[test]
    fn the_field_grows_to_pack_every_tile_without_overlap() {
        let packing = Packing::with_gutter(&[capacity_fixture()], 4.0).unwrap();
        let field = packing.gutter_field();
        assert!(packing.overview_growth() > 1.0);
        let (regions, _, _) = packing.sample(0).unwrap();
        let tiles: Vec<_> = regions.iter().map(|r| r.tile.unwrap()).collect();
        for (index, tile) in tiles.iter().enumerate() {
            assert!(tile.low.cmpge(field.low - Vec2::splat(1e-5)).all());
            assert!(tile.high.cmple(field.high + Vec2::splat(1e-5)).all());
            for other in &tiles[index + 1..] {
                let overlap = tile.high.min(other.high) - tile.low.max(other.low);
                assert!(overlap.min_element() <= 1e-5, "{tile:?} {other:?}");
            }
        }
    }

    #[test]
    fn tile_counts_prioritise_motion_over_casts_and_casts_over_holds() {
        let mut opening = capacity_fixture();
        opening.truncate(2);
        opening[0].items = 2.0;
        let mut changed = opening.clone();
        changed[1].items = 3.0;
        let packing = Packing::before_service(&[opening, changed]);
        let (_, settled) = packing.rebalances().next().unwrap();
        let lock = |tick, id| {
            packing
                .tile_counts(tick, 1, [0].into_iter())
                .into_iter()
                .find(|tile| tile.id == id)
                .unwrap()
                .lock
        };
        assert_eq!(lock(settled - 1, 0), Some(TileLock::Moving));
        assert_eq!(lock(settled, 0), Some(TileLock::Contributor));
        assert_eq!(lock(settled, 1), Some(TileLock::Hold));
    }

    #[test]
    fn two_tile_areas_minimize_worst_relative_share_error_within_the_caps() {
        let counts = [25.0, 75.0];
        let row: Vec<_> = counts
            .iter()
            .enumerate()
            .map(|(i, &items)| RepositoryRegion {
                label: format!("Repository {i}"),
                items,
                ..capacity_fixture()[0].clone()
            })
            .collect();
        let packing = Packing::before_service(&vec![row; 60]);
        assert!(packing.lifecycle.is_some());
        let (regions, _, _) = packing.sample(59).unwrap();
        let areas: Vec<_> = regions.iter().map(|r| r.tile.unwrap().area()).collect();
        let total: f32 = areas.iter().sum();
        let expected = tile_planner::diagnostics::nearest_two_tile_share(
            packing.gutter_field().pixels().as_dvec2(),
            f64::from(packing.gutter_scale),
            0.75,
        );
        assert!(
            (f64::from(areas[1] / total) - expected).abs() < 0.001,
            "{areas:?}"
        );
    }

    #[test]
    fn content_uses_the_full_fit_when_a_neighbour_exits() {
        let mut row = capacity_fixture();
        row.truncate(2);
        let extent = Vec2::new(110.0, 50.0);
        row[1].low = -extent;
        row[1].high = extent;
        row[1].outline = outline::rectangle(-extent, extent);
        let mut inputs = Inputs::new(301);
        for _ in 0..301 {
            inputs.push(row.clone());
        }
        let exits = crate::model::exits_from_starts(&[Some(60), None]);
        let packing = Packing::from_inputs(inputs, exits.into(), 4.0).unwrap();
        for tick in [60, 180, 300] {
            let (regions, _, scales) = packing.sample(tick).unwrap();
            let input = &packing.inputs[usize::try_from(tick).unwrap()][1];
            let turn = |point: Vec2| {
                (if packing.rotated[1] {
                    point.perp()
                } else {
                    point
                }) * regions[1].stretch
            };
            let shape: Vec<_> = input.outline.iter().copied().map(turn).collect();
            let tile = regions[1].tile.unwrap();
            let fit = fit::anchored(
                tile.usable(),
                &shape,
                input.height / packing.overview_growth(),
                Vec2::splat(0.5),
            );
            assert!(
                (scales[1] - fit.scale).abs() < 1e-6,
                "tick {tick}: scale={} fit={} stretch={:?}",
                scales[1],
                fit.scale,
                regions[1].stretch
            );
        }
    }

    #[test]
    fn full_and_selective_samples_match_across_seeks() {
        let rows = fixture();
        let packing = Packing::before_service(&rows);
        let replay = Packing::before_service(&rows);
        for tick in [0, 60, 700, 1599, 700, 60, u64::MAX] {
            let (regions, origins, scales) = packing.sample(tick).unwrap();
            let (repeated, replay_origins, replay_scales) =
                replay.sample(tick).unwrap();
            let (selected, selected_origins, selected_scales) =
                packing.sample_repositories(tick, &[0]).unwrap();
            assert_eq!(format!("{regions:?}"), format!("{repeated:?}"));
            assert_eq!(origins, replay_origins);
            assert_eq!(scales, replay_scales);
            assert_eq!(selected[0].tile, regions[0].tile);
            assert_eq!(selected_origins[0], origins[0]);
            assert_eq!(selected_scales[0], scales[0]);
            assert!(selected[1..].iter().all(|r| r.tile.is_none()));
        }
        assert!(Packing::default().sample(0).is_none());
    }
    #[test]
    fn births_finish_by_service_including_a_short_lead_in() {
        let regions = fixture();
        let packing = Packing::before_service(&regions);
        let opening = packing
            .sample(0)
            .unwrap()
            .0
            .iter()
            .filter(|r| r.tile.is_some())
            .count();
        assert_eq!(packing.flat_lifecycle_counts(), (30 - opening, 0));
        for repository in 0..30 {
            let birth = regions.iter().position(|r| r[repository].live).unwrap();
            assert!((packing.samples[birth].presence[repository] - 1.0).abs() < 1e-6);
            assert!(
                packing
                    .sample(u64::try_from(packing.pacing().layout_tick(birth)).unwrap())
                    .unwrap()
                    .0[repository]
                    .tile
                    .is_some()
            );
        }
        assert!(packing.samples[1].presence[1] > 0.0);
    }

    fn fixture() -> Vec<Vec<RepositoryRegion>> {
        (0..1600_u16)
            .map(|tick| {
                (0..30_u16)
                    .map(|i| {
                        let size =
                            Vec2::new(4.0 + f32::from(i % 7), 5.0 + f32::from(i % 5));
                        RepositoryRegion {
                            label: format!("Repository {i}"),
                            low: -size,
                            high: size,
                            live: tick >= i * 40,
                            items: f32::from(1 + (i * 37 + tick / 30) % 200),
                            tile: None,
                            gutter: None,
                            outline: outline::rectangle(-size, size),
                            height: 0.105,
                            rotated: false,
                            stretch: Vec2::ONE,
                        }
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn configurable_gutters_partition_five_and_thirty_repository_views() {
        for count in [5, 30] {
            let rows: Vec<_> = fixture()
                .into_iter()
                .map(|mut row| {
                    row.truncate(count);
                    row
                })
                .collect();
            let shares: Vec<_> = [0.0, 4.0, 20.0]
                .into_iter()
                .map(|scale| {
                    let packing = Packing::with_gutter(&rows, scale).unwrap();
                    let row = packing.sample(packing.motion_end()).unwrap().0;
                    let area = row
                        .iter()
                        .filter_map(|r| r.tile)
                        .map(Tile::area)
                        .sum::<f32>();
                    assert_eq!(row.iter().filter(|r| r.tile.is_some()).count(), count);
                    assert!(row.iter().filter_map(|r| r.gutter).all(|t| t.low.y
                        * framing::VIEWPORT.y
                        * 0.5
                        - 14.0
                        >= caption::BOTTOM));

                    packing.gutter_field().area() - area
                })
                .collect();
            assert!(shares[0].abs() < 0.00001);
            assert!(shares[1] > shares[0]);
            assert!(shares[2] > shares[1]);
            eprintln!(
                "GUTTER_SHARE repositories={count} before={} after={} viewport={}",
                shares[0],
                shares[1],
                Tile::viewport().area()
            );
        }
    }

    #[test]
    fn birth_reaches_full_extent_before_content_arrives() {
        let packing = two_tiles_with_birth_at(180);
        let before = packing.sample(179).unwrap().0;
        let birth = packing.sample(180).unwrap().0;
        let after = packing.sample(181).unwrap().0;
        assert!(!before[1].live);
        assert!(birth[1].live);
        assert!(before[1].tile.is_some());
        assert_eq!(birth[1].tile, after[1].tile);
    }

    #[test]
    fn drift_catches_up_during_successive_births() {
        let mut initial = capacity_fixture();
        initial.truncate(4);
        let rows: Vec<_> = (0..460)
            .map(|tick| {
                let mut row = initial.clone();
                row[0].items = if tick < 150 { 20.0 } else { 200.0 };
                row[1].items = 20.0;
                row[2].live = tick >= 230;
                row[3].live = tick >= 310;
                row
            })
            .collect();
        let packing = Packing::before_service(&rows);
        let share = |tick| {
            let (regions, _, _) = packing.sample_split(tick, tick, &[], None).unwrap();
            let areas: Vec<_> = regions
                .into_iter()
                .filter_map(|repo| repo.tile.map(Tile::area))
                .collect();
            areas[0] / areas.iter().sum::<f32>()
        };
        let before = share(149);
        let after = share(packing.motion_end());
        assert!(
            after > before,
            "dominant tile share grew from {before:.3} to {after:.3}"
        );
    }

    #[test]
    fn content_scale_follows_birth_and_archive_without_jumps() {
        let mut initial = capacity_fixture();
        initial.truncate(2);
        let rows: Vec<_> = (0..520)
            .map(|tick| {
                let mut row = initial.clone();
                row[0].items = 20.0;
                row[1].items = 20.0;
                row[1].live = tick >= 220;
                let size = if tick < 110 {
                    Vec2::new(2.0, 2.0)
                } else if tick < 205 {
                    Vec2::new(5.0, 3.0)
                } else {
                    Vec2::new(4.0, 15.0)
                };
                row[0].outline = outline::rectangle(-size, size);
                row[0].low = -size;
                row[0].high = size;
                row
            })
            .collect();
        let exits = [
            None,
            Some(crate::model::RepositoryExit {
                start: 280,
                end: 520,
            }),
        ];
        let mut inputs = Inputs::new(rows.len());
        for row in rows {
            inputs.push(row);
        }
        let packing = Packing::from_inputs(inputs, exits.into(), 0.0).unwrap();
        assert_eq!(packing.flat_lifecycle_counts(), (1, 1));
        let mut previous: Option<(f32, f32)> = None;
        for tick in 0..=packing.motion_end() {
            let (regions, _, scales) = packing.sample(tick).unwrap();
            let area = regions[0].tile.unwrap().area();
            let scale = scales[0];
            if let Some((prior_area, prior_scale)) = previous {
                let change: f32 = scale - prior_scale;
                assert!(change.abs() <= 0.025, "scale jump at {tick}: {change}");
                assert!(
                    (area - prior_area) * change >= -1e-6,
                    "scale reversed at {tick}: {prior_area} to {area}, {prior_scale} to {scale}",
                );
            }
            previous = Some((area, scale));
        }
        assert!(
            packing.sample(packing.motion_end()).unwrap().0[1]
                .tile
                .is_none()
        );
    }

    #[test]
    fn birth_shares_the_gutter_as_both_tiles_move() {
        let packing = two_tiles_with_birth_at(180);
        let field = packing.sample(0).unwrap().0[0].gutter.unwrap();
        for tick in 1..=180 {
            let (regions, _, _) = packing.sample(tick).unwrap();
            let cells: Vec<_> =
                regions.iter().filter_map(|region| region.gutter).collect();
            let area: f32 = cells.iter().map(|tile| tile.area()).sum();
            assert!((area - field.area()).abs() < 2e-6);
            if let [a, b] = cells.as_slice() {
                assert!((a.high.cmple(b.low) | b.high.cmple(a.low)).any());
            }
            crate::model::assert_gutter_routes(cells.into_iter());
        }
    }

    #[test]
    fn birth_edges_move_at_constant_speed() {
        let packing = two_tiles_with_birth_at(600);
        let edge = |tick| {
            let tile = packing.sample(tick).unwrap().0[0].tile.unwrap();
            [tile.low, tile.high]
        };
        let (_, first, last) = packing.lifecycle.as_ref().unwrap().birth_intervals()[0];
        let first = u64::try_from(first).unwrap();
        let last = u64::try_from(last).unwrap();
        assert_ne!(edge(first), edge(last));
        // Every edge advances by one shared step per tick until it arrives.
        let steps: Vec<Vec<f32>> = (first + 1..=last)
            .map(|tick| {
                let [low, high] = edge(tick);
                let [before_low, before_high] = edge(tick - 1);
                [low - before_low, high - before_high]
                    .iter()
                    .flat_map(Vec2::to_array)
                    .map(f32::abs)
                    .collect()
            })
            .collect();
        let shared = steps.iter().flatten().fold(0.0_f32, |a, &b| a.max(b));
        for coordinate in 0..4 {
            let moving: Vec<_> = steps
                .iter()
                .map(|tick| tick[coordinate])
                .filter(|&step| step > 2e-6)
                .collect();
            if let Some((_, interior)) = moving.split_last() {
                assert!(interior.iter().all(|step| (step - shared).abs() <= 2e-6));
            }
        }
    }

    #[test]
    fn overlapping_birth_requests_keep_edges_at_constant_speed() {
        let mut row = capacity_fixture();
        row.truncate(3);
        row[1].live = false;
        row[2].live = false;
        let mut rows = vec![row.clone(); 150];
        row[1].live = true;
        rows.extend(std::iter::repeat_n(row.clone(), 8));
        row[2].live = true;
        rows.extend(std::iter::repeat_n(row, 20));
        let packing = Packing::before_service(&rows);
        assert_eq!(packing.flat_lifecycle_counts(), (2, 0));
        let starts: Vec<_> = (1..3)
            .map(|id| rows.iter().position(|row| row[id].live).unwrap())
            .collect();
        assert!(starts[1] - starts[0] < usize::try_from(BIRTH_TICKS).unwrap());
        let samples: Vec<_> = (0..=usize::try_from(packing.motion_end()).unwrap())
            .map(|tick| packing.layout_at(tick, &[]).tiles)
            .collect();
        assert!(samples.last().unwrap().iter().all(Option::is_some));
        let mut moving = 0;
        let jump = tile_planner::MotionSpeed::default().jump_px();
        let boundaries: Vec<_> = packing
            .lifecycle
            .as_ref()
            .unwrap()
            .primitive_intervals()
            .flat_map(|(start, end)| [start, end])
            .collect();
        for (repository, edge) in
            (0..3).flat_map(|repository| (0..4).map(move |edge| (repository, edge)))
        {
            let coordinate = |tile: Tile| {
                let point = if edge < 2 { tile.low } else { tile.high };
                point[edge % 2] * framing::VIEWPORT[edge % 2] * 0.5
            };
            let steps: Vec<_> = samples
                .windows(2)
                .map(|pair| {
                    pair[0][repository]
                        .zip(pair[1][repository])
                        .map_or(0.0, |(a, b)| coordinate(b) - coordinate(a))
                })
                .collect();
            for (tick, &step) in steps.iter().enumerate() {
                assert!(step.abs() <= jump, "{tick}/{repository}/{edge}: {step}");
                if step.abs() <= 0.001 {
                    continue;
                }
                moving += 1;
                let same_direction =
                    |other: f32| other.abs() > 0.001 && other.signum() == step.signum();
                if !boundaries.contains(&tick)
                    && !boundaries.contains(&(tick + 1))
                    && tick > 0
                    && tick + 1 < steps.len()
                    && same_direction(steps[tick - 1])
                    && same_direction(steps[tick + 1])
                {
                    assert!(
                        (step - steps[tick - 1]).abs() <= 0.001,
                        "interior step {tick}/{repository}/{edge}: {step}; neighbours={:?}; boundaries={boundaries:?}; motion={}",
                        &steps[tick - 1..=tick + 1],
                        packing.lifecycle.as_ref().unwrap().inspect(tick)
                    );
                }
            }
        }
        assert!(moving > 0);
    }

    fn two_tiles_with_birth_at(birth: usize) -> Packing {
        let mut row = capacity_fixture();
        row.truncate(2);
        row[1].live = false;
        let mut rows = vec![row.clone(); birth];
        row[1].live = true;
        rows.extend(std::iter::repeat_n(row, 10));
        Packing::before_service(&rows)
    }

    fn assert_disjoint(placement: &[Option<Tile>]) {
        let visible: Vec<_> = placement.iter().flatten().collect();
        for (i, a) in visible.iter().enumerate() {
            for b in &visible[..i] {
                assert!((a.high.min(b.high) - a.low.max(b.low)).min_element() <= 1e-5);
            }
        }
    }

    fn archive_window(packing: &Packing, repository: usize) -> (u64, u64) {
        let program = packing.lifecycle.as_ref().unwrap();
        let first = (0..=program.last_tick())
            .find(|&tick| {
                program
                    .archive_progress(tick, repository)
                    .is_some_and(|progress| progress > 0.0)
            })
            .unwrap();
        let end = (first..=program.last_tick())
            .find(|&tick| program.archive_progress(tick, repository) == Some(1.0))
            .unwrap();
        (
            u64::try_from(first - 1).unwrap(),
            u64::try_from(end).unwrap(),
        )
    }

    #[test]
    fn thirty_tiles_partition_with_gutters_and_remain_readable_and_continuous() {
        let rows = fixture();
        let packing = Packing::before_service(&rows);
        let mut previous = vec![None; 30];
        for (tick, sample) in packing.samples.iter().enumerate() {
            let layout = packing.layout_at(tick, &[]);
            let placement = layout.tiles;
            let moving = packing.reflowing(u64::try_from(tick).unwrap());
            let field = packing.gutter_field();
            let cells = layout.gutters;
            assert_disjoint(&cells);
            assert_disjoint(&placement);
            let area = cells
                .iter()
                .flatten()
                .map(|tile| f64::from(tile.area()))
                .sum::<f64>();
            // Gutter cells hold heads only; tails take the rest while a tile moves.
            let swap = (0..30)
                .any(|repo| packing.exchanging(u64::try_from(tick).unwrap(), repo));
            if !swap && packing.trails(u64::try_from(tick).unwrap()).is_empty() {
                assert!((area - f64::from(field.area())).abs() < 2e-6, "{tick}");
            }
            assert!(
                cells.iter().flatten().all(|cell| {
                    cell.low.cmpge(field.low).all() && cell.high.cmple(field.high).all()
                }),
                "{tick}"
            );
            for (i, tile) in placement
                .iter()
                .enumerate()
                .filter_map(|(i, t)| t.map(|t| (i, t)))
            {
                if !moving && sample.presence.iter().all(|&p| p <= 0.0 || p >= 1.0) {
                    assert!(tile.ground_aspect() >= 0.5 - 1e-4, "aspect at {tick}/{i}");
                    assert!(tile.ground_aspect() <= 5.0 + 1e-4, "aspect at {tick}/{i}");
                }
                if let Some(before) = previous[i] {
                    let before: Tile = before;
                    assert!(
                        (tile.low - before.low).abs().max_element() < 0.15,
                        "low jump at {tick}/{i}"
                    );
                    assert!(
                        (tile.high - before.high).abs().max_element() < 0.15,
                        "high jump at {tick}/{i}: {before:?} -> {tile:?}"
                    );
                }
            }
            previous = placement;
        }
        packing.verify_tile_cover().unwrap();
        let replay = Packing::before_service(&rows);
        for tick in [0, 60, 700, 1599] {
            let (_, origins, scales) = packing.sample(tick).unwrap();
            let (_, replay_origins, replay_scales) = replay.sample(tick).unwrap();
            assert_eq!((origins, scales), (replay_origins, replay_scales));
        }
    }

    #[test]
    fn one_live_repository_uses_the_flat_opening() {
        let mut row = capacity_fixture();
        row.truncate(1);
        let mut inputs = Inputs::new(1);
        inputs.push(row);
        let packing = Packing::from_inputs(inputs, Arc::default(), 4.0).unwrap();
        assert!(packing.lifecycle.is_some());
        let (regions, _, _) = packing.sample(0).unwrap();
        let cell = packing.gutter_field();
        let padding = Vec2::splat(packing.gutter_scale) / framing::VIEWPORT;
        assert_eq!(
            regions[0].tile,
            Some(Tile {
                low: cell.low + padding,
                high: cell.high - padding
            })
        );
    }

    #[test]
    fn shared_archives_close_with_at_most_one_survivor_reversal() {
        let packing = ending_fixture(true);
        assert_eq!(packing.flat_lifecycle_counts(), (0, 3));
        let at = |tick| packing.sample(tick).unwrap().0;
        let mut previous = at(0);
        let mut last = [0.0; 3];
        let mut direction = [0.0_f32; 3];
        let mut reversals = [0; 3];
        let windows: Vec<_> = (0..3).map(|id| archive_window(&packing, id)).collect();
        let mut concurrent = 0;
        for tick in 1..=packing.motion_end() {
            concurrent += usize::from(
                windows
                    .iter()
                    .filter(|&&(start, end)| start < tick && tick < end)
                    .count()
                    > 1,
            );
            let current = at(tick);
            for (index, (before, after)) in previous.iter().zip(&current).enumerate() {
                let width = |region: &RepositoryRegion| {
                    region.tile.map_or(0.0, |tile| tile.pixels().x)
                };
                let loss = width(before) - width(after);
                assert!(
                    before.tile.is_none()
                        || after.tile.is_none()
                        || loss.abs() <= tile_planner::MotionSpeed::default().jump_px(),
                    "repository {index} moved {loss} px at tick {tick}"
                );
                if loss.abs() > 0.001 {
                    reversals[index] += usize::from(direction[index] * loss < 0.0);
                    direction[index] = loss.signum();
                }
                last[index] += loss;
            }
            previous = current;
        }
        assert!(last.iter().all(|&loss| loss > 20.0));
        assert!(reversals.iter().all(|&count| count <= 1), "{reversals:?}");
        eprintln!(
            "archive survivor reversals: {reversals:?}; concurrent closure ticks: {concurrent}"
        );
        assert!(previous.iter().all(|region| region.tile.is_none()));
    }

    fn ending_fixture(shared_ending: bool) -> Packing {
        let mut row = capacity_fixture();
        row.truncate(3);
        row[0].items = 2.0;
        for region in &mut row[1..] {
            let extent = Vec2::new(1.0, 0.5);
            region.low = -extent;
            region.high = extent;
            region.outline = outline::rectangle(-extent, extent);
        }
        let mut inputs = Inputs::new(301);
        for _ in 0..301 {
            inputs.push(row.clone());
        }
        let other = shared_ending.then_some(60);
        let exits = crate::model::exits_from_starts(&[Some(60), other, other]);
        Packing::from_inputs(inputs, exits.into(), 4.0).unwrap()
    }

    #[test]
    fn archives_in_separate_columns_close_concurrently() {
        let mut row = capacity_fixture();
        row.truncate(4);
        let mut inputs = Inputs::new(601);
        for _ in 0..601 {
            inputs.push(row.clone());
        }
        let exits = crate::model::exits_from_starts(&[Some(60), None, Some(60), None]);
        let packing = Packing::from_inputs(inputs, exits.into(), 4.0).unwrap();
        let a = archive_window(&packing, 0);
        let b = archive_window(&packing, 2);
        assert!(a.0.max(b.0) < a.1.min(b.1), "{a:?} / {b:?}");
        for tick in 0..=packing.motion_end() {
            let layout = packing.layout_at(usize::try_from(tick).unwrap(), &[]);
            assert_disjoint(&layout.gutters);
            assert_disjoint(&layout.tiles);
        }
        let final_layout =
            packing.layout_at(usize::try_from(packing.motion_end()).unwrap(), &[]);
        assert!(final_layout.tiles[0].is_none() && final_layout.tiles[2].is_none());
        assert!(final_layout.tiles[1].is_some() && final_layout.tiles[3].is_some());
    }

    #[test]
    fn an_expanded_field_reopens_at_full_size_when_growth_cannot_fit() {
        let mut row = capacity_fixture();
        row.truncate(2);
        row[0].items = 10_000.0;
        row[1].items = 1.0;
        let mut inputs = Inputs::new(500);
        for tick in 0..500 {
            row[0].live = tick < 300;
            row[1].live = tick >= 450;
            inputs.push(row.clone());
        }
        let exits = crate::model::exits_from_starts(&[Some(60), None]);
        let packing = Packing::from_inputs(inputs, exits.into(), 4.0).unwrap();
        let cell = packing.gutter_field();
        let padding = Vec2::splat(packing.gutter_scale) / framing::VIEWPORT;
        let field = Tile {
            low: cell.low + padding,
            high: cell.high - padding,
        };
        assert!(field.pixels().x > 2.0 * 630.0);
        let sample = |tick, births: &[_]| {
            packing.sample_split(tick, tick, births, None).unwrap().0
        };
        let (_, closed) = archive_window(&packing, 0);
        let birth = (closed..=packing.motion_end())
            .find(|&tick| sample(tick, &[])[1].tile.is_some())
            .unwrap();
        assert!(birth > closed);
        assert!(
            sample(birth - 1, &[])
                .iter()
                .all(|region| region.tile.is_none())
        );
        for tick in birth..=packing.motion_end() {
            let regions = sample(tick, &[]);
            assert!(regions[0].tile.is_none());
            assert_eq!(regions[1].tile, Some(field));
        }
        assert!(sample(birth - 1, &[(1, 1)])[1].tile.is_none());
    }

    #[test]
    fn flat_lifecycle_opens_a_late_repository_and_retains_the_archive_layout() {
        let mut row = capacity_fixture();
        row.truncate(3);
        for region in &mut row {
            region.items = 32.0;
            let extent = Vec2::new(2.0, 3.0);
            region.low = -extent;
            region.high = extent;
            region.outline = outline::rectangle(-extent, extent);
        }
        let mut inputs = Inputs::new(700);
        for tick in 0..700 {
            row[2].live = tick >= 160;
            inputs.push(row.clone());
        }
        let exits = crate::model::exits_from_starts(&[None, None, Some(320)]);
        let packing = Packing::from_inputs(inputs, exits.into(), 4.0).unwrap();
        assert_eq!(packing.flat_lifecycle_counts(), (1, 1));
        let sample = |tick| packing.sample_split(tick, tick, &[], None).unwrap().0;
        let (_, start, end) = packing.lifecycle.as_ref().unwrap().birth_intervals()[0];
        let (start, end) = (u64::try_from(start).unwrap(), u64::try_from(end).unwrap());
        assert!(sample(start)[2].tile.is_none());
        let opening = sample(end);
        assert!(opening[2].tile.is_some());
        let midpoint = start + (end - start) / 2;
        let partial = packing
            .sample_split(midpoint, midpoint, &[(2, 1)], None)
            .unwrap()
            .0;
        assert!(partial[2].tile.unwrap().area() < opening[2].tile.unwrap().area());
        let (archive_start, archive_end) = archive_window(&packing, 2);
        let archiving = sample(archive_start + 1);
        let late_birth = packing
            .sample_split(archive_start + 1, archive_start + 1, &[(2, 1)], None)
            .unwrap()
            .0;
        assert_eq!(late_birth[2].tile, archiving[2].tile);
        assert_eq!(late_birth[2].gutter, archiving[2].gutter);
        let after = sample(archive_end);
        assert!(after[2].tile.is_none());
        crate::model::assert_gutter_routes(
            after.into_iter().filter_map(|region| region.gutter),
        );
    }

    #[test]
    fn adjacent_birth_windows_fit_without_reverting_a_live_tile() {
        let mut row = capacity_fixture();
        row.truncate(3);
        row[0].items = 32.0;
        let mut inputs = Inputs::new(250);
        for tick in 0..250 {
            row[1].live = tick >= 160;
            row[2].live = tick >= 218;
            if tick == 240 {
                row[2].items = 10_000.0;
            }
            inputs.push(row.clone());
        }
        let packing = Packing::from_inputs(inputs, vec![None; 3].into(), 20.0).unwrap();
        assert_eq!(packing.flat_lifecycle_counts(), (2, 0));
        let layout =
            |tick, births| packing.sample_split(tick, tick, births, None).unwrap().0;
        let intervals = packing.lifecycle.as_ref().unwrap().birth_intervals();
        let first_start =
            u64::try_from(intervals.iter().find(|&&(id, _, _)| id == 1).unwrap().1)
                .unwrap();
        let second_start =
            u64::try_from(intervals.iter().find(|&&(id, _, _)| id == 2).unwrap().1)
                .unwrap();
        assert!(second_start > first_start);
        let first = layout(second_start, &[]);
        let early_second = layout(second_start, &[(2, 10)]);
        assert_eq!(first[1].tile, early_second[1].tile);
        assert!(early_second[2].tile.is_none());
        let second = layout(second_start + 1, &[]);
        let late_first = layout(second_start + 1, &[(1, 1)]);
        assert_eq!(second[2].tile, late_first[2].tile);
        assert!(second[2].tile.is_some());
        for tick in 0..packing.motion_end() {
            for (before, after) in
                layout(tick, &[]).into_iter().zip(layout(tick + 1, &[]))
            {
                if let Some((before, after)) = before.tile.zip(after.tile) {
                    let travel = (before.low - after.low)
                        .abs()
                        .max((before.high - after.high).abs());
                    assert!(
                        (travel * framing::VIEWPORT * 0.5).max_element()
                            <= tile_planner::MotionSpeed::default().jump_px()
                    );
                }
            }
        }
    }

    #[test]
    fn a_stable_wide_gutter_opening_uses_the_flat_partition() {
        let mut row = capacity_fixture();
        row.truncate(5);
        let shapes = [
            (48.0, Vec2::new(30.0, 28.0)),
            (69.0, Vec2::new(13.0, 15.0)),
            (90.0, Vec2::new(26.0, 32.0)),
            (111.0, Vec2::new(9.0, 19.0)),
            (132.0, Vec2::new(22.0, 6.0)),
        ];
        for (region, (items, extent)) in row.iter_mut().zip(shapes) {
            region.items = items;
            region.low = -extent;
            region.high = extent;
            region.outline = outline::rectangle(-extent, extent);
        }
        let mut inputs = Inputs::new(10);
        for _ in 0..10 {
            inputs.push(row.clone());
        }
        let packing = Packing::from_inputs(inputs, Arc::default(), 20.0).unwrap();
        let program = packing.lifecycle.as_ref().expect("flat opening");
        let cells = |tick| {
            packing
                .sample_split(tick, tick, &[], None)
                .unwrap()
                .0
                .into_iter()
                .map(|region| region.gutter.unwrap())
                .collect::<Vec<_>>()
        };
        let opening = cells(0);
        let layout = program.sample(0);
        assert_eq!(program.field(), packing.space().field(GUTTER_MARGIN));
        assert!(packing.settled_glass_error_px() < 0.001);
        assert!(layout.tiles.iter().flatten().all(|tile| {
            tile.pixels().min_element() >= MIN_TILE_SIDE_PX
                && (0.5..=5.0).contains(&tile.ground_aspect())
        }));
        assert_eq!(opening, cells(9));
        crate::model::assert_gutter_routes(opening.into_iter());
    }

    #[test]
    fn an_exterior_archive_stays_visible_until_presence_is_zero() {
        let mut row = capacity_fixture();
        row.truncate(2);
        row[0].items = 64.0;
        row[1].items = 64.0;
        let mut inputs = Inputs::new(500);
        for _ in 0..500 {
            inputs.push(row.clone());
        }
        let exits = crate::model::exits_from_starts(&[Some(100), None]);
        let packing = Packing::from_inputs(inputs, exits.into(), 4.0).unwrap();
        assert_eq!(packing.flat_lifecycle_counts(), (0, 1));
        let (start, end) = archive_window(&packing, 0);
        let at = |tick| packing.sample_split(tick, tick, &[], None).unwrap().0;
        for tick in start..end {
            assert!(at(tick)[0].tile.is_some(), "archive vanished at {tick}");
        }
        let closed = at(end);
        assert!(closed[0].tile.is_none() && closed[0].gutter.is_none());
        assert_eq!(closed[1].tile, at(end + 15)[1].tile);

        assert!(packing.settled_glass_error_px() <= 0.01);
    }

    #[test]
    fn a_wide_gutter_preserves_asymmetric_opening_caps() {
        let mut row = capacity_fixture();
        row.truncate(2);
        row[0].items = 1.0;
        row[1].items = 64.0;
        let mut inputs = Inputs::new(500);
        for _ in 0..500 {
            inputs.push(row.clone());
        }
        let exits = crate::model::exits_from_starts(&[Some(100), None]);
        let packing = Packing::from_inputs(inputs, exits.into(), 20.0).unwrap();
        let opening = packing.sample_split(0, 0, &[], None).unwrap().0;
        for region in opening {
            let aspect = region.tile.unwrap().ground_aspect();
            assert!((0.5 - 1e-4..=5.0 + 1e-4).contains(&aspect), "{aspect}");
        }
    }

    #[test]
    fn ended_repository_shrinks_while_its_neighbour_reclaims_the_field() {
        let mut inputs = Inputs::new(1600);
        for row in fixture().into_iter().take(1600) {
            inputs.push(row.into_iter().take(2).collect());
        }
        let exits = crate::model::exits_from_starts(&[Some(1350), None]);
        let packing = Packing::from_inputs(inputs, exits.into(), 4.0).unwrap();
        let tiles = |tick| {
            let regions = packing.sample(tick).unwrap().0;
            [regions[0].tile, regions[1].tile]
        };
        let (start, end) = archive_window(&packing, 0);
        let mut previous = tiles(start);
        assert!(previous[0].is_some());
        let mut largest = 0.0_f32;
        for tick in start + 1..=end {
            let current = tiles(tick);
            for (before, after) in previous.into_iter().zip(current) {
                if let Some((before, after)) = before.zip(after) {
                    let delta = (before.low - after.low)
                        .abs()
                        .max((before.high - after.high).abs())
                        * framing::VIEWPORT
                        * 0.5;
                    largest = largest.max(delta.max_element());
                } else if let Some(before) = before {
                    largest = largest.max(before.pixels().min_element());
                }
            }
            previous = current;
        }
        assert!(
            largest <= tile_planner::MotionSpeed::default().jump_px(),
            "tile jumped {largest} reference pixels"
        );
        assert!(tiles(start.midpoint(end))[0].is_some());
        let cell = packing.gutter_field();
        let padding = Vec2::splat(packing.gutter_scale) / framing::VIEWPORT;
        assert_eq!(
            tiles(end),
            [
                None,
                Some(Tile {
                    low: cell.low + padding,
                    high: cell.high - padding
                })
            ]
        );
    }
}
