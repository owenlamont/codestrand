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

fn audit(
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
            "head floor {tick}/{id}"
        );
        let old = previous.tiles[id].unwrap();
        let step = ((head.low - old.low).abs().max((head.high - old.high).abs())
            * framing::VIEWPORT
            * 0.5)
            .max_element();
        assert!(
            step <= swap::MAX_EDGE_STEP_PX + 0.001,
            "head step {tick}/{id}: {step}"
        );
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
        let insert = Insert::plan(&source, 3, &[0, 1, 2], 4.0).unwrap();
        let mut previous = source.clone();
        for tick in 0..=insert.duration() {
            let (frame, tails) = insert.frame(tick);
            audit(builder.field.tile(), &previous, &frame, &tails, tick);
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
    let insert = Insert::plan(&source, 1, &[2], 4.0).unwrap();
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
    let insert = Cross::plan(&source, 4.0).unwrap();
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
