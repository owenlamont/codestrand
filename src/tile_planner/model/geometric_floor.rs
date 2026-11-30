use glam::Vec2;

use crate::tile_planner::layout::packing::{MIN_TILE_SIDE_PX, Tile, minimum_tile_span};

use super::framing;

pub(crate) fn minimum_area_anywhere() -> f32 {
    MIN_TILE_SIDE_PX.powi(2) / framing::VIEWPORT.element_product()
}

pub(crate) fn minimum_area(tile: Tile, field: Tile) -> f32 {
    let square = MIN_TILE_SIDE_PX * MIN_TILE_SIDE_PX;
    let spanning = (tile.low - field.low).abs().cmple(Vec2::splat(1e-5))
        & (tile.high - field.high).abs().cmple(Vec2::splat(1e-5));
    let size = field.pixels();
    let pixels = match (spanning.x, spanning.y) {
        (true, false) => size.x * minimum_tile_span(size.x),
        (false, true) => size.y * minimum_tile_span(size.y),
        _ => square,
    }
    .max(square);
    pixels / framing::VIEWPORT.element_product()
}
