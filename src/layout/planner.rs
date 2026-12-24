use std::{collections::VecDeque, sync::Arc};

use bevy::math::Vec2;

use super::{Layout, MAX_ACCELERATION, MAX_SPEED, Presence, parent_path};
use crate::{
    model::{self, Time},
    progress::{Progress, Stage},
    timeline::{Event, Kind},
};

mod tree;
pub(super) use tree::{
    Arrangement, Branches, Effort, Grid, MAX_SEARCH_FILES, STALLED, Trail, beside,
    crowding, expired, refine_current, seated,
};

const SAMPLE_TICKS: usize = 15;
// The first two passes each smooth eight quarter-second samples.
pub(super) const OPENING_SECONDS: f32 = 4.0;
pub(super) const RELEASE_RADIUS: f32 = 0.05;

#[derive(Clone, Copy)]
pub(super) struct TileAspect {
    pub(super) opening: f32,
    pub(super) rigid: f32,
}

impl TileAspect {
    pub(super) fn fixed(aspect: f32) -> Self {
        Self {
            opening: aspect,
            rigid: aspect,
        }
    }

    // The geometric mean minimises the worst loss of uniform scale between the
    // forecast and that orientation's aspect cap.
    pub(super) fn forecast(opening: f32) -> Self {
        let limit = if opening >= 1.0 { 5.0 } else { 0.5 };
        Self {
            opening,
            rigid: (opening * limit).sqrt(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    pub(super) parts: Vec<(usize, Plan)>,
    samples: Arc<[Vec<Vec2>]>,
    pub(super) time: Time,
    origin: Time,
    cursor: Time,
    step: f32,
    seconds: f64,
    clearance: f32,
    bands: Option<Arc<tree::Bands>>,
}

impl Plan {
    pub(super) fn replay_bytes(&self) -> u128 {
        use crate::model::checkpoint_memory::{buffer_bytes, retained_fields};

        let (parts,) = retained_fields!(self, Plan {
            parts; samples, time, origin, cursor, step, seconds, clearance, bands,
        });
        buffer_bytes::<(usize, Self)>(parts.capacity())
            + parts
                .iter()
                .map(|(_, plan)| plan.replay_bytes())
                .sum::<u128>()
    }

    pub(super) fn add_part(&mut self, base: usize, plan: Self) {
        self.seconds += plan.seconds;
        self.parts.push((base, plan));
    }
    fn new(
        layout: &mut Layout,
        events: &[&Event],
        starts: &[Time],
        skip: usize,
        progress: &Progress,
        deadline: Option<std::time::Instant>,
        aspect: TileAspect,
    ) -> Self {
        for (index, event) in events.iter().enumerate() {
            progress.report(Stage::Directories, index as u64, events.len() as u64);
            for change in &event.changes {
                layout.ensure_dir(parent_path(&change.path[skip..]), None);
            }
        }
        if layout.dir_count() <= tree::MAX_SEARCH_SITES {
            for dir in &mut layout.dirs {
                dir.keeps_slots = true;
            }
        }
        let (required, step) = occupancy(layout, events, starts, skip, progress);
        let mut children = vec![Vec::new(); layout.dir_count()];
        for (index, dir) in layout.dirs.iter().enumerate() {
            if let Some(parent) = dir.parent {
                children[parent].push(index);
            }
        }
        let preview = Time::seconds(OPENING_SECONDS).steps(step, usize::MAX).0;
        let horizon = Time::seconds(model::WINDOW_SECONDS)
            .steps(step, usize::MAX)
            .0;
        let tree =
            tree::Tree::new(&children, &required, deadline, aspect, preview, horizon);
        tree.install(&mut layout.dirs);
        // Two filters and the spline reach up to four samples beyond their support.
        let max_window = (horizon.saturating_sub(4) / 2).max(1);
        let initial_window = 8_usize.min(max_window);
        let mut windows = vec![initial_window; required[0].len()];
        let mut pass = 1;
        let samples = loop {
            let report = |phase, done, total| {
                progress.report_part(
                    Stage::DirectoryPacking,
                    pass,
                    phase,
                    5,
                    done,
                    total,
                );
            };
            let mut samples = {
                // Reverse the two filter supports, including the spline, into reservations.
                let reserved: Vec<_> = required
                    .iter()
                    .enumerate()
                    .map(|(index, row)| {
                        report(0, index, required.len());
                        spread(&spread(&maximum(row, 2), &windows), &windows)
                    })
                    .collect();
                tree.pack(&reserved, |done, total| {
                    report(1, done, total);
                })
            };
            anchor_motion(&mut samples, &required, |done, total| {
                report(2, done, total);
            });
            for (index, row) in samples.iter_mut().enumerate() {
                report(3, index, required.len());
                *row = smooth(&smooth(row, &windows), &windows);
            }
            let failed = motion_failures(&samples, &required, step, |done, total| {
                report(4, done, total);
            });
            if !failed.contains(&true) {
                break samples;
            }
            let widened = widen_windows(&windows, &failed, max_window);
            if widened == windows {
                // The shared playback cursor enforces speed when the look-ahead runs out.
                eprintln!(
                    "directory motion reached {max_window} samples of look-ahead"
                );
                break samples;
            }
            pass += 1;
            windows = widened;
        };
        Self {
            clearance: 0.0,
            bands: tree.bands,
            parts: Vec::new(),
            samples: samples.into(),
            time: Time::ZERO,
            origin: Time::ZERO,
            cursor: Time::ZERO,
            step,
            seconds: 0.0,
        }
    }

    pub(super) fn position(&self, dir: usize) -> Option<Vec2> {
        if !self.parts.is_empty() {
            let (offset, plan) =
                self.parts.iter().rev().find(|(offset, _)| *offset <= dir)?;
            return plan.at(dir - offset, self.time);
        }
        self.at(dir, self.time)
    }

    fn at(&self, dir: usize, time: Time) -> Option<Vec2> {
        let row = self.samples.get(dir)?;
        Some(interpolate(row, time, self.step))
    }

    fn place(&mut self, time: Time, dirs: &mut [super::Dir], max_step: f32) {
        if !self.parts.is_empty() {
            let mut remaining = dirs;
            for (index, (base, plan)) in self.parts.iter_mut().enumerate().rev() {
                let (earlier, region) = remaining.split_at_mut(*base);
                debug_assert_eq!(index == 0, earlier.is_empty());
                plan.place(time, region, max_step);
                remaining = earlier;
            }
            return;
        }
        assert_eq!(dirs.len(), self.samples.len(), "planned directories");
        let time = if max_step.is_finite() {
            time.max(self.cursor)
        } else {
            time
        };
        let allows = |time| {
            let sample = interpolator(time, self.step, self.samples[0].len());
            dirs.iter().zip(self.samples.iter()).all(|(dir, row)| {
                !dir.live
                    || !dir.has_landed_file
                    || dir.position.distance_squared(sample(row))
                        <= max_step
                            * max_step
                            * if dir.shifting > 0 { 0.25 } else { 1.0 }
            })
        };
        self.cursor = if allows(time) {
            time
        } else {
            // A shared cursor keeps the repository on the same crossing-free curve.
            let start = self.cursor;
            let (mut low, mut high) = (0.0_f32, time - start);
            for _ in 0..10 {
                let middle = low.midpoint(high);
                if allows(start + middle) {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            start + low
        };
        let sample = interpolator(self.cursor, self.step, self.samples[0].len());
        let mut recovery = 1.0_f32;
        for (dir, row) in dirs.iter_mut().zip(self.samples.iter()) {
            let position = sample(row);
            if dir.live && dir.has_landed_file && dir.file_scale < 1.0 {
                let remaining = (max_step - position.distance(dir.position)).max(0.0);
                let reach = dir.grid.reach(dir.slots.len().max(dir.shifting));
                recovery = recovery.min(dir.file_scale + remaining * 0.5 / reach);
            }
            dir.position = position;
        }
        let scale = if let Some(bands) = &self.bands {
            bands.fit(dirs)
        } else {
            tree::fit(dirs, &mut self.clearance)
        };
        for dir in dirs {
            dir.file_scale = scale.min(recovery);
        }
    }
}

fn interpolate(row: &[Vec2], time: Time, step: f32) -> Vec2 {
    interpolator(time, step, row.len())(row)
}

fn interpolator(time: Time, step: f32, length: usize) -> impl Fn(&[Vec2]) -> Vec2 {
    let (index, rest) = time.steps(step, length - 1);
    let fraction = (rest / step).clamp(0.0, 1.0);
    let u = fraction;
    let weights = [
        (1.0 - u).powi(3),
        3.0 * u.powi(3) - 6.0 * u * u + 4.0,
        -3.0 * u.powi(3) + 3.0 * u * u + 3.0 * u + 1.0,
        u.powi(3),
    ];
    let controls = [
        index.saturating_sub(1),
        index,
        (index + 1).min(length - 1),
        (index + 2).min(length - 1),
    ];
    move |row| {
        let position = row[controls[0]];
        if controls.iter().all(|&index| row[index] == position) {
            return position;
        }
        controls
            .into_iter()
            .zip(weights)
            .map(|(index, weight)| row[index] * (weight / 6.0))
            .sum()
    }
}

#[cfg(test)]
#[test]
fn identical_spline_controls_keep_large_coordinates_exactly() {
    let position = Vec2::new(4_194_304.0, 2_097_143_611_392.0);
    let row = [position; 4];
    let at = interpolator(Time::seconds(2.0 / 60.0), 0.25, row.len());
    assert_eq!(at(&row), position);
}

#[cfg(test)]
#[test]
fn retained_directory_stretches_an_overspeed_spline_segment() {
    let controls = [0.0, 0.0, 2.0, 4.0, 4.0].map(|x| Vec2::new(x, 0.0));
    let mut layout = Layout::planned_paths(&["src/a.rs"], 0);
    layout.plan.samples = vec![vec![Vec2::ZERO; 5], controls.to_vec()].into();
    layout.plan.step = 0.25;
    layout.dirs[1].live = true;
    layout.dirs[1].has_landed_file = true;
    let dt = model::tick_seconds();
    let start = Time::seconds(0.75);
    layout.plan.place(start, &mut layout.dirs, f32::INFINITY);
    let raw = interpolate(&controls, start + dt, 0.25);
    assert!(layout.dirs[1].position.distance(raw) > MAX_SPEED * dt);
    for tick in 46..=120 {
        let before = layout.dirs[1].position;
        layout
            .plan
            .place(model::tick_time(tick), &mut layout.dirs, MAX_SPEED * dt);
        assert!(before.distance(layout.dirs[1].position) <= MAX_SPEED * dt);
    }
    assert_eq!(layout.dirs[1].position, Vec2::new(4.0, 0.0));
}

fn occupancy(
    layout: &Layout,
    events: &[&Event],
    starts: &[Time],
    skip: usize,
    progress: &Progress,
) -> (Vec<Vec<f32>>, f32) {
    let mut shadow = layout.clone();
    let duration = starts.last().copied().unwrap_or(Time::seconds(0.5)) + 2.5;
    let ticks = duration.ticks(true);
    let sample_ticks = (usize::try_from(ticks).expect("tick count fits usize") / 8_192
        + 1)
    .max(SAMPLE_TICKS);
    let step = model::ticks_duration(
        u64::try_from(sample_ticks).expect("sample interval fits u64"),
    );
    let samples =
        usize::try_from(ticks).expect("tick count fits usize") / sample_ticks + 2;
    let mut required = vec![vec![0.0_f32; samples]; layout.dir_count()];
    let mut event_index = 0;
    let mut releases = std::collections::BinaryHeap::new();
    let mut deadlines = std::collections::HashMap::new();
    let mut tick = 0;
    let mut previous = Time::ZERO;
    while tick <= ticks {
        progress.report(Stage::DirectoryOccupancy, tick, ticks);
        let time = model::tick_time(tick);
        for dir in &mut shadow.dirs {
            dir.release_shifts(time - previous);
        }
        previous = time;
        while starts.get(event_index).is_some_and(|&start| start <= time) {
            for change in &events[event_index].changes {
                let id = model::apply_within(&mut shadow, change, skip, 0);
                if matches!(change.kind, Kind::Deleted)
                    && shadow.files[&id].state == Presence::Leaving
                {
                    let end = (time
                        + shadow.files[&id].delay
                        + super::LEAVE_SECONDS
                        + 2.0 / 60.0)
                        .ticks(true);
                    deadlines.insert(id, end);
                    releases.push(std::cmp::Reverse((end, id)));
                } else if shadow.files[&id].state != Presence::Leaving {
                    deadlines.remove(&id);
                }
            }
            event_index += 1;
        }
        while releases
            .peek()
            .is_some_and(|&std::cmp::Reverse((end, _))| end <= tick)
        {
            let std::cmp::Reverse((end, id)) = releases.pop().expect("release is due");
            if deadlines.get(&id) != Some(&end) {
                continue;
            }
            deadlines.remove(&id);
            let Some(file) = shadow.files.remove(&id) else {
                continue;
            };
            shadow.fading.remove(&id);
            if shadow.file_index.get(&file.path) == Some(&id) {
                shadow.file_index.remove(&file.path);
            }
            shadow.free_slot(file.dir, file.slot);
        }
        shadow.compact_slots();
        let mut active: Vec<_> = shadow.dirs.iter().map(|dir| dir.files > 0).collect();
        for index in (1..active.len()).rev() {
            if active[index] {
                active[shadow.dirs[index]
                    .parent
                    .expect("non-root directories have parents")] = true;
            }
        }
        active[0] = true;
        let sample =
            usize::try_from(tick).expect("tick count fits usize") / sample_ticks;
        for (index, dir) in shadow.dirs.iter().enumerate() {
            // Zero denotes an absent node, so a live empty directory needs a cell.
            let demand = if active[index] {
                super::slot_count(dir.slots.len().max(dir.shifting) + 1)
            } else {
                0.0
            };
            required[index][sample] = required[index][sample].max(demand);
            required[index][sample + 1] = required[index][sample + 1].max(demand);
        }
        let next_sample =
            u64::try_from((sample + 1) * sample_ticks).expect("sample tick fits u64");
        let next_event = starts
            .get(event_index)
            .map_or(ticks.saturating_add(1), |&start| start.ticks(true));
        let next_release = releases
            .peek()
            .map_or(ticks.saturating_add(1), |&std::cmp::Reverse((end, _))| end);
        tick = next_sample.min(next_event).min(next_release).max(tick + 1);
    }
    (required, step)
}

fn maximum(values: &[f32], window: usize) -> Vec<f32> {
    let mut deque: VecDeque<usize> = VecDeque::new();
    let mut end = 0;
    values
        .iter()
        .enumerate()
        .map(|(index, _)| {
            while end < values.len().min(index + window + 1) {
                while deque
                    .back()
                    .is_some_and(|&last| values[last] <= values[end])
                {
                    deque.pop_back();
                }
                deque.push_back(end);
                end += 1;
            }
            while deque
                .front()
                .is_some_and(|&first| first < index.saturating_sub(window))
            {
                deque.pop_front();
            }
            values[*deque.front().expect("window contains its centre")]
        })
        .collect()
}

#[cfg(test)]
fn average(values: &[Vec2], window: usize) -> Vec<Vec2> {
    let width = u16::try_from(window * 2 + 1).expect("smoothing window fits u16");
    let mut sum =
        values[0] * f32::from(u16::try_from(window + 1).expect("window fits u16"));
    for index in 1..=window {
        sum += values[index.min(values.len() - 1)];
    }
    let mut result = Vec::with_capacity(values.len());
    for index in 0..values.len() {
        result.push(sum / f32::from(width));
        sum -= values[index.saturating_sub(window)];
        sum += values[(index + window + 1).min(values.len() - 1)];
    }
    result
}

fn motion_failures(
    samples: &[Vec<Vec2>],
    required: &[Vec<f32>],
    step: f32,
    report: impl Fn(usize, usize),
) -> Vec<bool> {
    let mut failed = vec![false; required[0].len()];
    for (index, (row, radii)) in samples.iter().zip(required).enumerate() {
        report(index, required.len());
        for (index, (points, radii)) in row.windows(3).zip(radii.windows(3)).enumerate()
        {
            if radii.iter().all(|&radius| radius > 0.0)
                && (points[0].distance(points[1]) / step > MAX_SPEED
                    || points[1].distance(points[2]) / step > MAX_SPEED
                    || (points[0] - 2.0 * points[1] + points[2]).length()
                        / (step * step)
                        > MAX_ACCELERATION)
            {
                failed[index..index + 3].fill(true);
            }
        }
    }
    failed
}

fn widen_windows(windows: &[usize], failed: &[bool], maximum: usize) -> Vec<usize> {
    let mut updated = windows.to_vec();
    for (index, _) in failed.iter().enumerate().filter(|&(_, failed)| *failed) {
        let window = windows[index];
        for value in &mut updated
            [index.saturating_sub(window)..windows.len().min(index + window + 1)]
        {
            *value = (*value).max((window * 2).min(maximum));
        }
    }
    updated
}
fn spread(values: &[f32], windows: &[usize]) -> Vec<f32> {
    let mut intervals: Vec<_> = values
        .iter()
        .zip(windows)
        .enumerate()
        .map(|(index, (&radius, &window))| {
            (index.saturating_sub(window), index + window, radius)
        })
        .collect();
    intervals.sort_by_key(|&(start, ..)| start);
    let mut pending = 0;
    let mut heap = std::collections::BinaryHeap::new();
    (0..values.len())
        .map(|index| {
            while pending < intervals.len() && intervals[pending].0 <= index {
                let (_, end, radius) = intervals[pending];
                heap.push((radius.to_bits(), end));
                pending += 1;
            }
            while heap.peek().is_some_and(|&(_, end)| end < index) {
                heap.pop();
            }
            f32::from_bits(heap.peek().expect("support includes its centre").0)
        })
        .collect()
}

fn smooth(values: &[Vec2], windows: &[usize]) -> Vec<Vec2> {
    let mut prefix = vec![bevy::math::DVec2::ZERO; values.len() + 1];
    for (index, value) in values.iter().enumerate() {
        prefix[index + 1] = prefix[index] + value.as_dvec2();
    }
    windows
        .iter()
        .enumerate()
        .map(|(index, &window)| {
            let low = index.saturating_sub(window);
            let high = values.len().min(index + window + 1);
            let left = window.saturating_sub(index);
            let right = (index + window + 1).saturating_sub(values.len());
            let count = |n| f64::from(u32::try_from(n).expect("filter width fits u32"));
            ((prefix[high] - prefix[low]
                + values[0].as_dvec2() * count(left)
                + values[values.len() - 1].as_dvec2() * count(right))
                / count(window * 2 + 1))
            .as_vec2()
        })
        .collect()
}
fn anchor_motion(
    samples: &mut [Vec<Vec2>],
    required: &[Vec<f32>],
    report: impl Fn(usize, usize),
) {
    let mut previous: Vec<_> = samples.iter().map(|row| row[0]).collect();
    let mut shift = Vec2::ZERO;
    for sample in 1..samples[0].len() {
        report(sample, samples[0].len());
        let deltas: Vec<_> = samples
            .iter()
            .zip(&previous)
            .zip(required)
            .map(|((row, &previous), radii)| {
                let weight = radii[sample].min(radii[sample - 1]);
                (row[sample] - previous, weight)
            })
            .collect();
        let total: f32 = deltas.iter().map(|&(_, weight)| weight).sum();
        let mut translation = if total > 0.0 {
            deltas
                .iter()
                .map(|&(delta, weight)| delta * weight)
                .sum::<Vec2>()
                / total
        } else {
            Vec2::ZERO
        };
        for _ in 0..16 {
            let mut sum = Vec2::ZERO;
            let mut total = 0.0;
            for &(delta, weight) in &deltas {
                let influence = weight / delta.distance(translation).max(0.0001);
                sum += delta * influence;
                total += influence;
            }
            if total > 0.0 {
                translation = sum / total;
            }
        }
        shift += translation;
        for (row, previous) in samples.iter_mut().zip(&mut previous) {
            *previous = row[sample];
            row[sample] -= shift;
        }
    }
}

impl Layout {
    #[cfg(test)]
    pub(crate) fn shares_repository_plan(&self, other: &Self) -> bool {
        self.plan.parts.len() == other.plan.parts.len()
            && self.plan.parts.iter().zip(&other.plan.parts).all(
                |((base, plan), (other_base, other_plan))| {
                    base == other_base
                        && Arc::ptr_eq(&plan.samples, &other_plan.samples)
                },
            )
    }

    #[cfg(test)]
    pub(crate) fn planned(events: &[Event]) -> Self {
        let starts = model::schedule::Schedule::new(events, 0.5, 1.0).starts;
        Self::scheduled(
            &events.iter().collect::<Vec<_>>(),
            &starts,
            0,
            &Progress::default(),
            None,
            TileAspect::fixed(16.0 / 9.0),
        )
    }

    /// Plans directories for `events`, whose paths all start with `skip` bytes of
    /// repository prefix that the layout omits.
    pub(super) fn scheduled(
        events: &[&Event],
        starts: &[Time],
        skip: usize,
        progress: &Progress,
        limit: Option<std::time::Duration>,
        aspect: TileAspect,
    ) -> Self {
        let mut layout = Self::empty();
        let started = std::time::Instant::now();
        let deadline = limit.and_then(|duration| started.checked_add(duration));
        layout.plan = Plan::new(
            &mut layout,
            events,
            starts,
            skip,
            progress,
            deadline,
            aspect,
        );
        layout.plan.seconds = started.elapsed().as_secs_f64();
        for (index, dir) in layout.dirs.iter_mut().enumerate() {
            dir.live = index == 0;
            dir.children = 0;
            if let Some(position) = layout.plan.position(index) {
                dir.position = position;
            }
        }
        layout
    }

    pub(crate) fn planning_seconds(&self) -> f64 {
        self.plan.seconds
    }

    pub(crate) fn plan_time(&mut self, origin: Time) {
        self.plan.time = origin;
        self.plan.origin = origin;
        self.plan.place(origin, &mut self.dirs, f32::INFINITY);
    }

    pub(crate) fn sample_plan(&mut self, time: Time, dt: f32) {
        self.plan.time = time.after(self.plan.origin) - dt;
    }

    pub(super) fn relax(&mut self, dt: f32) {
        self.plan.time += dt;

        self.plan
            .place(self.plan.time, &mut self.dirs, MAX_SPEED * dt);
        let coefficient = 1.0 - (-dt / 0.2).exp();
        self.reserve_fixed_points.resize(self.dirs.len(), None);
        for (index, dir) in self.dirs.iter_mut().enumerate() {
            let rested = &mut self.reserve_fixed_points[index];
            if !dir.live && index != 0 && *rested == Some(coefficient.to_bits()) {
                continue;
            }
            *rested = None;
            let target = if index != 0 && dir.files == 0 && dir.children == 0 {
                0.0
            } else {
                dir.reserve_target()
            };
            let before = dir.reserve.to_bits();
            dir.reserve += (target - dir.reserve) * coefficient;
            if !dir.live && index != 0 && dir.reserve.to_bits() == before {
                *rested = Some(coefficient.to_bits());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        contributors::Mappings,
        model::{Options, Simulation},
        theme::Theme,
        timeline::{FileChange, Kind},
    };

    fn full_relax(layout: &mut Layout, dt: f32) {
        layout.plan.time += dt;
        layout
            .plan
            .place(layout.plan.time, &mut layout.dirs, MAX_SPEED * dt);
        for (index, dir) in layout.dirs.iter_mut().enumerate() {
            let target = if index != 0 && dir.files == 0 && dir.children == 0 {
                0.0
            } else {
                dir.reserve_target()
            };
            dir.reserve += (target - dir.reserve) * (1.0 - (-dt / 0.2).exp());
        }
    }

    #[test]
    fn inactive_reserves_match_full_relax_after_reactivation() {
        let mut layout = Layout::planned_paths(&["src/a.rs"], 0);
        layout.add("src/a.rs", 0.0, 0);
        layout.remove("src/a.rs", 0.0, 0);
        layout.fade_files(2.0);
        let mut full = layout.clone();
        for _ in 0..1500 {
            layout.prune_empty();
            full.prune_empty();
            layout.relax(1.0 / 60.0);
            full_relax(&mut full, 1.0 / 60.0);
            assert_eq!(layout.exact_state(), full.exact_state());
        }
        let index = layout.dir_index["src"];
        assert!(!layout.dirs[index].live);
        assert!(layout.reserve_fixed_points[index].is_some());
        layout.add("src/a.rs", 0.0, 0);
        full.add("src/a.rs", 0.0, 0);
        assert_eq!(layout.reserve_fixed_points[index], None);
        for _ in 0..3 {
            layout.relax(1.0 / 60.0);
            full_relax(&mut full, 1.0 / 60.0);
            assert_eq!(layout.exact_state(), full.exact_state());
        }
    }

    #[test]
    fn reserve_fixed_points_require_exact_bits_and_the_same_coefficient() {
        let mut layout = Layout::planned_paths(&["src/a.rs"], 0);
        let index = layout.dir_index["src"];
        let mut full = layout.clone();
        layout.relax(0.0);
        full_relax(&mut full, 0.0);
        assert!(layout.reserve_fixed_points[index].is_some());
        for _ in 0..1500 {
            layout.relax(1.0 / 60.0);
            full_relax(&mut full, 1.0 / 60.0);
            assert_eq!(layout.exact_state(), full.exact_state());
        }
        let reserve = layout.dirs[index].reserve.to_bits();
        assert!(reserve > 0);
        assert!(layout.reserve_fixed_points[index].is_some());
        layout.relax(1.0 / 60.0);
        full_relax(&mut full, 1.0 / 60.0);
        assert_eq!(layout.dirs[index].reserve.to_bits(), reserve);
        layout.relax(0.2);
        full_relax(&mut full, 0.2);
        assert_ne!(layout.dirs[index].reserve.to_bits(), reserve);
        assert_eq!(layout.exact_state(), full.exact_state());
    }

    #[test]
    fn batched_splines_match_individual_directory_samples_exactly() {
        let histories = (0..3)
            .map(|repository| {
                let mut events = crate::timeline::synthetic();
                crate::repositories::namespace(&mut events, repository);
                events
            })
            .collect();
        let events = crate::repositories::merge(histories);
        let starts = model::schedule::Schedule::new(&events, 0.5, 1.0).starts;
        let combined = Layout::scheduled_repositories(
            &events,
            &starts,
            &["First".into(), "Second".into(), "Third".into()],
            &crate::progress::Progress::default(),
            None,
            4.0,
            0,
        );
        for mut layout in [Layout::planned(&crate::timeline::synthetic()), combined] {
            for tick in [0, 1, 13, 90, 1000, 10_000, 90, 1] {
                layout.plan.time = model::tick_time(tick);
                let expected: Vec<_> = (0..layout.dirs.len())
                    .map(|index| layout.plan.position(index).unwrap())
                    .collect();
                layout
                    .plan
                    .place(layout.plan.time, &mut layout.dirs, f32::INFINITY);
                let actual: Vec<_> =
                    layout.dirs.iter().map(|dir| dir.position).collect();
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn single_repository_reports_work_within_directory_planning() {
        let mut events = crate::timeline::synthetic();
        crate::repositories::namespace(&mut events, 0);
        let starts = model::schedule::Schedule::new(&events, 0.5, 1.0).starts;
        let (progress, updates) = Progress::channel(std::time::Duration::ZERO);

        Layout::scheduled_repositories(
            &events,
            &starts,
            &["Fixture".into()],
            &progress,
            None,
            4.0,
            0,
        );

        let updates: Vec<_> = updates.try_iter().collect();
        for stage in [
            Stage::Directories,
            Stage::DirectoryOccupancy,
            Stage::DirectoryPacking,
        ] {
            assert!(
                updates.iter().any(|update| {
                    update.stage == stage
                        && update.fraction > 0.0
                        && update.fraction < 1.0
                }),
                "{stage:?}"
            );
        }
    }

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
    fn directory_packing_restarts_progress_with_a_new_pass() {
        let mut events = vec![Event::at(
            0,
            (0..32)
                .map(|dir| change(format!("d{dir}/seed"), Kind::Added))
                .collect(),
        )];
        events.push(Event::at(
            5 * 86_400,
            (0..32)
                .flat_map(|dir| {
                    (0..80)
                        .map(move |file| change(format!("d{dir}/{file}"), Kind::Added))
                })
                .collect(),
        ));
        let starts = [Time::ZERO, Time::seconds(12.0)];
        let events: Vec<_> = events.iter().collect();
        let (progress, updates) = Progress::channel(std::time::Duration::ZERO);
        Layout::scheduled(
            &events,
            &starts,
            0,
            &progress,
            None,
            TileAspect::fixed(16.0 / 9.0),
        );

        let packing: Vec<_> = updates
            .try_iter()
            .filter(|update| update.stage == Stage::DirectoryPacking)
            .collect();
        assert!(packing.windows(2).any(|pair| {
            pair[0].pass == 1 && pair[1].pass == 2 && pair[1].fraction == 0.0
        }));
        assert!(packing.windows(2).all(|pair| {
            pair[1].pass > pair[0].pass || pair[1].fraction >= pair[0].fraction
        }));
    }

    #[test]
    fn empty_history_has_a_root_trajectory() {
        let layout = Layout::planned(&[]);
        assert_eq!(layout.plan.samples.len(), 1);
        assert_eq!(layout.plan.position(0), Some(Vec2::ZERO));
    }

    #[test]
    fn local_windows_preserve_filter_support_and_leave_remote_spans_alone() {
        let values = [0.0_f32, 1.0, 0.0, 4.0, 2.0, 0.0];
        let windows = [1, 2, 1, 3, 1, 2];
        let actual = spread(&values, &windows);
        for (index, &value) in actual.iter().enumerate() {
            let expected = values
                .iter()
                .zip(windows)
                .enumerate()
                .filter(|&(source, (_, window))| source.abs_diff(index) <= window)
                .map(|(_, (&value, _))| value)
                .fold(0.0, f32::max);
            assert_eq!(value, expected);
        }
        let values: Vec<_> = values.into_iter().map(Vec2::splat).collect();
        let fixed = vec![2; values.len()];
        for (actual, expected) in
            smooth(&values, &fixed).iter().zip(average(&values, 2))
        {
            assert!(actual.distance(expected) < 0.00001);
        }
        let mut failed = vec![false; 400];
        failed[200] = true;
        let widened = widen_windows(&[8; 400], &failed, 64);
        assert_eq!(widened[200], 16);
        assert_eq!(widened[0], 8);
        assert_eq!(widened[399], 8);
    }

    #[test]
    fn global_sibling_order_never_changes_even_when_later_paths_sort_first() {
        let events = burst();
        let layout = Layout::planned(&events);
        let samples = &layout.plan.samples;
        for a in 0..samples.len() {
            for b in a + 1..samples.len() {
                let mut low = Vec2::splat(f32::INFINITY);
                let mut high = Vec2::splat(f32::NEG_INFINITY);
                for (&a, &b) in samples[a].iter().zip(&samples[b]) {
                    low = low.min(b - a);
                    high = high.max(b - a);
                }
                assert!(low.x > 0.0 || high.x < 0.0 || low.y > 0.0 || high.y < 0.0);
            }
        }
        let mut replay = layout.clone();
        replay.step(1.0 / 60.0);
        assert!(Arc::ptr_eq(&layout.plan.samples, &replay.plan.samples));
        assert_eq!(layout.plan.time, 0.0);
    }

    #[test]
    fn a_rigid_fan_balances_uniform_fit_at_both_ends_of_its_aspect_range() {
        for (opening, limit) in [(1.5, 5.0), (0.8, 0.5)] {
            let fan = TileAspect::forecast(opening).rigid;
            assert!((opening / fan - fan / limit).abs() < 1e-6);
        }
    }

    #[test]
    fn region_space_opens_before_a_subtree_burst_without_lifetime_reservation() {
        let events = burst();
        let layout = Layout::planned(&events);
        let a = layout.dir_index["a/deep"];
        let z = layout.dir_index["a"];
        let mut plan = layout.plan.clone();
        let separation = |plan: &Plan| {
            plan.position(a)
                .unwrap()
                .distance(plan.position(z).unwrap())
        };
        let early = separation(&plan);
        plan.time = Time::seconds(10.0);
        let before = separation(&plan);
        plan.time = Time::seconds(10.5);
        let at_growth = separation(&plan);
        assert!(before > early + 0.5, "early={early}, before={before}");
        assert!(at_growth >= before);
        let mut sim = Simulation::new(
            events,
            &Options::default(),
            &Theme::neon(),
            &Mappings::default(),
        );
        for tick in 0..850 {
            sim.advance_to(tick, 60);
            let dirs: Vec<_> = sim.layout().dirs().collect();
            for (offset, (_, a)) in dirs.iter().enumerate() {
                for (_, b) in &dirs[offset + 1..] {
                    assert!(
                        a.position.distance(b.position) + 0.0001
                            >= a.radius() + b.radius(),
                        "{} overlaps {} at {tick}",
                        a.path,
                        b.path
                    );
                }
            }
        }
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
                assert!(
                    velocity.length() <= MAX_SPEED + 0.001,
                    "speed {:?}: {} at {tick}",
                    id,
                    velocity.length()
                );
                if let Some(&before) = velocities.get(&id) {
                    let acceleration: Vec2 = (velocity - before) / dt;
                    assert!(
                        acceleration.length() <= MAX_ACCELERATION + 0.02,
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

    #[test]
    fn maximum_matches_a_brute_force_window() {
        let values = [0.0_f32, 1.0, 0.0, 4.0, 2.0, 0.0];
        for window in [0, 1, 4, 20] {
            let expected: Vec<_> = (0..values.len())
                .map(|index| {
                    values[index.saturating_sub(window)
                        ..values.len().min(index + window + 1)]
                        .iter()
                        .copied()
                        .fold(0.0, f32::max)
                })
                .collect();
            assert_eq!(maximum(&values, window), expected);
        }
    }

    #[test]
    fn long_idle_histories_skip_settled_ticks_and_bound_schedule_storage() {
        let events: Vec<_> = (0..1_000)
            .map(|day| event(i64::from(day) * 86_400, &[("a/file", Kind::Modified)]))
            .collect();
        let starts = model::schedule::Schedule::new(&events, 86_400.0, 86_400.0).starts;
        assert!(starts[999].ticks(true) > u64::from(u32::MAX));
        let layout = Layout::scheduled(
            &events.iter().collect::<Vec<_>>(),
            &starts,
            0,
            &Progress::default(),
            None,
            TileAspect::fixed(16.0 / 9.0),
        );
        assert!(layout.plan.samples[0].len() <= 8_194);
    }

    #[test]
    #[ignore = "developer planning cost measurement"]
    fn planning_cost_large_inline_history() {
        let events: Vec<_> = (0..1_000)
            .map(|commit| {
                let mut entry = event(i64::from(commit) * 3_600, &[]);
                entry.changes = (0..12)
                    .map(|file| {
                        let ordinal = commit * 12 + file;
                        FileChange {
                            path: format!(
                                "crate-{}/src/{}.rs",
                                ordinal / 4,
                                ordinal % 4
                            ),
                            kind: Kind::Added,
                            insertions: 1,
                            removals: 0,
                            samples: Vec::new(),
                        }
                    })
                    .collect();
                entry
            })
            .collect();

        let started = std::time::Instant::now();
        let layout = Layout::planned(&events);
        eprintln!(
            "large_inline_plan_seconds={:.6} events={} directories={} files=12000",
            started.elapsed().as_secs_f64(),
            events.len(),
            layout.dir_count()
        );
        assert_eq!(layout.dir_count(), 6_001);
        assert!(layout.plan.samples[0].len() <= 8_194);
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

    pub(super) fn assert_separated(sim: &Simulation) {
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
    }

    fn audit(_name: &str, events: Vec<Event>, ticks: u32) {
        let mut sim = Simulation::new(
            events,
            &Options::default(),
            &Theme::neon(),
            &Mappings::default(),
        );
        let mut previous = std::collections::BTreeMap::new();
        for _ in 0..ticks {
            sim.tick_layout();
            assert_separated(&sim);
            for (id, file) in sim.layout().files() {
                if file.presence == 0.0 {
                    previous.remove(&id);
                } else if let Some(before) = previous.insert(id, file.local_position) {
                    assert!(
                        file.local_position.distance(before) * 60.0
                            <= MAX_SPEED + 0.001
                    );
                }
                let own = sim.layout().dir(file.dir);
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

    #[test]
    fn probe_scaling() {
        for dirs in [100usize, 200, 400] {
            let events: Vec<_> = (0..200)
                .map(|c| {
                    ev(
                        i64::try_from(c).unwrap() * 3_600,
                        (0..=dirs / 50)
                            .map(|k| {
                                (
                                    format!(
                                        "crate-{}/src/{c}.rs",
                                        (c * 7 + k * 13) % dirs
                                    ),
                                    Kind::Added,
                                )
                            })
                            .collect(),
                    )
                })
                .collect();
            let started = std::time::Instant::now();
            let layout = Layout::planned(&events);
            assert_eq!(layout.dir_count(), dirs * 2 + 1);
            assert!(layout.plan.samples[0].len() <= 53);
            eprintln!(
                "PROBE scaling dirs={} samples={} secs={:.3}",
                layout.dir_count(),
                layout.plan.samples[0].len(),
                started.elapsed().as_secs_f64()
            );
        }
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
            for _ in 0..ticks {
                sim.tick_layout();
                super::probes::assert_separated(&sim);
            }
            sim.restart();
            let ticks = u32::try_from(sim.end_tick()).unwrap();
            for _ in 0..ticks {
                sim.tick_layout();
                super::probes::assert_separated(&sim);
            }
        }
    }
}
