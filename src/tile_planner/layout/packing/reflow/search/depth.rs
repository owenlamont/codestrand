use super::{
    Action, Budget, Builder, Compact, Error, Group, Key, Layout, LimitHit, Motion,
    ParallelIterator, ParallelSlice, Plan, Slots, Space, buffer_bytes, builder_bytes,
    compact_bytes, estimate, groups_bytes, order_bound, successors,
};
use std::collections::BTreeMap;

const TABLE_BYTES: u128 = 32 * 1024 * 1024;

#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct Best {
    duration: usize,
    key: Key,
    actions: Vec<Action>,
}

struct Outcome {
    best: Option<Best>,
    next: usize,
    expanded: usize,
    peak: u128,
    work: usize,
    stopped: Option<LimitHit>,
}

struct Worker<'a> {
    goal: &'a Layout,
    space: Space,
    threshold: usize,
    duration: usize,
    work_limit: usize,
    work_per_action: usize,
    deadline: Option<std::time::Instant>,
    table: BTreeMap<Key, (usize, usize)>,
    table_bytes: u128,
    table_limit: u128,
    stack_bytes: u128,
    memory_limit: u128,
    source_tick: usize,
    outcome: Outcome,
}

fn ordered_actions(current: &Layout, goal: &Layout) -> Vec<(usize, Action)> {
    let mut projected = Slots::from_layout(current);
    let wanted = Slots::from_layout(goal);
    let bound = order_bound::Target::new(goal);
    let mut scratch = Vec::new();
    let mut actions: Vec<_> = projected
        .actions(&wanted)
        .into_iter()
        .map(|action| {
            let undo = projected.apply_mut(action, &mut scratch);
            let remaining = bound.estimate_with(&projected, &mut scratch);
            projected.apply_mut(undo, &mut scratch);
            (remaining, action)
        })
        .collect();
    actions.sort_unstable();
    actions
}

fn affected_columns(
    before: &Layout,
    edge: &Builder,
    action: Action,
) -> Option<(usize, usize)> {
    if !matches!(
        action,
        Action::Swap(..)
            | Action::SettledSwap(..)
            | Action::Insert { .. }
            | Action::SeamSwap { .. }
    ) {
        return None;
    }
    let mut members: Vec<_> =
        edge.moves.iter().flat_map(Motion::participants).collect();
    members.extend(
        before
            .gutters
            .iter()
            .zip(&edge.current.gutters)
            .enumerate()
            .filter_map(|(id, (a, b))| (a != b).then_some(id)),
    );
    let columns: Vec<_> = before
        .columns
        .iter()
        .enumerate()
        .filter_map(|(column, rows)| {
            rows.members()
                .any(|id| members.contains(&id))
                .then_some(column)
        })
        .collect();
    Some((*columns.first()?, *columns.last()?))
}

