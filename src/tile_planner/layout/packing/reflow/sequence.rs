use super::{Layout, Tile, construct::Motion};

pub(super) const MAX_SIMULTANEOUS_MOTIONS: Option<usize> = None;

#[derive(Debug)]
pub(super) struct Group {
    pub end: usize,
    change: ColumnChange,
}

#[derive(Debug)]
struct RowChange {
    column: usize,
    row: usize,
    members: Vec<usize>,
    reversed: bool,
}

#[derive(Debug)]
enum ColumnChange {
    Rows(Vec<RowChange>),
    Columns {
        first: usize,
        removed: usize,
        columns: Vec<super::columns::Column>,
    },
}

impl Group {
    pub fn new(end: usize, before: &Layout, after: &Layout) -> Self {
        let unchanged_cuts = before.columns.len() == after.columns.len()
            && before
                .columns
                .iter()
                .zip(&after.columns)
                .all(|(a, b)| a.rows.len() == b.rows.len() && a.upward == b.upward);
        if unchanged_cuts {
            let mut rows = Vec::new();
            for (column, (old, next)) in
                before.columns.iter().zip(&after.columns).enumerate()
            {
                for row in (0..old.rows.len()).filter(|&row| {
                    old.rows[row] != next.rows[row]
                        || old.reversed[row] != next.reversed[row]
                }) {
                    rows.push(RowChange {
                        column,
                        row,
                        members: next.rows[row].clone(),
                        reversed: next.reversed[row],
                    });
                }
            }
            return Self {
                end,
                change: ColumnChange::Rows(rows),
            };
        }
        let first = before
            .columns
            .iter()
            .zip(&after.columns)
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = before.columns[first..]
            .iter()
            .rev()
            .zip(after.columns[first..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        Self {
            end,
            change: ColumnChange::Columns {
                first,
                removed: before.columns.len() - first - suffix,
                columns: after.columns[first..after.columns.len() - suffix].to_vec(),
            },
        }
    }

    pub fn heap_bytes(&self) -> u128 {
        match &self.change {
            ColumnChange::Rows(rows) => {
                super::buffer_bytes(rows)
                    + rows
                        .iter()
                        .map(|row| super::buffer_bytes(&row.members))
                        .sum::<u128>()
            }
            ColumnChange::Columns { columns, .. } => {
                super::buffer_bytes(columns)
                    + columns
                        .iter()
                        .map(super::columns::Column::heap_bytes)
                        .sum::<u128>()
            }
        }
    }

    fn apply(&self, layout: &mut Layout) {
        match &self.change {
            ColumnChange::Rows(rows) => {
                for row in rows {
                    layout.columns[row.column].rows[row.row].clone_from(&row.members);
                    layout.columns[row.column].reversed[row.row] = row.reversed;
                }
            }
            ColumnChange::Columns {
                first,
                removed,
                columns,
            } => {
                layout
                    .columns
                    .splice(*first..first + removed, columns.iter().cloned());
            }
        }
    }
}
#[derive(Debug)]
pub(super) struct Compact {
    members: Vec<usize>,
    territory: Tile,
    motion: Motion,
}

impl Compact {
    pub fn new(mut motion: Motion) -> Option<Self> {
        let from = motion.source();
        let to = motion.target();
        let mut members: Vec<_> = from
            .gutters
            .iter()
            .zip(&to.gutters)
            .enumerate()
            .filter_map(|(id, (from, to))| (from != to).then_some(id))
            .collect();
        members.extend(motion.participants());
        members.sort_unstable();
        members.dedup();
        if members.is_empty() {
            return None;
        }
        let territory = members
            .iter()
            .flat_map(|&id| [from.gutters[id], to.gutters[id]])
            .flatten()
            .reduce(envelope)
            .expect("moving territory");

        motion.retain_members(&members);
        Some(Self {
            members,
            territory,
            motion,
        })
    }

    #[cfg(test)]
    pub fn duration(&self) -> usize {
        self.motion.duration()
    }

    pub fn heap_bytes(&self) -> u128 {
        super::buffer_bytes(&self.members) + self.motion.heap_bytes()
    }
}
#[derive(Debug)]
pub(super) struct Scheduled {
    pub start: usize,
    pub end: usize,
    pub members: Vec<usize>,
    territory: Tile,
    pub motion: Motion,
    group: usize,
}

// Reference-pixel displacement on this tick, after each edge has consumed its travel.
fn centre_step(from: Tile, to: Tile, elapsed: usize, step: f32) -> glam::Vec2 {
    use crate::tile_planner::model::{count, framing::VIEWPORT};
    let travel = count(elapsed) * step;
    let edge = |delta: glam::Vec2| {
        let pixels = delta * (VIEWPORT * 0.5);
        pixels.signum()
            * (pixels.abs() - travel).clamp(glam::Vec2::ZERO, glam::Vec2::splat(step))
    };
    (edge(to.low - from.low) + edge(to.high - from.high)) * 0.5
}

impl Scheduled {
    fn reverses_into(&self, next: &Motion, members: &[usize]) -> bool {
        let (
            Motion::Resize {
                before,
                after,
                ticks,
                step,
            },
            Motion::Resize {
                before: opening,
                after: target,
                step: next_step,
                ..
            },
        ) = (&self.motion, next)
        else {
            return false;
        };
        self.members.iter().enumerate().any(|(old, id)| {
            let Ok(new) = members.binary_search(id) else {
                return false;
            };
            let (Some(a), Some(b), Some(c), Some(d)) = (
                before.tiles[old],
                after.tiles[old],
                opening.tiles[new],
                target.tiles[new],
            ) else {
                return false;
            };
            let arriving = centre_step(a, b, ticks - 1, *step);
            let leaving = centre_step(c, d, 0, *next_step);
            (arriving * leaving).min_element() < 0.0
        })
    }

    fn swept_cell(&self, local: usize) -> Option<Tile> {
        [
            self.motion.source().gutters[local],
            self.motion.target().gutters[local],
        ]
        .into_iter()
        .flatten()
        .reduce(envelope)
    }

    fn active_at(&self, tick: usize) -> bool {
        self.start <= tick && tick < self.end
    }

    /// Whether the member at `local` still has a tile when this motion ends.
    pub(super) fn keeps(&self, local: usize) -> bool {
        self.motion.target().gutters[local]
            .is_some_and(|cell| cell.high.cmpgt(cell.low).all())
    }

    #[cfg(test)]
    fn lifecycle(&self, local: usize) -> (bool, bool) {
        let absent = |tile: Option<Tile>| {
            tile.is_none_or(|tile| !tile.high.cmpgt(tile.low).all())
        };
        let before = absent(self.motion.source().gutters[local]);
        let after = absent(self.motion.target().gutters[local]);
        (before && !after, !before && after)
    }
}

#[derive(Debug)]
pub(super) struct Sequence {
    pub(super) before: Layout,
    pub after: Layout,
    pub motions: Vec<Scheduled>,
    pub ticks: usize,
    tracks: Vec<Vec<usize>>,
    groups: Vec<Group>,
}

fn envelope(a: Tile, b: Tile) -> Tile {
    Tile {
        low: a.low.min(b.low),
        high: a.high.max(b.high),
    }
}

pub(super) fn overlap(a: Tile, b: Tile) -> bool {
    (a.high.min(b.high) - a.low.max(b.low)).min_element() > 1e-6
}

#[cfg(test)]
fn incremental_cover(
    field: Tile,
    old: &[Tile],
    rectangles: &[Tile],
    missing: f64,
) -> f64 {
    use super::coverage::uncovered;
    let changed = (0..old.len().max(rectangles.len()))
        .filter(|&index| old.get(index) != rectangles.get(index))
        .flat_map(|index| [old.get(index), rectangles.get(index)])
        .flatten()
        .copied()
        .reduce(|a, b| Tile {
            low: a.low.min(b.low),
            high: a.high.max(b.high),
        });
    let Some(changed) = changed else {
        return missing;
    };
    let changed = Tile {
        low: changed.low.max(field.low),
        high: changed.high.min(field.high),
    };
    if !changed.high.cmpgt(changed.low).all() {
        return missing;
    }
    if changed.area() * 2.0 >= field.area() {
        return uncovered(field, rectangles);
    }
    missing - uncovered(changed, old) + uncovered(changed, rectangles)
}

#[cfg(test)]
fn audit_visible(
    before: &Layout,
    after: &Layout,
    layout: &Layout,
    visible: &[Tile],
    tick: usize,
    tolerance: f32,
    active: &std::collections::BTreeSet<usize>,
) -> Result<(), String> {
    for (id, tile) in layout
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(id, tile)| tile.map(|tile| (id, tile)))
    {
        let lifecycle = before.tiles[id].is_none() || after.tiles[id].is_none();
        if !tile.low.is_finite() || !tile.high.is_finite() {
            return Err(format!("non-finite at {tick}, tile {id}"));
        }
        if !lifecycle && !layout.head_fits(id, tile) {
            return Err(format!("minimum at {tick}, tile {id}"));
        }
    }
    let mut sorted = visible.to_vec();
    sorted.sort_by(|a, b| a.low.x.total_cmp(&b.low.x));
    for (index, tile) in sorted.iter().enumerate() {
        for other in sorted[index + 1..]
            .iter()
            .take_while(|other| other.low.x < tile.high.x)
        {
            let overlap = (tile.high.min(other.high) - tile.low.max(other.low))
                .max(glam::Vec2::ZERO);
            if overlap.element_product() > tolerance {
                return Err(format!(
                    "overlap at {tick}: {tile:?} / {other:?}; active {active:?}"
                ));
            }
        }
    }
    Ok(())
}

impl Sequence {
    #[cfg(test)]
    pub(super) fn preserves_slot(&self, id: usize) -> bool {
        self.motions.iter().all(|scheduled| {
            let Ok(local) = scheduled.members.binary_search(&id) else {
                return true;
            };
            match &scheduled.motion {
                Motion::Resize { .. } => true,
                Motion::Exchange(swap) => !swap.relocates(local),
                Motion::Insert(insert) => !insert.participants().contains(&local),
                Motion::Across(insert) => !insert.participants().contains(&local),
            }
        })
    }

