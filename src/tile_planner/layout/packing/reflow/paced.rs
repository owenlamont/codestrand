use std::time::{Duration, Instant};

use super::{Layout, Space, construct::Builder, endpoint, sequence::Sequence};
use crate::tile_planner::Timeline;

const COALESCE_TICKS: usize = 60;
const ORDER_HOLD_TICKS: usize = 180;
const MEMBERSHIP_LOOK_AHEAD_TICKS: usize = 600;

#[derive(Debug)]
pub(super) struct Event {
    pub source: usize,
    pub padding_start: usize,
    pub start: usize,
    pub end: usize,
    pub sequence: Sequence,
    #[cfg(test)]
    pending_birth: Option<usize>,
}

impl Event {
    fn birth_intervals(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.sequence
            .before
            .tiles
            .iter()
            .zip(&self.sequence.after.tiles)
            .enumerate()
            .filter_map(|(id, (before, after))| {
                if before.is_some() || after.is_none() {
                    return None;
                }
                let motion = self.sequence.motions.iter().find(|motion| {
                    motion.members.binary_search(&id).is_ok_and(|local| {
                        motion.motion.target().tiles[local].is_some()
                    })
                });
                Some(motion.map_or((id, self.start, self.start), |motion| {
                    (id, self.start + motion.start, self.start + motion.end)
                }))
            })
    }
}

#[derive(Debug)]
pub struct Program {
    opening: Layout,
    pub(super) events: Vec<Event>,
    pub source_end: usize,
    pub worst_planning: Duration,
    #[cfg(test)]
    space: Space,
}

fn active(timeline: Timeline<'_>, tick: usize) -> Vec<bool> {
    timeline
        .births
        .iter()
        .zip(timeline.archives)
        .map(|(&(start, _), exit)| {
            start <= tick
                && exit.is_none_or(|exit| {
                    exit.end > u64::try_from(tick).expect("bounded tick")
                })
        })
        .collect()
}

fn settled_layout_is_legal(layout: &Layout, space: Space) -> bool {
    let tiles: Vec<_> = layout.tiles.iter().flatten().collect();
    if tiles.is_empty()
        || tiles.iter().any(|tile| {
            tile.pixels().min_element() < 16.0 - 0.001
                || !(0.5 - 1e-6..=5.0 + 1e-6).contains(&tile.ground_aspect())
        })
    {
        return false;
    }
    let ordered: Vec<_> = layout
        .columns
        .iter()
        .flat_map(super::columns::Column::members)
        .filter_map(|id| layout.tiles[id])
        .collect();
    if !ordered
        .windows(2)
        .all(|pair| pair[0].area() + 1e-6 >= pair[1].area())
    {
        return false;
    }
    let largest = ordered.first().expect("nonempty settled layout");
    let field = space.field(super::super::GUTTER_MARGIN);
    let inset =
        glam::Vec2::splat(space.gap) / crate::tile_planner::model::framing::VIEWPORT;
    (largest.low.x - field.low.x - inset.x).abs() < 1e-5
        && (largest.high.y - field.high.y + inset.y).abs() < 1e-5
}