impl Worker<'_> {
    fn spend(&mut self, actions: usize) -> bool {
        if self
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            self.outcome.stopped = Some(LimitHit::Time);
            return false;
        }
        let cost = actions.saturating_mul(self.work_per_action);
        if cost > self.work_limit - self.outcome.work {
            self.outcome.stopped = Some(LimitHit::Work);
            return false;
        }
        self.outcome.work += cost;
        true
    }

    fn check(&mut self, transient: u128) -> Result<(), Error> {
        let retained = self.stack_bytes + self.table_bytes + transient;
        self.outcome.peak = self.outcome.peak.max(retained);
        if retained > self.memory_limit {
            return Err(Error::MemoryLimit {
                source_tick: self.source_tick,
                retained,
                limit: self.memory_limit,
            });
        }
        Ok(())
    }

    fn visit(
        &mut self,
        current: &Layout,
        elapsed: usize,
        actions: &mut Vec<Action>,
        previous: Option<(Action, (usize, usize))>,
    ) -> Result<(), Error> {
        let retained = current.heap_bytes();
        self.stack_bytes += retained;
        let result = self.visit_inner(current, elapsed, actions, previous);
        self.stack_bytes -= retained;
        result
    }

    fn record_goal(
        &mut self,
        current: &Layout,
        key: Key,
        elapsed: usize,
        path: &[Action],
    ) -> Result<(), Error> {
        let mut terminal = Builder::new(current.clone(), self.space);
        terminal.resize(self.goal.clone());
        self.check(builder_bytes(&terminal))?;
        let duration =
            elapsed + terminal.moves.iter().map(Motion::duration).sum::<usize>();
        self.duration = self.duration.min(duration);
        let candidate = Best {
            duration,
            key,
            actions: path.to_vec(),
        };
        if self
            .outcome
            .best
            .as_ref()
            .is_none_or(|known| candidate < *known)
        {
            self.outcome.best = Some(candidate);
        }
        Ok(())
    }

    fn visit_inner(
        &mut self,
        current: &Layout,
        elapsed: usize,
        path: &mut Vec<Action>,
        previous: Option<(Action, (usize, usize))>,
    ) -> Result<(), Error> {
        if !self.spend(0) {
            return Ok(());
        }
        self.check(buffer_bytes(path))?;
        let bound = estimate(current, self.goal, self.space);
        let count = cost(path);
        if count + bound.0 > self.threshold {
            self.outcome.next = self.outcome.next.min(count + bound.0);
            return Ok(());
        }
        if elapsed + bound.1 > self.duration {
            return Ok(());
        }
        let key = Key::new(current);
        if super::reaches_goal(current, self.goal) {
            return self.record_goal(current, key, elapsed, path);
        }
        if self
            .table
            .get(&key)
            .is_some_and(|&known| known < (count, elapsed))
        {
            return Ok(());
        }
        let entry_bytes = key.heap_bytes() + 128;
        if self.table_bytes + entry_bytes > self.table_limit {
            self.table.clear();
            self.table_bytes = 0;
        }
        if entry_bytes <= self.table_limit
            && self.table.insert(key, (count, elapsed)).is_none()
        {
            self.table_bytes += entry_bytes;
        }
        self.outcome.expanded += 1;
        let actions = ordered_actions(current, self.goal);
        if !self.spend(actions.len()) {
            return Ok(());
        }
        let action_bytes = buffer_bytes(&actions);
        self.stack_bytes += action_bytes;
        for (remaining, action) in actions {
            if !self.spend(0) {
                break;
            }
            let required = count + action.cost() + remaining;
            if required > self.threshold {
                self.outcome.next = self.outcome.next.min(required);
                continue;
            }
            let Some(edge) =
                successors::construct(current, self.goal, self.space, action)
            else {
                continue;
            };
            self.check(builder_bytes(&edge))?;
            let columns = affected_columns(current, &edge, action);
            if let (Some((old, (low, high))), Some((next_low, next_high))) =
                (previous, columns)
                && action < old
                && (high < next_low || next_high < low)
            {
                continue;
            }
            let elapsed = elapsed
                + edge
                    .moves
                    .iter()
                    .map(super::super::construct::Motion::duration)
                    .sum::<usize>();
            let next = edge.current;
            drop(edge.moves);
            path.push(action);
            let result = self.visit(
                &next,
                elapsed,
                path,
                columns.map(|columns| (action, columns)),
            );
            path.pop();
            result?;
            if self.outcome.stopped.is_some() {
                break;
            }
        }
        self.stack_bytes -= action_bytes;
        Ok(())
    }
}

struct Layer<'a> {
    before: &'a Layout,
    goal: &'a Layout,
    space: Space,
    threshold: usize,
    branch_budget: usize,
    work_per_action: usize,
    deadline: Option<std::time::Instant>,
    table_limit: u128,
    worker_limit: u128,
    source_tick: usize,
}

