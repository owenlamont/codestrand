//! Draws one repository's tree: directories at sites, their files on slots round them.
mod arrange;
mod cells;
mod geometry;
mod minimise;
mod optimise;

pub(crate) use arrange::Search;
pub(in crate::layout) use arrange::{Arrangement, Branches};
use glam::Vec2;
use std::time::Instant;

const PITCH: f32 = 0.69;
const HALF: f32 = super::super::GLYPH_HALF;
const NODE: f32 = super::super::NODE_RADIUS;
pub(in crate::layout) const EDGE_MARGIN: f32 = 0.1 * PITCH;

pub(in crate::layout) fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|end| Instant::now() >= end)
}

/// Where a directory without a drawing puts the file in `slot`.
pub(in crate::layout) fn offset(slot: usize) -> Vec2 {
    cells::lattice(slot).as_vec2() * PITCH
}

/// The radius, in slots, of a disc that stands in for `files` files.
fn radius(files: usize) -> f64 {
    if files == 0 {
        0.72
    } else {
        0.56 * geometry::count(files).sqrt() + 0.77
    }
}
