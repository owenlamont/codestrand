use super::{
    Layout, Space,
    construct::{Builder, Motion},
    insert::{Insert, across::Across},
    swap::{Rect, Swap},
    topology::{Action, Slots},
};

fn archive(builder: &mut Builder, guest: usize, expected: &Slots) -> Option<()> {
    if !builder.current.aligned_columns() {
        // A neighbour closing over the guest would cross a seam a swap left staggered.
        builder.widen(&[], 0.0)?;
    }
    let closure = builder.moves.len();
    let before_columns = builder.current.columns.clone();
    if builder.current.tiles.iter().flatten().count() == 1 {
        let mut after = builder.current.clone();
        let mut zero = builder.cell(guest);
        zero.high.x = zero.low.x;
        builder.put(&mut after, guest, zero);
        builder.resize(after);
        builder.current.tiles[guest] = None;
        builder.current.gutters[guest] = None;
    } else {
        builder.archive(guest);
    }
    builder.current.columns = expected.columns();
    for motion in &mut builder.moves[closure..] {
        if let Motion::Resize { before, after, .. } = motion {
            before.columns.clone_from(&before_columns);
            after.columns = expected.columns();
        }
    }
    Some(())
}

fn birth(
    builder: &mut Builder,
    guest: usize,
    expected: &Slots,
    goal: &Layout,
) -> Option<()> {
    let mut target = if *expected == Slots::from_layout(goal) {
        goal.clone()
    } else {
        let mut target = builder.current.clone();
        let occupied = expected
            .0
            .iter()
            .filter(|column| !column.is_empty())
            .count();
        let width = builder.width() / f64::from(u32::try_from(occupied).ok()?);
        if expected
            .0
            .iter()
            .any(|column| width < builder.minimum_width(column))
        {
            return None;
        }
        let mut left = builder.field.low.x;
        for (index, column) in expected.0.iter().enumerate() {
            if column.is_empty() {
                continue;
            }
            if f64::from(u32::try_from(column.len()).ok()?) * builder.minimum()
                > builder.height()
            {
                return None;
            }
            builder.column(&mut target, column, index, left, left + width, None);
            left += width;
        }
        target
    };
    target.columns = expected.columns();
    let mut reverse = Builder::new(target, builder.space);
    archive(&mut reverse, guest, &Slots::from_layout(&builder.current))?;
    builder.resize(reverse.current);
    for motion in reverse.moves.into_iter().rev() {
        let Motion::Resize { before, after, .. } = motion else {
            unreachable!("archive resizes rectangles");
        };
        if after
            .gutters
            .iter()
            .flatten()
            .all(|cell| !cell.high.cmpgt(cell.low).all())
        {
            builder.current = before;
        } else {
            builder.current = after;
            builder.resize(before);
        }
    }
    Some(())
}

fn reserve_transfer_width(
    builder: &mut Builder,
    slots: &Slots,
    source: usize,
    destination: usize,
    affected: &[usize],
) -> Option<()> {
    let floor = 4.0 * builder.minimum_width(affected);
    let selected: Vec<_> = [source, destination]
        .into_iter()
        .filter(|&column| !slots.0[column].is_empty())
        .collect();
    let per_column = floor / f64::from(u32::try_from(selected.len()).ok()?);
    let required: f64 = slots
        .0
        .iter()
        .enumerate()
        .map(|(index, members)| {
            if members.is_empty() {
                0.0
            } else if selected.contains(&index) {
                per_column.max(builder.minimum_width(members))
            } else {
                builder.minimum_width(members)
            }
        })
        .sum();
    if required <= builder.width()
        && selected.iter().any(|&index| {
            let cell = builder.cell(slots.0[index][0]);
            cell.high.x - cell.low.x < per_column
        })
    {
        builder.widen(&selected, per_column)?;
    }
    Some(())
}

