use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::model::checkpoint_memory::{
    buffer_bytes, hash_table_bytes, retained_fields, tree_bytes,
};
use bevy::math::Vec2;
use planner::Plan;

pub(crate) mod outline;
pub(crate) mod packing;
mod planner;
mod repositories;
pub(crate) mod sweep;
pub(crate) use repositories::{RegionSample, in_order};

#[derive(Clone, Debug)]
pub(super) struct RepositoryRegion {
    pub label: String,
    pub low: Vec2,
    pub high: Vec2,
    /// Admitted to the sampled packing timeline, independently of displayed content.
    pub live: bool,
    /// Live files and directories; after packing, the tile weight scaled by presence.
    pub items: f32,
    pub tile: Option<packing::Tile>,
    pub gutter: Option<packing::Tile>,
    pub outline: Vec<Vec2>,
    pub height: f32,
    pub rotated: bool,
}

impl RepositoryRegion {
    fn replay_bytes(&self) -> u128 {
        let (label, outline) = retained_fields!(self, Self {
            label, outline; low, high, live, items, tile, gutter, height, rotated,
        });
        label.capacity() as u128 + buffer_bytes::<Vec2>(outline.capacity())
    }

    pub(crate) fn local_axes(&self, point: Vec2) -> Vec2 {
        if self.rotated { point.perp() } else { point }
    }

    pub(super) fn corners(&self) -> [Vec2; 4] {
        [
            self.low,
            self.high,
            Vec2::new(self.low.x, self.high.y),
            Vec2::new(self.high.x, self.low.y),
        ]
    }
}

pub(crate) const MAX_SPEED: f32 = 3.0;
const MAX_ACCELERATION: f32 = 48.0;
const GLYPH_SCALE: f32 = 1.25;
const GLYPH_HALF: f32 = 0.5 * crate::theme::GLYPH_WIDTH * GLYPH_SCALE;
pub(crate) const NODE_RADIUS: f32 = 0.14;
const LEAVE_SECONDS: f32 = 1.2;

fn slot_duration(length: f32) -> f32 {
    // Smoothstep peaks at 1.5 times the average speed, and the directory carrying
    // the file takes half the motion budget.
    (3.0 * length / MAX_SPEED)
        .max((12.0 * length / MAX_ACCELERATION).sqrt())
        .max(0.2)
}
pub(super) const FADE_SECONDS: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Presence {
    Arriving,
    Recovering,
    Present,
    Leaving,
}

#[derive(Clone, Debug)]
pub(super) struct File {
    local_position: Vec2,
    pub path: String,
    pub dir: usize,
    slot: usize,
    slot_offset: Vec2,
    previous_slot: Option<(Vec2, f32)>,
    pub position: Vec2,
    pub presence: f32,
    pub state: Presence,
    delay: f32,
    pub heat: f32,
    pub activity: f32,
    pub author: usize,
    pub arrival_author: usize,
    pub arrival_revision: u64,
    pub flight: Option<DirectoryFlight>,
    pub arrival_cancelled: bool,
}

impl File {
    #[cfg(test)]
    pub(super) fn local_position(&self) -> Vec2 {
        self.local_position
    }

    fn replay_bytes(&self) -> u128 {
        let (path,) = retained_fields!(self, Self {
            path; local_position, dir, slot, slot_offset, previous_slot, position,
            presence, state, delay, heat, activity, author, arrival_author,
            arrival_revision, flight, arrival_cancelled,
        });
        path.capacity() as u128
    }

    pub(super) fn draw_scale(&self, layout: &Layout) -> f32 {
        layout.dir(self.dir).glyph_scale()
    }

    fn restore(&mut self, author: usize, revision: u64) {
        self.state = if matches!(self.state, Presence::Leaving | Presence::Recovering)
            && self.presence > 0.0
            && !self.arrival_cancelled
        {
            Presence::Recovering
        } else {
            Presence::Arriving
        };
        if self.arrival_cancelled {
            self.presence = 0.0;
        }
        self.arrival_author = author;
        self.arrival_revision = revision;
        self.flight = None;
        self.arrival_cancelled = false;
    }
    fn offset(&self) -> Vec2 {
        self.previous_slot.map_or(self.slot_offset, |(from, t)| {
            from.lerp(self.slot_offset, t * t * (3.0 - 2.0 * t))
        })
    }

    fn set_slot(&mut self, slot: usize, offset: Vec2) {
        if slot != self.slot {
            self.previous_slot = Some((self.offset(), 0.0));
            self.slot = slot;
            self.slot_offset = offset;
        }
    }

    pub(super) fn visible_half_width(&self, dir: &Dir) -> f32 {
        self.visible_scale(dir) * crate::theme::GLYPH_WIDTH * 0.5
    }

    pub(super) fn visible_scale(&self, dir: &Dir) -> f32 {
        if self.presence > 0.0 {
            dir.glyph_scale()
        } else {
            0.0
        }
    }

