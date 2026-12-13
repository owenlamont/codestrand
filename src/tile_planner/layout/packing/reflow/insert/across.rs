use super::super::Space;
#[cfg(test)]
use super::geometry;
use super::{Layout, Tile, cross::Cross};
use crate::tile_planner::model::framing;
use glam::Vec2;

#[derive(Debug)]
pub(in super::super) struct Across {
    pub source: Layout,
    pub target: Layout,
    motion: Cross,
    members: Vec<usize>,
    reflected: bool,
    reverse: bool,
    #[cfg(test)]
    gap: f32,
    preparation: Vec<super::super::construct::Motion>,
}

fn reflect(cell: Tile) -> Tile {
    Tile {
        low: Vec2::new(cell.low.x, -cell.high.y),
        high: Vec2::new(cell.high.x, -cell.low.y),
    }
}

fn aligned_columns(source: &Layout, columns: &[Vec<usize>]) -> Option<()> {
    for members in columns {
        let first = source.gutters[*members.first()?]?;
        if members.iter().any(|&id| {
            source.gutters[id].is_none_or(|cell| {
                (cell.low.x - first.low.x).abs() > 1e-6
                    || (cell.high.x - first.high.x).abs() > 1e-6
            })
        }) {
            return None;
        }
    }
    Some(())
}
impl Across {
    pub fn plan(
        source: &Layout,
        guest: usize,
        passed: &[usize],
        space: Space,
    ) -> Option<Self> {
        Self::forward(source, guest, passed, space)
            .or_else(|| Self::backward(source, guest, passed, space))
    }

    fn forward(
        source: &Layout,
        guest: usize,
        passed: &[usize],
        space: Space,
    ) -> Option<Self> {
        let gap = space.gap;
        let columns: Vec<Vec<_>> = source
            .columns
            .iter()
            .map(|column| column.members().collect())
            .collect();
        let first = passed.first()?;
        let left = columns.iter().position(|column| column.contains(first))?;
        let right = left + 1;
        aligned_columns(source, columns.get(left..=right)?)?;
        let destination = columns[left]
            .iter()
            .position(|id| Some(id) == passed.first())?;
        let origin = columns.get(right)?.iter().position(|&id| id == guest)?;
        let expected: Vec<_> = columns[left][destination..]
            .iter()
            .chain(&columns[right][..origin])
            .copied()
            .collect();
        if expected != passed {
            return None;
        }
        let reflected = left % 2 == 1;
        let transform = |cell| if reflected { reflect(cell) } else { cell };
        let arriving = transform(source.gutters[guest]?);
        let receiving = transform(source.gutters[passed[0]]?);
        if receiving.high.y < arriving.low.y || receiving.high.y > arriving.high.y {
            return None;
        }
        let dummy = source.tiles.len();
        let anchor = Tile {
            low: Vec2::new(receiving.low.x, receiving.high.y),
            high: Vec2::new(receiving.high.x, arriving.high.y),
        };
        if anchor.high.y > anchor.low.y && anchor.pixels().min_element() < 16.0 + gap {
            return None;
        }
        let mut local = Layout {
            allow_title_gap: false,
            minimum_heads: (0..=dummy).map(|id| source.minimum_head(id)).collect(),
            tiles: vec![None; dummy + 1],
            gutters: vec![None; dummy + 1],
            columns: Vec::new(),
        };
        let members: Vec<_> = passed.iter().copied().chain([guest]).collect();
        for &id in &members {
            local.tiles[id] = source.tiles[id].map(transform);
            local.gutters[id] = source.gutters[id].map(transform);
        }
        let padding = (Vec2::splat(gap) / framing::VIEWPORT)
            .min((anchor.high - anchor.low) * 0.5);
        local.gutters[dummy] = Some(anchor);
        local.tiles[dummy] = Some(Tile {
            low: anchor.low + padding,
            high: anchor.high - padding,
        });
        super::super::construct::Builder::columns(
            &mut local,
            &[
                std::iter::once(dummy)
                    .chain(columns[left][destination..].iter().copied())
                    .collect(),
                columns[right][..=origin].to_vec(),
            ],
        );
        let motion = Cross::plan(&local, space)?;
        let mut target = source.clone();
        for &id in &members {
            target.tiles[id] = motion.target.tiles[id].map(transform);
            target.gutters[id] = motion.target.gutters[id].map(transform);
        }
        let mut order: Vec<_> = columns.iter().flatten().copied().collect();
        let from = order.iter().position(|&id| id == guest)?;
        let to = order.iter().position(|&id| id == passed[0])?;
        order.remove(from);
        order.insert(to, guest);
        let mut cursor = 0;
        for column in &mut target.columns {
            for id in column.rows.iter_mut().flatten() {
                *id = order[cursor];
                cursor += 1;
            }
        }
        Some(Self {
            source: source.clone(),
            target,
            motion,
            members,
            reflected,
            reverse: false,
            #[cfg(test)]
            gap,
            preparation: Vec::new(),
        })
    }