/// Opens `guest`'s column into the empty column `destination`, or closes the singleton
/// column `source` into `destination`, as half a within-column swap.
/// Opens `guest`'s column into the empty column `destination`, or closes the singleton
/// column `source` into `destination`, as half a within-column swap. A singleton moving
/// into an adjacent empty column only renames its column.
fn pivot(builder: &mut Builder, source: usize, destination: usize) -> Option<()> {
    let slots = Slots::from_layout(&builder.current);
    aligned_columns(&builder.current, [source, destination])?;
    if slots.0[source].len() == 1 && slots.0[destination].is_empty() {
        builder.current.columns = slots
            .apply(Action::Transfer {
                source,
                destination,
            })
            .columns();
        return Some(());
    }
    let (target, guest, closing) = if slots.0[destination].is_empty() {
        let guest = if source < destination {
            *slots.0[source].last()?
        } else {
            slots.0[source][0]
        };
        builder.prepare_opening(source, guest)?;
        (
            builder.opening_target(source, destination, guest)?,
            guest,
            false,
        )
    } else {
        let guest = slots.0[source][0];
        (
            builder.closing_target(source, destination, true)?,
            guest,
            true,
        )
    };
    let motion = Swap::pivot(&builder.current, &target, guest, builder.space, closing)?;
    builder.exchange(motion);
    Some(())
}

fn transfer(builder: &mut Builder, source: usize, destination: usize) -> Option<()> {
    let slots = Slots::from_layout(&builder.current);
    if slots.0[destination].is_empty() || slots.0[source].len() == 1 {
        return pivot(builder, source, destination);
    }
    if builder.slide_member(source, destination).is_some() {
        return Some(());
    }
    aligned_columns(&builder.current, [source, destination])?;
    let action = Action::Transfer {
        source,
        destination,
    };
    let next = slots.apply(action);
    let guest = if source < destination {
        *slots.0[source].last()?
    } else {
        slots.0[source][0]
    };
    let affected: Vec<_> = slots.0[source]
        .iter()
        .chain(&slots.0[destination])
        .copied()
        .collect();
    reserve_transfer_width(builder, &slots, source, destination, &affected)?;
    let bounds = super::geometry::rectangle_bounds(
        &affected
            .iter()
            .map(|&id| builder.current.gutters[id])
            .collect::<Vec<_>>(),
    )?;
    let bounds = Rect::from_tile(bounds);
    let make = |members: &Slots| {
        let span = bounds.high.x - bounds.low.x;
        let pair = [source.min(destination), source.max(destination)]
            .map(|column| &members.0[column]);
        let floors = pair.map(|rows| {
            if rows.is_empty() {
                0.0
            } else {
                builder.minimum_width(rows)
            }
        });
        if floors[0] + floors[1] > span {
            return None;
        }
        // An even split, moved only as far as a title's width needs.
        let first = match pair.map(Vec::is_empty) {
            [_, true] => span,
            [true, _] => 0.0,
            _ => (span / 2.0).clamp(floors[0], span - floors[1]),
        };
        let mut layout = builder.current.clone();
        let mut left = bounds.low.x;
        for ((column, rows), width) in members
            .0
            .iter()
            .enumerate()
            .skip(source.min(destination))
            .zip([first, span - first])
        {
            if rows.is_empty() {
                continue;
            }
            if f64::from(u32::try_from(rows.len()).ok()?) * builder.minimum()
                > builder.height()
            {
                return None;
            }
            let reserve = if rows.len() > 1 && rows.contains(&guest) {
                Some((
                    guest,
                    (4.0 * builder.minimum()).min(
                        builder.height()
                            - f64::from(u32::try_from(rows.len() - 1).ok()?)
                                * builder.minimum(),
                    ),
                ))
            } else {
                None
            };
            builder.column(&mut layout, rows, column, left, left + width, reserve);
            left += width;
        }
        layout.columns = members.columns();
        Some(layout)
    };
    let before = make(&slots)?;
    let after = make(&next)?;
    let motion = Swap::transfer(&before, &after, guest, builder.space)?;
    builder.resize(before);
    builder.exchange(motion);
    Some(())
}

fn aligned_columns(
    layout: &Layout,
    columns: impl IntoIterator<Item = usize>,
) -> Option<()> {
    for index in columns {
        let mut cells = layout.columns[index]
            .members()
            .filter_map(|id| layout.gutters[id]);
        let Some(first) = cells.next() else { continue };
        if cells.any(|cell| {
            (cell.low.x - first.low.x).abs() > 1e-6
                || (cell.high.x - first.high.x).abs() > 1e-6
        }) {
            return None;
        }
    }
    Some(())
}

