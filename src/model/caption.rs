use bevy::prelude::*;

use super::Simulation;
use crate::timeline::Event;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, serde::Serialize,
)]
pub(crate) enum Style {
    Chip,
    #[default]
    Bar,
}

pub(crate) const FONT_SIZE: f32 = 14.0;
pub(crate) const MULTI_TOP: f32 = 698.0;
pub(crate) const BAR_HEIGHT: f32 = 22.0;
pub(crate) const BUFFER: f32 = 4.0;
pub(crate) const BOTTOM: f32 = 360.0 - MULTI_TOP + BUFFER;
pub(crate) const TOP: f32 = 360.0 - BAR_HEIGHT - BUFFER;
pub(crate) const HEADING_LEFT: f32 = 24.0;
pub(crate) const HEADING_SIZE: f32 = 18.0;

use crate::display_name::columns;

fn shown_repository(label: &str) -> std::borrow::Cow<'_, str> {
    crate::display_name::middle_ellipsis(label, crate::display_name::TITLE_GRAPHEMES)
}

fn shown_contributor(name: &str) -> std::borrow::Cow<'_, str> {
    crate::display_name::contributor(name)
}

pub(super) fn outside(rect: Rect, margin: f32) -> f32 {
    let low = Vec2::new(-640.0 + margin, BOTTOM + margin);
    let high = Vec2::new(640.0 - margin, TOP - margin);
    (rect.min - low).min(Vec2::ZERO).length_squared()
        + (rect.max - high).max(Vec2::ZERO).length_squared()
}

pub(super) fn frame_text_rects() -> [Rect; 2] {
    [
        Rect::from_corners(
            Vec2::new(HEADING_LEFT - 640.0, 360.0 - BAR_HEIGHT),
            Vec2::new(
                HEADING_LEFT - 640.0 + 10.0 * HEADING_SIZE * 0.6 + 4.0,
                360.0,
            ),
        ),
        Rect::from_corners(
            Vec2::new(-640.0, 360.0 - MULTI_TOP - BAR_HEIGHT),
            Vec2::new(640.0, BOTTOM),
        ),
    ]
}
// Embedded Fira Mono has 600-unit advances at 1,000 units per em.
pub(crate) const ADVANCE: f32 = FONT_SIZE * 0.6;
pub(crate) const SEPARATOR_WIDTH: f32 = ADVANCE * 3.0;

#[derive(Clone, Copy, Resource)]
pub(crate) struct Columns {
    pub widths: [usize; 6],
}

impl Columns {
    pub(crate) fn new(sim: &Simulation) -> Self {
        let longest = |field: usize| {
            sim.events
                .iter()
                .map(|event| match field {
                    0 => columns(&super::date(event.seconds)),
                    2 => columns(&shown_contributor(
                        &event
                            .contributor
                            .as_ref()
                            .expect("resolved contributor")
                            .name,
                    )),
                    _ => unreachable!(),
                })
                .max()
                .unwrap_or(0)
        };
        Self {
            widths: [
                longest(0),
                sim.layout()
                    .repositories
                    .iter()
                    .map(|r| columns(&shown_repository(&r.label)))
                    .max()
                    .unwrap_or(0),
                longest(2),
                format!("commit {} / {}", sim.total, sim.total).len(),
                if sim.windowed {
                    "0.125x 100%".len()
                } else {
                    "0.125x".len()
                },
                crate::theme::ThemeName::ALL
                    .iter()
                    .map(|t| columns(t.title()))
                    .max()
                    .expect("available themes"),
            ],
        }
    }

    pub(crate) fn layout(self) -> Vec<(usize, f32, f32)> {
        let mut left = 28.0;
        let mut columns = Vec::new();
        for (index, width) in self.widths.into_iter().enumerate() {
            let width = super::count(width) * ADVANCE + 8.0;
            columns.push((index, left, width));
            left += width + SEPARATOR_WIDTH;
        }
        columns
    }
}

/// A tile's tint as strong as its floor shows it, dimmed where white text needs that.
fn background(tint: Color) -> LinearRgba {
    let tint = tint.to_linear();
    let strength = tint.alpha.max(0.14).min(0.18 / tint.luminance());
    (tint * strength).with_alpha(1.0)
}

impl Simulation {
    fn applied_event(&self) -> Option<&Event> {
        self.schedule
            .applied(self.state.tick)
            .checked_sub(1)
            .and_then(|i| self.events.get(i))
    }

