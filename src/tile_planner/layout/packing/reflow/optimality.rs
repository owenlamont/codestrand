use super::{Layout, Space, columns::Column, construct::Builder, endpoint};

fn measured(first: &[f32], landed: &[f32]) -> (usize, usize) {
    let space = Space::new(4.0, 1.0);
    let active =
        |counts: &[f32]| counts.iter().map(|&count| count > 0.0).collect::<Vec<_>>();
    let before = endpoint::select(space, first, &active(first), &Layout::default());
    let target = endpoint::select(space, landed, &active(landed), &before);
    let (expected, _) = super::search::breadth_first(&before, &target, space);
    let plan =
        super::search::plan(&before, &target, space, 128 * 1024 * 1024, 0).unwrap();
    let actual = plan.primitives;
    eprintln!("optimal actions {:?}", plan.actions);
    super::sequence::Sequence::from_compact(before, target.clone(), plan.motions)
        .audit(space);
    let ordered: Vec<_> = target
        .columns
        .iter()
        .flat_map(Column::members)
        .map(|id| landed[id])
        .collect();
    assert!(ordered.windows(2).all(|pair| pair[0] >= pair[1]));
    (actual, expected)
}

#[test]
fn a_right_edge_birth_needs_a_transfer_and_a_birth() {
    assert_eq!(
        measured(&[8.0, 4.0, 2.0, 0.0], &[8.0, 4.0, 2.0, 1.0]),
        (2, 2)
    );
}

#[test]
fn overtaking_across_the_seam_needs_two_order_moves() {
    assert_eq!(measured(&[9.0, 5.0, 1.0], &[5.0, 9.0, 1.0]), (2, 2));
}

#[test]
fn growth_during_a_birth_adds_no_rank_swap() {
    assert_eq!(
        measured(&[8.0, 4.0, 2.0, 0.0], &[9.0, 4.0, 2.0, 1.0]),
        (2, 2)
    );
}

#[test]
fn archiving_a_neighbour_needs_an_archive_and_a_transfer() {
    assert_eq!(
        measured(&[8.0, 4.0, 2.0, 1.0], &[8.0, 4.0, 2.0, 0.0]),
        (2, 2)
    );
}

#[test]
fn opening_one_end_column_then_transferring_costs_two_actions() {
    let space = Space::new(4.0, 1.0);
    let mut before = Layout {
        speed: crate::tile_planner::EdgeSpeed::default(),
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
    let mut target = before.clone();
    builder.column(&mut target, &[0], 0, builder.field.low.x, 0.0, None);
    builder.column(&mut target, &[1], 1, 0.0, builder.field.high.x, None);
    Builder::columns(&mut target, &[vec![0], vec![1]]);
    assert_eq!(target.columns.len(), 2);
    let expected = super::search::breadth_first(&before, &target, space);
    let result =
        super::search::plan(&before, &target, space, 128 * 1024 * 1024, 0).unwrap();
    assert_eq!(expected.0, 2);
    assert_eq!(
        (
            result.primitives,
            result
                .motions
                .iter()
                .map(super::sequence::Compact::duration)
                .sum::<usize>()
        ),
        expected
    );
    assert_eq!(
        result.actions,
        [
            super::topology::Action::Open,
            super::topology::Action::Transfer {
                source: 0,
                destination: 1
            }
        ]
    );
    super::sequence::Sequence::from_compact(before, target, result.motions)
        .audit(space);
}

#[test]
fn changed_counts_in_the_same_order_need_no_primitive_motion() {
    assert_eq!(measured(&[9.0, 5.0, 1.0], &[10.0, 6.0, 1.0]), (0, 0));
}

#[test]
fn coalesced_bursts_report_the_bound_and_keep_legal_geometry() {
    let space = Space::new(4.0, 1.0);
    for (first, landed) in [
        (
            vec![10.0, 12.0, 4.0, 2.0, 2.0],
            vec![17.0, 15.0, 9.0, 15.0, 15.0],
        ),
        (vec![3.0, 8.0, 3.0, 3.0], vec![1.0, 2.0, 5.0, 8.0]),
    ] {
        let active = vec![true; first.len()];
        let before = endpoint::select(space, &first, &active, &Layout::default());
        let goal = endpoint::select(space, &landed, &active, &before);
        let bound = super::order_bound::estimate(&before, &goal).0;
        let plan =
            super::search::plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
        assert!(plan.primitives >= bound);
        eprintln!(
            "burst tiles={} count={} bound={bound} gap={}",
            first.len(),
            plan.primitives,
            plan.primitives - bound
        );
        super::sequence::Sequence::from_compact(before, goal, plan.motions)
            .audit(space);
    }
}
