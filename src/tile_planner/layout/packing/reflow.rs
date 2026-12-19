use super::{Space, Tile, timing};

#[path = "reflow/columns.rs"]
mod columns;
#[path = "reflow/construct.rs"]
mod construct;
#[cfg(test)]
#[path = "reflow/coverage.rs"]
mod coverage;
#[path = "reflow/endpoint.rs"]
mod endpoint;
#[path = "reflow/events.rs"]
mod events;
#[cfg(test)]
#[path = "reflow/gallery.rs"]
mod gallery;
#[path = "reflow/geometry.rs"]
mod geometry;
#[path = "reflow/insert.rs"]
mod insert;
#[path = "reflow/liquid.rs"]
mod liquid;
#[cfg(test)]
#[path = "reflow/motion_checks.rs"]
pub(crate) mod motion_checks;
#[cfg(test)]
#[path = "reflow/optimality.rs"]
mod optimality;
#[path = "reflow/order_bound.rs"]
mod order_bound;
#[path = "reflow/paced.rs"]
pub(crate) mod paced;
#[path = "reflow/pivot.rs"]
mod pivot;
#[path = "reflow/routing.rs"]
mod routing;
#[path = "reflow/search.rs"]
mod search;
#[path = "reflow/sequence.rs"]
mod sequence;
#[path = "reflow/slide.rs"]
mod slide;
#[path = "reflow/successors.rs"]
mod successors;
#[path = "reflow/swap.rs"]
mod swap;
#[path = "reflow/topology.rs"]
mod topology;
#[path = "reflow/transfer.rs"]
mod transfer;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub tiles: Vec<Option<Tile>>,
    pub gutters: Vec<Option<Tile>>,
    pub(crate) columns: Vec<columns::Column>,
    /// Per-tile head floors a motion sets, such as an insert's combined tile; empty
    /// means every head keeps the minimum side.
    pub(crate) minimum_heads: std::sync::Arc<[glam::Vec2]>,
}

fn aspect_fits(tile: Tile) -> bool {
    let size = tile.pixels();
    size.x <= 5.0 * size.y + 0.001 && size.y <= 2.0 * size.x + 0.001
}

impl Layout {
    pub(crate) fn order(&self) -> impl Iterator<Item = usize> + '_ {
        self.columns.iter().flat_map(columns::Column::members)
    }

    fn column_depth(&self) -> usize {
        self.columns
            .iter()
            .map(|column| column.members().count())
            .max()
            .unwrap_or(0)
    }

    fn same_membership(&self, other: &Self) -> bool {
        self.tiles
            .iter()
            .zip(&other.tiles)
            .all(|(a, b)| a.is_some() == b.is_some())
    }

    fn minimum_head(&self, id: usize) -> glam::Vec2 {
        self.minimum_heads
            .get(id)
            .copied()
            .unwrap_or_default()
            .max(glam::Vec2::splat(super::MIN_TILE_SIDE_PX))
    }

    fn head_fits(&self, id: usize, tile: Tile) -> bool {
        (tile.pixels() + glam::Vec2::splat(0.001))
            .cmpge(self.minimum_head(id))
            .all()
    }

    fn heads_fit(&self) -> bool {
        self.tiles
            .iter()
            .enumerate()
            .all(|(id, tile)| tile.is_none_or(|tile| self.head_fits(id, tile)))
    }

    fn settled_geometry_fits(&self) -> bool {
        self.heads_fit() && self.tiles.iter().flatten().copied().all(aspect_fits)
    }
    fn can_align_to(&self, goal: &Self) -> bool {
        self.columns == goal.columns
            && !self.aligned_columns()
            && goal.aligned_columns()
    }

    fn aligned_columns(&self) -> bool {
        self.columns.iter().all(|column| {
            let mut cells = column.members().filter_map(|id| self.gutters[id]);
            let Some(first) = cells.next() else {
                return true;
            };
            cells.all(|cell| {
                (cell.low.x - first.low.x).abs() < 1e-6
                    && (cell.high.x - first.high.x).abs() < 1e-6
            })
        })
    }

    fn retain_members(&mut self, members: &[usize]) {
        if !self.minimum_heads.is_empty() {
            self.minimum_heads =
                members.iter().map(|&id| self.minimum_head(id)).collect();
        }
        self.tiles = members.iter().map(|&id| self.tiles[id]).collect();
        self.gutters = members.iter().map(|&id| self.gutters[id]).collect();
        self.columns = Vec::new();
    }
    fn swapped(&self, a: usize, b: usize) -> Self {
        let mut to = self.clone();
        to.tiles.swap(a, b);
        to.gutters.swap(a, b);
        for column in &mut to.columns {
            for member in column.rows.iter_mut().flatten() {
                if *member == a {
                    *member = b;
                } else if *member == b {
                    *member = a;
                }
            }
        }
        to
    }

    fn heap_bytes(&self) -> u128 {
        buffer_bytes(&self.tiles)
            + buffer_bytes(&self.gutters)
            + buffer_bytes(&self.columns)
            + (self.minimum_heads.len() * std::mem::size_of::<glam::Vec2>()) as u128
            + self
                .columns
                .iter()
                .map(columns::Column::heap_bytes)
                .sum::<u128>()
    }

    fn advance_edges(&self, to: &Self, tick: usize, step: f32) -> Self {
        let mut layout = self.clone();
        let distance =
            glam::Vec2::splat(crate::tile_planner::model::count(tick) * step)
                / (crate::tile_planner::model::framing::VIEWPORT * 0.5);
        let advance = |from: glam::Vec2, to: glam::Vec2| {
            from + (to - from).clamp(-distance, distance)
        };
        let blend = |rects: &mut [Option<Tile>], target: &[Option<Tile>]| {
            for (rect, goal) in rects.iter_mut().zip(target) {
                if let (Some(rect), Some(goal)) = (rect, goal) {
                    rect.low = advance(rect.low, goal.low);
                    rect.high = advance(rect.high, goal.high);
                }
            }
        };
        blend(&mut layout.tiles, &to.tiles);
        blend(&mut layout.gutters, &to.gutters);
        layout
    }
}

fn buffer_bytes<T>(buffer: &Vec<T>) -> u128 {
    buffer.capacity() as u128 * std::mem::size_of::<T>() as u128
}

fn compatible(from: &[Option<Tile>], to: &[Option<Tile>]) -> bool {
    let pairs: Vec<_> = from
        .iter()
        .zip(to)
        .filter_map(|(&a, &b)| a.zip(b))
        .collect();
    for (i, &(a, end_a)) in pairs.iter().enumerate() {
        for &(b, end_b) in &pairs[..i] {
            // Equal-speed edge motion preserves a separating direction shared by both endpoints.
            let before = a.high.cmple(b.low);
            let after = end_a.high.cmple(end_b.low);
            let reverse_before = b.high.cmple(a.low);
            let reverse_after = end_b.high.cmple(end_a.low);
            if !((before & after) | (reverse_before & reverse_after)).any() {
                return false;
            }
        }
    }
    true
}
