use bevy::prelude::*;

use crate::layout::Layout;

const MIN_EDGE_TILE_SIDE_PIXELS: f32 = 16.0;
const MIN_ROOT_PIXELS: f32 = 6.0;
const COLLAPSE_PIXELS: f32 = 32.0;
const EXPAND_PIXELS: f32 = 40.0;
const EDGE_AREA_SHARE: f32 = 0.01;
const TRANSITION_SECONDS: f32 = 0.3;

#[derive(Default)]
pub(super) struct Lod {
    seconds: Option<crate::model::Time>,
    transition_seconds: crate::model::Time,
    collapsed: Vec<bool>,
    blend: Vec<f32>,
    pub screen: Option<super::neon::Screen>,
    pub detail: Vec<f32>,
    pub edge_detail: Vec<f32>,
    pub root_width: Vec<f32>,
    pub glyph: Vec<f32>,
    pub size: Vec<f32>,
    low: Vec<Vec2>,
    high: Vec<Vec2>,
    active: Vec<bool>,
    files: Vec<usize>,
    pub glyphs: Vec<usize>,
}

impl Lod {
    pub(super) fn disable(&mut self, layout: &Layout) {
        self.edge_detail.clear();
        self.root_width.clear();
        let count = layout.dir_count();
        self.collapsed.resize(count, false);
        self.collapsed.fill(false);
        self.blend.resize(count, 0.0);
        self.blend.fill(0.0);
        self.detail.resize(count, 1.0);
        self.detail.fill(1.0);
        self.glyph.resize(count, 0.0);
        self.glyph.fill(0.0);
        self.glyphs.clear();
        self.seconds = None;
    }

    pub(super) fn expand_names(
        &mut self,
        layout: &Layout,
        names: &std::collections::BTreeSet<crate::model::Target>,
    ) {
        // Neon already expands every directory that fits its edge budget.
        if self.screen.is_some() {
            return;
        }
        for target in names {
            let mut dir = match *target {
                crate::model::Target::File(id) => layout.file(id).map(|file| file.dir),
                crate::model::Target::Dir(index) => Some(index),
            };
            while let Some(index) = dir {
                self.collapsed[index] = false;
                self.blend[index] = 0.0;
                dir = layout.dir(index).parent;
            }
        }
        self.glyphs.clear();
        for index in 0..layout.dir_count() {
            let parent = layout.dir(index).parent.map_or(1.0, |p| self.detail[p]);
            let weight =
                self.blend[index] * self.blend[index] * (3.0 - 2.0 * self.blend[index]);
            self.glyph[index] = parent * weight;
            self.detail[index] = parent * (1.0 - weight);
            if self.glyph[index] > 0.0 {
                self.glyphs.push(index);
            }
        }
    }

    pub(super) fn incoming_edge(&self, index: usize, parent: usize) -> f32 {
        self.edge_detail
            .get(index)
            .copied()
            .unwrap_or(self.detail[parent])
    }

    pub(super) fn fade_subpixel(
        &mut self,
        layout: &Layout,
        scales: &crate::model::glyph_scale::GlyphScale,
        diameter: f32,
        screen: super::neon::Screen,
    ) {
        let tile_pixels: Vec<_> = layout
            .repositories
            .iter()
            .map(|region| screen.region_projection(region))
            .collect();
        self.root_width = tile_pixels
            .iter()
            .map(|&(pixels, side, _)| {
                if side >= MIN_EDGE_TILE_SIDE_PIXELS {
                    MIN_ROOT_PIXELS / pixels
                } else {
                    0.0
                }
            })
            .collect();
        self.edge_detail.clone_from(&self.detail);
        for (index, dir) in layout.dirs() {
            let (pixels_per_unit, short_side, _) = tile_pixels[dir.repository];
            if short_side < MIN_EDGE_TILE_SIDE_PIXELS {
                self.edge_detail[index] = 0.0;
            } else if let Some(parent) = dir.parent
                && dir.has_landed_file
                && self.root_width[dir.repository] > 0.0
            {
                let length = screen
                    .edge_length(layout.dir(parent).position, dir.position)
                    * self.edge_detail[index];
                let floor = (MIN_ROOT_PIXELS - length).max(0.0) / pixels_per_unit;
                self.root_width[dir.repository] =
                    self.root_width[dir.repository].min(floor);
            }
            let pixels =
                diameter * scales.scale(dir.repository, dir.scale) * pixels_per_unit;
            if pixels < 1.0 {
                self.detail[index] = 0.0;
                self.glyph[index] = 0.0;
            }
        }
        self.glyphs.retain(|&index| self.glyph[index] > 0.0);
    }