    pub(super) fn heap_bytes(&self) -> u128 {
        self.before.heap_bytes()
            + self.after.heap_bytes()
            + super::buffer_bytes(&self.motions)
            + self
                .motions
                .iter()
                .map(|motion| {
                    super::buffer_bytes(&motion.members) + motion.motion.heap_bytes()
                })
                .sum::<u128>()
            + super::buffer_bytes(&self.tracks)
            + self.tracks.iter().map(super::buffer_bytes).sum::<u128>()
            + super::buffer_bytes(&self.groups)
            + self.groups.iter().map(Group::heap_bytes).sum::<u128>()
    }
    pub fn new(before: Layout, after: Layout, moves: Vec<Motion>) -> Self {
        Self::from_compact(
            before,
            after,
            moves.into_iter().filter_map(Compact::new).collect(),
        )
    }

    pub fn from_compact(before: Layout, after: Layout, moves: Vec<Compact>) -> Self {
        let groups = vec![Group::new(moves.len(), &before, &after)];
        Self::grouped(before, after, moves, groups)
    }

    pub(super) fn touches(&self, repository: usize) -> bool {
        !self.tracks[repository].is_empty()
    }

    pub(super) fn closes_in_place(&self) -> bool {
        let mut departing = false;
        for (before, after) in self.before.tiles.iter().zip(&self.after.tiles) {
            if before.is_none() && after.is_some() {
                return false;
            }
            departing |= before.is_some() && after.is_none();
        }
        departing && self.only_resizes()
    }

