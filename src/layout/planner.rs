//! Where directories stand before anything plans how a repository is drawn, and the
//! drawings themselves.
use super::{Layout, parent_path};
use crate::{
    progress::{Progress, Stage},
    timeline::{Event, Kind},
};
use std::collections::HashSet;

mod tree;
pub(crate) use tree::Search;
pub(super) use tree::{Arrangement, Branches, EDGE_MARGIN, expired, offset};

impl Layout {
    #[cfg(test)]
    pub(crate) fn planned(events: &[Event]) -> Self {
        Self::scheduled(&events.iter().collect::<Vec<_>>(), 0, &Progress::default())
    }

    /// Finds the directories of `events`, whose paths all start with `skip` bytes of
    /// repository prefix that the layout omits, and puts them where all the files they
    /// ever hold would stand clear.
    pub(super) fn scheduled(
        events: &[&Event],
        skip: usize,
        progress: &Progress,
    ) -> Self {
        let mut layout = Self::empty();
        let mut paths = HashSet::new();
        for (index, event) in events.iter().enumerate() {
            progress.report(Stage::Directories, index as u64, events.len() as u64);
            for change in &event.changes {
                let path = &change.path[skip..];
                let dir = layout.ensure_dir(parent_path(path), None);
                if !matches!(change.kind, Kind::Deleted) && paths.insert(path) {
                    layout.dirs[dir].files += 1;
                }
            }
        }
        let mut children = vec![Vec::new(); layout.dirs.len()];
        for (index, dir) in layout.dirs.iter().enumerate() {
            if let Some(parent) = dir.parent {
                children[parent].push(index);
            }
        }
        let counts: Vec<_> = layout.dirs.iter().map(|dir| dir.files).collect();
        let homes = Branches {
            children: &children,
            counts: &counts,
            aspect: 1.0,
            deadline: None,
            limit: None,
            search: Search::FULL,
        }
        .rows();
        for (dir, home) in layout.dirs.iter_mut().zip(homes.points) {
            dir.live = dir.parent.is_none();
            (dir.files, dir.children) = (0, 0);
            (dir.home, dir.position) = (home, home);
        }
        layout
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        contributors::Mappings,
        model::{Options, Simulation},
        theme::Theme,
        timeline::FileChange,
    };
    use bevy::math::Vec2;

    pub(super) fn change(path: String, kind: Kind) -> FileChange {
        FileChange {
            path,
            kind,
            insertions: 1,
            removals: 0,
            samples: Vec::new(),
        }
    }

    pub(super) fn event(seconds: i64, changes: &[(&str, Kind)]) -> Event {
        Event::at(
            seconds,
            changes
                .iter()
                .map(|(path, kind)| change((*path).to_owned(), kind.clone()))
                .collect(),
        )
    }

    fn burst() -> Vec<Event> {
        let mut events = vec![event(0, &[("z/keep", Kind::Added)])];
        for day in 1..20 {
            events.push(event(day * 86_400, &[("a/keep", Kind::Modified)]));
        }
        let mut growth = event(20 * 86_400, &[]);
        growth.changes = (0..80)
            .map(|index| FileChange {
                path: format!("a/deep/{index}"),
                kind: Kind::Added,
                insertions: 1,
                removals: 0,
                samples: Vec::new(),
            })
            .collect();
        events.push(growth);
        events.push(event(
            21 * 86_400,
            &[(
                "z/moved",
                Kind::Moved {
                    from: "a/keep".to_owned(),
                },
            )],
        ));
        let mut deletion = event(22 * 86_400, &[]);
        deletion.changes = (0..79)
            .map(|index| FileChange {
                path: format!("a/deep/{index}"),
                kind: Kind::Deleted,
                insertions: 0,
                removals: 1,
                samples: Vec::new(),
            })
            .collect();
        events.push(deletion);
        events
    }