    pub(super) fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DirectoryFlight {
    pub directory: usize,
    pub offset: f32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DirectoryArrival {
    pub author: usize,
    delay: f32,
    pub progress: f32,
    pub revision: u64,
    pub flight: Option<DirectoryFlight>,
}

impl DirectoryArrival {
    fn new(author: usize, delay: f32, revision: u64) -> Self {
        Self {
            author,
            delay,
            progress: 0.0,
            revision,
            flight: None,
        }
    }

    fn step(mut self, dt: f32) -> Option<Self> {
        if self.delay > 0.0 {
            self.delay -= dt;
        } else {
            self.progress += dt / FADE_SECONDS;
        }
        (self.progress < 1.0).then_some(self)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Dir {
    local_position: Vec2,
    pub(super) scale: f32,
    pub(super) repository: usize,
    pub path: String,
    pub parent: Option<usize>,
    pub depth: u16,
    pub position: Vec2,
    slots: Vec<Option<u64>>,
    // A refit pose is keyed by slot for the directory's whole life.
    keeps_slots: bool,
    grid: planner::Grid,
    occupied: Option<usize>,
    shifting: usize,
    shift_time: f32,
    file_scale: f32,
    pub files: usize,
    children: usize,
    pub live: bool,
    pub arrival: Option<DirectoryArrival>,
    pub(super) has_landed_file: bool,
    reserve: f32,
}

#[cfg(test)]
pub(crate) fn misses_square(
    a: glam::DVec2,
    b: glam::DVec2,
    centre: glam::DVec2,
    half: f64,
) -> bool {
    let edge = b - a;
    let offset = centre - (a + b) * 0.5;
    (offset.abs() - edge.abs() * 0.5).max_element() > half
        || edge.perp_dot(offset).abs() > half * edge.abs().element_sum()
}

impl Dir {
    fn replay_bytes(&self) -> u128 {
        let (path, slots) = retained_fields!(self, Self {
            path, slots; local_position, scale, repository, parent, depth, position, files,
            children, live, reserve, arrival, has_landed_file, grid, occupied, shifting, shift_time, file_scale,
            keeps_slots,
        });
        path.capacity() as u128 + buffer_bytes::<Option<u64>>(slots.capacity())
    }

    fn new(path: String, parent: Option<usize>, depth: u16, repository: usize) -> Self {
        Self {
            local_position: Vec2::ZERO,
            scale: 1.0,
            repository,
            path,
            parent,
            depth,
            position: Vec2::ZERO,
            slots: Vec::new(),
            keeps_slots: false,
            grid: planner::Grid::default(),
            occupied: None,
            shifting: 0,
            shift_time: 0.0,
            file_scale: 1.0,
            files: 0,
            children: 0,
            live: true,
            arrival: None,
            has_landed_file: false,
            reserve: 0.4,
        }
    }

    fn mark_file_landed(dirs: &mut [Self], mut index: usize) {
        while !dirs[index].has_landed_file {
            dirs[index].has_landed_file = true;
            let Some(parent) = dirs[index].parent else {
                break;
            };
            index = parent;
        }
    }

    #[cfg(test)]
    pub(super) fn local_position(&self) -> Vec2 {
        self.local_position
    }

    // Retire empty directories on the existing fade clock, independently of the
    // size of the node drawn at the centre of each cell.
    fn reserve_target(&self) -> f32 {
        0.62 * slot_count(self.slots.len()).sqrt() + 0.4
    }

    fn release_shifts(&mut self, dt: f32) {
        if self.shifting > 0 {
            self.shift_time -= dt;
            if self.shift_time <= 0.0 {
                self.shifting = 0;
            }
        }
    }

    fn glyph_scale(&self) -> f32 {
        self.scale * self.file_scale * GLYPH_SCALE
    }

    pub(super) fn radius(&self) -> f32 {
        NODE_RADIUS * self.scale * self.file_scale
    }

    pub(super) fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// Persistent file and directory positions on the ground plane.
#[derive(Clone, Debug)]
pub(super) struct Layout {
    dirs: Vec<Dir>,
    dir_index: HashMap<String, usize>,
    files: BTreeMap<u64, File>,
    /// Files with a delay or fade pending; every other file is present and still.
    fading: BTreeSet<u64>,
    file_index: HashMap<String, u64>,
    file_index_capacity: usize,
    next_id: u64,
    revision: u64,
    plan: Plan,
    pub repositories: Vec<RepositoryRegion>,
    placed: bool,
    reserve_fixed_points: Vec<Option<u32>>,
    refitted: Vec<(usize, Vec2, f32)>,
    skipped_refits: Vec<Option<usize>>,
    // The slots and directories given up since the last call to `take_releases`.
    released: Option<Vec<Release>>,
    script: Option<Script>,
}

/// A slot or a directory that the layout gave up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Release {
    File(u64),
    Dir(usize),
}

/// The releases of a recorded replay, each with the tick it happened in.
#[derive(Clone, Debug)]
struct Script {
    releases: Arc<[(u64, Release)]>,
    next: usize,
    /// Each released file with its tick, sorted by file.
    files: Arc<[(u64, u64)]>,
    now: u64,
}

impl Layout {
    pub(super) fn replay_bytes(&self) -> u128 {
        let (
            dirs,
            dir_index,
            files,
            fading,
            file_index,
            file_index_capacity,
            plan,
            repositories,
            reserve_fixed_points,
            refitted,
            skipped_refits,
            released,
        ) = retained_fields!(self, Self {
            dirs, dir_index, files, fading, file_index, file_index_capacity, plan,
            repositories, reserve_fixed_points, refitted, skipped_refits, released;
            next_id, revision, placed, script,
        });
        buffer_bytes::<Dir>(dirs.capacity())
            + dirs.iter().map(Dir::replay_bytes).sum::<u128>()
            + hash_table_bytes::<String, usize>(dir_index.capacity())
            + dir_index
                .keys()
                .map(|path| path.capacity() as u128)
                .sum::<u128>()
            + tree_bytes::<u64, File>(files.len())
            + files.values().map(File::replay_bytes).sum::<u128>()
            + tree_bytes::<u64, ()>(fading.len())
            + hash_table_bytes::<String, u64>(*file_index_capacity)
            + file_index
                .keys()
                .map(|path| path.capacity() as u128)
                .sum::<u128>()
            + plan.replay_bytes()
            + buffer_bytes::<RepositoryRegion>(repositories.capacity())
            + repositories
                .iter()
                .map(RepositoryRegion::replay_bytes)
                .sum::<u128>()
            + buffer_bytes::<Option<u32>>(reserve_fixed_points.capacity())
            + buffer_bytes::<(usize, Vec2, f32)>(refitted.capacity())
            + buffer_bytes::<Option<usize>>(skipped_refits.capacity())
            + buffer_bytes::<Release>(released.as_ref().map_or(0, Vec::capacity))
    }
}

/// The parts of [`Layout::step_observed`], in the order it runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepPart {
    Fade,
    Compact,
    Prune,
    Relax,
    Files,
}

/// What a tick advances for each file. Only drawn frames read heat and activity, and
/// travel replays read only repository tiles, directories and file existence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileMotion {
    /// Position, heat and activity.
    Advance,
    /// Position only.
    Glide,
    Hold,
}

/// File and directory visits by layout steps, and how many of them could change nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StepCounts {
    pub(crate) files: usize,
    /// Files with no delay or fade pending.
    pub(crate) steady_files: usize,
    /// Files that have finished moving between slots.
    pub(crate) resting_files: usize,
    /// Files whose heat is already zero.
    pub(crate) cold_files: usize,
    pub(crate) directories: usize,
    /// Directories whose position and reserve the relax left unchanged.
    pub(crate) still_directories: usize,
}

impl StepCounts {
    fn count(&mut self, layout: &Layout, before: &[(Vec2, f32)], files: FileMotion) {
        self.directories += layout.dirs.len();
        self.still_directories += layout
            .dirs
            .iter()
            .zip(before)
            .filter(|(dir, before)| (dir.position, dir.reserve) == **before)
            .count();
        if files != FileMotion::Advance {
            return;
        }
        for file in layout.files.values() {
            self.files += 1;
            self.steady_files +=
                usize::from(file.state == Presence::Present && file.delay <= 0.0);
            self.resting_files += usize::from(file.previous_slot.is_none());
            self.cold_files += usize::from(file.heat == 0.0);
        }
    }
}

impl Layout {
    #[cfg(test)]
    pub(crate) fn planned_time(&self) -> crate::model::Time {
        self.plan.time
    }