    fn only_resizes(&self) -> bool {
        self.motions
            .iter()
            .all(|motion| matches!(motion.motion, Motion::Resize { .. }))
    }

    /// Reserve a survivor if its swept rectangle touches the closing tile's.
    pub(super) fn touches_closure(&self, motion: &Scheduled, local: usize) -> bool {
        let Some(cell) = motion.swept_cell(local) else {
            return true;
        };
        motion.members.iter().enumerate().any(|(index, &id)| {
            self.before.tiles[id].is_some()
                && self.after.tiles[id].is_none()
                && motion.swept_cell(index).is_some_and(|closing| {
                    (cell.high.min(closing.high) - cell.low.max(closing.low))
                        .min_element()
                        >= -1e-5
                })
        })
    }

    pub(super) fn resizes_in_place(&self) -> bool {
        let mut born = false;
        for (before, after) in self.before.tiles.iter().zip(&self.after.tiles) {
            if before.is_some() && after.is_none() {
                return false;
            }
            born |= before.is_none() && after.is_some();
        }
        (born || self.before.columns == self.after.columns) && self.only_resizes()
    }

    pub fn grouped(
        before: Layout,
        after: Layout,
        moves: Vec<Compact>,
        groups: Vec<Group>,
    ) -> Self {
        let mut motions = Vec::<Scheduled>::new();
        let mut endings = std::collections::BTreeMap::<usize, Vec<usize>>::new();
        for (index, compact) in moves.into_iter().enumerate() {
            let Compact {
                members,
                territory,
                motion,
            } = compact;
            let mut start = 0;
            for (&end, indices) in endings.iter().rev() {
                if end <= start {
                    break;
                }
                if indices.iter().any(|&index| {
                    let earlier = &motions[index];
                    overlap(territory, earlier.territory)
                        || earlier.members.iter().any(|id| members.contains(id))
                }) {
                    start = end;
                }
            }
            // Let the tile come to rest before the next resize reverses its centre.
            if endings.get(&start).is_some_and(|ending| {
                ending
                    .iter()
                    .any(|&i| motions[i].reverses_into(&motion, &members))
            }) {
                start += 1;
            }
            while let Some(limit) = MAX_SIMULTANEOUS_MOTIONS {
                let end = start + motion.duration();
                let crowded = std::iter::once(start)
                    .chain(
                        motions
                            .iter()
                            .map(|earlier| earlier.start)
                            .filter(|&tick| start < tick && tick < end),
                    )
                    .filter(|&tick| {
                        motions
                            .iter()
                            .filter(|earlier| earlier.active_at(tick))
                            .count()
                            >= limit
                    })
                    .min();
                let Some(tick) = crowded else { break };
                start = motions
                    .iter()
                    .filter(|earlier| earlier.start <= tick && tick < earlier.end)
                    .map(|earlier| earlier.end)
                    .min()
                    .expect("crowded interval ends");
            }
            endings
                .entry(start + motion.duration())
                .or_default()
                .push(motions.len());

            motions.push(Scheduled {
                group: groups.partition_point(|group| group.end <= index),
                start,
                end: start + motion.duration(),
                members,
                territory,
                motion,
            });
        }
        let ticks = motions.iter().map(|motion| motion.end).max().unwrap_or(0);
        let mut tracks = vec![Vec::new(); before.tiles.len()];
        for (index, scheduled) in motions.iter().enumerate() {
            for &id in &scheduled.members {
                tracks[id].push(index);
            }
        }
        Self {
            before,
            after,
            motions,
            ticks,
            tracks,
            groups,
        }
    }

