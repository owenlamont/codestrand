use std::{cell::RefCell, collections::HashMap};

use bevy::math::{Rect, Vec2};
use parley::{
    FontContext, FontFamily, Layout, LayoutContext, StyleProperty, TextWrapMode,
    fontique::{Collection, CollectionOptions, SourceCache},
};

pub(super) fn scale(active: usize) -> f32 {
    (1.0 / (1.0 + super::count(active.saturating_sub(3)) * 0.035).sqrt()).max(0.72)
}

use crate::display_name::columns;

/// `text` cut to at most `limit` display columns, ending in `…`, without splitting a
/// grapheme cluster.
pub(super) fn elide(text: &str, limit: usize) -> String {
    if columns(text) <= limit {
        return text.to_owned();
    }
    let mut kept = String::new();
    let mut used = 0;
    for cluster in unicode_segmentation::UnicodeSegmentation::graphemes(text, true) {
        used += columns(cluster);
        if used >= limit {
            break;
        }
        kept.push_str(cluster);
    }
    kept.push('…');
    kept
}

const LABEL_FONT_SIZE: f32 = 14.0;
const WIDTH_CACHE_ENTRIES: usize = 4096;
const MAX_CACHED_LABEL_BYTES: usize = 1024;

thread_local! {
    static LABEL_WIDTHS: RefCell<LabelWidths> = RefCell::new(LabelWidths::new());
}

struct LabelWidths {
    fonts: FontContext,
    layout: LayoutContext<()>,
    widths: HashMap<String, f32>,
}

impl LabelWidths {
    fn new() -> Self {
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        });
        for bytes in [
            include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf").as_slice(),
            include_bytes!("../../assets/fonts/ShareTechMono-Regular.ttf").as_slice(),
            include_bytes!("../../assets/fonts/Fraunces[SOFT,WONK,opsz,wght].ttf")
                .as_slice(),
        ] {
            collection.register_fonts(bytes.to_vec().into(), None);
        }
        Self {
            fonts: FontContext {
                collection,
                source_cache: SourceCache::default(),
            },
            layout: LayoutContext::new(),
            widths: HashMap::new(),
        }
    }

    fn width(&mut self, text: &str) -> f32 {
        if let Some(&width) = self.widths.get(text) {
            return width;
        }
        let upper = text.to_uppercase();
        // Bevy's default Fira Mono is 8.4 px per glyph at the label font size.
        let mut width = 8.6 * super::count(columns(text).max(columns(&upper)));
        for text in [text, &upper] {
            for family in [
                "Fraunces, IBM Plex Mono",
                "Share Tech Mono, IBM Plex Mono",
                "IBM Plex Mono",
            ] {
                let mut builder =
                    self.layout.ranged_builder(&mut self.fonts, text, 1.0, true);
                builder
                    .push_default(StyleProperty::FontFamily(FontFamily::from(family)));
                builder.push_default(StyleProperty::FontSize(LABEL_FONT_SIZE));
                builder.push_default(StyleProperty::TextWrapMode(TextWrapMode::NoWrap));
                let mut layout: Layout<()> = builder.build(text);
                layout.break_all_lines(None);
                width = width.max(layout.full_width());
            }
        }
        let width = width.ceil();
        if text.len() <= MAX_CACHED_LABEL_BYTES {
            if self.widths.len() == WIDTH_CACHE_ENTRIES {
                self.widths.clear();
            }
            self.widths.insert(text.to_owned(), width);
        }
        width
    }
}

/// Bounds every bundled theme font, including the upper-case form used by small caps.
pub(crate) fn rect(point: Vec2, text: &str, scale: f32, height: f32) -> Rect {
    let width = LABEL_WIDTHS.with_borrow_mut(|widths| widths.width(text));
    Rect::from_corners(point, point + Vec2::new(width + 10.0, height + 4.0) * scale)
}

