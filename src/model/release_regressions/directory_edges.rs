use super::*;
use crate::layout::packing::Tile;
use bevy::math::DVec2;

use crate::layout::sweep::Edge;

#[derive(Clone, Copy)]
struct DirectoryFrame {
    position: DVec2,
    local: Vec2,
    scale: f32,
    visible_edge: bool,
    /// Its parent and where it stands, while it is shown.
    branch: Option<Branch>,
}

type Branch = (Option<usize>, DVec2);

/// Fails unless each directory's branches, the one to its parent included, stand in
/// the cyclic order they had before. Only those shown both times count.
fn check_turning_order(
    before: &[Option<Branch>],
    after: &[Option<Branch>],
) -> Result<(), proptest::test_runner::TestCaseError> {
    let mut rings = vec![Vec::new(); after.len()];
    for (id, (old, new)) in before.iter().zip(after).enumerate() {
        let Some(((_, old), (Some(parent), new))) = old.zip(*new) else {
            continue;
        };
        let Some(((_, old_parent), (_, new_parent))) =
            before[parent].zip(after[parent])
        else {
            continue;
        };
        let rays = [old - old_parent, new - new_parent];
        for ray in rays {
            proptest::prop_assert!(ray.length_squared() > 0.0, "collapsed edge {id}");
        }
        rings[parent].push((id, rays));
        rings[id].push((parent, rays.map(|ray| -ray)));
    }
    for (id, ring) in rings.iter_mut().enumerate().filter(|(_, r)| r.len() > 2) {
        let axis = ring[0].1;
        let [old, new] = [0, 1].map(|time| {
            let turn =
                |ray: DVec2| axis[time].angle_to(ray).rem_euclid(std::f64::consts::TAU);
            ring[1..].sort_by(|(_, a), (_, b)| turn(a[time]).total_cmp(&turn(b[time])));
            ring.iter().map(|&(branch, _)| branch).collect::<Vec<_>>()
        });
        proptest::prop_assert_eq!(old, new, "branches at {} changed order", id);
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct DirectoryAudit {
    previous: Vec<DirectoryFrame>,
}

fn frames(sim: &Simulation) -> Vec<DirectoryFrame> {
    let layout = sim.layout();
    (0..layout.dir_count())
        .map(|id| {
            let dir = layout.dir(id);
            DirectoryFrame {
                position: dir.position.as_dvec2(),
                local: dir.local_position(),
                scale: dir.scale,
                visible_edge: dir.live
                    && dir.has_landed_file
                    && dir.scale > 0.0
                    && sim.repository_effect(dir.repository).1 > 0.0,
                branch: (dir.live && dir.scale > 0.0)
                    .then(|| (dir.parent, dir.position.as_dvec2())),
            }
        })
        .collect()
}

impl DirectoryAudit {
    pub(super) fn observe(
        &mut self,
        sim: &Simulation,
        previous_tiles: &[Option<Tile>],
        freeze_transport: bool,
    ) -> Result<(usize, usize, usize), proptest::test_runner::TestCaseError> {
        let layout = sim.layout();
        audit_cells(sim)?;
        let mut current = frames(sim);
        let branches = |frames: &[DirectoryFrame]| -> Vec<_> {
            frames.iter().map(|frame| frame.branch).collect()
        };
        check_turning_order(&branches(&self.previous), &branches(&current))?;
        if freeze_transport {
            self.freeze_transport(sim, previous_tiles, &mut current);
        }
        audit_footprints(sim)?;
        let mut edges = Vec::new();
        let mut retained = 0;
        let mut resizing = 0;
        let mut carried = 0;
        for (child, after) in current.iter().enumerate() {
            let dir = layout.dir(child);
            let Some(parent) = dir.parent else { continue };
            let before = self.previous.get(child);
            let swept = before.filter(|frame| frame.scale > 0.0 && after.scale > 0.0);
            if !after.visible_edge && !before.is_some_and(|frame| frame.visible_edge) {
                continue;
            }
            if let Some(before) =
                swept.filter(|frame| frame.visible_edge && after.visible_edge)
            {
                let movement = before.local.distance(after.local);
                proptest::prop_assert!(
                    movement <= (crate::layout::MAX_SPEED + 0.001) * tick_seconds(),
                    "tick {}: retained directory {} moved {} units in one frame",
                    sim.state.tick,
                    dir.path,
                    movement,
                );
                retained += 1;
                let repo = dir.repository;
                let new_tile = layout.repositories[repo].tile;
                let old_tile = previous_tiles.get(repo).copied().flatten();
                let local_edge = after.local - current[parent].local;
                let old_edge = before.local - self.previous[parent].local;
                if let Some((old, new)) = old_tile.zip(new_tile)
                    && old.high - old.low != new.high - new.low
                {
                    resizing += usize::from(local_edge.distance(old_edge) > 1e-5);
                    carried += usize::from(
                        after.position != before.position
                            || current[parent].position
                                != self.previous[parent].position,
                    );
                }
            }
            let ids = [parent, child];
            let mut to = ids.map(|id| current[id].position);
            let mut from =
                before.map_or(to, |_| ids.map(|id| self.previous[id].position));
            // A collapsed fit makes every edge a homothetic copy of the visible endpoint.
            if before.is_some_and(|frame| frame.scale <= 0.0) {
                proptest::prop_assert_eq!(from[0], from[1]);
                from = to;
            } else if after.scale <= 0.0 {
                proptest::prop_assert_eq!(to[0], to[1]);
                to = from;
            }
            let edge = Edge { ids, from, to };
            proptest::prop_assert!(
                edge.nondegenerate(),
                "tick {}: directory edge {ids:?} has zero length",
                sim.state.tick
            );
            edges.push((dir.repository, edge, edge.bounds()));
        }

        edges.sort_unstable_by(|(repo, _, (a, _)), (other, _, (b, _))| {
            repo.cmp(other).then_with(|| a.x.total_cmp(&b.x))
        });
        for (index, &(repository, first, (_, high))) in edges.iter().enumerate() {
            for &(other_repository, second, (low, _)) in &edges[index + 1..] {
                if repository != other_repository || low.x > high.x {
                    break;
                }
                proptest::prop_assert!(
                    first.separated(second, 12),
                    "tick {}: repo {repository}, directory edges {:?} and {:?} are not separated over the interval ending here",
                    sim.state.tick,
                    first.ids,
                    second.ids,
                );
            }
        }
        self.previous = current;
        Ok((retained, resizing, carried))
    }
    fn freeze_transport(
        &self,
        sim: &Simulation,
        previous_tiles: &[Option<Tile>],
        current: &mut [DirectoryFrame],
    ) {
        let layout = sim.layout();
        for (id, frame) in current.iter_mut().enumerate() {
            let repo = layout.dir(id).repository;
            if previous_tiles
                .get(repo)
                .copied()
                .flatten()
                .zip(layout.repositories[repo].tile)
                .is_some_and(|(old, new)| old.high - old.low != new.high - new.low)
                && let Some(before) = self.previous.get(id)
            {
                frame.position = before.position;
            }
        }
    }
}

/// Single-precision ulps of a tile's coordinates that placing a file and two
/// directories can move the ownership margin by.
const PLACEMENT_ULPS: f64 = 8.0;

fn audit_cells(sim: &Simulation) -> Result<(), proptest::test_runner::TestCaseError> {
    let layout = sim.layout();
    let cores = crate::scene::core_radii(layout, sim.field_space().scale());
    let mut widths = vec![None; layout.repositories.len()];
    let tick = sim.state.tick;
    for (id, file) in layout.files() {
        let owner = layout.dir(file.dir);
        if owner.scale <= 0.0 {
            continue;
        }
        let width = file.draw_scale(layout) * sim.theme().glyph_transform().scale.x;
        proptest::prop_assert!(width.is_finite() && width > 0.0);
        let expected = widths[owner.repository].get_or_insert(width);
        proptest::prop_assert_eq!(
            width.to_bits(),
            expected.to_bits(),
            "tick {}: different file sizes in one tile",
            tick
        );
        let centre = file.position.as_dvec2();
        let own = owner.position.as_dvec2();
        let half = f64::from(width) * 0.5;
        for (i, other) in layout
            .dirs()
            .filter(|(_, d)| d.repository == owner.repository)
        {
            if i == file.dir {
                continue;
            }
            if let Some(parent) = other.parent.filter(|&parent| parent != file.dir) {
                proptest::prop_assert!(
                    crate::layout::misses_square(
                        other.position.as_dvec2(),
                        layout.dir(parent).position.as_dvec2(),
                        centre,
                        half + cores[i]
                    ),
                    "tick {}: file {} under foreign edge to {}",
                    tick,
                    id,
                    other.path
                );
            }
            let delta = other.position.as_dvec2() - own;
            let span = delta.abs().element_sum();
            let reach = (centre - own).dot(delta) + half * span;
            let rounding = PLACEMENT_ULPS
                * f64::from(f32::EPSILON)
                * centre.abs().max(own.abs()).max_element()
                * span;
            proptest::prop_assert!(
                2.0 * reach < delta.length_squared() + rounding,
                "tick {}: file {} in {} has a corner outside its cell towards {}",
                tick,
                id,
                owner.path,
                other.path
            );
        }
    }
    Ok(())
}
fn audit_footprints(
    sim: &Simulation,
) -> Result<(), proptest::test_runner::TestCaseError> {
    let layout = sim.layout();
    for (_, dir) in layout.dirs().filter(|(_, dir)| dir.scale > 0.0) {
        let region = &layout.repositories[dir.repository];
        let Some(tile) = region.tile else {
            continue;
        };
        let usable = tile.usable();
        let pad = Vec2::splat(dir.radius());
        for corner in [dir.position - pad, dir.position + pad] {
            let point = framing::world_to_field(corner);
            proptest::prop_assert!(
                point.cmpge(usable.low - Vec2::splat(0.0001)).all()
                    && point.cmple(usable.high + Vec2::splat(0.0001)).all(),
                "tick {}: directory {} escaped its usable tile",
                sim.state.tick,
                dir.path
            );
        }
    }
    Ok(())
}

#[test]
fn an_edge_cannot_collapse_between_nonzero_samples() {
    let edge = Edge {
        ids: [0, 1],
        from: [DVec2::ZERO, DVec2::X],
        to: [DVec2::ZERO, DVec2::NEG_X * 48.0],
    };
    assert!(!edge.nondegenerate());
}

#[test]
fn edge_crossing_inside_an_interval_fails_with_legal_ends_and_midpoint() {
    let horizontal = [DVec2::NEG_X, DVec2::X];
    let first = Edge {
        ids: [0, 1],
        from: horizontal,
        to: horizontal,
    };
    let vertical = |x| [DVec2::new(x, -1.0), DVec2::new(x, 1.0)];
    let second = Edge {
        ids: [2, 3],
        from: vertical(-2.0),
        to: vertical(6.0),
    };
    for x in [-2.0, 2.0, 6.0] {
        let points = vertical(x);
        assert!(first.separated(
            Edge {
                from: points,
                to: points,
                ..second
            },
            0
        ));
    }
    assert!(!first.separated(second, 12));
    let shift = DVec2::Y * 2.0;
    let safe = Edge {
        from: second.from.map(|p| p + shift),
        to: second.to.map(|p| p + shift),
        ..second
    };
    assert!(first.separated(safe, 12));
}

#[test]
fn edges_may_meet_only_at_a_shared_endpoint() {
    let edge = |ids, endpoints| Edge {
        ids,
        from: endpoints,
        to: endpoints,
    };
    let first = edge([0, 1], [DVec2::ZERO, DVec2::X]);
    assert!(first.separated(edge([0, 2], [DVec2::ZERO, DVec2::Y]), 0));
    assert!(first.separated(edge([0, 2], [DVec2::ZERO, DVec2::NEG_X]), 0));
    assert!(!first.separated(edge([0, 2], [DVec2::ZERO, DVec2::X * 2.0]), 0));
    assert!(!first.separated(edge([2, 3], [DVec2::X, DVec2::ONE]), 0));
}

#[test]
fn branches_may_turn_and_come_and_go_but_never_swap() {
    let root = Some((None, DVec2::ZERO));
    let at = |degrees: f64| Some((Some(0), DVec2::from_angle(degrees.to_radians())));
    let before = [root, at(0.0), at(120.0), at(240.0), None];
    let holds =
        |after: [Option<Branch>; 5]| check_turning_order(&before, &after).is_ok();
    assert!(holds([root, at(200.0), at(300.0), at(100.0), None]));
    assert!(holds([root, at(0.0), None, at(240.0), at(60.0)]));
    assert!(!holds([root, at(0.0), at(240.0), at(120.0), None]));
    // Two branches either side of the one to the parent swap past it.
    let child = |degrees: f64| {
        Some((Some(1), DVec2::X + DVec2::from_angle(degrees.to_radians())))
    };
    let before = [root, at(0.0), child(90.0), child(-90.0)];
    let after = [root, at(0.0), child(-90.0), child(90.0)];
    assert!(check_turning_order(&before, &after).is_err());
}