    pub fn sample(&self, tick: usize) -> Layout {
        if tick == 0 && self.ticks == 0 {
            return self.before.clone();
        }
        if tick >= self.ticks {
            return self.after.clone();
        }
        self.sample_geometry(tick, self.groups.len())
    }

    fn sample_geometry(&self, tick: usize, groups: usize) -> Layout {
        let mut result = self.before.clone();
        let mut active = Vec::new();
        for (id, track) in self.tracks.iter().enumerate() {
            let next = track.partition_point(|&index| {
                self.motions[index].group < groups && self.motions[index].start <= tick
            });
            let Some(previous) = next.checked_sub(1) else {
                continue;
            };
            let index = track[previous];
            let scheduled = &self.motions[index];
            if tick < scheduled.end {
                active.push(index);
            } else {
                let target = scheduled.motion.target();
                let local = scheduled
                    .members
                    .binary_search(&id)
                    .expect("tracked participant");
                let cell = target.gutters[local]
                    .filter(|cell| cell.high.cmpgt(cell.low).all());
                result.gutters[id] = cell;
                result.tiles[id] = cell.and(target.tiles[local]);
            }
        }
        active.sort_unstable();
        active.dedup();
        for index in active {
            let action = &self.motions[index];
            let frame = action.motion.sample(tick - action.start);
            for (local, &id) in action.members.iter().enumerate() {
                result.tiles[id] = frame.tiles[local];
                result.gutters[id] = frame.gutters[local];
            }
        }
        result
    }