fn landed_counts(timeline: Timeline<'_>) -> impl Fn(usize) -> Vec<f32> + '_ {
    let first_counts: Vec<_> = (0..timeline.births.len())
        .map(|id| {
            timeline
                .live_files
                .iter()
                .enumerate()
                .find_map(|(tick, row)| (row[id] > 0.0).then_some((tick, row[id])))
        })
        .collect();
    move |tick: usize| {
        timeline.live_files[tick]
            .iter()
            .enumerate()
            .map(|(id, &count)| {
                first_counts[id]
                    .filter(|&(first, _)| tick < first)
                    .map_or(count, |(_, first)| first)
            })
            .collect::<Vec<_>>()
    }
}

fn prepare_birth(
    current: &Layout,
    target: &Layout,
    future: Layout,
    membership: &[bool],
    space: Space,
) -> Option<Layout> {
    let mut collapsed = Builder::new(future, space);
    for (id, &live) in membership.iter().enumerate() {
        if !live && collapsed.current.tiles[id].is_some() {
            collapsed.archive(id);
        }
    }
    let mut survivors = Builder::new(current.clone(), space);
    for (id, &live) in membership.iter().enumerate() {
        if !live && survivors.current.tiles[id].is_some() {
            survivors.archive(id);
        }
    }
    (collapsed.members() == survivors.members()
        && collapsed.current.columns.len() != target.columns.len()
        && settled_layout_is_legal(&collapsed.current, space))
    .then_some(collapsed.current)
}
fn check_memory(
    source_tick: usize,
    retained: u128,
    limit: u128,
) -> Result<(), crate::tile_planner::Error> {
    if retained > limit {
        return Err(crate::tile_planner::Error::MemoryLimit {
            source_tick,
            retained,
            limit,
        });
    }
    Ok(())
}
impl Program {
    pub fn retained_bytes(&self) -> u128 {
        std::mem::size_of::<Self>() as u128
            + self.opening.heap_bytes()
            + super::buffer_bytes(&self.events)
            + self
                .events
                .iter()
                .map(|event| event.sequence.heap_bytes())
                .sum::<u128>()
    }
    #[cfg(test)]
    pub(crate) fn sample_source(
        &self,
        source: usize,
        births: &[(usize, usize)],
    ) -> Layout {
        let tick = source
            + self
                .events
                .iter()
                .take_while(|event| event.source < source)
                .map(|event| event.end - event.padding_start)
                .sum::<usize>();
        let tick =
            self.birth_intervals()
                .iter()
                .fold(tick, |tick, &(id, start, end)| {
                    let Some(&(_, elapsed)) =
                        births.iter().find(|&&(member, _)| member == id)
                    else {
                        return tick;
                    };
                    if elapsed < end - start {
                        tick.min(start + elapsed)
                    } else {
                        tick
                    }
                });
        eprintln!(
            "SOURCE_BOUNDARY source={source} layout={tick} births={:?} events={:?}",
            self.birth_intervals(),
            self.events
                .iter()
                .map(|event| (event.source, event.start, event.end))
                .collect::<Vec<_>>()
        );
        self.sample(tick)
    }

    #[cfg(test)]
    pub(crate) fn minimum_side_exempt(&self, tick: usize, id: usize) -> bool {
        self.events.iter().any(|event| {
            event.start <= tick
                && tick < event.end
                && event.sequence.lifecycle_at(tick - event.start, id)
        })
    }

    #[cfg(test)]
    pub(crate) fn archiving(&self, tick: usize) -> bool {
        self.events.iter().any(|event| {
            event.start <= tick
                && tick < event.end
                && event.sequence.closing_at(tick - event.start)
        })
    }

    #[cfg(test)]
    pub(crate) fn gutter_cells(&self, tick: usize) -> Vec<(super::Tile, glam::Vec2)> {
        self.events
            .iter()
            .filter(|event| event.start <= tick && tick < event.end)
            .flat_map(|event| event.sequence.gutter_cells(tick - event.start))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn occupied_transfer_heads(space: Space) -> Vec<[super::Tile; 3]> {
        let mut builder = Builder::new(Layout::default(), space);
        let mut layout = Layout {
            tiles: vec![None; 4],
            gutters: vec![None; 4],
            columns: Vec::new(),
        };
        let columns = vec![vec![0, 1], vec![2], vec![3]];
        let left = builder.field.low.x;
        builder.column(&mut layout, &columns[0], 0, left, left + 88.0, None);
        builder.column(&mut layout, &columns[1], 1, left + 88.0, left + 176.0, None);
        builder.column(
            &mut layout,
            &columns[2],
            2,
            left + 176.0,
            builder.field.high.x,
            None,
        );
        Builder::columns(&mut layout, &columns);
        builder.current = layout;
        builder.transfer_member(0, 1);
        builder
            .moves
            .iter()
            .flat_map(|motion| {
                (0..=motion.duration()).map(|tick| {
                    let frame = motion.sample(tick);
                    [0, 1, 2].map(|id| frame.tiles[id].unwrap())
                })
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn opening_transfer_heads(
        space: Space,
        members: usize,
        width: f64,
    ) -> Vec<super::Tile> {
        let mut builder = Builder::new(Layout::default(), space);
        let mut layout = Layout {
            tiles: vec![None; members + 1],
            gutters: vec![None; members + 1],
            columns: Vec::new(),
        };
        let columns = vec![vec![0], (1..=members).collect()];
        let split = builder.field.high.x - width;
        builder.column(
            &mut layout,
            &columns[0],
            0,
            builder.field.low.x,
            split,
            None,
        );
        builder.column(
            &mut layout,
            &columns[1],
            1,
            split,
            builder.field.high.x,
            None,
        );
        Builder::columns(&mut layout, &columns);
        builder.current = layout;
        builder.open_column(1);
        builder
            .moves
            .iter()
            .flat_map(|motion| {
                (0..=motion.duration())
                    .map(|tick| motion.sample(tick).tiles[members].unwrap())
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn exact_state(&self) -> String {
        format!(
            "{:?}{:?}{:?}{:?}",
            self.opening, self.events, self.source_end, self.space
        )
    }

    #[cfg(test)]
    pub fn compile(timeline: Timeline<'_>, space: Space) -> Self {
        Self::compile_with_look_ahead(timeline, space, MEMBERSHIP_LOOK_AHEAD_TICKS)
    }

    #[cfg(test)]
    fn compile_with_look_ahead(
        timeline: Timeline<'_>,
        space: Space,
        look_ahead: usize,
    ) -> Self {
        Self::compile_bounded(timeline, space, look_ahead, 2 * 1024 * 1024 * 1024)
            .expect("test plan fits RAM budget")
    }

    pub fn compile_with_memory_limit(
        timeline: Timeline<'_>,
        space: Space,
        memory_limit: u128,
    ) -> Result<Self, crate::tile_planner::Error> {
        Self::compile_bounded(
            timeline,
            space,
            MEMBERSHIP_LOOK_AHEAD_TICKS,
            memory_limit,
        )
    }

    fn compile_bounded(
        timeline: Timeline<'_>,
        space: Space,
        look_ahead: usize,
        memory_limit: u128,
    ) -> Result<Self, crate::tile_planner::Error> {
        let landed_counts = landed_counts(timeline);
        let initial = active(timeline, 0);
        let opening =
            endpoint::select(space, &landed_counts(0), &initial, &Layout::default());
        let mut retained = std::mem::size_of::<Self>() as u128 + opening.heap_bytes();
        check_memory(0, retained, memory_limit)?;
        let mut states = vec![(0, initial)];
        for tick in 1..timeline.live_files.len() {
            let membership = active(timeline, tick);
            if membership != states.last().expect("initial state").1
                || timeline.live_files[tick] != timeline.live_files[tick - 1]
            {
                states.push((tick, membership));
            }
        }
        let source_end = timeline.live_files.len() - 1;
        let mut current = opening.clone();
        let mut events = Vec::new();
        let (mut cursor, mut source, mut layout) = (1, 0, 0);
        let mut worst_planning = Duration::ZERO;
        while cursor < states.len() {
            let mut ready = (states[cursor].0 + COALESCE_TICKS).min(source_end);
            let membership = &states[cursor - 1].1;
            if let Some((barrier, _)) = states[cursor..]
                .iter()
                .take_while(|(tick, _)| *tick <= ready)
                .find(|(_, next)| next != membership)
            {
                ready = *barrier;
            }
            while cursor + 1 < states.len() && states[cursor + 1].0 <= ready {
                cursor += 1;
            }
            let (selected, membership) = &states[cursor];
            layout += ready - source;
            let began = Instant::now();
            let mut target = endpoint::select(
                space,
                &landed_counts(*selected),
                membership,
                &current,
            );
            #[cfg(test)]
            let mut pending_birth = None;
            if let Some((next_tick, next_membership)) = states[cursor + 1..]
                .iter()
                .take_while(|(tick, _)| *tick <= ready.saturating_add(look_ahead))
                .find(|(_, next)| next != membership)
                .filter(|(_, next)| {
                    membership
                        .iter()
                        .zip(next)
                        .all(|(&live, &later)| !live || later)
                })
            {
                let future = endpoint::select(
                    space,
                    &landed_counts(*next_tick),
                    next_membership,
                    &current,
                );
                if let Some(collapsed) =
                    prepare_birth(&current, &target, future, membership, space)
                {
                    target = collapsed;
                    #[cfg(test)]
                    pending_birth.replace(*next_tick);
                }
            }
            let mut builder = Builder::new(current.clone(), space);
            let swaps = builder.construct(&target);
            let sequence = Sequence::new(current, target.clone(), builder.moves);
            worst_planning = worst_planning.max(began.elapsed());
            let end =
                layout + sequence.ticks + usize::from(swaps > 0) * ORDER_HOLD_TICKS;
            retained += sequence.heap_bytes();
            events.push(Event {
                source: ready,
                padding_start: layout,
                start: layout,
                end,
                sequence,
                #[cfg(test)]
                pending_birth,
            });
            check_memory(ready, retained + super::buffer_bytes(&events), memory_limit)?;
            current = target;
            layout = end;
            source = ready;
            cursor += 1;
        }
        Ok(Self {
            opening,
            events,
            source_end,
            worst_planning,
            #[cfg(test)]
            space,
        })
    }

    pub fn layout_tick(&self, source: usize) -> usize {
        source
            + self
                .events
                .iter()
                .take_while(|event| event.source <= source)
                .map(|event| event.end - event.padding_start)
                .sum::<usize>()
    }

    pub fn source_tick(&self, layout: usize) -> usize {
        let mut padding = 0;
        for event in &self.events {
            if layout < event.padding_start {
                break;
            }
            if layout < event.end {
                return event.source;
            }
            padding += event.end - event.padding_start;
        }
        layout - padding
    }

    pub fn pace_services(&mut self, services: &[usize], lifetime: usize) {
        assert!(services.is_sorted(), "service ticks are ordered");
        let mut cursor = 0;
        let mut padding = 0;
        let mut landing = 0;
        for event in &mut self.events {
            while cursor < services.len() && services[cursor] < event.source {
                landing = services[cursor] + padding + lifetime;
                cursor += 1;
            }
            let duration = event.end - event.start;
            event.padding_start = event.source + padding;
            event.start = if event.sequence.ticks == 0 {
                event.padding_start
            } else {
                event.padding_start.max(landing)
            };
            event.end = event.start + duration;
            padding += event.end - event.padding_start;
        }
    }

    pub fn sample(&self, tick: usize) -> Layout {
        let index = self.events.partition_point(|event| event.start <= tick);
        index.checked_sub(1).map_or_else(
            || self.opening.clone(),
            |index| {
                let event = &self.events[index];
                event.sequence.sample(tick - event.start)
            },
        )
    }

    pub fn last_tick(&self) -> usize {
        self.layout_tick(self.source_end)
    }

    #[cfg(test)]
    pub(crate) fn inspect(&self, tick: usize) -> serde_json::Value {
        let index = self.events.partition_point(|event| event.start <= tick);
        let event = index.checked_sub(1).map(|index| &self.events[index]);
        let bounds = |layout: &Layout| {
            layout
                .tiles
                .iter()
                .map(|tile| {
                    tile.map(|tile| [tile.low.x, tile.low.y, tile.high.x, tile.high.y])
                })
                .collect::<Vec<_>>()
        };
        serde_json::json!({
            "source": self.source_tick(tick),
            "field": [self.field().low.x, self.field().low.y, self.field().high.x, self.field().high.y],
            "heads": bounds(&self.sample(tick)),
            "target": bounds(event.map_or(&self.opening, |event| &event.sequence.after)),
            "event": event.map(|event| [event.source, event.padding_start, event.start, event.start + event.sequence.ticks, event.end]),
            "pending_birth": event.and_then(|event| event.pending_birth),
            "active": event.map(|event| event.sequence.motions.iter().filter(|motion| {
                event.start + motion.start <= tick && tick < event.start + motion.end
            }).map(|motion| serde_json::json!({
                "members": motion.members, "start": event.start + motion.start,
                "end": event.start + motion.end,
                "primitive": match &motion.motion {
                    super::construct::Motion::Exchange(swap) => swap.inspect(&motion.members),
                    super::construct::Motion::Insert(insert) => insert.inspect(&motion.members, tick - event.start - motion.start),
                    super::construct::Motion::Resize { before, after, .. } => serde_json::json!({
                        "births": motion.members.iter().enumerate().filter_map(|(local, &id)| {
                            let absent = |cell: Option<super::Tile>| cell.is_none_or(|cell| !cell.high.cmpgt(cell.low).all());
                            (absent(before.gutters[local]) && !absent(after.gutters[local])).then_some(id)
                        }).collect::<Vec<_>>(),
                        "archives": motion.members.iter().enumerate().filter_map(|(local, &id)| {
                            after.gutters[local].is_none_or(|cell| !cell.high.cmpgt(cell.low).all()).then_some(id)
                        }).collect::<Vec<_>>(),
                    }),
                },
                "target": bounds(motion.motion.target()),
            })).collect::<Vec<_>>()),
            "trails": self.trails(tick).iter().map(|(id, tile)| serde_json::json!({"id": id, "bounds": [tile.low.x, tile.low.y, tile.high.x, tile.high.y]})).collect::<Vec<_>>()
        })
    }

    pub fn trails(&self, tick: usize) -> Vec<(usize, super::Tile)> {
        let index = self.events.partition_point(|event| event.start <= tick);
        index.checked_sub(1).map_or_else(Vec::new, |index| {
            let event = &self.events[index];
            event.sequence.trails(tick - event.start)
        })
    }

    pub fn shifting(&self, tick: usize) -> bool {
        self.events.iter().any(|event| {
            event.start <= tick && tick < event.start + event.sequence.ticks
        })
    }

    pub fn exchanges(&self, tick: usize, repository: usize) -> bool {
        self.events.iter().any(|event| {
            event.start <= tick
                && tick < event.end
                && event.sequence.motions.iter().any(|motion| {
                    motion.start <= tick - event.start
                        && tick - event.start < motion.end
                        && motion.members.contains(&repository)
                        && matches!(
                            motion.motion,
                            super::construct::Motion::Exchange(_)
                        )
                })
        })
    }

    #[cfg(test)]
    pub fn motion_intervals(&self) -> impl Iterator<Item = (usize, usize)> {
        self.events
            .iter()
            .filter(|event| event.sequence.ticks > 0)
            .map(|event| (event.start, event.start + event.sequence.ticks))
    }

    #[cfg(test)]
    pub fn field(&self) -> super::Tile {
        self.space.field(super::super::GUTTER_MARGIN)
    }

    pub fn pauses(&self) -> impl Iterator<Item = (usize, usize, usize)> {
        self.events
            .iter()
            .map(|event| (event.source, event.padding_start, event.end))
    }

    pub fn pacing(&self) -> crate::tile_planner::Pacing {
        crate::tile_planner::Pacing::new(self.pauses())
    }

    pub fn birth_intervals(&self) -> Vec<(usize, usize, usize)> {
        self.events
            .iter()
            .flat_map(Event::birth_intervals)
            .collect()
    }
    pub fn archive_progress(&self, tick: usize, repository: usize) -> Option<f32> {
        let event = self.events.iter().find(|event| {
            event.sequence.before.tiles[repository].is_some()
                && event.sequence.after.tiles[repository].is_none()
        })?;
        let motion = event
            .sequence
            .motions
            .iter()
            .find(|motion| {
                motion
                    .members
                    .binary_search(&repository)
                    .is_ok_and(|local| {
                        motion.motion.target().gutters[local]
                            .is_none_or(|cell| !cell.high.cmpgt(cell.low).all())
                    })
            })
            .expect("archive has a closing motion");
        let start = event.start + motion.start;
        let end = event.start + motion.end;
        Some(super::timing::progress(
            tick.saturating_sub(start),
            end - start,
        ))
    }

    pub fn swap_gaps(
        &self,
    ) -> impl Iterator<Item = (usize, usize, Vec<usize>, f32, usize)> {
        self.events.iter().flat_map(|event| {
            event
                .sequence
                .motions
                .iter()
                .filter(|&motion| {
                    matches!(motion.motion, super::construct::Motion::Exchange(_))
                })
                .map(|motion| {
                    (
                        event.start + motion.start,
                        event.start + motion.end,
                        motion.members.clone(),
                        0.0,
                        0,
                    )
                })
        })
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        let archives = self
            .events
            .iter()
            .map(|event| {
                event
                    .sequence
                    .before
                    .tiles
                    .iter()
                    .zip(&event.sequence.after.tiles)
                    .filter(|(before, after)| before.is_some() && after.is_none())
                    .count()
            })
            .sum();
        (self.birth_intervals().len(), archives)
    }

    #[cfg(test)]
    pub(crate) fn settled_glass_error_px(&self, space: Space) -> f32 {
        std::iter::once(&self.opening)
            .chain(self.events.iter().map(|event| &event.sequence.after))
            .map(|layout| {
                super::geometry::settled_glass_error_px(&self.opening, layout, space)
            })
            .fold(0.0, f32::max)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn retained_motion_memory_reports_the_event_that_exceeds_the_limit() {
        let mut counts = vec![vec![1.0, 0.0]; 11];
        counts[10][1] = 1.0;
        let timeline = crate::tile_planner::Timeline {
            live_files: &counts,
            births: &[(0, 0), (10, 10)],
            archives: &[None; 2],
        };
        let space = crate::tile_planner::Space::new(4.0, 1.0);
        let full = super::Program::compile(timeline, space);
        let limit =
            std::mem::size_of::<super::Program>() as u128 + full.opening.heap_bytes();
        let error = super::Program::compile_with_memory_limit(timeline, space, limit)
            .expect_err("the opening fits, but the birth must exceed the tiny budget");
        assert!(matches!(error, crate::tile_planner::Error::MemoryLimit {
            source_tick: 10, retained, limit: reported,
        } if retained > limit && reported == limit));
    }
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn nearby_archive_and_birth_do_not_move_survivors_out_and_back() {
        let mut rows = vec![vec![8.0, 4.0, 2.0, 0.0]; 101];
        for row in &mut rows[10..] {
            row[2] = 0.0;
        }
        rows[100][3] = 2.0;
        let plan = Program::compile(
            Timeline {
                live_files: &rows,
                births: &[(0, 0), (0, 0), (0, 0), (100, 100)],
                archives: &[
                    None,
                    None,
                    Some(crate::tile_planner::RepositoryExit { start: 9, end: 10 }),
                    None,
                ],
            },
            Space::new(4.0, 1.0),
        );
        assert!(
            plan.events
                .iter()
                .all(
                    |event| event.sequence.motions.iter().all(|motion| !matches!(
                        motion.motion,
                        super::super::construct::Motion::Exchange(_)
                    ))
                )
        );
        assert!(settled_layout_is_legal(
            &plan.events[0].sequence.after,
            Space::new(4.0, 1.0)
        ));
        assert!(settled_layout_is_legal(
            &plan.events.last().unwrap().sequence.after,
            Space::new(4.0, 1.0)
        ));
        for event in &plan.events {
            event.sequence.audit(Space::new(4.0, 1.0));
        }
        let bounded = Program::compile_with_look_ahead(
            Timeline {
                live_files: &rows,
                births: &[(0, 0), (0, 0), (0, 0), (100, 100)],
                archives: &[
                    None,
                    None,
                    Some(crate::tile_planner::RepositoryExit { start: 9, end: 10 }),
                    None,
                ],
            },
            Space::new(4.0, 1.0),
            89,
        );
        assert!(
            bounded
                .events
                .iter()
                .all(|event| event.pending_birth.is_none())
        );
        for tick in 0..plan.last_tick() {
            if plan.source_tick(tick) < 100 {
                assert!(plan.sample(tick).tiles[3].is_none());
            }
        }
    }

    #[test]
    fn settled_layout_accepts_a_smallest_tile_at_the_top_right() {
        let space = Space::new(4.0, 1.0);
        let layout =
            endpoint::select(space, &[8.0, 4.0, 2.0], &[true; 3], &Layout::default());
        assert_eq!(layout.columns.len(), 2);
        assert!(settled_layout_is_legal(&layout, space));
    }

    #[test]
    fn settled_layout_rejects_oversized_aspect_and_short_sides() {
        let space = Space::new(4.0, 1.0);
        let layout =
            endpoint::select(space, &[8.0, 4.0, 2.0], &[true; 3], &Layout::default());
        let mut builder = Builder::new(layout, space);
        builder.archive(2);
        let legal = builder.current.clone();
        let right = builder.current.tiles[1].as_mut().unwrap();
        right.low.x = right.high.x - 0.1;
        assert!(!settled_layout_is_legal(&builder.current, space));
        builder.current = legal;
        let right = builder.current.tiles[1].as_mut().unwrap();
        right.low.x = right.high.x - 0.001;
        assert!(!settled_layout_is_legal(&builder.current, space));
    }

    #[test]
    fn settled_layout_rejects_a_largest_tile_on_the_right() {
        let space = Space::new(4.0, 1.0);
        let layout =
            endpoint::select(space, &[8.0, 4.0, 2.0], &[true; 3], &Layout::default());
        let mut builder = Builder::new(layout, space);
        builder.archive(2);
        for tile in builder.current.tiles.iter_mut().flatten() {
            let low = tile.low.x;
            tile.low.x = -tile.high.x;
            tile.high.x = -low;
        }
        assert!(!settled_layout_is_legal(&builder.current, space));
    }

    #[test]
    #[ignore = "bounded external count-history membership sweep"]
    fn membership_look_ahead_history_probe() {
        #[derive(serde::Deserialize)]
        struct Counts {
            live_files: Vec<Vec<f32>>,
            births: Vec<(usize, usize)>,
            archives: Vec<Option<crate::tile_planner::RepositoryExit>>,
            gutter: f32,
        }
        let input = std::env::var_os("CODESTRAND_COUNT_WITNESS").unwrap();
        let output = std::env::var_os("CODESTRAND_LOOK_AHEAD_OUTPUT").unwrap();
        let window: usize = std::env::var("CODESTRAND_LOOK_AHEAD")
            .unwrap()
            .parse()
            .unwrap();
        let data: Counts = serde_json::from_reader(std::io::BufReader::new(
            std::fs::File::open(input).unwrap(),
        ))
        .unwrap();
        let peak = data
            .live_files
            .iter()
            .map(|row| row.iter().sum::<f32>())
            .fold(1.0, f32::max);
        let area = peak * 100.0
            + crate::tile_planner::model::count(data.births.len()) * 96.0_f32.powi(2);
        let growth = (area / super::super::Tile::viewport().pixels().element_product())
            .sqrt()
            .max(1.0);
        let began = Instant::now();
        let plan = Program::compile_with_look_ahead(
            Timeline {
                live_files: &data.live_files,
                births: &data.births,
                archives: &data.archives,
            },
            Space::new(data.gutter, growth),
            window,
        );
        let elapsed = began.elapsed();
        let events: Vec<_> = plan.events.iter().map(|event| {
            let motions: Vec<_> = event.sequence.motions.iter().map(|motion| {
                let primitive = match &motion.motion {
                    super::super::construct::Motion::Exchange(swap) => swap.inspect(&motion.members),
                    super::super::construct::Motion::Insert(insert) => insert.inspect(&motion.members, 0),

                    super::super::construct::Motion::Resize { .. } => serde_json::json!({"resize": true}),
                };
                serde_json::json!({"start": event.start + motion.start, "end": event.start + motion.end,
                    "members": motion.members, "primitive": primitive,
                    "target": motion.motion.target().tiles.iter().map(|tile| tile.map(|tile| [tile.low.x, tile.low.y, tile.high.x, tile.high.y])).collect::<Vec<_>>()})
            }).collect();
            serde_json::json!({"source": event.source, "start": event.start, "end": event.end,
                "pending_birth": event.pending_birth, "motions": motions,
                "live": event.sequence.after.tiles.iter().filter(|tile| tile.is_some()).count()})
        }).collect();
        let report = serde_json::json!({"window": window, "source_ticks": plan.source_end,
            "layout_ticks": plan.last_tick(), "seconds": elapsed.as_secs_f64(),
            "worst_event_seconds": plan.worst_planning.as_secs_f64(), "growth": growth,
            "pending_intervals": plan.events.iter().filter(|event| event.pending_birth.is_some()).count(), "events": events});
        serde_json::to_writer(
            std::io::BufWriter::new(std::fs::File::create(output).unwrap()),
            &report,
        )
        .unwrap();
        eprintln!(
            "membership window={window}, elapsed={elapsed:?}, worst={:?}",
            plan.worst_planning
        );
    }

    #[test]
    #[ignore = "profiles an external two-row count witness"]
    fn profile_count_witness() {
        let path =
            std::env::var_os("CODESTRAND_COUNT_WITNESS").expect("count witness path");
        let rows: Vec<Vec<f32>> =
            serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
        assert_eq!(rows.len(), 2);
        let active = vec![true; rows[0].len()];
        let space = Space::new(4.0, 1.0);
        let opening = endpoint::select(space, &rows[0], &active, &Layout::default());
        let began = Instant::now();
        let target = endpoint::select(space, &rows[1], &active, &opening);
        eprintln!("PROFILE endpoint={:?}", began.elapsed());
        let began = Instant::now();
        let mut builder = Builder::new(opening.clone(), space);
        builder.construct(&target);
        eprintln!(
            "PROFILE construct={:?} motions={}",
            began.elapsed(),
            builder.moves.len()
        );
        let began = Instant::now();
        let sequence = Sequence::new(opening, target, builder.moves);
        eprintln!(
            "PROFILE schedule={:?} ticks={} retained_cells={}",
            began.elapsed(),
            sequence.ticks,
            sequence
                .motions
                .iter()
                .map(|motion| motion.motion.target().tiles.len())
                .sum::<usize>()
        );
        let began = Instant::now();
        sequence.audit(space);
        eprintln!("PROFILE audit={:?}", began.elapsed());
    }

    #[test]
    fn birth_targets_first_landed_counts_before_the_content_arrives() {
        let mut rows = vec![vec![8.0, 4.0, 0.0]; 101];
        rows[100][2] = 20.0;
        let space = Space::new(4.0, 1.0);
        let plan = Program::compile(
            Timeline {
                live_files: &rows,
                births: &[(0, 0), (0, 0), (10, 99)],
                archives: &[None; 3],
            },
            space,
        );
        let birth = &plan.events[0].sequence;
        let order: Vec<_> = birth
            .after
            .columns
            .iter()
            .flat_map(super::super::columns::Column::members)
            .collect();
        assert_eq!(order, [2, 0, 1]);
        assert!(birth.motions.iter().all(|motion| {
            !matches!(motion.motion, super::super::construct::Motion::Exchange(_))
                || !motion.members.contains(&2)
        }));
        birth.audit(space);
        assert_eq!(plan.events.last().unwrap().sequence.ticks, 0);
    }

    #[test]
    fn padding_holds_source_without_skipping_layout_ticks() {
        let rows = vec![vec![4.0, 3.0, 2.0, 1.0], vec![1.0, 2.0, 3.0, 4.0]];
        let plan = Program::compile(
            Timeline {
                live_files: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            Space::new(4.0, 1.0),
        );
        assert_eq!(plan.events.len(), 1);
        let event = &plan.events[0];
        assert!(event.end > event.start);
        for tick in event.start..event.end {
            assert_eq!(plan.source_tick(tick), 1);
        }
        assert_eq!(plan.layout_tick(1), event.end);
        assert_eq!(plan.source_tick(event.end + 1), 2);
    }

    #[test]
    fn rays_drain_before_motion_and_unchanged_count_services_survive() {
        let mut rows = vec![vec![4.0, 3.0, 2.0, 1.0]; 91];
        rows[90] = vec![1.0, 2.0, 3.0, 4.0];
        let mut plan = Program::compile(
            Timeline {
                live_files: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            Space::new(4.0, 1.0),
        );
        let services = [0, 30, 60, 90];
        plan.pace_services(&services, 158);
        let event = &plan.events[0];
        assert_eq!(event.start, 60 + 158);
        for tick in event.padding_start..event.start {
            assert_eq!(plan.sample(tick).tiles, plan.opening.tiles);
            assert_eq!(plan.source_tick(tick), 90);
        }
        assert_eq!(
            services.map(|tick| plan.layout_tick(tick)),
            [0, 30, 60, event.end]
        );
        for tick in 0..plan.layout_tick(91) {
            assert!(plan.source_tick(tick + 1) - plan.source_tick(tick) <= 1);
        }
    }

    #[test]
    fn archive_fade_advances_with_closure_while_source_time_is_held() {
        let rows = vec![vec![4.0, 1.0]; 61];
        let plan = Program::compile(
            Timeline {
                live_files: &rows,
                births: &[(0, 0); 2],
                archives: &[
                    Some(crate::tile_planner::RepositoryExit { start: 29, end: 30 }),
                    None,
                ],
            },
            Space::new(4.0, 1.0),
        );
        let event = &plan.events[0];
        assert_eq!(plan.archive_progress(event.start, 0), Some(0.0));
        let middle = event.start + event.sequence.motions[0].end / 2;
        assert_eq!(plan.source_tick(middle), 30);
        let progress = plan.archive_progress(middle, 0).unwrap();
        assert!((0.0..1.0).contains(&progress));
        assert!(plan.sample(middle).tiles[0].is_some());
        assert_eq!(plan.archive_progress(event.end, 0), Some(1.0));
        assert!(plan.sample(event.end).tiles[0].is_none());
    }

    proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 8, timeout: 10_000, ..proptest::test_runner::Config::default() })]
        #[test]
        fn never_refuse_small_ladder(seed in prop::collection::vec(1u16..100, 32)) {
            for repositories in [4, 8, 16] {
                let first: Vec<_> = seed[..repositories].iter().map(|&count| f32::from(count)).collect();
                let second: Vec<_> = seed[repositories..2 * repositories].iter().map(|&count| f32::from(count)).collect();
                let rows = vec![first, second];
                let births = vec![(0, 0); repositories];
                let exits = vec![None; repositories];
                let plan = Program::compile(Timeline { live_files: &rows, births: &births, archives: &exits }, Space::new(4.0, 1.0));
                for event in &plan.events { event.sequence.audit(Space::new(4.0, 1.0)); }
                let last = plan.sample(plan.layout_tick(plan.source_end));
                prop_assert_eq!(last.tiles.iter().flatten().count(), repositories);
                for tile in last.tiles.iter().flatten() {
                    prop_assert!((0.5 - 1e-5..=5.0 + 1e-5).contains(&tile.ground_aspect()));
                }
                let order: Vec<_> = last.columns.iter().flat_map(super::super::columns::Column::members).map(|id| last.gutters[id].unwrap().area()).collect();
                prop_assert!(order.windows(2).all(|pair| pair[0] + 1e-6 >= pair[1]));
            }
        }
    }

    proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 2, timeout: 10_000, ..proptest::test_runner::Config::default() })]
        #[test]
        fn never_refuse_32(seed in prop::collection::vec(1u16..100, 64)) {
            let rows: Vec<Vec<f32>> = seed.as_chunks::<32>().0.iter().map(|row| row.iter().map(|&value| f32::from(value)).collect()).collect();
            let plan = Program::compile(Timeline { live_files: &rows, births: &[(0, 0); 32], archives: &[None; 32] }, Space::new(4.0, 1.0));
            eprintln!("32 repositories worst construction {:?}", plan.worst_planning);
            for event in &plan.events { event.sequence.audit(Space::new(4.0, 1.0)); }
        }
    }

    proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 2, timeout: 10_000, ..proptest::test_runner::Config::default() })]
        #[test]
        fn never_refuse_64(seed in prop::collection::vec(1u16..100, 128)) {
            let rows: Vec<Vec<f32>> = seed.as_chunks::<64>().0.iter().map(|row| row.iter().map(|&value| f32::from(value)).collect()).collect();
            let plan = Program::compile(Timeline { live_files: &rows, births: &[(0, 0); 64], archives: &[None; 64] }, Space::new(4.0, 1.0));
            eprintln!("64 repositories worst construction {:?}", plan.worst_planning);
            for event in &plan.events { event.sequence.audit(Space::new(4.0, 1.0)); }
        }
    }

    proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 2, timeout: 10_000, ..proptest::test_runner::Config::default() })]
        #[test]
        fn never_refuse_128(seed in prop::collection::vec(1u16..100, 256)) {
            let rows: Vec<Vec<f32>> = seed.as_chunks::<128>().0.iter().map(|row| row.iter().map(|&value| f32::from(value)).collect()).collect();
            let plan = Program::compile(Timeline { live_files: &rows, births: &[(0, 0); 128], archives: &[None; 128] }, Space::new(4.0, 1.0));
            eprintln!("128 repositories worst construction {:?}", plan.worst_planning);
            for event in &plan.events { event.sequence.audit(Space::new(4.0, 1.0)); }
        }
    }

    proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 2, timeout: 10_000, ..proptest::test_runner::Config::default() })]
        #[test]
        fn never_refuse_256(seed in prop::collection::vec(1u16..100, 512)) {
            let rows: Vec<Vec<f32>> = seed.as_chunks::<256>().0.iter().map(|row| row.iter().map(|&value| f32::from(value)).collect()).collect();
            let plan = Program::compile(Timeline { live_files: &rows, births: &[(0, 0); 256], archives: &[None; 256] }, Space::new(4.0, 1.0));
            eprintln!("256 repositories worst construction {:?}", plan.worst_planning);
            for event in &plan.events { event.sequence.audit(Space::new(4.0, 1.0)); }
        }
    }
}
