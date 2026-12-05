use super::{Layout, Sequence, check_memory};
use crate::tile_planner::{Error, Service, Timeline};

#[derive(Default)]
pub(super) struct Forecast {
    tiles: Vec<Tile>,
}

#[derive(Default)]
struct Tile {
    spans: Vec<Span>,
    last_reset: usize,
}

struct Span {
    start: usize,
    end: usize,
    low: usize,
    high: usize,
}

impl Span {
    fn contains(&self, rank: usize) -> bool {
        (self.low..=self.high).contains(&rank)
    }
}

impl Tile {
    fn record(&mut self, commit: usize, low: usize, high: usize) -> u128 {
        if let Some(span) = self
            .spans
            .last_mut()
            .filter(|span| (span.low, span.high, span.end) == (low, high, commit))
        {
            span.end += 1;
            return 0;
        }
        let capacity = self.spans.capacity();
        self.spans.push(Span {
            start: commit,
            end: commit + 1,
            low,
            high,
        });
        ((self.spans.capacity() - capacity) * size_of::<Span>()) as u128
    }

    fn at(&self, commit: usize) -> Option<&Span> {
        let end = self.spans.partition_point(|span| span.start <= commit);
        end.checked_sub(1)
            .map(|i| &self.spans[i])
            .filter(|span| commit < span.end)
    }
}

impl Forecast {
    pub fn new(
        timeline: Timeline<'_>,
        commits: &[Service],
        limit: u128,
    ) -> Result<Self, Error> {
        let working = timeline.births.len() as u128
            * (size_of::<usize>() + size_of::<bool>()) as u128;
        check_memory(
            0,
            working + timeline.births.len() as u128 * size_of::<Tile>() as u128,
            limit,
        )?;
        let mut forecast = Self {
            tiles: (0..timeline.births.len())
                .map(|_| Tile::default())
                .collect(),
        };
        let mut seen: Vec<_> = timeline
            .births
            .iter()
            .enumerate()
            .map(|(id, &(start, _))| start == 0 && timeline.live_files[0][id] > 0.0)
            .collect();
        let mut order = Vec::with_capacity(seen.len());
        let mut bytes = forecast.bytes() + working;
        for (commit, service) in commits.iter().enumerate() {
            seen[service.repository] = true;
            let counts = &timeline.live_files[service.tick];
            order.clear();
            order.extend((0..counts.len()).filter(|&id| {
                seen[id]
                    && timeline.archives[id]
                        .is_none_or(|exit| exit.start > service.tick as u64)
            }));
            order.sort_unstable_by(|&a, &b| counts[b].total_cmp(&counts[a]));
            let mut low = 0;
            for group in
                order.chunk_by(|&a, &b| counts[a].to_bits() == counts[b].to_bits())
            {
                let high = low + group.len() - 1;
                for &id in group {
                    bytes += forecast.tiles[id].record(commit, low, high);
                    check_memory(service.tick, bytes, limit)?;
                }
                low = high + 1;
            }
        }
        Ok(forecast)
    }

