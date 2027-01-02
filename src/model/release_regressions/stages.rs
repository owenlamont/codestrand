//! One repository whose files and directories come and go in stages.
use super::*;
use crate::timeline::{FileChange, Kind};
use glam::Vec2;
use proptest::{prelude::*, test_runner::TestRunner};
use std::collections::BTreeSet;

type Files = BTreeSet<String>;

/// A stage adds files to a directory, or takes a whole subtree away.
#[derive(Clone, Debug)]
struct Stage {
    grows: bool,
    dir: usize,
    nested: bool,
    files: usize,
}

fn stages() -> impl Strategy<Value = Vec<Stage>> {
    let stage = (
        prop::bool::weighted(0.7),
        0..64_usize,
        any::<bool>(),
        1..24_usize,
    )
        .prop_map(|(grows, dir, nested, files)| Stage {
            grows,
            dir,
            nested,
            files,
        });
    prop::collection::vec(stage, 6..18)
}

/// The files after each day of three stages, always including `seed`.
fn days(stages: &[Stage]) -> Vec<Files> {
    let mut dirs = vec![String::new()];
    let mut files = Files::from(["seed".to_owned()]);
    let mut days = Vec::new();
    for (i, stage) in stages.iter().enumerate() {
        let mut dir = dirs[stage.dir % dirs.len()].clone();
        if stage.grows {
            if stage.nested {
                dir = format!("{dir}{i}/");
                dirs.push(dir.clone());
            }
            files.extend((0..stage.files).map(|file| format!("{dir}f{i}-{file}")));
        } else if !dir.is_empty() {
            files.retain(|file| !file.starts_with(&dir));
        }
        if i % 3 == 2 {
            days.push(files.clone());
        }
    }
    days
}

fn change(path: &str, kind: Kind) -> FileChange {
    FileChange {
        path: path.to_owned(),
        kind,
        insertions: 1,
        removals: 0,
        samples: Vec::new(),
    }
}

/// Plays each day followed by edits to `seed`, with the longest run after the last day.
fn play(days: &[Files]) -> Simulation {
    const QUIET: i64 = 16;
    let empty = Files::new();
    let before = std::iter::once(&empty).chain(days);
    let events = before.zip(days).enumerate().flat_map(|(day, (old, new))| {
        let added = new.difference(old).map(|path| change(path, Kind::Added));
        let gone = old.difference(new).map(|path| change(path, Kind::Deleted));
        let start = i64::try_from(day).unwrap() * QUIET;
        let rests = if day + 1 == days.len() {
            3 * QUIET
        } else {
            QUIET
        };
        let quiet = (1..rests).map(move |rest| {
            Event::at(
                (start + rest) * 86_400,
                vec![change("seed", Kind::Modified)],
            )
        });
        std::iter::once(Event::at(start * 86_400, added.chain(gone).collect()))
            .chain(quiet)
    });
    let (theme, contributors) = (Theme::neon(), Mappings::default());
    Simulation::new(events.collect(), &Options::default(), &theme, &contributors)
}

/// The centre of each file shown, with those that leave or without, the directory it is
/// in and half its side.
fn squares(sim: &Simulation, leaving: bool) -> Vec<(Vec2, usize, f32)> {
    let side = sim.theme().glyph_transform().scale.x;
    let layout = sim.layout();
    let shown = layout.files().filter(|(_, file)| {
        file.presence > 0.0
            && (leaving || file.state != crate::layout::Presence::Leaving)
    });
    shown
        .map(|(_, file)| {
            (
                file.position,
                file.dir,
                0.5 * side * file.draw_scale(layout),
            )
        })
        .collect()
}

/// The pairs of files of which one covers part of the other.
fn covered(squares: &[(Vec2, usize, f32)]) -> usize {
    let pairs = squares.iter().enumerate().flat_map(|(i, a)| {
        squares[i + 1..].iter().filter(move |b| {
            let apart = (a.0 - b.0).abs().max_element();
            apart < 0.999 * (a.2 + b.2)
        })
    });
    pairs.count()
}

fn side(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    (b - a).perp_dot(c - a)
}

fn cross([a, b]: [Vec2; 2], [c, d]: [Vec2; 2]) -> bool {
    side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
}