    #[test]
    fn retained_files_and_directories_have_bounded_tick_velocity_and_acceleration() {
        use std::collections::BTreeMap;
        let mut sim = Simulation::new(
            burst(),
            &Options::default(),
            &Theme::neon(),
            &Mappings::default(),
        );
        let dt = 1.0 / 60.0;
        let mut previous = BTreeMap::new();
        let mut velocities = BTreeMap::new();
        for tick in 0..950 {
            sim.advance_to(tick, 60);
            let positions: BTreeMap<_, _> = sim
                .layout()
                .files()
                .filter(|(_, file)| file.presence > 0.0)
                .map(|(id, file)| ((false, id), file.local_position))
                .chain(sim.layout().dirs().map(|(id, dir)| {
                    ((true, u64::try_from(id).unwrap()), dir.local_position)
                }))
                .collect();
            let mut next_velocities = BTreeMap::new();
            for (&id, &position) in &positions {
                let Some(&before) = previous.get(&id) else {
                    continue;
                };
                let velocity: Vec2 = (position - before) / dt;
                let most = sim.step(0) / dt;
                assert!(
                    velocity.length() <= most,
                    "speed {:?}: {} at {tick}",
                    id,
                    velocity.length()
                );
                if let Some(&before) = velocities.get(&id) {
                    let acceleration: Vec2 = (velocity - before) / dt;
                    assert!(
                        acceleration.length() <= 16.1 * most,
                        "acceleration {:?}: {} at {tick}",
                        id,
                        acceleration.length()
                    );
                }
                next_velocities.insert(id, velocity);
            }
            previous = positions;
            velocities = next_velocities;
        }
    }
}

#[cfg(test)]
mod probes {
    use super::*;
    use crate::{
        contributors::Mappings,
        model::{Options, Simulation},
        theme::Theme,
        timeline::Kind,
    };

    fn ev(seconds: i64, changes: Vec<(String, Kind)>) -> Event {
        Event::at(
            seconds,
            changes
                .into_iter()
                .map(|(path, kind)| super::tests::change(path, kind))
                .collect(),
        )
    }

    /// Whether the tree stands still, and so its directories are clear of each other.
    pub(super) fn assert_separated(sim: &Simulation) -> bool {
        if sim.flies(0) {
            return false;
        }
        let dirs: Vec<_> = sim.layout().dirs().collect();
        for (index, (_, a)) in dirs.iter().enumerate() {
            for (_, b) in &dirs[index + 1..] {
                assert!(
                    a.position.distance(b.position) + 0.0001 >= a.radius() + b.radius(),
                    "{} overlaps {} at {}",
                    a.path,
                    b.path,
                    sim.seconds()
                );
            }
        }
        true
    }

    fn audit(_name: &str, events: Vec<Event>, ticks: u32) {
        let mut sim = Simulation::new(
            events,
            &Options::default(),
            &Theme::neon(),
            &Mappings::default(),
        );
        let mut previous = std::collections::BTreeMap::new();
        let mut settled = 0;
        for _ in 0..ticks {
            sim.tick_layout();
            let still = assert_separated(&sim);
            settled += u32::from(still);
            for (id, file) in sim.layout().files() {
                if file.presence == 0.0 {
                    let gone = previous.remove(&id).is_none()
                        || file.state == crate::layout::Presence::Leaving;
                    assert!(gone, "{} vanished at {}", file.path, sim.seconds());
                } else if let Some(before) = previous.insert(id, file.local_position) {
                    assert!(file.local_position.distance(before) <= sim.step(0));
                }
                if !still || sim.layout().glide(id).is_some() {
                    continue;
                }
                let own = sim.layout().dir(file.dir);
                let place = own.local_position() + file.offset() * own.file_scale;
                assert!(
                    file.local_position.distance(place) < 1e-4,
                    "file {id} stands beside its slot at {}",
                    sim.seconds()
                );
                let half = 0.5
                    * file.draw_scale(sim.layout())
                    * sim.theme().glyph_transform().scale.x;
                for (i, other) in sim
                    .layout()
                    .dirs()
                    .filter(|(i, d)| *i != file.dir && d.repository == own.repository)
                {
                    let normal = other.position - own.position;
                    let extent = normal.dot(file.position - own.position)
                        + half * normal.abs().element_sum();
                    assert!(
                        2.0 * extent < normal.length_squared(),
                        "file {id} has a corner in cell {i}"
                    );
                }
            }
        }
        assert!(settled > 0, "the tree never stood still");
    }
    fn files(prefix: &str, n: usize, kind: &Kind) -> Vec<(String, Kind)> {
        (0..n)
            .map(|i| (format!("{prefix}/{i}"), kind.clone()))
            .collect()
    }

