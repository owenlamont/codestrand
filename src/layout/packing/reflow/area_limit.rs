use super::{Layout, Tile, retirement::rectangle_bounds};
use crate::model::geometric_floor;

const MAX_AREA_RATIO: f32 = 2.0;

pub(super) struct AreaLimits<'a> {
    before: &'a Layout,
    weights: &'a [f32],
    area: f32,
    files: f32,
    field: Option<Tile>,
}

impl<'a> AreaLimits<'a> {
    pub(super) fn new(before: &'a Layout, weights: &'a [f32]) -> Self {
        Self {
            before,
            weights,
            area: before.tiles.iter().flatten().map(|tile| tile.area()).sum(),
            files: weights.iter().sum(),
            field: rectangle_bounds(&before.tiles),
        }
    }

    fn target(&self, tile: Tile, files: f32) -> f32 {
        let ideal = self.area * files / self.files;
        self.field.map_or(ideal, |field| {
            ideal.max(geometric_floor::minimum_area(tile, field))
        })
    }

    fn ratio_limit(&self, repo: usize, files: f32) -> f32 {
        self.before.tiles[repo].map_or(MAX_AREA_RATIO, |tile| {
            MAX_AREA_RATIO.max(tile.area() / self.target(tile, files))
        })
    }

    pub(super) fn area_limit(&self, repo: usize) -> Option<f32> {
        let files = *self.weights.get(repo)?;
        let tile = self.before.tiles[repo].filter(|_| files > 0.0)?;
        Some(self.ratio_limit(repo, files) * self.target(tile, files))
    }

    pub(super) fn allows(&self, to: &Layout) -> bool {
        self.before
            .tiles
            .iter()
            .zip(&to.tiles)
            .zip(self.weights)
            .enumerate()
            .all(|(repo, ((before, after), &files))| {
                files <= 0.0
                    || before == after
                    || after.is_none_or(|tile| {
                        tile.area()
                            <= self.ratio_limit(repo, files) * self.target(tile, files)
                                + 1e-6
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::math::Vec2;

    #[test]
    fn a_move_cannot_increase_an_existing_oversized_share() {
        let layout = |seam| {
            let tiles = vec![
                Some(Tile {
                    low: Vec2::new(0.0, 0.0),
                    high: Vec2::new(seam, 0.2),
                }),
                Some(Tile {
                    low: Vec2::new(seam, 0.0),
                    high: Vec2::new(1.0, 0.2),
                }),
            ];
            Layout {
                gutters: tiles.clone(),
                tiles,
            }
        };
        let weights = [4.0, 96.0];
        let oversized = layout(0.2);
        let limits = AreaLimits::new(&oversized, &weights);
        assert!(limits.allows(&layout(0.18)));
        assert!(!limits.allows(&layout(0.22)));

        let compact = layout(0.04);
        let limits = AreaLimits::new(&compact, &weights);
        assert!(limits.allows(&layout(weights[0] / 100.0 * MAX_AREA_RATIO)));
        assert!(!limits.allows(&layout(weights[0] / 100.0 * MAX_AREA_RATIO + 0.02)));
    }
}