fn insert(builder: &mut Builder, guest: usize, passed: &[usize]) -> Option<()> {
    let same_column = builder.current.columns.iter().any(|column| {
        let members: Vec<_> = column.members().collect();
        members.contains(&guest) && passed.iter().all(|id| members.contains(id))
    });
    let motion = if same_column || passed.len() == 1 {
        Motion::Insert(Box::new(Insert::plan(
            &builder.current,
            guest,
            passed,
            builder.space,
        )?))
    } else {
        Motion::Across(Box::new(Across::plan(
            &builder.current,
            guest,
            passed,
            builder.space,
        )?))
    };
    builder.current = motion.target().clone();
    builder.moves.push(motion);
    Some(())
}

fn swap(builder: &mut Builder, first: usize, second: usize) -> Option<()> {
    let columns = builder.members();
    let a = columns.iter().position(|column| column.contains(&first))?;
    let b = columns.iter().position(|column| column.contains(&second))?;
    if a.abs_diff(b) > 1 {
        return None;
    }
    if a != b && (columns[a].len() == 1) != (columns[b].len() == 1) {
        let motion =
            Swap::landing(&builder.current, &[[first, second]], builder.space)?;
        builder.exchange(motion);
    } else {
        if a != b && columns[a].len().max(columns[b].len()) > 1 {
            let count =
                u32::try_from(columns[a].len().max(columns[b].len()) + 1).ok()?;
            if f64::from(count) * builder.minimum() > builder.height() {
                return None;
            }
        }
        if a == b
            && f64::from(u32::try_from(columns.len() + 1).ok()?) * builder.minimum()
                > builder.width()
        {
            return None;
        }
        if columns.iter().any(|column| {
            let mut cells = column.iter().filter_map(|&id| builder.current.gutters[id]);
            let Some(first) = cells.next() else {
                return false;
            };
            cells.any(|cell| {
                (cell.low.x - first.low.x).abs() > 1e-6
                    || (cell.high.x - first.high.x).abs() > 1e-6
            })
        }) {
            return None;
        }
        builder.try_roll(first, second)?;
    }
    Some(())
}

