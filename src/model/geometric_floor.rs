use bevy::math::Vec2;

use crate::layout::packing::{MIN_TILE_SIDE_PX, Tile, minimum_tile_span};

use super::framing;

#[cfg(test)]
pub(super) fn bounds(tiles: impl Iterator<Item = Tile>) -> Tile {
    tiles.fold(
        Tile {
            low: Vec2::splat(f32::INFINITY),
            high: Vec2::splat(f32::NEG_INFINITY),
        },
        |field, tile| Tile {
            low: field.low.min(tile.low),
            high: field.high.max(tile.high),
        },
    )
}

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

#[cfg(test)]
pub(crate) fn bound(ideal: f32, actual: f32, floor: f32) -> bool {
    ideal < floor && (actual / floor - 1.0).abs() <= 5e-4
}
