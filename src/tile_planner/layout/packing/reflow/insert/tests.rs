use super::super::{Layout, Space, Tile, construct::Builder, coverage, swap};
use super::{Insert, cross::Cross};
use crate::tile_planner::model::framing;
use glam::Vec2;

fn touches(a: Tile, b: Tile) -> bool {
    (0..2).any(|axis| {
        let cross = 1 - axis;
        a.high[cross].min(b.high[cross]) > a.low[cross].max(b.low[cross])
            && ((a.high[axis] - b.low[axis]).abs() < 1e-6
                || (b.high[axis] - a.low[axis]).abs() < 1e-6)
    })
}

fn connected(parts: &[Tile]) -> bool {
    let mut seen = vec![false; parts.len()];
    seen[0] = true;
    for _ in 0..parts.len() {
        for next in 0..parts.len() {
            seen[next] |= (0..parts.len())
                .any(|old| seen[old] && touches(parts[next], parts[old]));
        }
    }
    seen.iter().all(|value| *value)
}

pub(super) fn audit(
    field: Tile,
    previous: &Layout,
    frame: &Layout,
    tails: &[(usize, Tile)],
    tick: usize,
) {
    let mut visible = Vec::new();
    for (id, head) in frame.tiles.iter().enumerate() {
        let head = head.unwrap();
        assert!(
            head.pixels().min_element() >= 16.0 - 0.001,
            "head floor {tick}/{id}: {:?}",
            head.pixels()
        );
        let old = previous.tiles[id].unwrap();
        let step = ((head.low - old.low).abs().max((head.high - old.high).abs())
            * framing::VIEWPORT
            * 0.5)
            .max_element();
        assert!(step <= swap::jump_px(), "head step {tick}/{id}: {step}");
        let parts: Vec<_> = std::iter::once(head)
            .chain(
                tails
                    .iter()
                    .filter(|(owner, _)| *owner == id)
                    .map(|&(_, tile)| tile),
            )
            .collect();
        assert!(connected(&parts), "detached {tick}/{id}");
        visible.extend(parts);
    }
    let gap = Vec2::splat(4.0) / framing::VIEWPORT;
    let expanded: Vec<_> = visible
        .iter()
        .map(|cell| Tile {
            low: cell.low - gap,
            high: cell.high + gap,
        })
        .collect();
    assert!(coverage::uncovered(field, &expanded) < 1e-6, "cover {tick}");
    for (index, a) in visible.iter().enumerate() {
        for b in &visible[..index] {
            assert!(
                (a.high.min(b.high) - a.low.max(b.low)).min_element() <= 1e-6,
                "overlap {tick}"
            );
        }
    }
}

fn empty(count: usize) -> Layout {
    Layout {
        allow_title_gap: false,
        minimum_heads: std::sync::Arc::default(),
        tiles: vec![None; count],
        gutters: vec![None; count],
        columns: Vec::new(),
    }
}

#[test]
fn a_tile_inserts_three_places_up_one_column() {
    for fraction in [0.125, 0.25] {
        let mut source = empty(4);
        let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
        builder.column(
            &mut source,
            &[0, 1, 2, 3],
            0,
            builder.field.low.x,
            builder.field.high.x,
            Some((3, builder.height() * fraction)),
        );
        Builder::columns(&mut source, &[vec![0, 1, 2, 3]]);
        let insert =
            Insert::plan(&source, 3, &[0, 1, 2], Space::new(4.0, 1.0)).unwrap();
        // Each phase's fastest step, which every moving boundary of the phase shares.
        let mut peaks = [0.0_f32; 4];
        for tick in 1..insert.duration() {
            if let Some(phase) = insert.motion.rolling_phase(tick - 1) {
                let step =
                    swap::edge_travel(&insert.frame(tick - 1).0, &insert.frame(tick).0);
                peaks[phase] = peaks[phase].max(step);
            }
        }
        let mut previous = source.clone();
        for tick in 0..=insert.duration() {
            let (frame, tails) = insert.frame(tick);
            audit(builder.field.tile(), &previous, &frame, &tails, tick);
            if tick > 0
                && tick < insert.duration()
                && insert.motion.rolling_phase(tick - 1)
                    == insert.motion.rolling_phase(tick + 1)
            {
                let next = insert.frame(tick + 1).0;
                let phase = insert.motion.rolling_phase(tick).unwrap();
                assert_cut_velocity(&previous, &frame, &next, tick, 0.5 * peaks[phase]);
            }
            previous = frame;
        }
        assert!(
            (previous.tiles[3].unwrap().high.y - source.tiles[0].unwrap().high.y).abs()
                < 1e-6
        );
    }
}