impl Layer<'_> {
    fn finish(
        &self,
        best: Best,
        mut upper: Option<Plan>,
        memory: (u128, u128),
        progress: &Progress,
        stopped: Option<LimitHit>,
    ) -> Result<Plan, Error> {
        let (root, limit) = memory;
        let (motions, groups) =
            replay(self.before, self.goal, self.space, &best.actions);
        let retained = root + compact_bytes(&motions) + groups_bytes(&groups);
        if retained > limit {
            if let Some(mut plan) = upper.take() {
                plan.expanded = progress.expanded;
                plan.peak_bytes = plan.peak_bytes.max(progress.peak);
                plan.lower_bound = self.threshold;
                plan.limit_hit = Some(LimitHit::Memory);
                return Ok(plan);
            }
            return Err(Error::MemoryLimit {
                source_tick: self.source_tick,
                retained,
                limit,
            });
        }
        Ok(Plan {
            lower_bound: cost(&best.actions),
            limit_hit: stopped,
            primitives: cost(&best.actions),
            motions,
            groups,
            expanded: progress.expanded,
            peak_bytes: progress.peak.max(retained),
            actions: best.actions,
        })
    }

    fn branch(&self, first: Option<(usize, Action)>) -> Result<Outcome, Error> {
        let mut worker = Worker {
            goal: self.goal,
            space: self.space,
            threshold: self.threshold,
            duration: usize::MAX,
            work_limit: self.branch_budget,
            work_per_action: self.work_per_action,
            deadline: self.deadline,
            table: BTreeMap::new(),
            table_bytes: 0,
            table_limit: self.table_limit,
            stack_bytes: 0,
            memory_limit: self.worker_limit,
            source_tick: self.source_tick,
            outcome: Outcome {
                best: None,
                next: usize::MAX,
                expanded: 0,
                peak: 0,
                work: 0,
                stopped: None,
            },
        };
        let result = self.start(&mut worker, first);
        match result {
            Ok(()) => {}
            Err(Error::MemoryLimit { .. }) => {
                worker.outcome.stopped = Some(LimitHit::Memory);
            }
            Err(error) => return Err(error),
        }
        Ok(worker.outcome)
    }

    fn start(
        &self,
        worker: &mut Worker<'_>,
        first: Option<(usize, Action)>,
    ) -> Result<(), Error> {
        let Some((remaining, action)) = first else {
            return worker.visit(self.before, 0, &mut Vec::new(), None);
        };
        if action.cost() + remaining > self.threshold {
            worker.outcome.next = action.cost() + remaining;
            return Ok(());
        }
        if !worker.spend(1) {
            return Ok(());
        }
        if let Some(edge) =
            successors::construct(self.before, self.goal, self.space, action)
        {
            worker.check(builder_bytes(&edge))?;
            let elapsed = edge.moves.iter().map(Motion::duration).sum();
            let columns = affected_columns(self.before, &edge, action);
            let current = edge.current;
            drop(edge.moves);
            worker.visit(
                &current,
                elapsed,
                &mut vec![action],
                columns.map(|columns| (action, columns)),
            )?;
        }
        Ok(())
    }

    fn run(
        &self,
        actions: &[(usize, Action)],
        threads: usize,
    ) -> Result<Vec<Outcome>, Error> {
        if super::reaches_goal(self.before, self.goal) {
            return self.branch(None).map(|outcome| vec![outcome]);
        }
        actions
            .par_chunks(actions.len().div_ceil(threads).max(1))
            .map(|chunk| {
                chunk
                    .iter()
                    .map(|&action| self.branch(Some(action)))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|chunks| chunks.into_iter().flatten().collect())
    }
}

/// The primitives a route of `actions` stands for.
pub(super) fn cost(actions: &[Action]) -> usize {
    actions.iter().map(|action| action.cost()).sum()
}

fn replay(
    before: &Layout,
    goal: &Layout,
    space: Space,
    actions: &[Action],
) -> (Vec<Compact>, Vec<Group>) {
    let mut current = before.clone();
    let mut edges = Vec::new();
    for &action in actions {
        let edge = successors::construct(&current, goal, space, action)
            .expect("winning geometry reproducible");
        edges.push((Group::new(0, &current, &edge.current), edge.moves));
        current = edge.current;
    }
    let mut terminal = Builder::new(current.clone(), space);
    terminal.resize(goal.clone());
    edges.push((Group::new(0, &current, goal), terminal.moves));
    let mut motions = Vec::new();
    let mut groups = Vec::new();
    super::compact_edges(edges, space, &mut motions, &mut groups);
    (motions, groups)
}
struct Progress {
    expanded: usize,
    peak: u128,
}

impl Progress {
    fn record(&mut self, outcomes: &[Outcome], root: u128, threads: usize) {
        self.expanded += 1 + outcomes
            .iter()
            .map(|outcome| outcome.expanded)
            .sum::<usize>();
        self.peak = self.peak.max(
            root + outcomes
                .iter()
                .map(|outcome| outcome.peak)
                .max()
                .unwrap_or(0)
                * threads as u128,
        );
    }
}