    pub fn finish_started(&mut self, changed_at: usize) -> bool {
        let mut started = vec![false; self.groups.len()];
        for motion in &self.motions {
            started[motion.group] |= motion.start < changed_at;
        }
        for (index, group) in self.groups.iter().enumerate() {
            let begin = index
                .checked_sub(1)
                .map_or(0, |prior| self.groups[prior].end);
            if begin == group.end {
                let next = self.motions.iter().find(|motion| motion.group > index);
                let previous = self
                    .motions
                    .iter()
                    .rev()
                    .find(|motion| motion.group < index);
                let at =
                    if matches!(group.change, ColumnChange::Columns { removed: 0, .. })
                    {
                        next.map_or(self.ticks, |motion| motion.start)
                    } else {
                        previous.map_or(0, |motion| motion.end)
                    };
                started[index] = at < changed_at;
            }
        }
        // Each group's column change is recorded against the group before it.
        let keep = started
            .iter()
            .rposition(|&started| started)
            .map_or(0, |i| i + 1);
        let ticks = self
            .motions
            .iter()
            .filter(|motion| motion.group < keep)
            .map(|motion| motion.end)
            .max()
            .unwrap_or(0);
        let mut after = self.sample_geometry(ticks, keep);
        for group in &self.groups[..keep] {
            group.apply(&mut after);
        }
        if !after.settled_geometry_fits() {
            return false;
        }
        self.motions.retain(|motion| motion.group < keep);
        self.groups.truncate(keep);
        for track in &mut self.tracks {
            track.clear();
        }
        for (index, motion) in self.motions.iter().enumerate() {
            for &member in &motion.members {
                self.tracks[member].push(index);
            }
        }
        self.ticks = ticks;
        self.after = after;
        true
    }

    fn active(&self, tick: usize) -> Vec<usize> {
        let mut active: Vec<_> = self
            .tracks
            .iter()
            .filter_map(|track| {
                let next =
                    track.partition_point(|&index| self.motions[index].start <= tick);
                next.checked_sub(1)
                    .map(|previous| track[previous])
                    .filter(|&index| tick < self.motions[index].end)
            })
            .collect();
        active.sort_unstable();
        active.dedup();
        active
    }

    pub fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        self.active(tick)
            .into_iter()
            .map(|index| &self.motions[index])
            .flat_map(|motion| {
                motion
                    .motion
                    .trails(tick - motion.start)
                    .into_iter()
                    .map(|(id, tile)| (motion.members[id], tile))
            })
            .collect()
    }

    #[cfg(test)]
    pub fn lifecycle_at(&self, tick: usize, id: usize) -> bool {
        self.active(tick).into_iter().any(|index| {
            let scheduled = &self.motions[index];
            scheduled.members.binary_search(&id).is_ok_and(|local| {
                let (birth, archive) = scheduled.lifecycle(local);
                birth || archive
            })
        })
    }