    pub fn bytes(&self) -> u128 {
        (self.tiles.capacity() * size_of::<Tile>()) as u128
            + self
                .tiles
                .iter()
                .map(|tile| super::super::buffer_bytes(&tile.spans))
                .sum::<u128>()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    pub fn update(
        &mut self,
        displays: impl Iterator<Item = (usize, usize)>,
        events: &[super::Event],
        opening: &Layout,
    ) {
        if self.is_empty() {
            return;
        }
        for (commit, tick) in displays {
            let index = events.partition_point(|e| e.start <= tick);
            let event = index.checked_sub(1).map(|i| &events[i]);
            let mut order: Vec<_> = event.map_or_else(
                || opening.order().collect(),
                |event| self.displayed_order(commit, tick, event),
            );
            order.retain(|&id| self.tiles[id].at(commit).is_some());
            for (rank, id) in order.into_iter().enumerate() {
                if self.tiles[id].at(commit).is_some_and(|s| s.contains(rank)) {
                    self.tiles[id].last_reset = commit + 1;
                }
            }
        }
    }

    fn displayed_order(
        &mut self,
        commit: usize,
        tick: usize,
        event: &super::Event,
    ) -> Vec<usize> {
        let seq = &event.sequence;
        if tick >= event.start + seq.ticks {
            return seq.after.order().collect();
        }
        let mut order: Vec<_> = seq.before.order().collect();
        for (id, _, end) in event
            .birth_intervals()
            .filter(|&(_, start, _)| start <= tick)
        {
            if tick < end {
                self.tiles[id].last_reset = commit + 1;
            }
            let position = seq
                .after
                .order()
                .skip_while(|&next| next != id)
                .find_map(|next| order.iter().position(|&present| present == next))
                .unwrap_or(order.len());
            order.insert(position, id);
        }
        order
    }

    fn live_order<'a>(
        &'a self,
        layout: &'a Layout,
        commit: usize,
    ) -> impl Iterator<Item = usize> + 'a {
        layout
            .order()
            .filter(move |&id| self.tiles[id].at(commit).is_some())
    }

    pub fn next_overdue(
        &self,
        layout: &Layout,
        clock: &super::clock::Clock<'_>,
        motion: crate::tile_planner::MotionOptions,
    ) -> Option<usize> {
        if self.is_empty() {
            return None;
        }
        let displayed = clock.displayed();
        self.live_order(layout, displayed)
            .enumerate()
            .filter_map(|(rank, id)| {
                let tile = &self.tiles[id];
                let span = tile.at(displayed)?;
                let index = span
                    .start
                    .max(tile.last_reset)
                    .saturating_add(motion.overdue_commits);
                (index >= displayed && !span.contains(rank) && index < span.end)
                    .then(|| clock.services().get(index).map(|s| s.tick + 1))
                    .flatten()
            })
            .min()
    }

    pub fn corrects(
        &self,
        sequence: &Sequence,
        displayed: usize,
        completed: usize,
        motion: crate::tile_planner::MotionOptions,
    ) -> bool {
        let Some(commit) = displayed.checked_sub(1) else {
            return false;
        };
        let before = super::admission::ranks(
            self.live_order(&sequence.before, commit),
            self.tiles.len(),
        );
        self.live_order(&sequence.after, commit)
            .enumerate()
            .any(|(rank, id)| {
                let tile = &self.tiles[id];
                tile.at(commit).is_some_and(|span| {
                    displayed.saturating_sub(span.start.max(tile.last_reset))
                        > motion.overdue_commits
                        && (span.end.saturating_sub(completed) as u64)
                            >= motion.stable_commits
                        && span.contains(rank)
                        && before[id].is_some_and(|old| !span.contains(old))
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile_planner::RepositoryExit;

    #[test]
    fn visible_newborn_and_archiving_tiles_do_not_displace_live_ranks() {
        let counts = [vec![3.0, 0.0, 2.0], vec![3.0, 1.0, 2.0]];
        let timeline = Timeline {
            live_files: &counts,
            births: &[(0, 0), (1, 1), (0, 0)],
            archives: &[Some(RepositoryExit { start: 1, end: 2 }), None, None],
        };
        let commits = [0, 1].map(|tick| Service {
            tick,
            repository: 2,
        });
        let mut forecast = Forecast::new(timeline, &commits, 1024).unwrap();
        let layout = Layout {
            columns: vec![super::super::super::columns::Column {
                rows: vec![vec![0, 1, 2]],
                reversed: vec![false],
                upward: false,
            }],
            ..Layout::default()
        };
        assert_eq!(forecast.live_order(&layout, 1).collect::<Vec<_>>(), [2]);
        forecast.update([(1, 1)].into_iter(), &[], &layout);
        assert_eq!(forecast.tiles[2].last_reset, 2);
    }

    #[test]
    fn optional_forecast_releases_its_memory_when_spans_exceed_the_budget() {
        use super::super::{Space, admission::Debt, clock::Clock};
        use crate::tile_planner::Services;
        let counts = [vec![1.0], vec![2.0]];
        let timeline = Timeline {
            live_files: &counts,
            births: &[(0, 0)],
            archives: &[None],
        };
        let clock = Clock::new(timeline, Services::default());
        let mut debt = Debt::new(1);
        let mut space = Space::new(0.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        space.motion.pause_ticks = 120;
        let budget = (size_of::<Tile>() + size_of::<usize>() + 1) as u128;
        assert_eq!(debt.prepare_forecast(timeline, &clock, space, 0, budget), 0);
        assert!(debt.forecast.is_empty());
    }

    #[test]
    fn tied_ranks_remain_stable_across_count_changes() {
        let counts = [
            vec![3.0, 2.0, 2.0],
            vec![5.0, 3.0, 3.0],
            vec![3.0, 3.0, 1.0],
            vec![3.0, 3.0, 1.0],
        ];
        let timeline = Timeline {
            live_files: &counts,
            births: &[(0, 0); 3],
            archives: &[None, None, Some(RepositoryExit { start: 3, end: 4 })],
        };
        let commits = [0, 1, 2, 3].map(|tick| Service {
            tick,
            repository: 1,
        });
        let forecast = Forecast::new(timeline, &commits, 1 << 20).unwrap();
        let ranks: Vec<_> = forecast.tiles[1]
            .spans
            .iter()
            .map(|s| (s.start..s.end, s.low..=s.high))
            .collect();
        assert_eq!(ranks, [(0..2, 1..=2), (2..4, 0..=1)]);
        assert!(forecast.tiles[2].at(3).is_none());
    }
}
