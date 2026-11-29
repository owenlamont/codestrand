use std::{borrow::Cow, sync::Arc};

use bevy::math::Vec2;

use super::{RepositoryRegion, outline};
use crate::model::{BIRTH_TICKS, caption, framing};

mod aspect;
mod fit;
mod reflow;
mod timing;
#[cfg(test)]
pub(crate) use timing::MAX_EXCHANGE_HISTORY_DELAY_TICKS;

pub(crate) const BOUND: f32 = 3.5;
pub(crate) const MIN_TILE_SIDE_PX: f32 = 16.0;
pub(crate) const MAX_REBALANCE_TILES: usize = 128;
pub(crate) const DENSITY_TOLERANCE: f32 = 0.25;
const FIELD_GROWTH_STEP: f32 = 1.125;
const TILE_SPAN_EPSILON_PX: f32 = 0.001;

pub(crate) fn minimum_tile_span(cross_px: f32) -> f32 {
    (cross_px / BOUND).max(MIN_TILE_SIDE_PX)
}

#[derive(Clone, Copy, Debug)]
struct Space {
    gap: f32,
    growth: f32,
}

impl Space {
    fn new(gap: f32, growth: f32) -> Self {
        Self { gap, growth }
    }

    fn field(self, margin: f32) -> Tile {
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
pub(crate) struct Tile {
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

    pub(crate) fn viewport() -> Self {
        Self::inset(framing::MARGIN)
    }

    /// The field between the caption bars, `margin` reference pixels inside each edge.
    pub(crate) fn inset(margin: f32) -> Self {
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

    pub(crate) fn area(self) -> f32 {
        (self.high - self.low).element_product() * 0.25
    }

    pub(crate) fn usable(self) -> Self {
        let size = self.high - self.low;
        let padding = (Vec2::splat(8.0) * 2.0 / framing::VIEWPORT).min(size * 0.2);
        Self {
            low: self.low + padding,
            high: self.high - padding,
        }
    }

    pub(crate) fn pixels(self) -> Vec2 {
        (self.high - self.low) * framing::VIEWPORT * 0.5
    }

    pub(crate) fn ground_aspect(self) -> f32 {
        let size = self.pixels();
        size.x / size.y
    }

    pub(crate) fn corners(self) -> [Vec2; 4] {
        [
            self.low,
            Vec2::new(self.high.x, self.low.y),
            self.high,
            Vec2::new(self.low.x, self.high.y),
        ]
    }

    pub(crate) fn ground(self) -> [Vec2; 4] {
        self.corners().map(framing::field_to_world)
    }
}

#[cfg(test)]
/// Width of the gutter avatars travel along, in reference pixels.
pub(crate) const AVATAR_GUTTER: f32 = 16.0;

#[cfg(test)]
pub(crate) use reflow::lifecycle::diagnostics::{capture, capturing, replay};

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

fn log_density_error(tile: Tile, files: f32, density: f32) -> f32 {
    (tile.area() * density / files).ln().abs()
}

#[derive(Clone, Debug)]
struct Sample {
    items: Vec<f32>,
    presence: Vec<f32>,
}

#[derive(Clone, Copy, Debug)]
struct Placement {
    tile: Option<Tile>,
    gutter: Option<Tile>,
    origin: Vec2,
    scale: f32,
    center: Vec2,
}

const GUTTER_MARGIN: f32 = 16.0;

#[derive(Clone, Debug, Default)]
pub(crate) struct Packing {
    gutter_scale: f32,
    growth: f32,
    opening_ray_end: Option<usize>,
    lifecycle: Option<Arc<reflow::lifecycle::Program>>,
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
    live_files: Vec<Vec<f32>>,
    #[cfg(test)]
    writes: Vec<Vec<usize>>,
}

impl Inputs {
    pub(crate) fn new(ticks: usize) -> Self {
        Self {
            labels: Vec::new(),
            rows: Vec::with_capacity(ticks),
            items: Vec::with_capacity(ticks),
            live_files: Vec::with_capacity(ticks),
            #[cfg(test)]
            writes: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_writes(
        &mut self,
        repositories: usize,
        writes: impl Iterator<Item = (usize, u64)>,
    ) {
        self.writes = vec![Vec::new(); repositories];
        for (repository, tick) in writes {
            self.writes[repository]
                .push(usize::try_from(tick).expect("bounded write tick"));
        }
    }

    #[cfg(test)]
    pub(crate) fn push(&mut self, regions: Vec<RepositoryRegion>) {
        let files = regions.iter().map(|region| region.items).collect();
        self.push_with_files(regions, files);
    }

    pub(crate) fn push_with_files(
        &mut self,
        regions: Vec<RepositoryRegion>,
        files: Vec<f32>,
    ) {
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
        self.live_files.push(files);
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

fn rotations(
    program: &reflow::lifecycle::Program,
    regions: &[Vec<Input>],
) -> Vec<bool> {
    if regions[0].len() != 1 {
        return vec![false; regions[0].len()];
    }
    let mut scores = vec![[0.0; 2]; regions[0].len()];
    for tick in (0..regions.len()).step_by((regions.len() / 16).max(1)) {
        let placement = program.sample(tick, &[]).tiles;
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

#[cfg(test)]
pub(crate) use reflow::lifecycle::diagnostics::without_exchanges;
impl Packing {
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
            gutter_scale, growth, opening_ray_end, lifecycle, labels, inputs, samples, exits, content_scales, center_jumps,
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

    pub(crate) fn reflow_bytes(ticks: u128, repositories: u128) -> u128 {
        // The compiler can hold an exchange candidate and a history-only reference.
        2 * reflow::lifecycle::Program::retained_bytes(repositories, ticks)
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
            self.inputs, self.samples, self.rotated, self.lifecycle
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "birth, exit and weight timing share one pass"
    )]
    pub(crate) fn from_inputs(
        inputs: Inputs,
        exits: Arc<[Option<crate::model::RepositoryExit>]>,
        gutter_scale: f32,
    ) -> anyhow::Result<Self> {
        let Inputs {
            labels,
            rows: regions,
            items,
            live_files,
            #[cfg(test)]
            writes,
        } = inputs;
        let Some(first) = regions.first().filter(|r| !r.is_empty()) else {
            return Ok(Self::default());
        };
        let births: Vec<_> = (0..first.len())
            .map(|i| regions.iter().position(|r| r[i].live).unwrap_or(usize::MAX))
            .collect();
        let mut order: Vec<_> = (0..first.len()).collect();
        order.sort_by_key(|&i| (births[i], i));
        let peak = items
            .iter()
            .map(|row| row.iter().sum::<f32>())
            .fold(1.0, f32::max);
        let area = peak * 100.0 + crate::model::count(first.len()) * 96.0_f32.powi(2);
        let growth = (area / Tile::viewport().pixels().element_product())
            .sqrt()
            .max(1.0);
        let space = Space::new(gutter_scale, growth);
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
        let (stable, space) = if first.len() > 1
            && exits.iter().all(Option::is_none)
            && windows.iter().all(|&(start, end)| start == end)
            && live_files.windows(2).all(|rows| rows[0] == rows[1])
        {
            let (opening, grown) =
                reflow::opening::bands(space, &live_files[0], &births)?;
            (Some(reflow::lifecycle::Program::stationary(opening)), grown)
        } else {
            (None, space)
        };
        let samples: Vec<_> = items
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
                    presence[order[0]] = 1.0;
                }
                for (presence, exit) in presence.iter_mut().zip(exits.iter()) {
                    if let Some(exit) = exit {
                        *presence *= exit_presence(now, *exit);
                    }
                }
                Sample { items, presence }
            })
            .collect();
        let opening_ray_end = order.get(2).and_then(|_| {
            let end = births[*order.last()?];
            (births[order[0]] == 0
                && births[order[1]] > 0
                && end < samples.len()
                && exits.iter().flatten().all(|exit| exit.start > end as u64)
                && order[1..]
                    .windows(2)
                    .all(|pair| windows[pair[1]].0 <= births[pair[0]]))
            .then_some(end)
        });
        let rotated = vec![false; first.len()];
        let mut packing = Self {
            gutter_scale,
            growth: space.growth,
            opening_ray_end,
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
        let program = if let Some(program) = stable {
            program
        } else {
            let first = &packing.samples[0];
            let active: Vec<_> = first
                .presence
                .iter()
                .map(|&p| if p > 0.0 { 0 } else { usize::MAX })
                .collect();
            let (opening, grown) =
                reflow::opening::bands(packing.space(), &first.items, &active)?;
            packing.growth = grown.growth;
            reflow::lifecycle::Program::plan(
                &packing,
                opening,
                &windows,
                reflow::lifecycle::ReflowTimes {
                    live_files: &live_files,
                    #[cfg(test)]
                    writes: &writes,
                },
            )
            .ok_or_else(|| {
                anyhow::anyhow!("repository lifecycle has no certified flat schedule")
            })?
        };
        #[cfg(test)]
        reflow::lifecycle::diagnostics::finish(
            &packing,
            &program,
            reflow::lifecycle::ReflowTimes {
                live_files: &live_files,
                writes: &writes,
            },
        )?;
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
            let end = program.last_tick().max(packing.samples.len() - 1);
            for episode in program.aspect_episodes(end) {
                let repository =
                    crate::terminal_escape(&packing.labels[episode.repository]);
                let span = u64::try_from(episode.end - episode.start)
                    .expect("bounded archive episode");
                let seconds = crate::model::tick_time(span).lossy_secs_f32();
                eprintln!(
                    "archive aspect repository={repository:?} start_tick={} end_tick={} peak={:.4} seconds={seconds:.3}",
                    episode.start, episode.end, episode.peak
                );
            }
        }
        packing.center_jumps = packing.plan_center_jumps();
        packing.content_scales = packing.plan_content_scales();
        packing.aspects = packing.build_aspects(
            u64::try_from(packing.inputs.len() - 1).expect("bounded packing rows"),
            None,
            |tick| (tick, tick, Vec::new()),
        );
        Ok(packing)
    }

    pub(crate) fn sample(
        &self,
        tick: u64,
    ) -> Option<(Vec<RepositoryRegion>, Vec<Vec2>, Vec<f32>)> {
        self.sample_rows(tick, tick, &[], false, |_| true)
    }

    pub(crate) fn sample_repositories(
        &self,
        tick: u64,
        repositories: &[usize],
    ) -> Option<(Vec<RepositoryRegion>, Vec<Vec2>, Vec<f32>)> {
        self.sample_rows(tick, tick, &[], false, |repo| repositories.contains(&repo))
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
    pub(crate) fn exchange_count(&self) -> usize {
        self.lifecycle
            .as_deref()
            .map_or(0, |program| program.swap_gaps().count())
    }

    #[cfg(test)]
    pub(crate) fn strip_birth_count(&self) -> usize {
        self.lifecycle
            .as_ref()
            .map_or(0, |program| program.strip_birth_count())
    }

    pub(crate) fn motion_intervals(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.exits
            .iter()
            .flatten()
            .map(|exit| (exit.start, exit.end))
            .chain(
                self.lifecycle
                    .iter()
                    .flat_map(|program| program.seam_shifts()),
            )
    }

    pub(crate) fn exchanging(&self, tick: u64, repository: usize) -> bool {
        let tick = usize::try_from(tick).expect("bounded swap tick");
        self.lifecycle
            .as_ref()
            .is_some_and(|program| program.exchanges(tick, repository))
    }

    pub(crate) fn rebalances(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.lifecycle
            .iter()
            .flat_map(|program| program.rebalances())
    }

    pub(crate) fn reflowing(&self, tick: u64) -> bool {
        let tick = usize::try_from(tick).expect("bounded shift tick");
        self.lifecycle
            .as_ref()
            .is_some_and(|program| program.shifting(tick))
    }
    pub(crate) fn opening_end(&self) -> Option<u64> {
        self.opening_ray_end
            .map(|end| u64::try_from(end).expect("bounded opening ticks"))
    }

    pub(crate) fn expanding_neighbours(&self, repository: usize) -> Vec<bool> {
        self.lifecycle.as_ref().map_or_else(
            || vec![false; self.labels.len()],
            |program| program.expanding_neighbours(repository),
        )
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
        let row = tiles.min(self.samples.len() - 1);
        let sample = &self.samples[row];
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

    /// Samples tiled and samples that reused the previous polygons, since the last call.
    fn layout_at(&self, tick: usize, births: &[(usize, u64)]) -> reflow::Layout {
        self.lifecycle
            .as_ref()
            .expect("nonempty packing schedule")
            .sample(tick, births)
    }
    fn fit_rows(
        &self,
        tile_tick: usize,
        tick: usize,
        births: &[(usize, u64)],
    ) -> Vec<Placement> {
        let layout = self.layout_at(tile_tick, births);
        let row = tile_tick.min(self.samples.len() - 1);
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
            let tiles = usize::try_from(tiles).unwrap_or(usize::MAX).min(max);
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
        let count = width * self.inputs.len();
        let mut scales = Vec::with_capacity(count);
        let mut areas = Vec::with_capacity(count);
        for (tick, row) in self.inputs.iter().enumerate() {
            let layout = self.layout_at(tick, &[]);
            for (i, (input, tile)) in row.iter().zip(layout.tiles).enumerate() {
                let live = tile.filter(|_| {
                    input.live
                        && self
                            .exits
                            .get(i)
                            .and_then(|exit| *exit)
                            .is_none_or(|exit| (tick as u64) < exit.start)
                });
                areas.push(live.map_or(0.0, Tile::area));
                scales.push(tile.map_or(1.0, |tile| {
                    let shape = input.shape(self.rotated[i]);
                    self.fit_scale(
                        tile,
                        &shape,
                        input.height,
                        self.content_center(tick, &shape),
                    )
                    .min(32.0)
                }));
            }
        }
        // Preview a tighter fit early enough to remain below it without reversing tile motion.
        let permitted = |from, to, scale: f32| {
            let (a, b) = (areas[from], areas[to]);
            (a > 0.0 && b > 0.0).then(|| {
                if self.exchanging((from / width) as u64, from % width)
                    || self.exchanging((to / width) as u64, to % width)
                {
                    return f32::INFINITY;
                }
                // A settled tile can recover between changes to its content.
                if b + 1e-6 >= a {
                    (scale * 0.005).clamp(0.002, 0.02)
                } else {
                    0.0
                }
            })
        };
        for index in (0..count - width).rev() {
            if let Some(step) = permitted(index + width, index, scales[index + width]) {
                scales[index] = scales[index].min(scales[index + width] + step);
            }
        }
        for index in width..count {
            if let Some(step) = permitted(index - width, index, scales[index - width]) {
                scales[index] = scales[index].min(scales[index - width] + step);
            }
        }
        scales.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let field = packing.space().field(framing::MARGIN);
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
    fn tile_areas_follow_item_counts() {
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
        let total_items: f32 = counts.iter().sum();
        for (area, items) in areas.iter().zip(counts) {
            let share = area / total;
            assert!((share - items / total_items).abs() < 0.001, "{areas:?}");
        }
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
                if packing.rotated[1] {
                    point.perp()
                } else {
                    point
                }
            };
            let shape: Vec<_> = input.outline.iter().copied().map(turn).collect();
            let tile = regions[1].tile.unwrap();
            let fit = fit::anchored(
                tile.usable(),
                &shape,
                input.height / packing.overview_growth(),
                Vec2::splat(0.5),
            );
            assert!((scales[1] - fit.scale).abs() < 1e-6, "tick {tick}");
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
        assert_eq!(packing.flat_lifecycle_counts(), (29, 0));
        for repository in 0..30 {
            let birth = regions.iter().position(|r| r[repository].live).unwrap();
            assert!((packing.samples[birth].presence[repository] - 1.0).abs() < 1e-6);
            assert!(
                packing.sample(u64::try_from(birth).unwrap()).unwrap().0[repository]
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
                    let row = packing
                        .sample(u64::try_from(rows.len() - 1).unwrap())
                        .unwrap()
                        .0;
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

                    Tile::viewport().area() - area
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
        let program = packing.lifecycle.as_ref().unwrap();
        let (start, end) = program.seam_shifts().last().unwrap();
        let share = |tick| {
            let (regions, _, _) = packing.sample_split(tick, tick, &[], None).unwrap();
            let areas: Vec<_> = regions
                .into_iter()
                .filter_map(|repo| repo.tile.map(Tile::area))
                .collect();
            areas[0] / areas.iter().sum::<f32>()
        };
        let before = share(start);
        let after = share(end);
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
        for tick in 0..520 {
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
        assert!(packing.sample(520).unwrap().0[1].tile.is_none());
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
        let begin = 599 - BIRTH_TICKS;
        let ramp = BIRTH_TICKS.div_ceil(4);
        let first = begin + ramp;
        let last = begin + BIRTH_TICKS - ramp;
        let start = edge(first);
        let end = edge(last);
        assert_ne!(start, end);
        for tick in first + 1..last {
            let actual = edge(tick);
            let count = |span| crate::model::count(usize::try_from(span).unwrap());
            let fraction = count(tick - first) / count(last - first);
            for axis in 0..2 {
                assert!(
                    actual[axis]
                        .abs_diff_eq(start[axis].lerp(end[axis], fraction), 2e-6)
                );
            }
        }
    }

    #[test]
    fn overlapping_births_keep_shared_edge_acceleration_bounded() {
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
        let samples: Vec<_> = (0..rows.len())
            .map(|tick| packing.layout_at(tick, &[]).tiles)
            .collect();
        assert!(samples[140].iter().all(Option::is_some));
        for (tick, frame) in samples.windows(3).enumerate() {
            for (repository, ((a, b), c)) in
                frame[0].iter().zip(&frame[1]).zip(&frame[2]).enumerate()
            {
                let (Some(a), Some(b), Some(c)) = (a, b, c) else {
                    continue;
                };
                let low = c.low - b.low - (b.low - a.low);
                let high = c.high - b.high - (b.high - a.high);
                let peak =
                    (low.abs().max(high.abs()) * framing::VIEWPORT * 0.5).max_element();
                assert!(peak <= 1.0, "{tick}/{repository}: {peak}");
            }
        }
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
            let swap = (0..30)
                .any(|repo| packing.exchanging(u64::try_from(tick).unwrap(), repo));
            if !swap {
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
                    assert!(
                        tile.ground_aspect() >= 1.0 / BOUND - 1e-4,
                        "aspect at {tick}/{i}"
                    );
                    assert!(
                        tile.ground_aspect() <= BOUND + 1e-4,
                        "aspect at {tick}/{i}"
                    );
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
        assert_eq!(
            regions[0].tile,
            Some(packing.space().field(framing::MARGIN))
        );
    }

    #[test]
    fn repositories_with_a_shared_ending_all_shrink() {
        let packing = ending_fixture(true);
        assert_eq!(packing.flat_lifecycle_counts(), (0, 3));
        let at = |tick| packing.sample(tick).unwrap().0;
        let mut previous = at(60);
        let mut last = [0.0; 3];
        for tick in 61..=300 {
            let current = at(tick);
            for (index, (before, after)) in previous.iter().zip(&current).enumerate() {
                let width = |region: &RepositoryRegion| {
                    region.tile.map_or(0.0, |tile| tile.pixels().x)
                };
                let loss = width(before) - width(after);
                assert!(
                    (-0.01..10.0).contains(&loss),
                    "repository {index} moved {loss} px at tick {tick}"
                );
                last[index] += loss;
            }
            if tick == 180 {
                assert!(last.iter().all(|&loss| loss > 20.0));
            }
            previous = current;
        }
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
        let field = packing.space().field(framing::MARGIN);
        assert!(field.pixels().x > 2.0 * 630.0);
        let sample = |tick, births: &[_]| {
            packing.sample_split(tick, tick, births, None).unwrap().0
        };
        assert!(sample(359, &[]).iter().all(|region| region.tile.is_none()));
        for tick in 360..=450 {
            let regions = sample(tick, &[]);
            assert!(regions[0].tile.is_none());
            assert_eq!(regions[1].tile, Some(field));
        }
        assert_eq!(sample(359, &[(1, 1)])[1].tile, Some(field));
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
        assert!(sample(60)[2].tile.is_none());
        let opening = sample(160);
        assert!(opening[2].tile.is_some());
        let partial = packing.sample_split(68, 68, &[(2, 45)], None).unwrap().0;
        assert!(partial[2].tile.unwrap().area() < opening[2].tile.unwrap().area());
        let archiving = sample(440);
        let late_birth = packing.sample_split(440, 440, &[(2, 60)], None).unwrap().0;
        assert_eq!(late_birth[2].tile, archiving[2].tile);
        assert_eq!(late_birth[2].gutter, archiving[2].gutter);
        let after = sample(600);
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
        let first = layout(126, &[]);
        let early_second = layout(126, &[(2, 10)]);
        assert_eq!(first[1].tile, early_second[1].tile);
        assert!(early_second[2].tile.is_none());
        let second = layout(138, &[]);
        let late_first = layout(138, &[(1, 40)]);
        assert_eq!(second[2].tile, late_first[2].tile);
        assert!(second[2].tile.is_some());
        for tick in 69..218 {
            for (before, after) in
                layout(tick, &[]).into_iter().zip(layout(tick + 1, &[]))
            {
                if let Some((before, after)) = before.tile.zip(after.tile) {
                    let travel = (before.low - after.low)
                        .abs()
                        .max((before.high - after.high).abs());
                    assert!((travel * framing::VIEWPORT * 0.5).max_element() <= 8.001);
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
        let layout = program.sample(0, &[]);
        assert_eq!(program.field(), packing.space().field(GUTTER_MARGIN));
        assert!(packing.settled_glass_error_px() < 0.001);
        assert!(layout.tiles.iter().flatten().all(|tile| {
            tile.pixels().min_element() >= MIN_TILE_SIDE_PX
                && (1.0 / BOUND..=BOUND).contains(&tile.ground_aspect())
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
        let exit = exits[0].unwrap();
        let packing = Packing::from_inputs(inputs, exits.into(), 4.0).unwrap();
        assert_eq!(packing.flat_lifecycle_counts(), (0, 1));
        let at = |tick| packing.sample_split(tick, tick, &[], None).unwrap().0;
        for tick in exit.start..exit.end {
            assert!(at(tick)[0].tile.is_some(), "archive vanished at {tick}");
        }
        let end = at(exit.end);
        assert!(end[0].tile.is_none() && end[0].gutter.is_none());
        assert_eq!(end[1].tile, at(exit.end + 15)[1].tile);

        assert!(packing.settled_glass_error_px() <= 0.01);
    }

    #[test]
    fn a_wide_gutter_preserves_the_opening_aspect_limit() {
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
        let aspect = opening[0].tile.unwrap().ground_aspect();
        assert!(
            (1.0 / BOUND - 1e-4..=BOUND + 1e-4).contains(&aspect),
            "{aspect}"
        );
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
        let mut previous = tiles(1349);
        assert!(previous[0].is_some());
        let mut largest = 0.0_f32;
        for tick in 1350..=1590 {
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
        assert!(largest < 10.0, "tile jumped {largest} reference pixels");
        assert!(tiles(1450)[0].is_some());
        assert_eq!(
            tiles(1590),
            [None, Some(packing.space().field(framing::MARGIN))]
        );
    }
}