    #[cfg(test)]
    pub fn closing_at(&self, tick: usize) -> bool {
        self.active(tick).into_iter().any(|index| {
            let scheduled = &self.motions[index];
            (0..scheduled.members.len()).any(|local| scheduled.lifecycle(local).1)
        })
    }

    #[cfg(test)]
    pub fn gutter_cells(&self, tick: usize) -> Vec<(Tile, glam::Vec2)> {
        self.active(tick)
            .into_iter()
            .flat_map(|index| {
                let scheduled = &self.motions[index];
                match &scheduled.motion {
                    Motion::Exchange(swap) => swap.gutter_cells(tick - scheduled.start),
                    Motion::Resize { .. } => Vec::new(),
                    Motion::Across(insert) => {
                        insert.gutter_cells(tick - scheduled.start)
                    }
                    Motion::Insert(insert) => {
                        insert.gutter_cells(tick - scheduled.start)
                    }
                }
            })
            .collect()
    }

    #[cfg(test)]
    pub fn audit(&self, space: super::Space) {
        self.audit_with_scope(space, false).unwrap();
    }

    #[cfg(test)]
    fn audit_with_scope(
        &self,
        space: super::Space,
        whole_field: bool,
    ) -> Result<(), String> {
        use rayon::prelude::*;
        let mut starts: Vec<_> = (0..self.motions.len()).collect();
        let mut ends = starts.clone();
        starts.sort_by_key(|&index| (self.motions[index].start, index));
        ends.sort_by_key(|&index| (self.motions[index].end, index));
        let failure = (0..=self.ticks / 256)
            .into_par_iter()
            .map(|chunk| self.audit_chunk(space, whole_field, &starts, &ends, chunk))
            .find_first(Result::is_err);
        failure.unwrap_or(Ok(()))
    }

    #[cfg(test)]
    fn audit_frame(
        &self,
        layout: &Layout,
        tick: usize,
        active: &std::collections::BTreeSet<usize>,
        space: super::Space,
    ) -> Result<Vec<Tile>, String> {
        use super::coverage::gutter_bands;
        let field = space.field(super::super::GUTTER_MARGIN);
        let tolerance = 1e-6 * field.area().max(1.0);
        let padding = glam::Vec2::splat(space.gap)
            / crate::tile_planner::model::framing::VIEWPORT;
        let visible: Vec<_> = layout
            .tiles
            .iter()
            .flatten()
            .copied()
            .chain(active.iter().flat_map(|&index| {
                let scheduled = &self.motions[index];
                scheduled
                    .motion
                    .trails(tick - scheduled.start)
                    .into_iter()
                    .map(|(_, tile)| tile)
            }))
            .collect();
        audit_visible(
            &self.before,
            &self.after,
            layout,
            &visible,
            tick,
            tolerance,
            active,
        )?;
        let mut rectangles: Vec<_> = layout
            .gutters
            .iter()
            .flatten()
            .flat_map(|&cell| gutter_bands(cell, padding))
            .collect();
        rectangles.extend(visible);
        for &index in active {
            let scheduled = &self.motions[index];
            let cells = match &scheduled.motion {
                Motion::Exchange(swap) => swap.gutter_cells(tick - scheduled.start),
                Motion::Insert(insert) => insert.gutter_cells(tick - scheduled.start),
                Motion::Resize { .. } => Vec::new(),
                Motion::Across(insert) => insert.gutter_cells(tick - scheduled.start),
            };
            rectangles.extend(
                cells
                    .into_iter()
                    .flat_map(|(cell, padding)| gutter_bands(cell, padding)),
            );
        }
        Ok(rectangles)
    }

