use super::{Tile, fit};
use crate::{
    layout::{FileMotion, Layout},
    model::framing,
    progress::Progress,
    theme::Theme,
    timeline::{Event, FileChange, Kind},
};
use glam::Vec2;
use proptest::{
    prelude::*,
    test_runner::{TestCaseResult, TestRunner},
};
use std::cell::RefCell;

#[derive(Debug)]
struct Tree {
    parents: Vec<usize>,
    files: Vec<usize>,
}

fn trees() -> impl Strategy<Value = Tree> {
    (
        1..=2_000_usize,
        1..=64_usize,
        0..4_u8,
        any::<bool>(),
        any::<u64>(),
    )
        .prop_map(|(total, sites, shape, skewed, mut state)| {
            let sites = sites.min(total);
            let mut choose = |size: usize| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                usize::try_from(state >> 32).expect("32-bit random choice") % size
            };
            let parents = (1..sites)
                .map(|i| match shape {
                    0 => 0,
                    1 => i - 1,
                    2 => (i - 1) / 2,
                    _ => choose(i),
                })
                .collect();
            let hot = choose(sites);
            let mut files = vec![1; sites];
            for i in sites..total {
                let dir = if skewed && i % 5 != 0 {
                    hot
                } else {
                    choose(sites)
                };
                files[dir] += 1;
            }
            Tree { parents, files }
        })
}

fn growth() -> impl Strategy<Value = (Vec2, Vec2)> {
    (any::<bool>(), 16..=3840_u16, any::<u16>(), any::<u16>()).prop_map(
        |(wide, fixed, start, end)| {
            let (low, high) = if wide {
                (fixed.div_ceil(2).max(16), fixed.saturating_mul(5).min(3840))
            } else {
                (fixed.div_ceil(5).max(16), (fixed * 2).min(3840))
            };
            let before = low + start % (high * 4 / 5 - low + 1);
            let minimum = (before * 5).div_ceil(4);
            let after = minimum + end % (high - minimum + 1);
            let size = |side: u16| {
                if wide {
                    Vec2::new(f32::from(side), f32::from(fixed))
                } else {
                    Vec2::new(f32::from(fixed), f32::from(side))
                }
            };
            (size(before), size(after))
        },
    )
}