    #[cfg(test)]
    pub(super) fn sample(&mut self, layout: &Layout, seconds: f32, view: View) {
        let seconds = crate::model::Time::seconds(seconds);
        self.sample_clocks(layout, seconds, seconds, view, 1.0);
    }

    pub(super) fn sample_clocks(
        &mut self,
        layout: &Layout,
        seconds: crate::model::Time,
        transition_seconds: crate::model::Time,
        view: View,
        field_scale: f32,
    ) {
        let hidden = self
            .screen
            .map(|screen| crowded_edges(layout, screen, field_scale));
        let reset = self.seconds.is_none_or(|previous| seconds < previous);
        let dt = (transition_seconds - self.transition_seconds).max(0.0);
        self.seconds = Some(seconds);
        self.transition_seconds = transition_seconds;
        self.edge_detail.clear();
        self.root_width.clear();
        let count = layout.dir_count();
        if reset {
            self.collapsed.clear();
            self.blend.clear();
        }
        self.collapsed.resize(count, false);
        self.blend.resize(count, 0.0);
        self.detail.resize(count, 1.0);
        self.glyph.resize(count, 0.0);
        self.size.resize(count, 1.0);
        self.low.resize(count, Vec2::ZERO);
        self.low.fill(Vec2::splat(f32::INFINITY));
        self.high.resize(count, Vec2::ZERO);
        self.high.fill(Vec2::splat(f32::NEG_INFINITY));
        self.active.resize(count, false);
        self.active.fill(false);
        self.files.resize(count, 0);
        self.files.fill(0);
        self.glyphs.clear();
        let (low, high, active, files) = (
            &mut self.low,
            &mut self.high,
            &mut self.active,
            &mut self.files,
        );
        for (_, file) in layout.files() {
            low[file.dir] = low[file.dir].min(file.position - Vec2::splat(0.4));
            high[file.dir] = high[file.dir].max(file.position + Vec2::splat(0.4));
            files[file.dir] += 1;
        }
        for index in (0..count).rev() {
            let dir = layout.dir(index);
            active[index] |= dir.touch_age <= 2.5;
            if dir.live {
                low[index] = low[index].min(dir.position - Vec2::splat(0.4));
                high[index] = high[index].max(dir.position + Vec2::splat(0.4));
            }
            if let Some(parent) = dir.parent {
                low[parent] = low[parent].min(low[index]);
                high[parent] = high[parent].max(high[index]);
                active[parent] |= active[index];
                files[parent] += files[index];
            }
        }
        for index in 0..count {
            let dir = layout.dir(index);
            let pixels = view.footprint(low[index], high[index]);
            let small = dir.live
                && index != 0
                && files[index] > 1
                && !active[index]
                && pixels
                    < if self.collapsed[index] {
                        EXPAND_PIXELS
                    } else {
                        COLLAPSE_PIXELS
                    };
            self.collapsed[index] =
                hidden.as_ref().map_or(small, |hidden| hidden[index]);
            let target = if self.collapsed[index] { 1.0 } else { 0.0 };
            self.blend[index] = if reset {
                target
            } else {
                self.blend[index]
                    + (target - self.blend[index])
                        .clamp(-dt / TRANSITION_SECONDS, dt / TRANSITION_SECONDS)
            };
            let parent_detail = dir.parent.map_or(1.0, |parent| self.detail[parent]);
            let weight =
                self.blend[index] * self.blend[index] * (3.0 - 2.0 * self.blend[index]);
            self.glyph[index] = parent_detail * weight;
            if self.glyph[index] > 0.0 {
                self.glyphs.push(index);
            }
            self.detail[index] = parent_detail * (1.0 - weight);
            self.size[index] = dir.scale;
        }
    }
}