pub(super) fn construct(
    current: &Layout,
    goal: &Layout,
    space: Space,
    action: Action,
) -> Option<Builder> {
    let slots = Slots::from_layout(current);
    let expected = slots.apply(action);
    let mut builder = Builder::new(current.clone(), space);
    match action {
        Action::Open | Action::Close => builder.current.columns = expected.columns(),
        Action::Swap(first, second) => {
            if let Some(motion) = Swap::landing(current, &[[first, second]], space) {
                builder.exchange(motion);
            } else {
                swap(&mut builder, first, second)?;
                let end = builder
                    .moves
                    .iter()
                    .rposition(|motion| matches!(motion, Motion::Exchange(_)))?;
                builder.moves.truncate(end + 1);
                builder.current = builder.moves[end].target().clone();
            }
        }
        Action::SettledSwap(first, second) => {
            swap(&mut builder, first, second)?;
        }
        Action::SeamSwap { seam, rows } => {
            builder.seam_swap(seam, &slots.seam_pairs(seam, rows))?;
        }
        Action::Insert { from, to } | Action::AlignedInsert { from, to } => {
            let flat: Vec<_> = slots.0.iter().flatten().copied().collect();
            let passed = if from < to {
                &flat[from + 1..=to]
            } else {
                &flat[to..from]
            };
            if matches!(action, Action::AlignedInsert { .. }) {
                let column = slots.0.iter().position(|members| {
                    members.contains(&flat[from])
                        && passed.iter().all(|id| members.contains(id))
                })?;
                if slots.0.iter().any(Vec::is_empty)
                    || f64::from(u32::try_from(slots.0.len() + 1).ok()?)
                        * builder.minimum()
                        > builder.width()
                    || slots.0.iter().any(|members| {
                        let first = builder.cell(members[0]);
                        members.iter().any(|&id| {
                            let cell = builder.cell(id);
                            (cell.low.x - first.low.x).abs() > 1e-6
                                || (cell.high.x - first.high.x).abs() > 1e-6
                        })
                    })
                {
                    return None;
                }
                let cell = builder.cell(flat[from]);
                if cell.high.x - cell.low.x >= 2.0 * builder.minimum() {
                    return None;
                }
                let floor = 2.0 * builder.minimum();
                builder.widen(&[column], floor)?;
            }
            insert(&mut builder, flat[from], passed)?;
        }
        Action::Transfer {
            source,
            destination,
        } => transfer(&mut builder, source, destination)?,
        Action::AlignedTransfer {
            source,
            destination,
        } => {
            aligned_columns(current, 0..current.columns.len())?;
            if builder.slide_member(source, destination).is_none() {
                builder.transfer_adjacent(source, destination)?;
            }
        }
        Action::Birth { member, .. } => birth(&mut builder, member, &expected, goal)?,
        Action::Archive { column, row } => {
            archive(&mut builder, slots.0[column][row], &expected)?;
        }
    }
    assert_eq!(Slots::from_layout(&builder.current), expected);
    Some(builder)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guest half the field tall moves beside four short tiles: the next column recuts
    /// first, so the guest slides whole rather than squeezing through a band.
    #[test]
    fn a_tall_guest_slides_into_a_column_of_short_tiles() {
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 6],
            gutters: vec![None; 6],
            columns: Vec::new(),
        };
        let builder = Builder::new(before.clone(), space);
        let middle = f64::midpoint(builder.field.low.x, builder.field.high.x);
        builder.column(&mut before, &[0, 1], 0, builder.field.low.x, middle, None);
        builder.column(
            &mut before,
            &[2, 3, 4, 5],
            1,
            middle,
            builder.field.high.x,
            None,
        );
        Builder::columns(&mut before, &[vec![0, 1], vec![2, 3, 4, 5]]);
        let guest_height = |layout: &Layout| layout.gutters[1].unwrap().pixels().y;
        let route = construct(
            &before,
            &before,
            space,
            Action::Transfer {
                source: 0,
                destination: 1,
            },
        )
        .unwrap();
        let kinds: Vec<_> = route
            .moves
            .iter()
            .filter_map(|motion| match motion {
                Motion::Exchange(swap) => {
                    Some(swap.inspect(&[0, 1, 2, 3, 4, 5])["lone"].clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(kinds, [serde_json::json!("slide")]);
        assert!((guest_height(&route.current) - guest_height(&before)).abs() < 1e-3);
        super::super::sequence::Sequence::new(before, route.current, route.moves)
            .audit(space);
    }

    #[test]
    fn splitting_a_narrow_column_reserves_title_width() {
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            allow_title_gap: false,
            minimum_heads: vec![glam::Vec2::new(70.0, 16.0); 3].into(),
            tiles: vec![None; 3],
            gutters: vec![None; 3],
            columns: Vec::new(),
        };
        let builder = Builder::new(before.clone(), space);
        let right = builder.field.high.x;
        builder.column(
            &mut before,
            &[0],
            0,
            builder.field.low.x,
            right - 80.0,
            None,
        );
        builder.column(&mut before, &[1, 2], 1, right - 80.0, right, None);
        Builder::columns(&mut before, &[vec![0], vec![1, 2], vec![]]);
        let route = construct(
            &before,
            &before,
            space,
            Action::Transfer {
                source: 1,
                destination: 2,
            },
        )
        .unwrap();
        for motion in route.moves {
            for tick in 0..=motion.duration() {
                assert!(motion.sample(tick).heads_fit(), "tick {tick}");
            }
        }
    }

    #[test]
    fn empty_end_opening_and_transfer_are_two_separate_actions() {
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 2],
            gutters: vec![None; 2],
            columns: Vec::new(),
        };
        let builder = Builder::new(before.clone(), space);
        builder.column(
            &mut before,
            &[0, 1],
            0,
            builder.field.low.x,
            builder.field.high.x,
            None,
        );
        Builder::columns(&mut before, &[vec![0, 1]]);
        let opened = construct(&before, &before, space, Action::Open).unwrap();
        assert!(opened.moves.is_empty());
        assert_eq!(
            Slots::from_layout(&opened.current),
            Slots(vec![vec![0, 1], vec![]])
        );
        let transferred = construct(
            &opened.current,
            &before,
            space,
            Action::Transfer {
                source: 0,
                destination: 1,
            },
        )
        .unwrap();
        assert_eq!(
            Slots::from_layout(&transferred.current),
            Slots(vec![vec![0], vec![1]])
        );
        super::super::sequence::Sequence::new(
            before,
            transferred.current,
            transferred.moves,
        )
        .audit(space);
    }
}