    fn backward(
        source: &Layout,
        guest: usize,
        passed: &[usize],
        space: Space,
    ) -> Option<Self> {
        let flat: Vec<_> = source
            .columns
            .iter()
            .flat_map(super::super::columns::Column::members)
            .collect();
        let from = flat.iter().position(|&id| id == guest)?;
        let to = flat.iter().position(|id| Some(id) == passed.last())?;
        if from >= to || flat[from + 1..=to] != *passed {
            return None;
        }
        let column = source
            .columns
            .iter()
            .position(|column| column.members().any(|id| id == guest))?;
        let last = *passed.last()?;
        if !source
            .columns
            .get(column + 1)?
            .members()
            .any(|id| id == last)
        {
            return None;
        }
        let transform = |cell| if column % 2 == 1 { reflect(cell) } else { cell };
        let arriving = transform(source.gutters[guest]?);
        let receiving = transform(source.gutters[last]?);
        if receiving.high.y < arriving.low.y || receiving.high.y > arriving.high.y {
            return None;
        }
        let mut order = flat.clone();
        order.remove(from);
        order.insert(to, guest);
        let mut candidate = source.clone();
        for (&old, &new) in flat.iter().zip(&order) {
            candidate.tiles[new] = source.tiles[old];
            candidate.gutters[new] = source.gutters[old];
        }
        for (id, &new) in candidate
            .columns
            .iter_mut()
            .flat_map(|column| column.rows.iter_mut().flatten())
            .zip(&order)
        {
            *id = new;
        }
        let mut result = Self::forward(&candidate, guest, passed, space)?;
        let mut builder = super::super::construct::Builder::new(source.clone(), space);
        builder.resize(result.target.clone());
        result.preparation = builder.moves;
        let prepared: usize = result
            .preparation
            .iter()
            .map(super::super::construct::Motion::duration)
            .sum();
        // The whole reverse insert keeps the table duration, like the forward one.
        result.motion.fit_within(
            space
                .motion
                .speed
                .ticks(crate::tile_planner::timing::Move::CrossColumnInsert)
                .saturating_sub(prepared),
        )?;
        result.target = candidate;
        result.source = source.clone();
        result.reverse = true;
        Some(result)
    }

    pub fn duration(&self) -> usize {
        self.motion.duration()
            + self
                .preparation
                .iter()
                .map(super::super::construct::Motion::duration)
                .sum::<usize>()
    }

    pub fn participants(&self) -> Vec<usize> {
        self.members.clone()
    }

    pub fn heap_bytes(&self) -> u128 {
        self.source.heap_bytes()
            + self.target.heap_bytes()
            + self.motion.heap_bytes()
            + super::super::buffer_bytes(&self.members)
            + super::super::buffer_bytes(&self.preparation)
            + self
                .preparation
                .iter()
                .map(super::super::construct::Motion::heap_bytes)
                .sum::<u128>()
    }

    pub fn retain_members(&mut self, members: &[usize]) {
        let mut local = members.to_vec();
        local.push(self.source.tiles.len());
        self.motion.retain_members(&local);
        self.source.retain_members(members);
        self.target.retain_members(members);
        for id in &mut self.members {
            *id = members.binary_search(id).expect("insert member retained");
        }
        for motion in &mut self.preparation {
            motion.retain_members(members);
        }
    }

    #[cfg(test)]
    pub fn inspect(&self, members: &[usize]) -> serde_json::Value {
        serde_json::json!({
            "insert": members,
            "cross_column": true,
            "reverse": self.reverse,
            "phase_ticks": [self.phase_ticks()],
        })
    }

    #[cfg(test)]
    fn phase_ticks(&self) -> Vec<usize> {
        let mut crossing = self.motion.phase_ticks_in_order();
        if self.reverse {
            crossing.reverse();
        }
        self.preparation
            .iter()
            .map(super::super::construct::Motion::duration)
            .chain(crossing)
            .collect()
    }

    #[cfg(test)]
    pub fn gutter_cells(&self, mut tick: usize) -> Vec<(Tile, Vec2)> {
        let gap = Vec2::splat(self.gap) / framing::VIEWPORT;
        if tick >= self.duration() {
            return self
                .target
                .gutters
                .iter()
                .flatten()
                .map(|&cell| (cell, gap))
                .collect();
        }
        for motion in &self.preparation {
            if tick < motion.duration() {
                return motion
                    .sample(tick)
                    .gutters
                    .into_iter()
                    .flatten()
                    .map(|cell| (cell, gap))
                    .collect();
            }
            tick -= motion.duration();
        }
        if self.reverse {
            tick = self.motion.duration() - tick;
        }
        self.motion
            .gutter_cells(tick)
            .into_iter()
            .filter(|(id, _, _)| self.members.contains(id))
            .map(|(_, cell, padding)| {
                (if self.reflected { reflect(cell) } else { cell }, padding)
            })
            .collect()
    }

