use bevy::prelude::*;

use super::{
    OverlayText, Playback, PreviewCamera, TileLabels, names::ProjectedQuad, set_visible,
};
use crate::{
    display_name,
    layout::packing::{TileCount, TileLock},
    model,
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rank {
    items: f32,
    current: usize,
    nearest: usize,
    lock: Option<TileLock>,
}

fn ranks(order: &[TileCount], repositories: usize) -> Vec<Option<Rank>> {
    let mut counts: Vec<_> = order.iter().map(|tile| tile.items).collect();
    counts.sort_unstable_by(|a, b| b.total_cmp(a));
    let mut result = vec![None; repositories];
    for (index, &TileCount { id, items, lock }) in order.iter().enumerate() {
        let first = 1 + counts.partition_point(|&n| n > items);
        let last = counts.partition_point(|&n| n >= items);
        let current = index + 1;
        result[id] = Some(Rank {
            items,
            current,
            nearest: current.clamp(first, last),
            lock,
        });
    }
    result
}

#[derive(Resource)]
struct Badges(Vec<Badge>);

struct Badge {
    name: String,
    root: Entity,
    count: Entity,
    ranks: Entity,
}

const FONT: f32 = 16.0;
const CYAN: Color = Color::srgb_u8(102, 236, 224);

pub(super) fn setup(world: &mut World, camera: Entity, repositories: usize) {
    if !matches!(world.get_resource::<TileLabels>(), Some(TileLabels::Counts)) {
        return;
    }
    let mut badges = Vec::with_capacity(repositories);
    for index in 0..repositories {
        let name = &world.resource::<Playback>().0.layout().repositories[index].label;
        let name = display_name::overlay(name, display_name::TITLE_GRAPHEMES)
            .replace(['\r', '\n', '\t'], " ");
        let font = TextFont::from_font_size(FONT);
        let line = bevy::text::LineHeight::Px(FONT);
        let mut span = |color| {
            world
                .spawn((
                    OverlayText,
                    TextSpan::default(),
                    font.clone(),
                    line,
                    TextColor(color),
                ))
                .id()
        };
        let count = span(CYAN);
        let ranks = span(Color::WHITE);
        let root = world
            .spawn((
                OverlayText,
                Text::default(),
                font,
                line,
                TextLayout::new(Justify::Center, bevy::text::LineBreak::NoWrap),
                TextColor(Color::WHITE),
                BackgroundColor(Color::srgba_u8(7, 14, 25, 230)),
                GlobalZIndex(1),
                BorderColor::default(),
                Node {
                    position_type: PositionType::Absolute,
                    border: UiRect::all(px(1)),
                    padding: UiRect::axes(px(3), px(1)),
                    border_radius: BorderRadius::all(px(4)),
                    ..default()
                },
                Visibility::Hidden,
                UiTargetCamera(camera),
            ))
            .add_children(&[count, ranks])
            .id();
        badges.push(Badge {
            name,
            root,
            count,
            ranks,
        });
    }
    world.insert_resource(Badges(badges));
}

pub(super) fn showing(world: &World) -> bool {
    world.contains_resource::<Badges>()
        && world
            .get_resource::<PreviewCamera>()
            .is_none_or(PreviewCamera::is_fit)
}

pub(super) fn sync(
    world: &mut World,
    panes: &[Option<ProjectedQuad>],
    showing: bool,
    viewport_width: f32,
) {
    if !world.contains_resource::<Badges>() {
        return;
    }
    world.resource_scope(|world, badges: Mut<Badges>| {
        let field = panes
            .iter()
            .flatten()
            .flat_map(ProjectedQuad::points)
            .fold(Rect::EMPTY, |bounds, &point| bounds.union_point(point));
        let live = showing.then(|| {
            ranks(
                &world.resource::<Playback>().0.tile_counts(),
                badges.0.len(),
            )
        });
        for (id, badge) in badges.0.iter().enumerate() {
            let rank = live.as_ref().and_then(|ranks| ranks[id]);
            let pane = panes.get(id).and_then(Option::as_ref);
            if let (Some(rank), Some(pane)) = (rank, pane) {
                let points = pane.points();
                let mut head = Rect::from_corners(points[0], points[2]);
                if head.max.x >= field.max.x - 1.0 {
                    head.max.x = viewport_width - model::caption::BUFFER;
                }
                if head.min.y <= field.min.y + 1.0 {
                    let top = model::caption::BAR_HEIGHT + model::caption::BUFFER;
                    head.min.y = head.min.y.min((head.max.y - 1.75 * FONT).max(top));
                }
                badge.place(world, head, rank);
            } else {
                set_visible(world, badge.root, false);
            }
        }
    });
}

impl Badge {
    fn place(&self, world: &mut World, head: Rect, rank: Rank) {
        let wrong = rank.current != rank.nearest;
        let reason = match rank.lock {
            Some(TileLock::Moving) => "M ",
            Some(TileLock::Contributor) => "C ",
            Some(TileLock::Hold) => "H ",
            None => "",
        };
        let count = format!("{reason}{}", rank.items);
        let marker = if wrong { '◊' } else { '|' };
        let ranks = format!(" {marker} #{}→#{}", rank.current, rank.nearest);
        let stats = count.len() + ranks.chars().count();
        let width = |columns| model::count(columns) * FONT * 0.6 + 10.0;
        let inset = ((head.size().min_element() - 2.0 * FONT) * 0.1).clamp(0.0, 14.0);
        let room = head.size() - 2.0 * inset;
        let columns = display_name::columns(&self.name);
        let (name, size) = if width(columns + stats + 1) > room.x {
            let limit = if width(columns) > room.x * 1.25 {
                16
            } else {
                display_name::TITLE_GRAPHEMES
            };
            let name = display_name::middle_ellipsis(&self.name, limit);
            let line_width = width(display_name::columns(&name).max(stats));
            (format!("{name}\n"), Vec2::new(line_width, 2.0 * FONT + 4.0))
        } else {
            (
                format!("{} ", self.name),
                Vec2::new(width(columns + stats + 1), FONT + 4.0),
            )
        };
        let fit = (room / size).min(Vec2::ONE);
        let scale = Vec2::new(fit.min_element(), fit.y.min(fit.x * 1.25));
        let mut node = world.get_mut::<Node>(self.root).expect("badge node");
        node.left = px(head.min.x + inset);
        node.top = px(head.min.y + inset);
        node.width = px(size.x);
        world
            .get_mut::<UiTransform>(self.root)
            .expect("badge transform")
            .set_if_neq(UiTransform {
                scale,
                translation: Val2::percent(
                    50.0 * (scale.x - 1.0),
                    50.0 * (scale.y - 1.0),
                ),
                ..default()
            });
        world
            .get_mut::<Text>(self.root)
            .expect("badge text")
            .set_if_neq(Text::new(name));
        for (entity, text) in [(self.count, count), (self.ranks, ranks)] {
            let mut span = world.get_mut::<TextSpan>(entity).expect("badge span");
            if span.0 != text {
                span.0 = text;
            }
        }
        let border = if rank.lock.is_some() {
            CYAN
        } else {
            Color::NONE
        };
        world
            .get_mut::<BorderColor>(self.root)
            .expect("badge border")
            .set_if_neq(BorderColor::all(border));
        let ink = if wrong {
            Color::srgb_u8(255, 195, 75)
        } else {
            Color::WHITE
        };
        world
            .get_mut::<TextColor>(self.ranks)
            .expect("rank colour")
            .set_if_neq(TextColor(ink));
        set_visible(world, self.root, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(id: usize, items: f32) -> TileCount {
        TileCount {
            id,
            items,
            lock: None,
        }
    }

    #[test]
    fn tied_counts_keep_valid_ranks_and_clamp_to_the_nearer_end() {
        let order = [
            tile(0, 8.0),
            tile(1, 12.0),
            tile(2, 8.0),
            tile(3, 1.0),
            tile(4, 8.0),
        ];
        let ranks: Vec<_> = ranks(&order, 5)
            .into_iter()
            .flatten()
            .map(|rank| (rank.current, rank.nearest))
            .collect();
        assert_eq!(ranks, [(1, 2), (2, 1), (3, 3), (4, 5), (5, 4)]);
    }

    #[test]
    fn births_join_the_snake_and_archives_leave_no_rank_gap() {
        let before = ranks(&[tile(1, 8.0)], 2);
        assert_eq!(before[0], None);
        assert_eq!(before[1].unwrap().nearest, 1);
        let born = ranks(&[tile(1, 8.0), tile(0, 10.0)], 2);
        assert_eq!(born[1].unwrap().nearest, 2);
        assert_eq!(born[0].unwrap().current, 2);
        let archived = ranks(&[tile(0, 10.0)], 2);
        assert_eq!(archived[0].unwrap().current, 1);
        assert_eq!(archived[1], None);
    }
}