    pub(crate) fn caption_fields(&self) -> [String; 6] {
        let event = self.applied_event();
        [
            event.map_or_else(String::new, |e| super::date(e.seconds)),
            self.caption_repository()
                .map_or_else(String::new, |(_, r)| shown_repository(r).into_owned()),
            event.map_or_else(String::new, |e| {
                let contributor = e.contributor.as_ref().expect("resolved contributor");
                shown_contributor(&contributor.name).into_owned()
            }),
            format!(
                "commit {:>digits$} / {}",
                self.commit(),
                self.total,
                digits = self.total.to_string().len()
            ),
            if self.windowed {
                let (now, end) = self.history_progress();
                format!(
                    "{}x {:>3.0}%",
                    self.playback_multiplier,
                    (now.lossy_secs_f32() / end.lossy_secs_f32() * 100.0)
                        .clamp(0.0, 100.0)
                )
            } else {
                format!("{}x", self.playback_multiplier)
            },
            self.theme.name.title().to_owned(),
        ]
    }
    pub(crate) fn caption_repository(&self) -> Option<(usize, &str)> {
        let event = self.applied_event()?;
        self.layout()
            .repositories
            .get(event.repository)
            .map(|r| (event.repository, r.label.as_str()))
    }

    /// The colour of the tile whose commit the caption describes.
    pub(crate) fn caption_background(&self) -> Color {
        self.caption_repository()
            .map_or(Color::BLACK, |(repository, _)| {
                background(self.theme.repository_tint(repository)).into()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::frames_for;

    #[test]
    fn wordmark_strip_has_the_same_clearance_as_the_caption() {
        let wordmark = frame_text_rects()[0].inflate(-6.0);
        assert!(outside(wordmark, 0.5) > 0.0);
        let tile = crate::layout::packing::Tile::viewport();
        assert!(tile.high.y * 360.0 + super::super::framing::MARGIN <= 334.001);
    }

    #[test]
    #[ignore = "requires local repositories and caption diagnostic output path"]
    fn local_caption_audit() {
        let (mut sim, _) = super::super::nitpicks::local_simulation();
        let columns = Columns::new(&sim);
        let mut commits = Vec::new();
        let mut previous = 0;
        for frame in 0..=frames_for(sim.duration(), 60).unwrap() {
            sim.advance_to(frame, 60);
            assert!(
                sim.caption_fields()
                    .iter()
                    .zip(columns.widths)
                    .all(|(text, width)| crate::display_name::columns(text) <= width)
            );
            if sim.commit() != previous {
                let (repo, name) = sim.caption_repository().unwrap();
                commits.push(serde_json::json!({"frame":frame,"seconds":f64::from(frame)/60.0,"commit":sim.commit(),"repository":repo,"name":name,"caption":sim.caption()}));
                previous = sim.commit();
            }
        }
        let result = serde_json::json!({"commits":commits,"column_characters":columns.widths,"layout":columns.layout()});
        std::fs::write(
            std::env::var("CODESTRAND_CAPTION_AUDIT").unwrap(),
            serde_json::to_vec_pretty(&result).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn caption_and_colour_follow_each_commit_and_seek_exactly() {
        let mut sim = Simulation::two_synthetic_repositories();
        let frames = 0..=frames_for(sim.duration(), 60).unwrap();
        let mut shown = Vec::new();
        for frame in frames.clone() {
            sim.advance_to(frame, 60);
            let applied = sim.schedule.applied(sim.state.tick).checked_sub(1);
            let Some(event) = applied.map(|index| &sim.events[index]) else {
                assert_eq!(sim.caption_background(), Color::BLACK);
                shown.push((sim.caption(), sim.caption_background()));
                continue;
            };
            let label = &sim.layout().repositories[event.repository].label;
            assert!(sim.caption().contains(&format!("   |   {label}   |   ")));
            assert_eq!(
                sim.caption_background(),
                background(sim.theme.repository_tint(event.repository)).into(),
                "frame {frame}"
            );
            shown.push((sim.caption(), sim.caption_background()));
        }
        for frame in frames.rev().step_by(97) {
            sim.advance_to(frame, 60);
            let expected = &shown[usize::try_from(frame).unwrap()];
            assert_eq!(&(sim.caption(), sim.caption_background()), expected);
        }
    }

    #[test]
    fn internal_simulation_uses_the_shared_repository_caption() {
        let mut sim = Simulation::new(
            crate::timeline::synthetic(),
            &super::super::Options::default(),
            &crate::theme::Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        sim.advance_to(31, 60);
        let event = &sim.events[0];
        assert_eq!(
            sim.caption(),
            format!(
                "{}   |   Synthetic history   |   {}   |   commit 1 / {}   |   1x",
                super::super::date(event.seconds),
                event.contributor.as_ref().unwrap().name,
                sim.total
            )
        );
        assert_eq!(sim.caption_repository(), Some((0, "Synthetic history")));
    }

    #[test]
    fn white_text_exceeds_four_point_five_contrast_for_every_tile_tint() {
        for name in crate::theme::ThemeName::ALL {
            let theme = name.build();
            for index in 0..88 {
                let shade = background(theme.repository_tint(index));
                assert!(1.05 / (shade.luminance() + 0.05) >= 4.5);
            }
        }
    }
}