    #[test]
    fn probe_sibling_burst() {
        let mut events = vec![ev(
            0,
            (0..60)
                .map(|d| (format!("p/d{d}/seed"), Kind::Added))
                .collect(),
        )];
        for day in 1..5 {
            events.push(ev(day * 86_400, vec![("p/d0/seed".into(), Kind::Modified)]));
        }
        let mut big = Vec::new();
        for d in 0..60 {
            big.extend(files(&format!("p/d{d}"), 40, &Kind::Added));
        }
        events.push(ev(5 * 86_400, big));
        let mut del = Vec::new();
        for d in 0..60 {
            del.extend(files(&format!("p/d{d}"), 40, &Kind::Deleted));
        }
        events.push(ev(6 * 86_400, del));
        audit("sibling_burst", events, 60 * 10);
    }

    #[test]
    fn probe_far_rename() {
        let mut events = vec![ev(0, files("a/b/c/d", 30, &Kind::Added))];
        events.push(ev(86_400, files("z/y/x/w", 30, &Kind::Added)));
        for d in 0..20 {
            events.push(ev(
                2 * 86_400 + d,
                files(&format!("m{d}"), 30, &Kind::Added),
            ));
        }
        events.push(ev(
            3 * 86_400,
            (0..30)
                .map(|i| {
                    (
                        format!("z/y/x/w/r{i}"),
                        Kind::Moved {
                            from: format!("a/b/c/d/{i}"),
                        },
                    )
                })
                .collect(),
        ));
        events.push(ev(4 * 86_400, vec![("a/b/c/d/new".into(), Kind::Added)]));
        audit("far_rename", events, 60 * 8);
    }

    #[test]
    fn probe_root_burst_and_reactivation() {
        let mut events = vec![ev(0, files("x", 5, &Kind::Added))];
        events.push(ev(
            86_400,
            (0..400)
                .map(|i| (format!("r{i}.rs"), Kind::Added))
                .collect(),
        ));
        events.push(ev(2 * 86_400, files("x", 5, &Kind::Deleted)));
        events.push(ev(2 * 86_400 + 10, files("x", 50, &Kind::Added)));
        events.push(ev(
            3 * 86_400,
            (0..400)
                .map(|i| (format!("r{i}.rs"), Kind::Deleted))
                .collect(),
        ));
        audit("root_burst_reactivation", events, 60 * 7);
    }
}

#[cfg(test)]
mod rate_probe {
    use super::*;
    use crate::{
        contributors::Mappings,
        model::{Options, Simulation},
        theme::Theme,
        timeline::Kind,
    };

    #[test]
    fn probe_rate_change() {
        for factor in [0.25_f32, 4.0] {
            let ev = |s: i64, paths: Vec<String>| {
                Event::at(
                    s,
                    paths
                        .into_iter()
                        .map(|path| super::tests::change(path, Kind::Added))
                        .collect(),
                )
            };
            let mut events =
                vec![ev(0, (0..30).map(|d| format!("p/d{d}/seed")).collect())];
            for day in 1..40 {
                events.push(ev(day * 86_400, vec![format!("p/d{}/f{day}", day % 30)]));
            }
            for (k, day) in (40..46).enumerate() {
                events.push(ev(
                    day * 86_400,
                    (0..60).map(|i| format!("p/d{}/burst{i}", k * 5)).collect(),
                ));
            }
            let mut sim = Simulation::new(
                events,
                &Options::default(),
                &Theme::neon(),
                &Mappings::default(),
            );
            sim.change_rate(factor);
            let ticks = u32::try_from(sim.end_tick()).unwrap();
            let settled = (0..ticks).filter(|_| {
                sim.tick_layout();
                super::probes::assert_separated(&sim)
            });
            assert!(settled.count() > 0);
            sim.restart();
            let ticks = u32::try_from(sim.end_tick()).unwrap();
            let settled = (0..ticks).filter(|_| {
                sim.tick_layout();
                super::probes::assert_separated(&sim)
            });
            assert!(settled.count() > 0);
        }
    }
}