    #[cfg(test)]
    fn audit_chunk(
        &self,
        space: super::Space,
        whole_field: bool,
        starts: &[usize],
        ends: &[usize],
        chunk: usize,
    ) -> Result<(), String> {
        use super::coverage::uncovered;
        let field = space.field(super::super::GUTTER_MARGIN);
        let tolerance = 1e-6 * field.area().max(1.0);
        let first = chunk * 256;
        let mut previous = self.sample(first.saturating_sub(1));
        let mut previous_cover = None::<(Vec<Tile>, f64)>;
        let mut active: std::collections::BTreeSet<_> = if first == 0 {
            std::collections::BTreeSet::default()
        } else {
            self.active(first - 1).into_iter().collect()
        };
        let mut next_start =
            starts.partition_point(|&index| self.motions[index].start < first);
        let mut next_end =
            ends.partition_point(|&index| self.motions[index].end < first);
        for tick in first..=(first + 255).min(self.ticks) {
            let mut layout = previous.clone();
            while let Some(&index) = ends
                .get(next_end)
                .filter(|&&index| self.motions[index].end <= tick)
            {
                let scheduled = &self.motions[index];
                let target = scheduled.motion.target();
                for (local, &id) in scheduled.members.iter().enumerate() {
                    let cell = target.gutters[local]
                        .filter(|cell| cell.high.cmpgt(cell.low).all());
                    layout.gutters[id] = cell;
                    layout.tiles[id] = cell.and(target.tiles[local]);
                }
                active.remove(&index);
                next_end += 1;
            }
            while let Some(&index) = starts
                .get(next_start)
                .filter(|&&index| self.motions[index].start <= tick)
            {
                if self.motions[index].end > tick {
                    active.insert(index);
                }
                next_start += 1;
            }
            for &index in &active {
                let scheduled = &self.motions[index];
                let frame = scheduled.motion.sample(tick - scheduled.start);
                for (local, &id) in scheduled.members.iter().enumerate() {
                    layout.tiles[id] = frame.tiles[local];
                    layout.gutters[id] = frame.gutters[local];
                }
            }
            if tick == self.ticks {
                layout = self.after.clone();
            }
            if super::swap::edge_travel(&previous, &layout)
                > space.motion.speed.pixels_per_tick() + 0.001
            {
                return Err(format!("head step at {tick}"));
            }
            let rectangles = self.audit_frame(&layout, tick, &active, space)?;
            let closing = self
                .before
                .tiles
                .iter()
                .zip(&self.after.tiles)
                .any(|(before, after)| before.is_some() && after.is_none());
            if !closing && !rectangles.is_empty() {
                let missing = previous_cover
                    .as_ref()
                    .filter(|_| !whole_field)
                    .map_or_else(
                        || uncovered(field, &rectangles),
                        |(old, missing)| {
                            incremental_cover(field, old, &rectangles, *missing)
                        },
                    );
                previous_cover = Some((rectangles, missing));
                if missing > f64::from(tolerance) {
                    return Err(format!("cover at {tick}"));
                }
            } else {
                previous_cover = None;
            }
            previous = layout;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn consecutive_resizes_pause_only_when_the_tile_centre_reverses_at_the_handoff() {
        let layout = |left| {
            let cell = Some(Tile {
                low: glam::Vec2::new(left, 0.0),
                high: glam::Vec2::ONE,
            });
            Layout {
                tiles: vec![cell],
                gutters: vec![cell],
                ..Layout::default()
            }
        };
        let resize = |before, after, ticks| Motion::Resize {
            before,
            after,
            ticks,
            step: 12.0,
        };
        for incoming_ticks in [1, 2] {
            let initial = layout(0.0);
            let shifted = layout(0.01);
            // The left edge finishes on tick one, even if the resize lasts two ticks.
            let moves = vec![
                resize(initial.clone(), shifted.clone(), incoming_ticks),
                resize(shifted, initial.clone(), 1),
            ];
            let sequence = Sequence::new(initial.clone(), initial, moves);
            assert_eq!(sequence.motions[1].start, 2);
        }
    }

    #[test]
    fn retaining_a_later_row_swap_does_not_apply_an_unstarted_swap() {
        let make = |order: Vec<usize>| {
            let mut layout = Layout::default();
            super::super::construct::Builder::columns(&mut layout, &[order]);
            layout
        };
        let before = make(vec![0, 1, 2, 3]);
        let after_first = make(vec![1, 0, 2, 3]);
        let after_both = make(vec![1, 0, 3, 2]);
        let later = Group::new(2, &after_first, &after_both);
        let mut interrupted = before;
        later.apply(&mut interrupted);
        assert_eq!(interrupted.columns, make(vec![0, 1, 3, 2]).columns);
    }

    use super::super::{construct::Builder, endpoint};
    use super::*;
    use crate::tile_planner::Space;

    #[test]
    fn incremental_cover_matches_full_audit_and_detects_a_seeded_gap() {
        let space = Space::new(4.0, 1.0);
        let before = endpoint::select(space, &[1.0; 6], &[true; 6], &Layout::default());
        let mut builder = Builder::new(before.clone(), space);
        let members = builder.members()[0].clone();
        assert!(members.len() >= 2);
        builder.roll(members[0], members[1]);
        let mut sequence = Sequence::new(before, builder.current, builder.moves);
        assert_eq!(sequence.audit_with_scope(space, true), Ok(()));
        assert_eq!(sequence.audit_with_scope(space, false), Ok(()));
        sequence.after.tiles[members[0]].as_mut().unwrap().high.x -= 0.01;
        let full = sequence.audit_with_scope(space, true);
        assert_eq!(full, Err(format!("cover at {}", sequence.ticks)));
        assert_eq!(sequence.audit_with_scope(space, false), full);
    }

    #[test]
    fn seam_swap_restores_column_width_before_unequal_heights() {
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 4],
            gutters: vec![None; 4],
            columns: Vec::new(),
        };
        let geometry = Builder::new(before.clone(), space);
        let seam = geometry.field.low.x + geometry.width() * 0.4;
        geometry.column(
            &mut before,
            &[0, 1],
            0,
            geometry.field.low.x,
            seam,
            Some((1, 250.0)),
        );
        geometry.column(
            &mut before,
            &[2, 3],
            1,
            seam,
            geometry.field.high.x,
            Some((2, 300.0)),
        );
        Builder::columns(&mut before, &[vec![0, 1], vec![2, 3]]);
        let mut builder = Builder::new(before.clone(), space);
        builder.roll(1, 2);
        Sequence::new(before, builder.current, builder.moves).audit(space);
    }