/// The rules of a settled drawing, told from what is shown alone.
fn judge(sim: &Simulation) -> Result<(), TestCaseError> {
    let layout = sim.layout();
    let dirs: Vec<_> = layout.dirs().filter(|(_, dir)| dir.scale > 0.0).collect();
    let edges: Vec<_> = dirs
        .iter()
        .filter_map(|(id, dir)| {
            let parent = dir.parent?;
            Some(([layout.dir(parent).position, dir.position], [parent, *id]))
        })
        .collect();
    for (i, (a, ends)) in edges.iter().enumerate() {
        for (b, others) in &edges[i + 1..] {
            let apart = others.iter().all(|end| !ends.contains(end));
            prop_assert!(!(apart && cross(*a, *b)), "{ends:?} crosses {others:?}");
        }
    }
    let squares = squares(sim, true);
    prop_assert_eq!(covered(&squares), 0);
    for &(centre, own, half) in &squares {
        let corners = [
            Vec2::ONE,
            Vec2::NEG_ONE,
            Vec2::new(1.0, -1.0),
            Vec2::new(-1.0, 1.0),
        ]
        .map(|corner| centre + half * corner);
        let (home, tile) = (layout.dir(own).position, layout.dir(own).repository);
        let others = dirs
            .iter()
            .filter(|(id, dir)| *id != own && dir.repository == tile);
        for (id, dir) in others {
            for corner in corners {
                let (near, far) =
                    (corner.distance(home), corner.distance(dir.position));
                prop_assert!(near < far * 1.0001, "a file of {own} is nearer to {id}");
            }
        }
        for (edge, ends) in edges.iter().filter(|(_, ends)| !ends.contains(&own)) {
            let [c0, c1, c2, c3] = corners;
            let hit = cross(*edge, [c0, c1]) || cross(*edge, [c2, c3]);
            prop_assert!(!hit, "the edge {ends:?} is under a file of {own}");
        }
    }
    Ok(())
}

/// The size that `files` get when they are all there is.
fn fresh(files: &Files) -> f32 {
    let mut sim = play(std::slice::from_ref(files));
    for _ in 0..sim.end_tick() {
        sim.tick_layout();
    }
    squares(&sim, false)[0].2
}

fn check_drawing(days: &[Files]) -> Result<(), TestCaseError> {
    let mut sim = play(days);
    let (mut settled, mut covering, mut size) = (0, 0, 0.0);
    let ticks = sim.end_tick();
    for _ in 0..ticks {
        sim.tick_layout();
        let squares = squares(&sim, false);
        size = squares.first().map_or(0.0, |square| square.2);
        if sim.flies(0) {
            covering += u64::from(covered(&squares) > 0);
        } else {
            settled += 1;
            judge(&sim)?;
        }
    }
    prop_assert!(settled > 0);
    let best = fresh(&days[days.len() - 1]);
    prop_assert!(size > 0.7 * best, "files of {size} that could be {best}");
    prop_assert!(
        8 * covering < ticks,
        "files cover each other for {covering} ticks"
    );
    Ok(())
}

#[test]
fn a_changing_repository_comes_back_to_nearly_its_best_drawing() {
    let mut runner = TestRunner::new(generated::property_config(12));
    runner
        .run(&stages(), |history| check_drawing(&days(&history)))
        .unwrap();
}

#[test]
fn files_at_the_root_regain_their_size_after_the_last_child_goes() {
    let mut root = Files::from(["seed".to_owned()]);
    root.extend((0..30).map(|i| format!("f{i}")));
    for files in 1..=2 {
        let mut both = root.clone();
        both.extend((0..files).map(|i| format!("a/f{i}")));
        check_drawing(&[both, root.clone()]).unwrap();
    }
}

#[test]
fn a_repository_can_lose_every_file_and_get_them_back() {
    for repository in 0..2 {
        let all = |kind: Kind| -> Vec<_> {
            let path = |i| format!("{}/{i}", i % 7);
            (0..200).map(|i| change(&path(i), kind.clone())).collect()
        };
        let mut events = Vec::new();
        for day in 0..120 {
            events.push(write(1 - repository, day, ["kept".to_owned()]));
            let changes = match day {
                0 | 100 => all(Kind::Added),
                20 => all(Kind::Deleted),
                _ => continue,
            };
            let author = Identity::new("Ada", "ada@example.test");
            events.push(namespaced_event(repository, day, author, changes));
        }
        let mut sim = Simulation::with_repositories(
            events,
            &Options::default(),
            &Theme::neon(),
            &Mappings::default(),
            &["first".to_owned(), "second".to_owned()],
        );
        let shown = |sim: &Simulation| {
            let files = sim.layout().files();
            let dirs = files.map(|(_, file)| sim.layout().dir(file.dir).repository);
            dirs.filter(|&of| of == repository).count()
        };
        let mut empty = 0;
        for _ in 0..sim.end_tick() {
            sim.tick_layout();
            empty += usize::from(shown(&sim) == 0);
        }
        assert!(empty > 600, "empty for only {empty} ticks");
        assert_eq!(shown(&sim), 200);
        judge(&sim).unwrap();
    }
}