    fn empty() -> Self {
        Self {
            dirs: vec![Dir::new(String::new(), None, 0, 0)],
            dir_index: HashMap::from([(String::new(), 0)]),
            files: BTreeMap::new(),
            fading: BTreeSet::new(),
            file_index: HashMap::new(),
            file_index_capacity: 0,
            next_id: 0,
            revision: 0,
            plan: Plan::default(),
            repositories: Vec::new(),
            placed: false,
            reserve_fixed_points: Vec::new(),
            refitted: Vec::new(),
            skipped_refits: Vec::new(),
            released: None,
            script: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn planned_paths(paths: &[&str], others: usize) -> Self {
        use crate::timeline::{Event, FileChange, Identity, Kind};
        let event = Event {
            seconds: 0,
            author: Identity {
                name: Vec::new(),
                email: Vec::new(),
            },
            repository: 0,
            contributor: None,
            co_authors: Vec::new(),
            co_contributors: Vec::new(),
            commit: String::new(),
            changes: paths
                .iter()
                .map(|path| (*path).to_owned())
                .chain((0..others).map(|file| format!("other/{file}.rs")))
                .map(|path| FileChange {
                    path,
                    kind: Kind::Added,
                    insertions: 0,
                    removals: 0,
                    samples: Vec::new(),
                })
                .collect(),
        };
        Self::planned(&[event])
    }

    pub(super) fn files(&self) -> impl Iterator<Item = (u64, &File)> {
        self.files.iter().map(|(&id, file)| (id, file))
    }

    pub(super) fn arriving_files(&self) -> impl Iterator<Item = (u64, &File)> {
        self.fading.iter().filter_map(|&id| {
            let file = self.file(id)?;
            (file.state == Presence::Arriving).then_some((id, file))
        })
    }

    pub(super) fn route_arrival(
        &mut self,
        id: u64,
        since: u64,
        mut directory: usize,
        flight: DirectoryFlight,
        keep_directory_rays: bool,
    ) {
        if let Some(file) = self.files.get_mut(&id)
            && file.state == Presence::Arriving
            && file.arrival_revision > since
        {
            file.flight = Some(flight);
        }
        loop {
            let dir = &mut self.dirs[directory];
            let Some(arrival) = &mut dir.arrival else {
                break;
            };
            if arrival.revision <= since || arrival.flight.is_some() {
                break;
            }
            arrival.flight = Some(DirectoryFlight {
                directory: if keep_directory_rays {
                    directory
                } else {
                    flight.directory
                },
                offset: 0.0,
            });
            let Some(parent) = dir.parent else {
                break;
            };
            directory = parent;
        }
    }

    pub(super) fn new_file_arrival(&self, id: u64, since: u64) -> bool {
        self.file(id).is_some_and(|file| {
            file.state == Presence::Arriving && file.arrival_revision > since
        })
    }

    pub(super) fn new_directory_arrival(&self, index: usize, since: u64) -> bool {
        self.dir(index)
            .arrival
            .is_some_and(|arrival| arrival.revision > since)
    }

    pub(super) fn file(&self, id: u64) -> Option<&File> {
        self.files.get(&id)
    }

    #[cfg(test)]
    pub(super) fn file_identity(&self, path: &str) -> Option<u64> {
        self.file_index.get(path).copied()
    }

    pub(super) fn dirs(&self) -> impl Iterator<Item = (usize, &Dir)> {
        self.dirs.iter().enumerate().filter(|(_, dir)| dir.live)
    }

    #[cfg(test)]
    pub(crate) fn check_branch_order(&self) -> proptest::test_runner::TestCaseResult {
        let mut fans = vec![None; self.dir_count()];
        for (id, dir) in self.dirs().filter(|(_, dir)| dir.scale > 0.0) {
            let Some(parent) = dir.parent else { continue };
            let ray = dir.position.as_dvec2() - self.dir(parent).position.as_dvec2();
            proptest::prop_assert!(ray.length_squared() > 0.0, "collapsed edge {id}");
            fans[id] = Some((-ray, 0.0));
            if let Some((axis, previous)) = &mut fans[parent] {
                let turn = axis.angle_to(ray).rem_euclid(std::f64::consts::TAU);
                proptest::prop_assert!(
                    turn > *previous,
                    "branch {parent} to {id} changed order"
                );
                *previous = turn;
            } else {
                fans[parent] = Some((ray, 0.0));
            }
        }
        Ok(())
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn dir_count(&self) -> usize {
        self.dirs.len()
    }

    pub(super) fn dir(&self, index: usize) -> &Dir {
        &self.dirs[index]
    }

    pub(super) fn directory_label(&self, index: usize) -> &str {
        let dir = &self.dirs[index];
        dir.path.split_once('/').map_or_else(
            || self.repositories[dir.repository].label.as_str(),
            |(_, path)| path,
        )
    }

    pub(super) fn present_files(&self) -> usize {
        self.files
            .values()
            .filter(|file| file.state != Presence::Leaving)
            .count()
    }

    /// Where a file is heading, which differs from its position while it glides.
    pub(super) fn target(&self, id: u64) -> Option<Vec2> {
        let file = self.files.get(&id)?;
        let dir = &self.dirs[file.dir];
        Some(dir.position + file.slot_offset * dir.file_scale)
    }

    pub(super) fn add(&mut self, path: &str, delay: f32, author: usize) -> u64 {
        self.revision += 1;
        if let Some(&id) = self.file_index.get(path) {
            let file = self.files.get_mut(&id).expect("indexed files exist");
            file.restore(author, self.revision);
            file.delay = delay;
            file.author = author;
            file.activity = 1.0;
            self.fading.insert(id);
            return id;
        }
        let dir = self.ensure_dir(
            parent_path(path),
            Some(DirectoryArrival::new(author, delay, self.revision)),
        );
        let slot = self.claim_slot(dir);
        let id = self.next_id;
        self.next_id += 1;
        self.dirs[dir].slots[slot] = Some(id);
        self.dirs[dir].files += 1;
        self.files.insert(
            id,
            File {
                local_position: Vec2::ZERO,
                path: path.to_owned(),
                dir,
                slot,
                slot_offset: self.dirs[dir].grid.offset(slot),
                previous_slot: None,
                position: self.dirs[dir].position
                    + self.dirs[dir].grid.offset(slot) * self.dirs[dir].file_scale,
                presence: 0.0,
                state: Presence::Arriving,
                delay,
                heat: 0.0,
                activity: 1.0,
                author,
                arrival_author: author,
                arrival_revision: self.revision,
                flight: None,
                arrival_cancelled: false,
            },
        );
        self.index_file(path, id);
        self.fading.insert(id);
        id
    }

    pub(super) fn touch(&mut self, path: &str, author: usize) -> u64 {
        match self.file_index.get(path) {
            Some(&id) => {
                let file = self.files.get_mut(&id).expect("indexed files exist");
                file.author = author;
                file.activity = 1.0;
                id
            }
            None => self.add(path, crate::model::tick_seconds(), author),
        }
    }

    pub(super) fn delay_new_arrivals(
        &mut self,
        files: impl Iterator<Item = u64>,
        directories: impl Iterator<Item = usize>,
        since: u64,
        delay: f32,
    ) {
        for id in files {
            if self.new_file_arrival(id, since) {
                self.files.get_mut(&id).expect("arrival still exists").delay += delay;
            }
        }
        for index in directories {
            self.dirs[index]
                .arrival
                .as_mut()
                .expect("new directory flight")
                .delay += delay;
        }
    }

    pub(super) fn remove(
        &mut self,
        path: &str,
        delay: f32,
        author: usize,
    ) -> Option<u64> {
        let &id = self.file_index.get(path)?;
        let file = self.files.get_mut(&id).expect("indexed files exist");
        if file.state == Presence::Arriving {
            file.arrival_cancelled =
                file.presence <= file.flight.map_or(0.0, |flight| flight.offset);
        }
        file.state = Presence::Leaving;
        file.delay = delay;
        self.fading.insert(id);
        file.author = author;
        file.activity = 1.0;
        Some(id)
    }

    /// A rename keeps its identity. A change of parent starts a new arrival.
    pub(super) fn rename(&mut self, from: &str, to: &str, author: usize) -> u64 {
        self.revision += 1;
        let delay = crate::model::ADD_DELAY;
        let Some(id) = self.file_index.remove(from) else {
            return self.add(to, delay, author);
        };
        if let Some(previous) = self.file_index.remove(to) {
            self.release(previous);
            self.files.remove(&previous);
            self.fading.remove(&previous);
        }
        let dir = self.ensure_dir(
            parent_path(to),
            Some(DirectoryArrival::new(author, delay, self.revision)),
        );
        let slot = if self.files[&id].dir == dir {
            self.files[&id].slot
        } else {
            let slot = self.claim_slot(dir);
            self.dirs[dir].slots[slot] = Some(id);
            self.dirs[dir].files += 1;
            self.release(id);
            slot
        };
        let file = self.files.get_mut(&id).expect("indexed files exist");
        to.clone_into(&mut file.path);
        if file.dir != dir {
            file.dir = dir;
            file.slot = slot;
            file.slot_offset = self.dirs[dir].grid.offset(slot);
            file.previous_slot = None;
            file.position =
                self.dirs[dir].position + file.slot_offset * self.dirs[dir].file_scale;
            file.presence = 0.0;
            file.restore(author, self.revision);
            file.delay = delay;
            self.fading.insert(id);
        }
        file.author = author;
        file.activity = 1.0;
        if file.state == Presence::Leaving {
            file.restore(author, self.revision);
            if file.state == Presence::Arriving {
                file.delay = file.delay.max(delay);
            }
        }
        if file.state == Presence::Present {
            Dir::mark_file_landed(&mut self.dirs, dir);
        }
        self.index_file(to, id);
        id
    }

    fn index_file(&mut self, path: &str, id: u64) {
        self.file_index.insert(path.to_owned(), id);
        // Tombstones can lower reported capacity without releasing the allocation.
        self.file_index_capacity =
            self.file_index_capacity.max(self.file_index.capacity());
    }

    /// Every directory, file and region with floats printed exactly, in a stable order.
    #[cfg(test)]
    pub(crate) fn exact_state(&self) -> String {
        format!("{:?}{:?}{:?}", self.dirs, self.files, self.repositories)
    }

    pub(super) fn step(&mut self, dt: f32) {
        self.step_observed(dt, FileMotion::Advance, None, |_| ());
    }

    /// One step, calling `done` after each part and counting idle work into `counts`.
    pub(super) fn step_observed(
        &mut self,
        dt: f32,
        files: FileMotion,
        mut counts: Option<&mut StepCounts>,
        mut done: impl FnMut(StepPart),
    ) {
        self.revision += 1;
        self.fade_files(dt);
        for dir in &mut self.dirs {
            dir.arrival = dir.arrival.and_then(|arrival| arrival.step(dt));
            dir.release_shifts(dt);
        }
        done(StepPart::Fade);
        self.compact_slots();
        done(StepPart::Compact);
        self.prune_empty();
        done(StepPart::Prune);
        let before: Option<Vec<_>> = counts
            .is_some()
            .then(|| self.dirs.iter().map(|d| (d.position, d.reserve)).collect());
        self.relax(dt);
        if let (Some(counts), Some(before)) = (&mut counts, before) {
            counts.count(self, &before, files);
        }
        done(StepPart::Relax);
        if files == FileMotion::Hold {
            done(StepPart::Files);
            return;
        }
        for file in self.files.values_mut() {
            if let Some((from, progress)) = &mut file.previous_slot {
                *progress += dt / slot_duration(from.distance(file.slot_offset));
                if *progress >= 1.0 {
                    file.previous_slot = None;
                }
            }
            let dir = &self.dirs[file.dir];
            file.position = dir.position + file.offset() * dir.file_scale;
        }
        done(StepPart::Files);
    }

    // The displayed pose must never feed back into compaction or a later birth.
    fn restore_refits(&mut self) {
        for (id, point, scale) in self.refitted.drain(..) {
            let dir = &mut self.dirs[id];
            dir.position = point;
            dir.file_scale = scale;
            for key in dir.slots.iter().flatten() {
                let file = self.files.get_mut(key).expect("settled slot");
                file.slot_offset = dir.grid.offset(file.slot);
                file.previous_slot = None;
                file.position = point + file.slot_offset * dir.file_scale;
            }
        }
    }

    pub(super) fn heat(&mut self, id: u64, amount: f32) {
        let file = self.files.get_mut(&id).expect("touched file exists");
        file.heat = (file.heat + amount).min(1.0);
    }

    /// Undoes region placement, if any, and cools heat when files advance, visiting each
    /// file once.
    pub(super) fn begin_tick(&mut self, dt: f32, half_life: f32, files: FileMotion) {
        let placed = std::mem::take(&mut self.placed);
        if placed {
            for dir in &mut self.dirs {
                dir.position = dir.local_position;
                dir.scale = 1.0;
            }
        }
        self.restore_refits();
        match files {
            FileMotion::Hold => return,
            FileMotion::Glide => {
                if placed {
                    for file in self.files.values_mut() {
                        file.position = file.local_position;
                    }
                }
                return;
            }
            FileMotion::Advance => {}
        }
        let decay = (-dt / half_life).exp2();
        for file in self.files.values_mut() {
            if placed {
                file.position = file.local_position;
            }
            file.heat *= decay;
            if file.heat < 0.001 {
                file.heat = 0.0;
            }
            file.activity *= (-dt / 1.6).exp();
        }
    }

    /// Completes pending fades and relaxes for `steps` ticks, for history before playback.
    pub(super) fn settle(&mut self, steps: u32, dt: f32) {
        self.revision += 1;
        for dir in &mut self.dirs {
            dir.arrival = None;
        }
        for file in self.files.values_mut() {
            file.delay = 0.0;
            file.heat = 0.0;
            file.activity = 0.0;
            file.presence = match file.state {
                Presence::Leaving => 0.0,
                Presence::Arriving | Presence::Recovering | Presence::Present => 1.0,
            };
            if file.presence >= 1.0 {
                Dir::mark_file_landed(&mut self.dirs, file.dir);
            }
        }
        for _ in 0..steps {
            let time = self.plan.time;
            self.step(dt);
            self.plan.time = time;
        }
        for file in self.files.values_mut() {
            let dir = &self.dirs[file.dir];
            file.position = dir.position + file.slot_offset * dir.file_scale;
            file.previous_slot = None;
        }
    }

    fn fade_files(&mut self, dt: f32) {
        #[cfg(test)]
        for (id, file) in &self.files {
            assert!(
                self.fading.contains(id)
                    || (file.state == Presence::Present && file.delay <= 0.0),
                "file {id} has a fade pending outside the fading set"
            );
        }
        let mut gone = Vec::new();
        let script = self.script.as_ref().map(|s| (s.files.clone(), s.now));
        let files = &mut self.files;
        let dirs = &mut self.dirs;
        self.fading.retain(|id| {
            let Some(file) = files.get_mut(id) else {
                return false;
            };
            // A leaving file is gone by the tick that releases its slot.
            if file.state == Presence::Leaving
                && let Some((due, now)) = &script
                && let Ok(index) = due.binary_search_by_key(id, |&(file, _)| file)
            {
                let left = due[index].1.saturating_sub(now + 1);
                let left = u16::try_from(left).unwrap_or(u16::MAX);
                let cap = f32::from(left) * dt / LEAVE_SECONDS;
                file.presence = file.presence.min(cap);
            }
            if file.delay > 0.0 {
                file.delay -= dt;
                return true;
            }
            match file.state {
                Presence::Arriving | Presence::Recovering => {
                    file.presence = (file.presence + dt / FADE_SECONDS).min(1.0);
                    if file.presence >= 1.0 {
                        file.state = Presence::Present;
                        Dir::mark_file_landed(dirs, file.dir);
                    }
                }
                Presence::Leaving => {
                    file.presence = (file.presence - dt / LEAVE_SECONDS).max(0.0);
                    if file.presence <= 0.0 {
                        // A scripted slot stays taken until its release is due.
                        gone.extend(script.is_none().then_some(*id));
                        return script.is_some();
                    }
                }
                Presence::Present => {}
            }
            file.state != Presence::Present || file.delay > 0.0
        });
        for id in gone {
            self.vacate(id);
            self.files.remove(&id);
            if let Some(released) = &mut self.released {
                released.push(Release::File(id));
            }
        }
    }

    /// Frees the slot and the path of file `id`.
    fn vacate(&mut self, id: u64) {
        let file = &self.files[&id];
        let (dir, slot) = (file.dir, file.slot);
        if self.file_index.get(&file.path) == Some(&id) {
            self.file_index.remove(&file.path);
        }
        self.free_slot(dir, slot);
    }

    /// Starts logging each release, as a replay that others will follow does.
    pub(crate) fn record_releases(&mut self) {
        self.script = None;
        self.released = Some(Vec::new());
    }

    /// The releases logged since the last call.
    pub(crate) fn take_releases(&mut self) -> Vec<Release> {
        self.released.as_mut().map_or_else(Vec::new, std::mem::take)
    }

    /// Gives up slots and directories at the ticks `releases` names from now on,
    /// instead of when this playback's own fades end.
    pub(crate) fn follow_releases(&mut self, releases: Arc<[(u64, Release)]>) {
        self.released = None;
        let mut files: Vec<_> = releases
            .iter()
            .filter_map(|&(tick, release)| match release {
                Release::File(id) => Some((id, tick)),
                Release::Dir(_) => None,
            })
            .collect();
        files.sort_unstable();
        self.script = Some(Script {
            releases,
            next: 0,
            files: files.into(),
            now: 0,
        });
    }

    /// Applies the scripted releases due by `tick`; each file has faded by then and
    /// held its slot unseen.
    pub(crate) fn release_through(&mut self, tick: u64) {
        let Some(script) = &mut self.script else {
            return;
        };
        script.now = tick;
        let due = script.releases[script.next..].partition_point(|&(at, _)| at <= tick);
        let releases = script.releases.clone();
        let range = script.next..script.next + due;
        script.next = range.end;
        for &(_, release) in &releases[range] {
            match release {
                Release::File(id) => {
                    self.vacate(id);
                    self.files.remove(&id);
                    self.fading.remove(&id);
                }
                Release::Dir(dir) => {
                    self.dirs[dir].live = false;
                    if let Some(parent) = self.dirs[dir].parent {
                        self.dirs[parent].children -= 1;
                    }
                }
            }
        }
    }

    fn release(&mut self, id: u64) {
        let file = &self.files[&id];
        let (dir, slot) = (file.dir, file.slot);
        self.free_slot(dir, slot);
    }

    fn compact_slots(&mut self) {
        for dir in &mut self.dirs {
            if dir.keeps_slots || dir.slots.len() <= dir.files.saturating_mul(2) {
                continue;
            }
            dir.shifting = dir.shifting.max(dir.slots.len());
            let mut packed = Vec::with_capacity(dir.files);
            for &id in dir.slots.iter().flatten() {
                let file = self.files.get_mut(&id).expect("occupied slots have files");
                file.set_slot(packed.len(), dir.grid.offset(packed.len()));
                if let Some((from, _)) = file.previous_slot {
                    dir.shift_time = dir
                        .shift_time
                        .max(slot_duration(from.distance(file.slot_offset)));
                }
                packed.push(Some(id));
            }
            dir.slots = packed;
        }
    }

    fn free_slot(&mut self, dir: usize, slot: usize) {
        let entry = &mut self.dirs[dir];
        entry.slots[slot] = None;
        entry.files -= 1;
        while entry.slots.last() == Some(&None) {
            entry.slots.pop();
        }
    }

    /// Retires empty directories once per step, never mid-mutation, so a directory
    /// emptied and refilled within one commit keeps its place.
    fn prune_empty(&mut self) {
        if self.script.is_some() {
            return;
        }
        for index in 1..self.dirs.len() {
            let dir = &self.dirs[index];
            if dir.live && dir.files == 0 && dir.children == 0 {
                self.prune(index);
            }
        }
    }

    fn prune(&mut self, mut dir: usize) {
        while dir != 0
            && self.dirs[dir].files == 0
            && self.dirs[dir].children == 0
            && self.dirs[dir].reserve < planner::RELEASE_RADIUS
        {
            self.dirs[dir].live = false;
            if let Some(released) = &mut self.released {
                released.push(Release::Dir(dir));
            }
            let Some(parent) = self.dirs[dir].parent else {
                break;
            };
            self.dirs[parent].children -= 1;
            dir = parent;
        }
    }

    fn claim_slot(&mut self, dir: usize) -> usize {
        let slots = &mut self.dirs[dir].slots;
        if let Some(free) = slots.iter().position(Option::is_none) {
            free
        } else {
            slots.push(None);
            slots.len() - 1
        }
    }

    fn ensure_dir(&mut self, path: &str, arrival: Option<DirectoryArrival>) -> usize {
        if let Some(&index) = self.dir_index.get(path) {
            if !self.dirs[index].live {
                if self.dirs[index].parent.is_some() {
                    let parent = self.ensure_dir(parent_path(path), arrival);
                    self.dirs[parent].children += 1;
                }
                let position = self
                    .plan
                    .position(index)
                    .expect("history directories have planned trajectories");
                let dir = &mut self.dirs[index];
                dir.live = true;
                dir.position = position;
                dir.arrival = dir.parent.and(arrival);
                dir.has_landed_file = false;
                if let Some(rested) = self.reserve_fixed_points.get_mut(index) {
                    *rested = None;
                }
            }
            return index;
        }
        let parent = self.ensure_dir(parent_path(path), arrival);
        self.dirs[parent].children += 1;
        let index = self.dirs.len();
        self.dirs.push(Dir::new(
            path.to_owned(),
            Some(parent),
            self.dirs[parent].depth + 1,
            self.dirs[parent].repository,
        ));
        self.dirs[index].arrival = arrival;
        self.dir_index.insert(path.to_owned(), index);
        index
    }
}

fn parent_path(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn slot_count(count: usize) -> f32 {
    crate::model::count(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    #[test]
    fn outer_slots_keep_the_same_glyph_size_as_the_centre() {
        let mut layout = Layout::empty();
        let first = layout.add("src/inner", 0.0, 0);
        for i in 0..16 {
            layout.add(&format!("src/{i}"), 0.0, 0);
        }
        let last = layout.add("src/outer", 0.0, 0);
        let inner = &layout.files[&first];
        let outer = &layout.files[&last];
        assert!(outer.slot_offset.length() > inner.slot_offset.length());
        assert_eq!(inner.draw_scale(&layout), outer.draw_scale(&layout));
    }

    #[test]
    fn a_file_flies_at_its_landed_size() {
        let mut layout = Layout::empty();
        let id = layout.add("tree/file", 0.0, 0);
        let file = layout.files.get_mut(&id).unwrap();
        file.state = Presence::Present;
        file.presence = 1.0;
        let landed = layout.files[&id].draw_scale(&layout);
        assert!(landed > 0.0);
        for state in [Presence::Arriving, Presence::Recovering, Presence::Leaving] {
            let file = layout.files.get_mut(&id).unwrap();
            file.state = state;
            file.presence = 0.5;
            let file = &layout.files[&id];
            assert_eq!(file.draw_scale(&layout), landed);
            assert_eq!(file.visible_scale(layout.dir(file.dir)), landed);
        }
    }

    #[test]
    fn replay_file_index_charge_stays_flat_under_churn() {
        let mut layout = Layout::empty();
        layout.add("file", 0.0, 0);
        let before = layout.replay_bytes();

        for _ in 0..1_000 {
            layout.remove("file", 0.0, 0).unwrap();
            layout.fade_files(1.0);
            layout.add("file", 0.0, 0);
        }

        assert_eq!(layout.replay_bytes(), before);
    }

    #[test]
    fn slot_offsets_follow_compaction_and_cross_directory_renames() {
        let mut layout = Layout::planned_paths(&["source/4", "target/occupied"], 0);
        // Only a repository too large to refit packs its slots.
        for dir in &mut layout.dirs {
            dir.keeps_slots = false;
        }
        for index in 0..5 {
            layout.add(&format!("source/{index}"), 0.0, 0);
        }
        let kept = layout.file_index["source/4"];
        assert_eq!(layout.files[&kept].slot, 4);
        for index in 0..4 {
            layout.remove(&format!("source/{index}"), 0.0, 0);
        }
        layout.fade_files(1.0);
        layout.compact_slots();
        assert_eq!(layout.files[&kept].slot, 0);
        let from = &layout.dir(layout.files[&kept].dir).grid;
        assert_eq!(layout.files[&kept].slot_offset, from.offset(0));
        assert_eq!(
            layout.files[&kept].previous_slot,
            Some((from.offset(4), 0.0))
        );
        layout.add("target/occupied", 0.0, 0);
        assert_eq!(layout.rename("source/4", "target/moved", 0), kept);
        assert_eq!(layout.files[&kept].slot, 1);
        let target = layout.dir(layout.files[&kept].dir).grid.offset(1);
        assert_eq!(layout.files[&kept].slot_offset, target);
        layout.step(DT);
        let transition = layout.files[&kept].previous_slot;
        assert_eq!(transition, None);
        assert_eq!(layout.rename("target/moved", "target/renamed", 0), kept);
        assert_eq!(layout.files[&kept].slot_offset, target);
        assert_eq!(layout.files[&kept].previous_slot, transition);
    }

    #[test]
    fn a_rename_into_a_new_directory_leaves_time_to_start_its_ray() {
        let mut layout = Layout::planned_paths(&["file.rs", "relocated/file.rs"], 0);
        let id = layout.add("file.rs", 0.0, 0);
        layout.settle(60, DT);
        layout.rename("file.rs", "relocated/file.rs", 0);
        layout.step(DT);
        let dir = layout.dir(layout.file(id).unwrap().dir);
        let arrival = dir.arrival.unwrap();
        assert_eq!(arrival.progress, 0.0);
        assert!(arrival.delay > 0.0);
    }

    #[test]
    fn rename_keeps_identity_and_arrives_in_the_new_cell() {
        let mut layout = Layout::planned_paths(
            &[
                "src/layout.rs",
                "src/scene/mod.rs",
                "docs/a.md",
                "src/b.md",
                "docs/guide.md",
            ],
            40,
        );
        let id = layout.add("src/layout.rs", 0.0, 0);
        layout.add("src/scene/mod.rs", 0.0, 0);
        layout.settle(300, DT);
        let before = layout.file(id).expect("added file exists").position;
        assert_eq!(layout.rename("src/layout.rs", "src/scene/layout.rs", 0), id);
        assert_eq!(layout.file(id).unwrap().state, Presence::Arriving);
        for _ in 0..240 {
            layout.step(DT);
            let file = layout.file(id).unwrap();
            let owner = layout.dir(file.dir);
            for (_, other) in layout.dirs().filter(|(i, _)| *i != file.dir) {
                assert!(
                    file.position.distance(owner.position)
                        < file.position.distance(other.position)
                );
            }
        }
        let file = layout.file(id).expect("renamed file exists");
        assert_eq!(file.path, "src/scene/layout.rs");
        assert!(file.position.distance(before) > 0.5, "file did not move");
    }

    #[test]
    fn renaming_a_sole_file_keeps_its_directory_in_place() {
        let mut layout = Layout::planned_paths(
            &[
                "src/layout.rs",
                "src/scene/mod.rs",
                "docs/a.md",
                "src/b.md",
                "docs/guide.md",
            ],
            40,
        );
        let id = layout.add("docs/a.md", 0.0, 0);
        for file in 0..40 {
            layout.add(&format!("other/{file}.rs"), 0.0, 0);
        }
        layout.settle(600, DT);
        let dir = layout.file(id).expect("added file exists").dir;
        let before = layout.dir(dir).position;
        let radius = layout.dir(dir).radius();
        let target = layout.target(id);
        layout.rename("docs/a.md", "docs/b.md", 0);
        assert_eq!(layout.dir(dir).radius(), radius);
        assert_eq!(layout.target(id), target);
        layout.step(DT);
        assert_eq!(layout.file(id).expect("renamed file exists").dir, dir);
        assert!(
            layout.dir(dir).position.distance(before) < 0.05,
            "directory jumped"
        );
    }

    #[test]
    fn completed_deletion_releases_the_fade_and_its_slot_on_the_same_tick() {
        let mut layout = Layout::planned_paths(&["a"], 0);
        layout.add("a", 0.0, 0);
        layout.fade_files(1.0);
        layout.remove("a", 0.0, 0).unwrap();
        layout.fade_files(super::LEAVE_SECONDS);
        assert!(layout.fading.is_empty());
        assert_eq!(layout.dir(0).files, 0);
    }

    #[test]
    fn renaming_onto_a_fading_file_keeps_its_directory_in_place() {
        let mut layout = Layout::planned_paths(
            &[
                "src/layout.rs",
                "src/scene/mod.rs",
                "docs/a.md",
                "src/b.md",
                "docs/guide.md",
            ],
            40,
        );
        layout.add("docs/a.md", 0.0, 0);
        let id = layout.add("src/b.md", 0.0, 0);
        for file in 0..40 {
            layout.add(&format!("other/{file}.rs"), 0.0, 0);
        }
        layout.settle(600, DT);
        layout.remove("docs/a.md", 0.6, 0);
        layout.step(DT);
        let docs = layout.dir_index["docs"];
        let before = layout.dir(docs).position;
        layout.rename("src/b.md", "docs/a.md", 0);
        layout.step(DT);
        assert_eq!(layout.file(id).expect("renamed file exists").dir, docs);
        assert!(
            layout.dir(docs).position.distance(before) < 0.05,
            "directory jumped"
        );
    }

    #[test]
    fn deletion_fades_then_prunes_empty_directories() {
        let mut layout = Layout::planned_paths(
            &[
                "src/layout.rs",
                "src/scene/mod.rs",
                "docs/a.md",
                "src/b.md",
                "docs/guide.md",
            ],
            40,
        );
        let id = layout.add("docs/guide.md", 0.0, 0);
        layout.settle(10, DT);
        layout.remove("docs/guide.md", 0.5, 0);
        layout.step(DT);
        assert_eq!(layout.file(id).map(|file| file.presence), Some(1.0));
        for _ in 0..180 {
            layout.step(DT);
        }
        assert!(layout.file(id).is_none());
        assert_eq!(layout.dirs().count(), 1);
    }

    #[test]
    fn sibling_directories_separate() {
        let paths: Vec<_> = ["a", "b", "c", "d"]
            .into_iter()
            .flat_map(|dir| (0..12).map(move |file| format!("{dir}/{file}.rs")))
            .collect();
        let mut layout = Layout::planned_paths(
            &paths.iter().map(String::as_str).collect::<Vec<_>>(),
            0,
        );
        for name in ["a", "b", "c", "d"] {
            for file in 0..12 {
                layout.add(&format!("{name}/{file}.rs"), 0.0, 0);
            }
        }
        layout.settle(900, DT);
        let dirs: Vec<_> = layout.dirs().skip(1).map(|(_, dir)| dir).collect();
        for (index, a) in dirs.iter().enumerate() {
            for b in &dirs[index + 1..] {
                let clearance =
                    a.position.distance(b.position) - a.radius() - b.radius();
                assert!(clearance > 0.0, "{} overlaps {}", a.path, b.path);
            }
        }
    }
}