    #[test]
    fn rank_reversal_has_continuous_heads_under_composition() {
        let space = Space::new(4.0, 1.0);
        let before = endpoint::select(
            space,
            &[8.0, 4.0, 2.0, 1.0],
            &[true; 4],
            &Layout::default(),
        );
        let after = endpoint::select(space, &[1.0, 2.0, 4.0, 8.0], &[true; 4], &before);
        let mut builder = Builder::new(before.clone(), space);
        builder.construct(&after);
        let sequence = Sequence::new(before, after, builder.moves);
        let mut previous = sequence.sample(0);
        for tick in 1..=sequence.ticks {
            let current = sequence.sample(tick);
            assert!(
                super::super::swap::edge_travel(&previous, &current)
                    <= super::super::swap::MAX_EDGE_STEP_PX + 0.001,
                "tick={tick}"
            );
            assert!(
                current
                    .tiles
                    .iter()
                    .flatten()
                    .all(|tile| tile.pixels().min_element() >= 16.0 - 0.001)
            );
            assert!(MAX_SIMULTANEOUS_MOTIONS.is_none_or(|limit| {
                sequence
                    .motions
                    .iter()
                    .filter(|motion| motion.start <= tick && tick < motion.end)
                    .count()
                    <= limit
            }));
            previous = current;
        }
    }
}
