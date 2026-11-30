#[path = "model/framing.rs"]
pub(crate) mod framing;
#[path = "model/geometric_floor.rs"]
pub(crate) mod geometric_floor;
pub(crate) mod caption {
    pub(crate) const BOTTOM: f32 = -334.0;
    pub(crate) const TOP: f32 = 334.0;
}
pub(crate) const TICK_RATE: u32 = 60;
pub(crate) const BIRTH_TICKS: u64 = 90;
#[expect(
    clippy::cast_precision_loss,
    reason = "counts above 2^24 retain the precision of the planner's f32 geometry"
)]
pub(crate) fn count(value: usize) -> f32 {
    value as f32
}
#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
pub struct RepositoryExit {
    pub start: u64,
    pub end: u64,
}

#[cfg(test)]
pub(crate) fn assert_connected_gutters(
    gutters: impl Iterator<Item = crate::tile_planner::Tile>,
) {
    let cells: Vec<_> = gutters.map(Some).collect();
    let layout = crate::tile_planner::Layout {
        tiles: cells.clone(),
        gutters: cells,
        columns: Vec::new(),
    };
    assert!(crate::tile_planner::layout::packing::reflow::connected(
        &layout, &layout, true
    ));
}