#[test]
fn inserting_one_passed_tile_crosses_the_bottom_turn() {
    let mut source = empty(4);
    let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
    let middle = f64::midpoint(builder.field.low.x, builder.field.high.x);
    builder.column(&mut source, &[0, 1], 0, builder.field.low.x, middle, None);
    builder.column(&mut source, &[2, 3], 1, middle, builder.field.high.x, None);
    Builder::columns(&mut source, &[vec![0, 1], vec![2, 3]]);
    let insert = Insert::plan(&source, 1, &[2], Space::new(4.0, 1.0)).unwrap();
    let mut previous = source.clone();
    for tick in 0..=insert.duration() {
        let (frame, tails) = insert.frame(tick);
        audit(builder.field.tile(), &previous, &frame, &tails, tick);
        previous = frame;
    }
    assert_eq!(insert.target.tiles[1], source.tiles[2]);
    assert_eq!(insert.target.columns[0].rows[1], vec![2]);
    assert_eq!(insert.target.columns[1].rows[0], vec![1]);
}

fn cross_column(guest_fraction: f64) {
    let mut source = empty(7);
    let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
    let middle = builder.field.low.x + builder.width() * 0.575;
    builder.column(
        &mut source,
        &[0, 1, 2, 3],
        0,
        builder.field.low.x,
        middle,
        None,
    );
    builder.column(
        &mut source,
        &[4, 5, 6],
        1,
        middle,
        builder.field.high.x,
        Some((6, builder.height() * guest_fraction)),
    );
    Builder::columns(&mut source, &[vec![0, 1, 2, 3], vec![4, 5, 6]]);
    let cells = std::array::from_fn(|id| source.gutters[id].unwrap());
    let first = super::cross_candidate(&cells, 0.001);
    let entering = first.iter().find(|(id, _)| *id == 6).unwrap().1;
    assert_eq!(entering.low.x, cells[1].low.x);
    assert_eq!(entering.high.x, cells[1].high.x);
    let insert = Cross::plan(&source, Space::new(4.0, 1.0)).unwrap();
    let mut previous = source;
    for tick in 0..=insert.duration() {
        let (frame, tails) = insert.frame(tick);
        audit(builder.field.tile(), &previous, &frame, &tails, tick);
        previous = frame;
    }
    assert_eq!(
        insert.target.columns[0].rows,
        vec![vec![0], vec![6], vec![1], vec![2]]
    );
    assert_eq!(
        insert.target.columns[1].rows,
        vec![vec![3], vec![4], vec![5]]
    );
}

#[test]
fn full_edge_insert_shifts_five_tiles_and_crosses_the_turn() {
    cross_column(0.5);
}

#[test]
fn partial_edge_insert_keeps_its_guest_attached() {
    cross_column(1.0 / 3.0);
}

#[test]
fn cross_insert_supports_different_column_memberships() {
    for left_count in 2..=6 {
        for right_count in 2..=5 {
            let count = left_count + right_count;
            let mut source = empty(count);
            let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
            let left: Vec<_> = (0..left_count).collect();
            let right: Vec<_> = (left_count..count).collect();
            builder.column(&mut source, &left, 0, builder.field.low.x, 0.0, None);
            builder.column(
                &mut source,
                &right,
                1,
                0.0,
                builder.field.high.x,
                Some((
                    count - 1,
                    builder.height() * 1.5
                        / f64::from(u32::try_from(left_count).unwrap()),
                )),
            );
            Builder::columns(&mut source, &[left, right]);
            let insert = Cross::plan(&source, Space::new(4.0, 1.0)).unwrap();
            let mut previous = source;
            for tick in 0..=insert.duration() {
                let (frame, tails) = insert.frame(tick);
                audit(builder.field.tile(), &previous, &frame, &tails, tick);
                previous = frame;
            }
        }
    }
}