impl Tree {
    fn settle(&self) -> Layout {
        let mut paths = vec![String::new()];
        for (i, &parent) in self.parents.iter().enumerate() {
            paths.push(format!("{}{i}/", paths[parent]));
        }
        let changes = paths
            .iter()
            .zip(&self.files)
            .flat_map(|(prefix, &files)| {
                (0..files).map(move |file| FileChange {
                    path: format!("{prefix}f{file}"),
                    kind: Kind::Added,
                    insertions: 1,
                    removals: 0,
                    samples: Vec::new(),
                })
            })
            .collect();
        let event = Event::at(0, changes);
        let mut layout = Layout::scheduled(&[&event], 0, &Progress::default());
        for change in &event.changes {
            layout.add(&change.path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        layout
    }
}

fn place(layout: &mut Layout, tile: Tile) -> f32 {
    layout.remove_offsets();
    let theme = Theme::neon();
    let mut regions = layout
        .region_sample(&[true])
        .regions(&[String::new()], theme.geometry());
    let region = &mut regions[0];
    region.tile = Some(tile);
    let (origin, scale) = fit::anchored_scale(
        tile.usable(),
        &region.outline,
        region.height,
        Vec2::splat(0.5),
    );
    let mut origins = [origin];
    let mut scales = [scale];
    layout.constrain_directory_fit(&mut regions, &mut origins, &mut scales);
    layout.place_regions(regions, &origins, &scales, FileMotion::Advance);
    let (_, file) = layout.files().next().expect("at least one file");
    file.draw_scale(layout) * theme.glyph_transform().scale.x
}

fn assert_edges(layout: &Layout) -> TestCaseResult {
    for (i, dir) in layout.dirs() {
        let site = dir.position.as_dvec2();
        let Some(parent) = dir.parent else { continue };
        let end = layout.dir(parent).position.as_dvec2();
        for (j, other) in layout.dirs().take_while(|(j, _)| *j < i) {
            let Some(k) = other.parent else { continue };
            if k == parent || k == i || j == parent {
                continue;
            }
            let c = other.position.as_dvec2();
            let d = layout.dir(k).position.as_dvec2();
            let separated =
                |a: glam::DVec2, b: glam::DVec2, p: glam::DVec2, q: glam::DVec2| {
                    (b - a).perp_dot(p - a) * (b - a).perp_dot(q - a) > 0.0
                        || a.max(b).cmplt(p.min(q)).any()
                        || p.max(q).cmplt(a.min(b)).any()
                };
            prop_assert!(
                separated(site, end, c, d) || separated(c, d, site, end),
                "crossing {parent}-{i} with {k}-{j}"
            );
        }
    }
    Ok(())
}

fn rectangle(size: Vec2) -> Tile {
    Tile {
        low: -size / framing::VIEWPORT,
        high: size / framing::VIEWPORT,
    }
}

fn check(
    layout: &mut Layout,
    size: Vec2,
) -> Result<f64, proptest::test_runner::TestCaseError> {
    let tile = rectangle(size);
    let width = place(layout, tile);
    prop_assert!(width.is_finite() && width > 0.0);
    assert_edges(layout)?;
    let cores = crate::scene::core_radii(layout, 1.0);
    let glyph = Theme::neon().glyph_transform().scale;
    prop_assert_eq!(glyph.x.to_bits(), glyph.y.to_bits());
    let mut centres = Vec::new();
    let room = tile.usable();
    for (id, file) in layout.files() {
        let owner = layout.dir(file.dir);
        prop_assert_eq!(
            (file.draw_scale(layout) * glyph.x).to_bits(),
            width.to_bits()
        );
        let p = file.position.as_dvec2();
        centres.push(p);
        for (i, node) in layout.dirs() {
            let Some(parent) = node.parent else { continue };
            if i != file.dir && parent != file.dir {
                prop_assert!(
                    crate::layout::misses_square(
                        node.position.as_dvec2(),
                        layout.dir(parent).position.as_dvec2(),
                        p,
                        f64::from(width) * 0.5 + cores[i]
                    ),
                    "file {id} under edge {parent}-{i}"
                );
            }
        }
        for sign in [
            Vec2::ONE,
            Vec2::new(-1.0, 1.0),
            -Vec2::ONE,
            Vec2::new(1.0, -1.0),
        ] {
            let corner = p + sign.as_dvec2() * f64::from(width) * 0.5;
            let point = framing::world_to_field(corner.as_vec2());
            prop_assert!(
                point.cmpge(room.low - 1e-5).all()
                    && point.cmple(room.high + 1e-5).all()
            );
            let own = corner.distance_squared(owner.position.as_dvec2());
            for (j, other) in layout.dirs().filter(|(j, _)| *j != file.dir) {
                prop_assert!(
                    own < corner.distance_squared(other.position.as_dvec2()),
                    "file {id}, rival {j}, corner {corner:?}"
                );
            }
        }
    }
    centres.sort_unstable_by(|a, b| a.x.total_cmp(&b.x));
    let span = f64::from(width);
    for (i, &p) in centres.iter().enumerate() {
        for q in centres[i + 1..].iter().take_while(|q| q.x - p.x < span) {
            prop_assert!((p.y - q.y).abs() >= span, "overlap at {p:?} and {q:?}");
        }
    }
    Ok((span / f64::from(framing::WORLD_UNITS_PER_REFERENCE_PIXEL)).powi(2))
}

fn distribution(name: &str, mut values: Vec<f64>) {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    let median = values[(n - 1) / 2].midpoint(values[n / 2]);
    println!(
        "{name} n={n} min={:.8} median={median:.8} max={:.8}",
        values[0],
        values[n - 1]
    );
}

#[test]
fn a_crowded_minimum_tile_grows_to_either_aspect_limit() {
    let tree = Tree {
        parents: vec![0; 1_999],
        files: vec![1; 2_000],
    };
    let mut layout = tree.settle();
    let original = check(&mut layout, Vec2::splat(16.0)).unwrap();
    for size in [Vec2::new(80.0, 16.0), Vec2::new(16.0, 32.0)] {
        assert!(check(&mut layout, size).unwrap() > original);
    }
}

#[test]
fn a_single_file_still_grows_when_the_shorter_side_stays_fixed() {
    let mut layout = Tree {
        parents: Vec::new(),
        files: vec![1],
    }
    .settle();
    let original = check(&mut layout, Vec2::new(3072.0, 2160.0)).unwrap();
    assert!(check(&mut layout, Vec2::new(3840.0, 2160.0)).unwrap() > original);
}

/// The glyph areas of `tree` as it settles in tiles of `sizes` in turn.
fn areas(tree: &Tree, sizes: [Vec2; 2]) -> [f64; 2] {
    let mut layout = tree.settle();
    let poses = super::refit::Pose::resting_on(&layout, sizes.map(rectangle));
    std::array::from_fn(|i| {
        poses[i].show(&mut layout);
        check(&mut layout, sizes[i]).unwrap()
    })
}

#[test]
fn a_few_files_at_their_largest_keep_their_size_in_a_wider_tile() {
    let tree = Tree {
        parents: vec![0; 5],
        files: vec![1, 1, 1, 2, 1, 1],
    };
    let sizes = [2481.0, 3806.0].map(|width| Vec2::new(width, 993.0));
    let [narrow, wide] = areas(&tree, sizes);
    assert!(wide >= narrow, "glyph area {narrow} to {wide}");
}

#[test]
fn a_tree_stands_still_rather_than_move_to_smaller_files() {
    let tree = Tree {
        parents: (0..18).map(|i| i * 5 % (i + 1)).collect(),
        files: vec![1; 19],
    };
    let sizes = [2400.0, 3100.0].map(|height| Vec2::new(1800.0, height));
    let [low, high] = areas(&tree, sizes);
    assert!(high >= low, "glyph area {low} to {high}");
}

#[test]
fn growing_either_side_increases_settled_square_area() {
    let mut runner = TestRunner::new(crate::tile_planner::property_config(16));
    let stats = RefCell::new(Vec::new());
    let minimum = RefCell::new(None::<(f64, Tree, Vec2, Vec2)>);
    runner
        .run(&(trees(), growth()), |(tree, (small, big))| {
            let mut layout = tree.settle();
            let [first, second] = super::refit::Pose::resting_on(
                &layout,
                [rectangle(small), rectangle(big)],
            );
            first.show(&mut layout);
            let a = check(&mut layout, small)?;
            second.show(&mut layout);
            let b = check(&mut layout, big)?;
            let ratio =
                f64::from(big.element_product()) / f64::from(small.element_product());
            prop_assert!(ratio >= 1.25 && big.cmpge(small).all());
            prop_assert!(b > a, "glyph area {a} to {b} at {small} to {big}");
            let elasticity = (b / a).ln() / ratio.ln();
            let files = f64::from(crate::model::count(layout.present_files()));
            let mut least = minimum.borrow_mut();
            if least.as_ref().is_none_or(|(value, ..)| elasticity < *value) {
                *least = Some((elasticity, tree, small, big));
            }
            stats.borrow_mut().push((
                elasticity,
                [
                    a * files / f64::from(small.element_product()),
                    b * files / f64::from(big.element_product()),
                ],
            ));
            Ok(())
        })
        .unwrap();
    let (elasticity, coverage): (Vec<_>, Vec<_>) =
        stats.into_inner().into_iter().unzip();
    println!(
        "elasticity below 0.25={} below 0.5={}",
        elasticity.iter().filter(|&&e| e < 0.25).count(),
        elasticity.iter().filter(|&&e| e < 0.5).count()
    );
    distribution("elasticity", elasticity);
    if let Some((_, tree, small, big)) = minimum.into_inner() {
        println!("Least elastic case {small} to {big} with {tree:?}");
    }
    distribution("coverage", coverage.into_iter().flatten().collect());
}
