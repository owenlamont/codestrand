//! Which directories and file slots playback shows, and when.
use super::Slots;
use crate::layout::Layout;

/// One stay of a directory, or of the files that hold one of its slots in turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Life {
    pub(super) dir: usize,
    /// `None` for the directory itself.
    pub(super) slot: Option<usize>,
    pub(super) from: usize,
    /// The tick that releases it, inclusive: its last frame still sweeps to there.
    pub(super) until: usize,
}

/// The directories, parents first, and occupied slots shown during a span of ticks.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Roster(pub(super) Vec<(usize, Vec<usize>)>);

impl Roster {
    /// Everything of `lives` shown at some tick of `span`, both ends inclusive.
    pub(super) fn during(
        lives: &[Life],
        span: std::ops::RangeInclusive<usize>,
    ) -> Self {
        let mut shown: Vec<_> = lives
            .iter()
            .filter(|life| life.from <= *span.end() && life.until >= *span.start())
            .map(|life| (life.dir, life.slot))
            .collect();
        shown.sort_unstable();
        shown.dedup();
        let mut dirs: Vec<(usize, Vec<usize>)> = Vec::new();
        for (dir, slot) in shown {
            // `None` sorts first, so a directory opens its own row.
            match slot {
                None => dirs.push((dir, Vec::new())),
                Some(slot) => {
                    let (owner, slots) = dirs.last_mut().expect("a slot's directory");
                    debug_assert_eq!(*owner, dir);
                    slots.push(slot);
                }
            }
        }
        Self(dirs)
    }
}

#[derive(Clone, Default, PartialEq)]
struct Shown {
    live: bool,
    files: usize,
    slots: Slots,
}

#[derive(Default)]
struct Watch {
    // Repositories whose directories renumber their slots cannot keep a pose.
    repository: Option<usize>,
    latest: Shown,
    current: Shown,
    /// The open life of the directory and of each slot.
    open: Option<usize>,
    slots: Vec<Option<usize>>,
}

/// Records the lives of a replay, tick by tick.
pub(crate) struct Survey {
    watched: Vec<Watch>,
    pub(super) lives: Vec<Vec<Life>>,
    pub(super) bytes: u128,
    remaining: u128,
    pub(super) limited: bool,
}

impl Survey {
    const LIFE: u128 = (2 * size_of::<Life>() + size_of::<Option<usize>>()) as u128;

    pub(crate) fn new(layout: &Layout, memory: u128) -> Self {
        let watched: Vec<_> = layout
            .dirs
            .iter()
            .map(|dir| Watch {
                repository: dir.keeps_slots.then_some(dir.repository),
                ..Watch::default()
            })
            .collect();
        let repositories = layout.dirs.iter().map(|dir| dir.repository + 1);
        let repositories = repositories.max().unwrap_or(0);
        let bytes = (watched.len() * size_of::<Watch>()
            + repositories * size_of::<Vec<Life>>()) as u128;
        Self {
            limited: bytes > memory,
            remaining: memory.saturating_sub(bytes),
            watched,
            lives: vec![Vec::new(); repositories],
            bytes,
        }
    }

    pub(crate) fn observe(&mut self, layout: &Layout, tick: usize) {
        self.sample(layout);
        self.mark(tick);
    }

    /// Reads the layout, replacing a sample that `mark` gave no tick.
    pub(crate) fn sample(&mut self, layout: &Layout) {
        if self.limited {
            return;
        }
        for (watch, dir) in self.watched.iter_mut().zip(&layout.dirs) {
            if watch.repository.is_none() {
                continue;
            }
            let known = |shown: &Shown| {
                shown.live && shown.files == dir.files && shown.slots.matches(dir)
            };
            let slots = if !dir.live {
                Slots::default()
            } else if known(&watch.latest) {
                continue;
            } else if known(&watch.current) {
                watch.current.slots.clone()
            } else {
                Slots::capture(dir)
            };
            watch.latest = Shown {
                live: dir.live,
                files: if dir.live { dir.files } else { 0 },
                slots,
            };
        }
    }

    /// Records the last sample as the layout at `tick`.
    pub(crate) fn mark(&mut self, tick: usize) {
        if self.limited {
            return;
        }
        for (id, watch) in self.watched.iter_mut().enumerate() {
            if watch.latest == watch.current {
                continue;
            }
            let lives = &mut self.lives[watch.repository.expect("watched directory")];
            let mut turn = |open: &mut Option<usize>, shown: bool, slot| {
                if shown == open.is_some() {
                    return;
                }
                if let Some(life) = open.take() {
                    lives[life].until = tick;
                    return;
                }
                *open = Some(lives.len());
                lives.push(Life {
                    dir: id,
                    slot,
                    from: tick,
                    until: usize::MAX,
                });
                self.bytes += Self::LIFE;
                self.limited |= self.remaining < Self::LIFE;
                self.remaining = self.remaining.saturating_sub(Self::LIFE);
            };
            let Shown { live, files, slots } = &watch.latest;
            turn(&mut watch.open, *live, None);
            let top = files.checked_sub(1).map_or(0, |last| slots.index(last) + 1);
            watch.slots.resize(watch.slots.len().max(top), None);
            for (slot, open) in watch.slots.iter_mut().enumerate() {
                turn(open, slots.position(*files, slot).is_ok(), Some(slot));
            }
            watch.current = watch.latest.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_lives_from_its_file_to_its_release_and_a_refill_lives_anew() {
        let paths = ["first", "removed", "last", "late/file"];
        let mut layout = Layout::planned_paths(&paths, 0);
        for path in &paths[..3] {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        let mut survey = Survey::new(&layout, 1 << 20);
        survey.observe(&layout, 0);
        layout.remove("removed", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        survey.observe(&layout, 5);
        layout.add("late/file", 0.0, 0);
        survey.observe(&layout, 6);
        layout.add("removed", 0.0, 0);
        // A sample without a tick is replaced by the next.
        survey.sample(&layout);
        survey.observe(&layout, 9);

        let root = |slot, from, until| Life {
            dir: 0,
            slot,
            from,
            until,
        };
        let lives = &survey.lives[0];
        let late: Vec<_> = lives.iter().filter(|life| life.dir != 0).collect();
        assert!(late.iter().all(|life| life.from == 6));
        assert_eq!(late.len(), 2);
        let lives: Vec<_> =
            lives.iter().copied().filter(|life| life.dir == 0).collect();
        assert_eq!(
            lives,
            [
                root(None, 0, usize::MAX),
                root(Some(0), 0, usize::MAX),
                root(Some(1), 0, 5),
                root(Some(2), 0, usize::MAX),
                root(Some(1), 9, usize::MAX),
            ]
        );
        let shown = |span| Roster::during(&lives, span).0;
        assert_eq!(shown(5..=5), [(0, vec![0, 1, 2])]);
        assert_eq!(shown(6..=8), [(0, vec![0, 2])]);
    }

    #[test]
    fn a_survey_out_of_memory_stops() {
        let mut layout = Layout::planned_paths(&["a", "b"], 0);
        layout.add("a", 0.0, 0);
        let empty = Survey::new(&layout, 1 << 20).bytes;
        let mut survey = Survey::new(&layout, empty + Survey::LIFE);
        survey.observe(&layout, 0);
        assert!(survey.limited);
    }
}