#[test]
fn nine_place_walk_is_one_insert() {
    let mut source = empty(10);
    let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
    let order: Vec<_> = (0..10).collect();
    builder.column(
        &mut source,
        &order,
        0,
        builder.field.low.x,
        builder.field.high.x,
        None,
    );
    Builder::columns(&mut source, &[order]);
    let passed: Vec<_> = (0..9).collect();
    let insert = Insert::plan(&source, 9, &passed, Space::new(4.0, 1.0)).unwrap();
    let mut previous = source.clone();
    for tick in 0..=insert.duration() {
        let (frame, tails) = insert.frame(tick);
        audit(builder.field.tile(), &previous, &frame, &tails, tick);
        previous = frame;
    }
    let expected: Vec<_> = std::iter::once(9).chain(0..9).collect();
    assert_eq!(
        insert.target.columns[0].members().collect::<Vec<_>>(),
        expected
    );
    let sequence = super::super::sequence::Sequence::new(
        source,
        insert.target.clone(),
        vec![super::super::construct::Motion::Insert(Box::new(insert))],
    );
    assert_eq!(sequence.motions.len(), 1);
    sequence.audit(Space::new(4.0, 1.0));
}

#[test]
fn dense_cross_reserves_height_only_at_the_turns() {
    let mut source = empty(36);
    let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
    let left: Vec<_> = (0..18).collect();
    let right: Vec<_> = (18..36).collect();
    builder.column(&mut source, &left, 0, builder.field.low.x, 0.0, None);
    builder.column(&mut source, &right, 1, 0.0, builder.field.high.x, None);
    Builder::columns(&mut source, &[left, right]);
    let insert = Cross::plan(&source, Space::new(4.0, 1.0)).unwrap();
    let mut previous = source;
    for tick in 0..=insert.duration() {
        let (frame, tails) = insert.frame(tick);
        audit(builder.field.tile(), &previous, &frame, &tails, tick);
        previous = frame;
    }
}

#[test]
fn cross_insert_rejects_a_staggered_column_seam() {
    let mut source = empty(4);
    let builder = Builder::new(source.clone(), Space::new(4.0, 1.0));
    for (id, left, right, low, high) in [
        (0, builder.field.low.x, 0.0, 0.0, builder.field.high.y),
        (1, builder.field.low.x, 100.0, builder.field.low.y, 0.0),
        (2, 100.0, builder.field.high.x, builder.field.low.y, 0.0),
        (3, 0.0, builder.field.high.x, 0.0, builder.field.high.y),
    ] {
        builder.put(
            &mut source,
            id,
            super::super::swap::Rect {
                low: glam::DVec2::new(left, low),
                high: glam::DVec2::new(right, high),
            },
        );
    }
    Builder::columns(&mut source, &[vec![0, 1], vec![2, 3]]);
    assert!(
        super::across::Across::plan(&source, 3, &[0, 1, 2], Space::new(4.0, 1.0))
            .is_none()
    );
}

/// Asserts that no boundary creeps along below `slow` reference pixels a tick for two
/// ticks running.
fn assert_cut_velocity(
    previous: &Layout,
    frame: &Layout,
    next: &Layout,
    tick: usize,
    slow: f32,
) {
    for id in 0..3 {
        for edge in [0, 1] {
            let coordinate = |layout: &Layout| {
                if edge == 0 {
                    layout.tiles[id].unwrap().low.y
                } else {
                    layout.tiles[id].unwrap().high.y
                }
            };
            let first =
                (coordinate(frame) - coordinate(previous)) * framing::VIEWPORT.y * 0.5;
            let second =
                (coordinate(next) - coordinate(frame)) * framing::VIEWPORT.y * 0.5;
            assert!(
                !(first * second > 0.001 && first.abs() < slow && second.abs() < slow),
                "sustained slow boundary {tick}/{id}/{edge}: {first}/{second}"
            );
        }
    }
}
