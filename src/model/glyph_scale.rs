use bevy::math::Vec3;

use super::{Simulation, Time};
use crate::layout::Presence;

pub(super) const GLYPH_RATIO_GRACE: f32 = 2.5;
const MEDIAN_CAP: f32 = 2.0;
pub(super) const GLYPH_RATIO_MAX_EXEMPT: f32 = 10.0;

#[derive(Clone, Copy, Default)]
struct Repository {
    visible: bool,
    exemption: Option<Exemption>,
}

#[derive(Clone, Copy)]
struct Exemption {
    start: u64,
    last_placement: u64,
}

impl Repository {
    fn sample(&mut self, tick: u64, visible: bool, placing: bool, grace: u64) {
        if !visible {
            *self = Self::default();
        } else if placing || !self.visible {
            let episode = self.exemption.get_or_insert(Exemption {
                start: tick,
                last_placement: tick,
            });
            episode.last_placement = tick;
        } else if self
            .exemption
            .is_some_and(|episode| tick - episode.last_placement >= grace)
        {
            self.exemption = None;
        }
        self.visible = visible;
    }

    fn eligible(self, tick: u64, limit: u64) -> bool {
        self.visible
            && self
                .exemption
                .is_none_or(|episode| tick - episode.start >= limit)
    }
}

#[derive(Default)]
pub(crate) struct GlyphScale {
    repositories: Vec<Repository>,
    tick: Option<u64>,
    maximum: f32,
    eye_height: f32,
    glyph_height: f32,
}

impl GlyphScale {
    pub(crate) fn sample(&mut self, sim: &Simulation) {
        let tick = sim.state.tick;
        if self.tick == Some(tick) {
            return;
        }
        if self.tick.is_some_and(|previous| tick < previous) {
            *self = Self::default();
        }
        self.tick = Some(tick);
        let layout = sim.layout();
        self.repositories
            .resize(layout.repositories.len(), Repository::default());
        let grace = Time::seconds(GLYPH_RATIO_GRACE).ticks(true);
        let tile_tick = sim.clock.rows(tick).0;
        for (repo, (state, region)) in self
            .repositories
            .iter_mut()
            .zip(&layout.repositories)
            .enumerate()
        {
            let placing = sim
                .births
                .iter()
                .any(|&(birth, ready, _)| birth == repo && tick <= ready)
                || sim.packing.exchanging(tile_tick, repo);
            state.sample(tick, region.tile.is_some(), placing, grace);
        }
        let mut scales = vec![(0.0, 0); self.repositories.len()];
        for (_, file) in layout.files() {
            let dir = layout.dir(file.dir);
            if file.state != Presence::Leaving
                && self.settled(dir.repository)
                && dir.scale > 0.0
            {
                let (scale, files) = &mut scales[dir.repository];
                *scale = dir.scale;
                *files += 1;
            }
        }
        let median = file_weighted_median(&mut scales);
        let (focus, distance) = sim.world_view();
        self.eye_height = sim.field_space().to_planner(focus + Vec3::Y * distance).y;
        self.glyph_height = sim.theme().glyph_transform().translation.y;
        self.maximum = if let Some(median) = median {
            // A larger glyph sits higher in the overview perspective.
            MEDIAN_CAP * median * self.eye_height
                / (self.eye_height + (MEDIAN_CAP - 1.0) * self.glyph_height * median)
        } else {
            f32::INFINITY
        };
    }

    pub(crate) fn settled(&self, repository: usize) -> bool {
        self.repositories.get(repository).is_some_and(|state| {
            state.eligible(
                self.tick.unwrap_or(0),
                Time::seconds(GLYPH_RATIO_MAX_EXEMPT).ticks(true),
            )
        })
    }

    pub(crate) fn scale(&self, repository: usize, nominal: f32) -> f32 {
        if self.settled(repository) {
            nominal.min(self.maximum)
        } else {
            nominal
        }
    }

    pub(crate) fn edge_width(
        &self,
        repository: usize,
        scale: f32,
        glyph_diameter: f32,
        tile_width: f32,
    ) -> f32 {
        tile_width.min(glyph_diameter * self.scale(repository, scale))
    }

    #[cfg(test)]
    pub(super) fn overview_width(&self, scale: f32) -> f32 {
        scale / (self.eye_height - self.glyph_height * scale)
    }
}

fn file_weighted_median(scales: &mut [(f32, usize)]) -> Option<f32> {
    let files: usize = scales.iter().map(|&(_, count)| count).sum();
    let mut remaining = files.checked_sub(1)? / 2;
    scales.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    scales.iter().find_map(|&(scale, count)| {
        if count > remaining {
            Some(scale)
        } else {
            remaining -= count;
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settled_outlier_edges_use_the_same_cap_as_files() {
        let settled = Repository {
            visible: true,
            ..Default::default()
        };
        let glyphs = GlyphScale {
            repositories: vec![settled, settled],
            maximum: 2.0,
            ..Default::default()
        };
        assert_eq!(glyphs.edge_width(0, 1.0, 0.25, 1.0), 0.25);
        assert_eq!(glyphs.edge_width(1, 8.0, 0.25, 1.0), 0.5);
        assert_eq!(glyphs.edge_width(1, 8.0, 0.25, 0.1), 0.1);
    }

    #[test]
    fn a_small_outlier_does_not_anchor_the_band() {
        let mut scales = [(2.0, 20), (0.1, 1), (4.0, 30), (0.0, 0)];
        assert_eq!(file_weighted_median(&mut scales), Some(4.0));
    }

    #[test]
    fn continuous_placement_loses_its_exemption_at_the_cap() {
        let grace = Time::seconds(GLYPH_RATIO_GRACE).ticks(true);
        let cap = Time::seconds(GLYPH_RATIO_MAX_EXEMPT).ticks(true);
        let mut repo = Repository::default();
        for tick in 0..=cap {
            repo.sample(tick, true, true, grace);
            assert_eq!(repo.eligible(tick, cap), tick == cap);
        }
        repo.sample(cap + grace, true, false, grace);
        repo.sample(cap + grace + 1, true, true, grace);
        assert!(!repo.eligible(cap + grace + 1, cap));
    }
}