pub(super) fn top_left_rect(point: Vec2, text: &str, scale: f32, height: f32) -> Rect {
    let size = rect(Vec2::ZERO, text, scale, height).size();
    Rect::from_corners(point - Vec2::Y * size.y, point + Vec2::X * size.x)
}

#[derive(Clone, Debug, Default)]
pub(super) struct Visibility {
    pub joint_exhausted: bool,
    pub joint_clear: bool,
    pub opacity: f32,
    pub visible: bool,
    pub placement: Option<Placement>,
    pub full_clear_since: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Placement {
    pub point: Vec2,
    pub body: Vec2,
    pub angle: f32,
    pub angular_velocity: f32,
    pub commit: usize,
    pub text: String,
    pub scale: f32,
    pub motion: Motion,
}

impl Placement {
    pub(super) fn bounds(&self, label_height: f32) -> Rect {
        top_left_rect(self.point, &self.text, self.scale, label_height)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Motion {
    pub goal: f32,
    pub pending: Option<(u8, u64)>,
    pub direction: i8,
    pub reversal: Option<u64>,
}

impl super::State {
    pub(super) fn place_names(
        &mut self,
        dt: f32,
        travel: &super::travel::Plan,
        texts: &[Rect],
    ) {
        #[cfg(test)]
        if super::slots::name_oracle::place_checked(self, dt, travel, texts) {
            return;
        }
        self.place_slot_names(dt, travel, texts);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contributor_with_255_combining_marks_displays_an_ellipsis() {
        let name = format!("a{}", "\u{301}".repeat(255));
        let mut sim = simulation();
        sim.advance_to(180, 60);
        let avatar = &mut sim.state.avatars[0];
        avatar.rename(&name);
        assert!(
            rect(Vec2::ZERO, &avatar.display_name, 1.0, 20.0)
                .width()
                .is_finite()
        );
        assert_eq!(avatar.display_name, "…");
        assert_eq!(avatar.name, name);
    }

    fn simulation() -> super::super::Simulation {
        let events = (0..24)
            .map(|index| {
                let mut event = crate::timeline::synthetic().remove(0);
                event.author.name = format!("Contributor {index}").into_bytes();
                event.author.email = format!("author{index}@example.org").into_bytes();
                event.seconds = index;
                event
            })
            .collect();
        super::super::Simulation::new(
            events,
            &super::super::Options {
                max_idle_seconds: 0.05,
                ..Default::default()
            },
            &crate::theme::Theme::neon(),
            &crate::contributors::Mappings::default(),
        )
    }

    #[test]
    fn small_persistent_name_overlaps_clear_at_the_normal_turning_speed() {
        let mut sim = simulation();
        sim.advance_to(180, 60);
        sim.state.avatars.truncate(2);
        sim.state.pulses.clear();
        let scale = crate::model::LabelKind::Avatar.font_scale();
        let size =
            rect(Vec2::ZERO, "Contributor 0", scale, sim.theme().label_height).size();
        let distance = sim.state.avatar_radius() + 4.0 / 3.0;
        for (index, avatar) in sim.state.avatars.iter_mut().enumerate() {
            let body =
                Vec2::new((super::super::count(index) - 0.5) * size.x * 0.9, 280.0);
            avatar.position = super::super::slots::world(body);
            avatar.rename(&format!("Contributor {index}"));
            avatar.presence = 1.0;
            let angle = std::f32::consts::FRAC_PI_2;
            let bounds =
                super::super::slots::labels::tangent_rect(body, size, distance, angle);
            avatar.name_visibility.placement = Some(Placement {
                point: Vec2::new(bounds.min.x, bounds.max.y),
                body,
                angle,
                angular_velocity: 0.0,
                commit: 0,
                text: avatar.display_name.clone(),
                scale,
                motion: Motion {
                    goal: angle,
                    ..Default::default()
                },
            });
        }
        let travel = super::super::travel::Plan::default();
        for _ in 0..300 {
            let angles: Vec<_> = sim
                .state
                .avatars
                .iter()
                .map(|a| a.name_visibility.placement.as_ref().unwrap().angle)
                .collect();
            sim.state.tick += 1;
            sim.state.place_names(1.0 / 60.0, &travel, &[]);
            for (avatar, angle) in sim.state.avatars.iter().zip(angles) {
                assert!(
                    (avatar.name_visibility.placement.as_ref().unwrap().angle - angle)
                        .abs()
                        <= 30.0_f32.to_radians() / 60.0 + 1e-6
                );
            }
        }
        let bounds: Vec<_> = sim
            .state
            .avatars
            .iter()
            .map(|a| {
                super::super::occlusion::label_bounds(&sim, &sim.state.avatar_label(a))
            })
            .collect();
        assert!(
            bounds[0].intersect(bounds[1]).is_empty(),
            "persistent overlap: {bounds:?}"
        );
    }

    #[test]
    fn crowded_long_names_elide_only_after_full_names_cannot_fit() {
        let mut sim = simulation();
        sim.advance_to(180, 60);
        sim.state.avatars.truncate(7);
        sim.state.pulses.clear();
        for (index, avatar) in sim.state.avatars.iter_mut().enumerate() {
            avatar.position = super::super::slots::world(Vec2::new(
                -400.0 + super::super::count(index) * 160.0,
                300.0,
            ));
            avatar.rename(&format!("Contributor {index} {}", "long name ".repeat(20)));
            avatar.presence = 1.0;
            avatar.name_visibility.placement = None;
        }
        let quiet = sim.state.avatars.last_mut().unwrap();
        quiet.rename("Uncrowded contributor");
        quiet.position = super::super::slots::world(Vec2::new(0.0, -200.0));
        sim.state.place_names(1.0 / 60.0, &sim.travel, &[]);
        let names: Vec<_> = sim
            .state
            .avatars
            .iter()
            .map(|a| sim.state.avatar_label(a))
            .collect();
        assert!(names.iter().any(|l| l.text.contains('…')));
        assert_eq!(names.last().unwrap().text, "Uncrowded contributor");
        let rectangles: Vec<_> = names
            .iter()
            .map(|l| super::super::occlusion::label_bounds(&sim, l))
            .collect();
        for (index, rect) in rectangles.iter().enumerate() {
            assert_eq!(super::super::caption::outside(*rect, 0.0), 0.0);
            assert!(
                rectangles[..index]
                    .iter()
                    .all(|other| rect.intersect(*other).is_empty())
            );
        }
        sim.state.place_names(1.0 / 60.0, &sim.travel, &[]);
        assert_eq!(
            names.iter().map(|l| &l.text).collect::<Vec<_>>(),
            sim.state
                .avatars
                .iter()
                .map(|a| &a.name_visibility.placement.as_ref().unwrap().text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn every_visible_avatar_keeps_a_label_when_crowded() {
        let mut sim = simulation();
        for frame in 0..300 {
            sim.advance_to(frame, 60);
            for avatar in sim.avatars().iter().filter(|a| a.presence > 0.0) {
                let label = sim.state.avatar_label(avatar);
                assert!(label.opacity > 0.0 && !label.text.is_empty());
            }
        }
    }
    #[test]
    fn crowd_state_replays_at_different_frame_rates_and_after_rewind() {
        let mut sim = simulation();
        sim.advance_to(90, 30);
        let snapshot = |sim: &super::super::Simulation| {
            (
                sim.avatar_scale(),
                sim.avatars()
                    .iter()
                    .map(|avatar| {
                        (
                            avatar.position,
                            avatar.activity,
                            avatar.name_visibility.opacity,
                            avatar.name_visibility.placement.clone(),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        };
        let expected = snapshot(&sim);
        assert!(sim.avatar_scale() < 1.0);
        sim.advance_to(240, 60);
        sim.advance_to(180, 60);
        assert_eq!(snapshot(&sim), expected);
        sim.restart();
        for frame in 0..=72 {
            sim.advance_to(frame, 24);
        }
        assert_eq!(snapshot(&sim), expected);
    }

    #[test]
    fn crowd_scale_is_continuous_bounded_and_preserves_small_groups() {
        assert_eq!(scale(1), 1.0);
        assert_eq!(scale(3), 1.0);
        assert!(scale(20) < scale(10));
        assert!(scale(1000) >= 0.72);
        assert!((scale(4) - scale(3)).abs() < 0.02);
    }

    fn shortened_name() -> super::super::Simulation {
        let mut sim = simulation();
        sim.advance_to(180, 60);
        sim.state.avatars.truncate(1);
        sim.state.pulses.clear();
        let avatar = &mut sim.state.avatars[0];
        avatar.position = super::super::slots::world(Vec2::ZERO);
        avatar.rename("Ada Lovelace");
        avatar.presence = 1.0;
        avatar.name_visibility.placement = None;
        sim.state.place_names(1.0 / 60.0, &sim.travel, &[]);
        let placement = sim.state.avatars[0]
            .name_visibility
            .placement
            .as_mut()
            .unwrap();
        assert_eq!(placement.text, "Ada Lovelace");
        placement.text = "Ada…".into();
        sim
    }

    fn full_name_rect(sim: &super::super::Simulation) -> Rect {
        let avatar = &sim.state.avatars[0];
        let placement = avatar.name_visibility.placement.as_ref().unwrap();
        super::super::slots::labels::tangent_rect(
            placement.body,
            rect(
                Vec2::ZERO,
                &avatar.display_name,
                crate::model::LabelKind::Avatar.font_scale(),
                sim.state.geometry.label_height,
            )
            .size(),
            sim.state.avatar_radius() + 4.0 / 3.0,
            placement.angle,
        )
    }

    #[test]
    fn elided_names_recover_after_a_sustained_clear_interval() {
        let mut sim = shortened_name();
        for _ in 0..22 {
            sim.state.tick += 1;
            sim.state.place_names(1.0 / 60.0, &sim.travel, &[]);
        }
        let full = full_name_rect(&sim);
        let blocker =
            Rect::from_corners(full.max - Vec2::new(1.0, full.height()), full.max);
        sim.state.tick += 1;
        sim.state.place_names(1.0 / 60.0, &sim.travel, &[blocker]);
        for _ in 0..45 {
            sim.state.tick += 1;
            sim.state.place_names(1.0 / 60.0, &sim.travel, &[]);
            assert_eq!(
                sim.state.avatars[0]
                    .name_visibility
                    .placement
                    .as_ref()
                    .unwrap()
                    .text,
                "Ada…"
            );
        }
        sim.state.tick += 1;
        sim.state.place_names(1.0 / 60.0, &sim.travel, &[]);
        assert_eq!(
            sim.state.avatars[0]
                .name_visibility
                .placement
                .as_ref()
                .unwrap()
                .text,
            "Ada Lovelace"
        );
    }

    #[test]
    fn elided_names_do_not_flicker_at_the_frame_boundary() {
        let mut sim = shortened_name();
        let boundary = 640.0 - 0.5 - full_name_rect(&sim).max.x;
        for tick in 0..180 {
            let offset = if tick % 2 == 0 { -1.0 } else { 1.0 };
            sim.state.avatars[0].position =
                super::super::slots::world(Vec2::new(boundary + offset, 0.0));
            sim.state.tick += 1;
            sim.state.place_names(1.0 / 60.0, &sim.travel, &[]);
            assert_eq!(
                sim.state.avatars[0]
                    .name_visibility
                    .placement
                    .as_ref()
                    .unwrap()
                    .text,
                "Ada…"
            );
            assert_eq!(
                super::super::caption::outside(full_name_rect(&sim), 0.5) == 0.0,
                offset < 0.0
            );
        }
    }
}
