use glam::Vec2;
pub(crate) const VIEWPORT: Vec2 = Vec2::new(1280.0, 720.0);
pub(crate) const MARGIN: f32 = 24.0;
pub(crate) fn field_to_world(point: Vec2) -> Vec2 {
    let tangent = (std::f32::consts::FRAC_PI_4 * 0.5).tan();
    Vec2::new(point.x * VIEWPORT.x / VIEWPORT.y, -point.y) * tangent * 56.8
}
