#[path = "model/framing.rs"]
pub(crate) mod framing;
pub(crate) mod caption {
    pub(crate) const BOTTOM: f32 = -334.0;
    pub(crate) const TOP: f32 = 334.0;
}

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