fn crowded_edges(
    layout: &Layout,
    screen: super::neon::Screen,
    field_scale: f32,
) -> Vec<bool> {
    let mut tiles: Vec<_> = layout
        .repositories
        .iter()
        .map(|region| {
            let (pixels, _, area) = screen.region_projection(region);
            let width = (super::neon::nominal_width(region, field_scale) * pixels)
                .max(super::neon::EDGE_FLOOR_PIXELS);
            (area * EDGE_AREA_SHARE / width, 0_u32)
        })
        .collect();
    let mut edges: Vec<_> = layout
        .dirs()
        .filter_map(|(index, dir)| {
            Some((
                dir.depth,
                index,
                dir.parent.filter(|_| dir.has_landed_file)?,
            ))
        })
        .collect();
    // Interleave siblings in stable index order when only part of a level fits.
    edges.sort_unstable_by_key(|&(depth, index, _)| (depth, index.reverse_bits()));
    let mut hidden = vec![false; layout.dir_count()];
    for (_, index, parent) in edges {
        let dir = layout.dir(index);
        let (remaining, drawn) = &mut tiles[dir.repository];
        let length = screen.edge_length(layout.dir(parent).position, dir.position);
        hidden[index] = hidden[parent] || (*drawn >= 4 && length > *remaining);
        if !hidden[index] {
            *remaining = (*remaining - length).max(0.0);
            *drawn += u32::from(length > 0.0);
        }
    }
    hidden
}

#[derive(Clone, Copy)]
pub(super) struct View {
    pub eye: Vec3,
    pub focus: Vec3,
    pub height: f32,
    pub fov: f32,
}