    pub fn frame(&self, mut tick: usize) -> (Layout, Vec<(usize, Tile)>) {
        if tick >= self.duration() {
            return (self.target.clone(), Vec::new());
        }
        for motion in &self.preparation {
            if tick < motion.duration() {
                return (motion.sample(tick), motion.trails(tick));
            }
            tick -= motion.duration();
        }
        if self.reverse {
            tick = self.motion.duration() - tick;
        }
        let transform = |cell| if self.reflected { reflect(cell) } else { cell };
        let (local, tails) = self.motion.frame(tick);
        let mut result = self.source.clone();
        for &id in &self.members {
            result.tiles[id] = local.tiles[id].map(transform);
            result.gutters[id] = local.gutters[id].map(transform);
        }
        (
            result,
            tails
                .into_iter()
                .filter(|(id, _)| self.members.contains(id))
                .map(|(id, cell)| (id, transform(cell)))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Space, construct::Builder};
    use super::*;

    fn layout(counts: &[usize]) -> Layout {
        let count = counts.iter().sum();
        let mut source = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; count],
            gutters: vec![None; count],
            columns: Vec::new(),
        };
        let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
        let width = builder.width() / f64::from(u32::try_from(counts.len()).unwrap());
        let mut cursor = 0;
        let mut columns = Vec::new();
        for (column, &count) in counts.iter().enumerate() {
            let members: Vec<_> = (cursor..cursor + count).collect();
            let left =
                builder.field.low.x + f64::from(u32::try_from(column).unwrap()) * width;
            builder.column(&mut source, &members, column, left, left + width, None);
            columns.push(members);
            cursor += count;
        }
        Builder::columns(&mut source, &columns);
        source
    }

    #[test]
    fn cross_insert_uses_only_the_bordered_slot_and_passed_rows() {
        for counts in [&[4, 3][..], &[3, 4], &[2, 4, 3, 2], &[2, 3, 4, 2]] {
            let column = usize::from(counts.len() == 4);
            for (destination, origin) in [(1, 2), (2, 1), (0, counts[column + 1] - 1)] {
                let source = layout(counts);
                let left: Vec<_> = source.columns[column].members().collect();
                let right: Vec<_> = source.columns[column + 1].members().collect();
                let guest = right[origin];
                let passed: Vec<_> = left[destination..]
                    .iter()
                    .chain(&right[..origin])
                    .copied()
                    .collect();
                let motion =
                    Across::plan(&source, guest, &passed, Space::new(4.0, 1.0))
                        .unwrap();
                audit_motion(&motion);
                if destination == 0 {
                    let reverse = Across::plan(
                        &motion.target,
                        guest,
                        &passed,
                        Space::new(4.0, 1.0),
                    )
                    .unwrap();
                    audit_motion(&reverse);
                }
            }
        }
    }

    /// Whether each head edge holds a steady speed inside every phase, with a shorter
    /// tick only at the phase's start or end.
    fn holds_phase_speed(motion: &Across, phase_ticks: &[usize]) -> bool {
        let pixels = framing::VIEWPORT * 0.5;
        let edges = |tick| {
            let (frame, _) = motion.frame(tick);
            let heads = motion.members.iter().map(|&id| frame.tiles[id].unwrap());
            heads
                .flat_map(|head| [head.low * pixels, head.high * pixels])
                .flat_map(|corner| corner.to_array())
                .collect::<Vec<_>>()
        };
        let mut start = 0;
        phase_ticks.iter().all(|&span| {
            let positions: Vec<_> = (start..=start + span).map(edges).collect();
            start += span;
            (0..positions[0].len()).all(|edge| {
                let steps: Vec<_> = positions
                    .windows(2)
                    .map(|pair| (pair[1][edge] - pair[0][edge]).abs())
                    .collect();
                let moving = |step: &f32| *step > 0.001;
                let Some(first) = steps.iter().position(moving) else {
                    return true;
                };
                let run = &steps[first..=steps.iter().rposition(moving).unwrap()];
                let interior = run.get(1..run.len() - 1).unwrap_or_default();
                let Some(&speed) = interior.first() else {
                    return true;
                };
                interior
                    .iter()
                    .all(|step| (step - speed).abs() <= 0.01 * speed)
                    && run.iter().all(|&step| step <= 1.01 * speed)
            })
        })
    }

    #[test]
    fn cross_insert_declares_each_phase_end() {
        let motion =
            Across::plan(&layout(&[3, 4]), 5, &[1, 2, 3, 4], Space::new(4.0, 1.0))
                .unwrap();
        let declared = motion.phase_ticks();
        assert_eq!(
            motion.inspect(&motion.members)["phase_ticks"],
            serde_json::json!([declared])
        );
        assert_eq!(declared.iter().sum::<usize>(), motion.duration());
        assert!(holds_phase_speed(&motion, &declared));
        let mut late = declared.clone();
        late[0] += 1;
        late[1] -= 1;
        assert!(!holds_phase_speed(&motion, &late), "late phase end");
        assert!(
            !holds_phase_speed(&motion, &[motion.duration()]),
            "undeclared phase ends"
        );

        let passed = [0, 1, 2, 3, 4, 5];
        let forward =
            Across::plan(&layout(&[3, 4]), 6, &passed, Space::new(4.0, 1.0)).unwrap();
        let reverse =
            Across::plan(&forward.target, 6, &passed, Space::new(4.0, 1.0)).unwrap();
        assert!(reverse.reverse);
        assert!(holds_phase_speed(&reverse, &reverse.phase_ticks()));

        let prepared = Across::plan(
            &layout(&[6, 3]),
            8,
            &[2, 3, 4, 5, 6, 7],
            Space::new(4.0, 1.0),
        )
        .unwrap();
        let declared = prepared.phase_ticks();
        assert_eq!(declared.len(), 6, "preparation span");
        assert_eq!(declared.iter().sum::<usize>(), prepared.duration());
        assert!(holds_phase_speed(&prepared, &declared));

        // Preparation counts towards the table duration in both directions.
        let table = Space::new(4.0, 1.0)
            .motion
            .speed
            .ticks(crate::tile_planner::timing::Move::CrossColumnInsert);
        for motion in [&forward, &reverse, &prepared] {
            assert_eq!(motion.duration(), table);
        }
    }

    fn audit_motion(motion: &Across) {
        let field = geometry::gutter_bounds(&motion.source).unwrap();
        let mut previous = motion.source.clone();
        for tick in 0..=motion.duration() {
            let (frame, tails) = motion.frame(tick);
            super::super::tests::audit(field, &previous, &frame, &tails, tick);
            for id in (0..frame.tiles.len()).filter(|id| !motion.members.contains(id)) {
                assert_eq!(frame.tiles[id], motion.source.tiles[id]);
            }
            previous = frame;
        }
    }

    #[test]
    fn single_row_column_inserts_across_the_turn() {
        for counts in [&[4, 1][..], &[2, 4, 1, 2]] {
            let source = layout(counts);
            let column = usize::from(counts.len() == 4);
            let left: Vec<_> = source.columns[column].members().collect();
            let guest = source.columns[column + 1].members().next().unwrap();
            for destination in [0, 2] {
                let passed = &left[destination..];
                let motion =
                    Across::plan(&source, guest, passed, Space::new(4.0, 1.0)).unwrap();
                audit_motion(&motion);
                let reverse =
                    Across::plan(&motion.target, guest, passed, Space::new(4.0, 1.0));
                if destination == 0 {
                    audit_motion(&reverse.unwrap());
                } else {
                    assert!(reverse.is_none());
                }
            }
        }
    }

    #[test]
    fn scheduled_cross_insert_retains_local_members_and_gutters() {
        use super::super::super::{construct::Motion, sequence::Sequence};

        for counts in [&[4, 3][..], &[2, 4, 3, 2], &[2, 4, 1, 2]] {
            let source = layout(counts);
            let column = usize::from(counts.len() == 4);
            let left: Vec<_> = source.columns[column].members().collect();
            let right: Vec<_> = source.columns[column + 1].members().collect();
            let guest = *right.last().unwrap();
            let passed: Vec<_> = left[..]
                .iter()
                .chain(&right[..right.len() - 1])
                .copied()
                .collect();
            let motion =
                Across::plan(&source, guest, &passed, Space::new(4.0, 1.0)).unwrap();
            let target = motion.target.clone();
            Sequence::new(
                source,
                target.clone(),
                vec![Motion::Across(Box::new(motion))],
            )
            .audit(super::super::super::Space::new(4.0, 1.0));
            let reverse =
                Across::plan(&target, guest, &passed, Space::new(4.0, 1.0)).unwrap();
            Sequence::new(
                target,
                reverse.target.clone(),
                vec![Motion::Across(Box::new(reverse))],
            )
            .audit(super::super::super::Space::new(4.0, 1.0));
        }
    }
}