/// Improves `upper` until the budget stops the search, and never loses it.
pub(super) fn improve(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    source_tick: usize,
    upper: Plan,
    budget: Budget,
) -> Result<Plan, Error> {
    search(before, goal, space, limit, source_tick, Some(upper), budget)
}

/// The shortest executable route within `work`, searched without a deadline;
/// `None` when the work runs out first.
pub(super) fn first_route(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    source_tick: usize,
    work: usize,
) -> Result<Option<Plan>, Error> {
    let budget = Budget {
        work,
        deadline: None,
    };
    match search(before, goal, space, limit, source_tick, None, budget) {
        Err(Error::InvalidTimeline(_)) => Ok(None),
        route => route.map(Some),
    }
}

fn search(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    source_tick: usize,
    mut upper: Option<Plan>,
    budget: Budget,
) -> Result<Plan, Error> {
    let root_actions = ordered_actions(before, goal);
    let root_bytes = before.heap_bytes()
        + goal.heap_bytes()
        + buffer_bytes(&root_actions)
        + upper.as_ref().map_or(0, |plan| {
            compact_bytes(&plan.motions) + groups_bytes(&plan.groups)
        });
    if root_bytes > limit {
        if let Some(mut plan) = upper.take() {
            plan.limit_hit = Some(LimitHit::Memory);
            return Ok(plan);
        }
        return Err(Error::MemoryLimit {
            source_tick,
            retained: root_bytes,
            limit,
        });
    }
    let threads = 8_usize.min(root_actions.len()).max(1);
    let worker_limit = (limit - root_bytes) / threads as u128;
    let table_limit = (TABLE_BYTES / threads as u128).min(worker_limit / 2);
    let mut threshold = estimate(before, goal, space).0;
    let mut progress = Progress {
        expanded: 0,
        peak: root_bytes,
    };
    let count = before.tiles.len().max(goal.tiles.len()).max(1);
    let work_per_action = count.saturating_pow(3);
    let mut remaining_work = budget.work;
    loop {
        if upper
            .as_ref()
            .is_some_and(|plan| threshold >= plan.primitives)
        {
            let mut plan = upper.take().unwrap();
            plan.expanded = progress.expanded;
            plan.peak_bytes = plan.peak_bytes.max(progress.peak);
            plan.lower_bound = plan.primitives;
            return Ok(plan);
        }
        let branch_budget = remaining_work / root_actions.len().max(1);
        let layer = Layer {
            before,
            goal,
            space,
            threshold,
            branch_budget,
            work_per_action,
            deadline: budget.deadline,
            table_limit,
            worker_limit,
            source_tick,
        };
        let outcomes = layer.run(&root_actions, threads)?;
        remaining_work -= outcomes.iter().map(|outcome| outcome.work).sum::<usize>();
        let stopped = outcomes.iter().find_map(|outcome| outcome.stopped);
        progress.record(&outcomes, root_bytes, threads);
        let next = outcomes
            .iter()
            .map(|outcome| outcome.next)
            .min()
            .unwrap_or(usize::MAX);
        #[cfg(test)]
        if std::env::var_os("CODESTRAND_COUNT_WITNESS").is_some() {
            eprintln!(
                "DEPTH_ITERATION threshold={threshold} expanded={} peak_bytes={} next={next}",
                progress.expanded, progress.peak
            );
        }
        if let Some(best) = outcomes
            .into_iter()
            .filter_map(|outcome| outcome.best)
            .min()
        {
            return layer.finish(best, upper, (root_bytes, limit), &progress, stopped);
        }
        if (stopped.is_some() || next == usize::MAX)
            && let Some(mut plan) = upper.take()
        {
            plan.expanded = progress.expanded;
            plan.peak_bytes = plan.peak_bytes.max(progress.peak);
            plan.lower_bound = threshold;
            plan.limit_hit = stopped;
            return Ok(plan);
        }
        if stopped == Some(LimitHit::Memory) {
            return Err(Error::MemoryLimit {
                source_tick,
                retained: progress.peak,
                limit,
            });
        }
        if next == usize::MAX {
            return Err(Error::InvalidTimeline(
                "no executable primitive path connects the event layouts",
            ));
        }
        threshold = next;
    }
}