impl View {
    fn footprint(self, low: Vec2, high: Vec2) -> f32 {
        if !low.is_finite() || !high.is_finite() {
            return f32::INFINITY;
        }
        let forward = (self.focus - self.eye).normalize();
        let center = (low + high) * 0.5;
        let radius = (high - low).length() * 0.5;
        let depth = (Vec3::new(center.x, 0.0, center.y) - self.eye).dot(forward);
        if depth - radius <= 0.5 {
            return f32::INFINITY;
        }
        radius * self.height / (depth * (self.fov * 0.5).tan())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(distance: f32) -> View {
        View {
            eye: Vec3::new(0.0, distance, distance),
            focus: Vec3::ZERO,
            height: 720.0,
            fov: std::f32::consts::FRAC_PI_4,
        }
    }

    fn screen(view: View) -> super::super::neon::Screen {
        super::super::neon::Screen::perspective(
            view.eye,
            view.focus,
            view.fov,
            Vec2::splat(view.height * 0.5),
        )
    }

    fn layout() -> Layout {
        let mut layout = Layout::planned_paths(&["a/b/one.rs", "a/b/two.rs"], 0);
        layout.add("a/b/one.rs", 0.0, 0);
        layout.add("a/b/two.rs", 0.0, 0);
        layout.settle(120, 1.0 / 60.0);
        layout.repositories = layout
            .region_sample(&[true])
            .regions(&["tile".into()], crate::theme::Theme::neon().geometry())
            .0;
        layout.repositories[0].low = Vec2::splat(-2.0);
        layout.repositories[0].high = Vec2::splat(2.0);
        layout
    }

    #[test]
    fn a_visible_tile_with_subpixel_contents_keeps_its_root() {
        let mut flat = Layout::planned_paths(&["one.rs"], 0);
        flat.add("one.rs", 0.0, 0);
        flat.repositories = layout().repositories;
        let tile = &mut flat.repositories[0];
        tile.tile = Some(crate::layout::packing::Tile::viewport());
        tile.low = Vec2::splat(-0.01);
        tile.high = Vec2::splat(0.01);
        let mut lod = Lod::default();
        lod.disable(&flat);
        lod.fade_subpixel(&flat, &default(), 0.001, screen(view(80.0)));
        assert_eq!(lod.detail, [0.0]);
        assert!(lod.root_width[0] > 0.0);
    }

    #[test]
    fn dense_edges_fade_from_the_leaves_while_sparse_edges_stay_open() {
        let paths = [
            "a/b/1.rs",
            "a/b/c/2.rs",
            "a/b/d/3.rs",
            "a/b/e/4.rs",
            "a/b/f/5.rs",
        ];
        let mut layout = Layout::planned_paths(&paths, 0);
        for path in paths {
            layout.add(path, 0.0, 0);
        }
        layout.settle(120, 1.0 / 60.0);
        layout.repositories = layout
            .region_sample(&[true])
            .regions(&["tile".into()], crate::theme::Theme::neon().geometry())
            .0;
        let view = View {
            eye: Vec3::Y * 80.0,
            ..view(80.0)
        };
        let mut lod = Lod {
            screen: Some(screen(view)),
            ..default()
        };
        layout.repositories[0].low = Vec2::splat(-1.0);
        layout.repositories[0].high = Vec2::splat(1.0);
        layout.repositories[0].tile = Some(crate::layout::packing::Tile::viewport());
        lod.sample(&layout, 0.0, view);
        assert_eq!(lod.detail, vec![1.0; layout.dir_count()]);

        layout.repositories[0].tile = None;
        lod.sample(&layout, 0.15, view);
        assert!(
            lod.detail
                .iter()
                .any(|&weight| weight > 0.0 && weight < 1.0)
        );
        lod.sample(&layout, 0.31, view);
        assert_eq!(lod.detail[..3], [1.0; 3]);
        assert_eq!(lod.glyphs.len(), 2);
        assert!(lod.glyphs.iter().all(|&i| layout.dir(i).depth == 3));
    }

    #[test]
    fn subpixel_glyphs_keep_edges_from_a_sixteen_pixel_short_side() {
        let mut layout = layout();
        let mut lod = Lod::default();
        let screen = super::super::neon::Screen {
            clip: Mat4::from_cols(Vec4::X, Vec4::Z, Vec4::Y, Vec4::W),
            half_viewport: Vec2::splat(256.0),
        };
        let scales = crate::model::glyph_scale::GlyphScale::default();
        for (width, height, yaw, expected_edge) in [
            (48.0, 15.0, 0.0, 0.0),
            (15.0, 48.0, 0.0, 0.0),
            (48.0, 16.0, 0.0, 1.0),
            (4.0, 200.0, std::f32::consts::FRAC_PI_4, 0.0),
            (20.0, 200.0, std::f32::consts::FRAC_PI_4, 1.0),
        ] {
            let screen = super::super::neon::Screen {
                clip: screen.clip * Mat4::from_rotation_y(yaw),
                ..screen
            };
            layout.repositories[0].low = Vec2::ZERO;
            layout.repositories[0].high =
                Vec2::new(width, height) / screen.half_viewport;
            lod.disable(&layout);
            lod.fade_subpixel(&layout, &scales, 0.001, screen);
            assert_eq!(lod.edge_detail, vec![expected_edge; layout.dir_count()]);
            assert!(lod.detail.iter().all(|&detail| detail == 0.0));
        }
    }

    #[test]
    fn subpixel_glyphs_hide_at_all_depths_as_the_camera_moves() {
        let layout = layout();
        let scales = crate::model::glyph_scale::GlyphScale::default();
        let focus = Vec3::ZERO;
        for (direction, height) in [
            (Vec3::Y, 720.0),
            (Vec3::new(1.0, 1.0, 0.0).normalize(), 1080.0),
        ] {
            let mut lod = Lod::default();
            for (pixels, expected) in [(0.75, 0.0), (1.5, 1.0), (2.1, 1.0)] {
                lod.disable(&layout);
                lod.glyph.fill(1.0);
                let diameter = 0.48;
                let fov = std::f32::consts::FRAC_PI_4;
                let distance = diameter * layout.dir(0).scale * height
                    / (2.0 * (fov * 0.5).tan() * pixels);
                lod.fade_subpixel(
                    &layout,
                    &scales,
                    diameter,
                    screen(View {
                        eye: focus + direction * distance,
                        focus,
                        height,
                        fov,
                    }),
                );
                assert!(
                    lod.detail
                        .iter()
                        .chain(&lod.glyph)
                        .all(|&weight| (weight - expected).abs() < 1e-5)
                );
            }
        }
    }

    #[test]
    fn an_oblique_tile_keeps_detail_when_only_the_near_side_is_legible() {
        let mut layout = layout();
        layout.repositories[0].low = Vec2::splat(-40.0);
        layout.repositories[0].high = Vec2::splat(40.0);
        let mut lod = Lod::default();
        lod.disable(&layout);
        let view = View {
            eye: Vec3::new(0.0, 10.0, 60.0),
            focus: Vec3::ZERO,
            height: 100.0,
            fov: std::f32::consts::FRAC_PI_2,
        };
        // At the centre the diameter projects to 0.82 px, at the near side to over 2 px.
        lod.fade_subpixel(
            &layout,
            &crate::model::glyph_scale::GlyphScale::default(),
            1.0 / layout.dir(0).scale,
            screen(view),
        );
        assert!(lod.detail.iter().all(|&detail| detail > 0.0));
    }

    #[test]
    fn an_offscreen_near_corner_does_not_keep_subpixel_glyphs_visible() {
        let mut layout = layout();
        layout.repositories[0].low = Vec2::new(30.0, -60.0);
        layout.repositories[0].high = Vec2::new(40.0, -5.0);
        let mut lod = Lod::default();
        lod.disable(&layout);
        let eye = Vec3::Y * 2.0;
        let view = View {
            eye,
            focus: eye - Vec3::Z,
            height: 100.0,
            fov: std::f32::consts::FRAC_PI_2,
        };
        // Half a world unit spans 5 px at depth 5, but only 0.83 px at the visible depth of 30.
        lod.fade_subpixel(
            &layout,
            &crate::model::glyph_scale::GlyphScale::default(),
            0.5 / layout.dir(0).scale,
            screen(view),
        );
        assert!(lod.detail.iter().all(|&detail| detail == 0.0));
    }

    #[test]
    fn projection_uses_pixels_and_expands_near_the_camera() {
        let low = Vec2::splat(-1.0);
        let high = Vec2::splat(1.0);
        assert!(view(1000.0).footprint(low, high) < COLLAPSE_PIXELS);
        assert!(view(3.0).footprint(low, high) > EXPAND_PIXELS);
        assert!(view(0.1).footprint(low, high).is_infinite());
        let mut doubled = view(1000.0);
        doubled.height *= 2.0;
        assert_eq!(
            doubled.footprint(low, high),
            2.0 * view(1000.0).footprint(low, high)
        );
    }

    #[test]
    fn nested_collapse_has_one_glyph() {
        let layout = layout();
        let mut lod = Lod::default();
        lod.sample(&layout, 0.0, view(10000.0));
        assert_eq!(lod.glyph.iter().sum::<f32>(), 1.0);
        assert_eq!(lod.detail[0], 1.0);
        assert_eq!(*lod.detail.last().unwrap(), 0.0);
    }

    #[test]
    fn zoom_transition_uses_playback_time_and_repeated_capture_is_idempotent() {
        let layout = layout();
        let mut lod = Lod::default();
        lod.sample(&layout, 0.0, view(10000.0));
        lod.sample(&layout, 0.15, view(1.0));
        let half = lod.detail.clone();
        assert!(half[1] > 0.0 && half[1] < 1.0);
        lod.sample(&layout, 0.15, view(1.0));
        assert_eq!(half, lod.detail);
        lod.sample(&layout, 0.31, view(1.0));
        assert_eq!(lod.detail, vec![1.0; lod.detail.len()]);
        lod.sample(&layout, 0.0, view(10000.0));
        assert_eq!(lod.glyph.iter().sum::<f32>(), 1.0);
    }

    #[test]
    fn activity_expands_ancestors() {
        let mut layout = layout();
        let mut lod = Lod::default();
        lod.sample(&layout, 0.0, view(10000.0));
        let id = layout.touch("a/b/one.rs", 0);
        layout.heat(id, 0.12 + 0.08 * 2.0_f32.ln());
        assert!(layout.file(id).unwrap().heat < 0.2);
        lod.sample(&layout, 0.31, view(10000.0));
        assert_eq!(lod.detail, vec![1.0; lod.detail.len()]);
        layout.heat(id, 1.0);
        for _ in 0..200 {
            layout.begin_tick(1.0 / 60.0, 3.0, crate::layout::FileMotion::Advance);
        }
        assert!(layout.file(id).unwrap().heat > 0.2);
        lod.sample(&layout, 3.64, view(10000.0));
        assert_eq!(lod.glyph.iter().sum::<f32>(), 1.0);
    }

    #[test]
    fn directory_activity_outlives_deleted_and_renamed_files() {
        for change in ["delete", "rename", "modify"] {
            let mut layout = Layout::planned_paths(
                &["a/b/one.rs", "a/b/two.rs", "a/b/three.rs", "other/one.rs"],
                0,
            );
            layout.add("a/b/one.rs", 0.0, 0);
            layout.add("a/b/two.rs", 0.0, 0);
            layout.add("a/b/three.rs", 0.0, 0);
            layout.settle(120, 1.0 / 60.0);
            let initial = layout.clone();
            let mut lod = Lod::default();
            lod.sample(&layout, 0.0, view(10000.0));
            assert!(lod.collapsed[1]);
            let id = match change {
                "delete" => layout.remove("a/b/one.rs", 0.6, 0).unwrap(),
                "rename" => layout.rename("a/b/one.rs", "other/one.rs", 0),
                _ => layout.touch("a/b/one.rs", 0),
            };
            for tick in 1_u16..=10 {
                layout.begin_tick(0.25, 3.0, crate::layout::FileMotion::Advance);
                layout.step(0.25);
                let seconds = f32::from(tick) * 0.25;
                lod.sample(&layout, seconds, view(10000.0));
                assert!(!lod.collapsed[1], "{change} at {seconds}");
                assert!(!lod.collapsed[2], "{change} at {seconds}");
                let detail = lod.detail.clone();
                lod.sample(&layout, seconds, view(10000.0));
                assert_eq!(lod.detail, detail);
                if change == "delete" && tick >= 9 {
                    assert!(layout.file(id).is_none());
                }
            }
            layout.begin_tick(0.5, 3.0, crate::layout::FileMotion::Advance);
            layout.step(0.5);
            lod.sample(&layout, 3.0, view(10000.0));
            assert!(lod.collapsed[1]);
            assert!(lod.collapsed[2]);
            lod.sample(&initial, 0.0, view(10000.0));
            let mut fresh = Lod::default();
            fresh.sample(&initial, 0.0, view(10000.0));
            assert_eq!(lod.detail, fresh.detail);
            assert_eq!(lod.glyph, fresh.glyph);
        }
    }

    #[test]
    fn preview_transition_ignores_playback_speed() {
        let layout = layout();
        for speed in [0.125, 8.0] {
            let mut lod = Lod::default();
            let clocks = |seconds| crate::model::Time::seconds(seconds);
            lod.sample_clocks(&layout, clocks(0.0), clocks(0.0), view(10000.0), 1.0);
            lod.sample_clocks(
                &layout,
                clocks(0.15 * speed),
                clocks(0.15),
                view(1.0),
                1.0,
            );
            assert_eq!(lod.detail[1], 0.5);
            lod.sample_clocks(
                &layout,
                clocks(0.3 * speed),
                clocks(0.3),
                view(1.0),
                1.0,
            );
            assert_eq!(lod.detail[1], 1.0);
        }
    }

    #[test]
    fn bounding_circle_is_stable_during_orbit() {
        let camera = view(100.0);
        let expected = camera.footprint(Vec2::splat(-2.0), Vec2::splat(2.0));
        for angle in [0.2, 0.7, 1.4, 2.5] {
            let rotated = View {
                eye: Quat::from_rotation_y(angle) * camera.eye,
                ..camera
            };
            assert!(
                (rotated.footprint(Vec2::splat(-2.0), Vec2::splat(2.0)) - expected)
                    .abs()
                    < 0.001
            );
        }
    }

    #[test]
    fn hysteresis_keeps_the_previous_decision_inside_the_band() {
        let layout = layout();
        let mut lod = Lod::default();
        let mut camera = view(10000.0);
        lod.sample(&layout, 0.0, camera);
        let bounds = (lod.low[1], lod.high[1]);
        camera.height *= 36.0 / camera.footprint(bounds.0, bounds.1);
        lod.sample(&layout, 0.4, camera);
        assert!(lod.collapsed[1]);
        camera.height *= 2.0;
        lod.sample(&layout, 0.8, camera);
        assert!(!lod.collapsed[1]);
        camera.height *= 0.5;
        lod.sample(&layout, 1.2, camera);
        assert!(!lod.collapsed[1]);
    }
}
