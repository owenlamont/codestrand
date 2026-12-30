use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::model::checkpoint_memory::{
    buffer_bytes, hash_table_bytes, retained_fields, tree_bytes,
};
use bevy::math::Vec2;

pub(crate) mod outline;
pub(crate) mod packing;
mod planner;
pub(crate) use planner::Search;
mod repositories;
#[cfg(test)]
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

const GLYPH_SCALE: f32 = 1.25;
const GLYPH_HALF: f32 = 0.5 * crate::theme::GLYPH_WIDTH * GLYPH_SCALE;
pub(crate) const NODE_RADIUS: f32 = 0.14;
const LEAVE_SECONDS: f32 = 1.2;

/// How fast directories and their files may move in a drawing, whatever its units: the
/// same on the tile for every size of tree.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    /// The longer side of the drawing.
    side: f32,
}

impl Pace {
    /// The seconds it takes to cross a whole tile.
    const CROSSING: f32 = 2.5;
    /// The seconds in which something at rest could reach full speed.
    const STARTING: f32 = 1.0 / 16.0;
    /// The seconds the shortest move takes.
    const LEAST: f32 = 0.2;

    pub(crate) fn across(side: f32) -> Self {
        Self { side }
    }

    /// The most units a second.
    fn speed(self) -> f32 {
        // Smoothstep peaks at 1.5 times its average speed.
        1.5 * self.side / Self::CROSSING
    }

    /// The seconds in which a smoothstep covers `length`.
    pub(crate) fn seconds(self, length: f32) -> f32 {
        let acceleration = self.speed() / Self::STARTING;
        (1.5 * length / self.speed())
            .max((6.0 * length / acceleration).sqrt())
            .max(Self::LEAST)
    }

    /// The whole ticks in which a smoothstep covers `length`.
    pub(crate) fn ticks(self, length: f32) -> usize {
        Self::whole(self.seconds(length))
    }

    /// The ticks the shortest move takes.
    pub(crate) fn least() -> usize {
        Self::whole(Self::LEAST)
    }

    fn whole(seconds: f32) -> usize {
        let ticks = crate::model::Time::seconds(seconds).ticks(true);
        usize::try_from(ticks).expect("a bounded move")
    }
}

#[cfg(test)]
impl Pace {
    /// The most units between two ticks, with room for rounding.
    pub(crate) fn step(self) -> f32 {
        1.001 * self.speed() * crate::model::tick_seconds() + 1e-5
    }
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
    /// The seat it last glided from.
    seat: Option<u64>,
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
            path; local_position, dir, slot, slot_offset, previous_slot, seat, position,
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

    /// Whether it only holds the place that a renamed file glides from.
    fn is_seat(&self) -> bool {
        self.path.is_empty()
    }

    fn offset(&self) -> Vec2 {
        self.previous_slot.map_or(self.slot_offset, |(from, t)| {
            from.lerp(self.slot_offset, t * t * (3.0 - 2.0 * t))
        })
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

impl DirectoryFlight {
    /// How far a file is along its own flight when its arrival is `presence` done.
    pub fn progress(self, presence: f32) -> f32 {
        ((presence - self.offset) / (1.0 - crate::model::MAX_ARRIVAL_OFFSET))
            .clamp(0.0, 1.0)
    }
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

/// The low and high corners of where a directory's files stand round it.
type Reach = (Vec2, Vec2);

const NOWHERE: Reach = (Vec2::INFINITY, Vec2::NEG_INFINITY);

fn reaching((low, high): Reach, offset: Vec2) -> Reach {
    (low.min(offset), high.max(offset))
}

/// How a drawing stands a directory's files.
#[derive(Clone)]
struct Drawn {
    /// The resting drawing that they stand in, or none where they must be placed again.
    rest: Option<Arc<packing::refit::Pose>>,
    reach: Reach,
    /// Whether the tick under way has shown it.
    shown: bool,
}

// A whole drawing for each of its directories would swamp a printed layout.
impl std::fmt::Debug for Drawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut fields = f.debug_struct("Drawn");
        fields.field("reach", &self.reach).finish_non_exhaustive()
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
    /// Where it stands while no drawing says otherwise.
    home: Vec2,
    // A drawing is keyed by slot for the directory's whole life.
    slots: Vec<Option<u64>>,
    file_scale: f32,
    pub files: usize,
    children: usize,
    pub live: bool,
    pub arrival: Option<DirectoryArrival>,
    pub(super) has_landed_file: bool,
    /// Where its taken slots reach, or none since one was taken or given up.
    reach: Option<Reach>,
    drawn: Option<Drawn>,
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
            path, slots; local_position, scale, repository, parent, depth, position, home,
            files, children, live, arrival, has_landed_file, file_scale,
            reach, drawn,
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
            home: Vec2::ZERO,
            slots: Vec::new(),
            file_scale: 1.0,
            files: 0,
            children: 0,
            live: true,
            arrival: None,
            has_landed_file: false,
            reach: None,
            drawn: None,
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

    /// Where its taken slots reach, whatever a drawing makes of them.
    fn slot_reach(&self) -> Reach {
        self.reach.unwrap_or_else(|| {
            let taken = self.slots.iter().enumerate().filter(|(_, id)| id.is_some());
            taken
                .map(|(slot, _)| planner::offset(slot))
                .fold(NOWHERE, reaching)
        })
    }

    /// Has the next drawing shown place its files again.
    fn unsettle(&mut self) {
        if let Some(drawn) = &mut self.drawn {
            drawn.rest = None;
        }
    }

    /// The size its node and files are drawn at, in its tile and its tree's drawing.
    pub(super) fn drawn_scale(&self) -> f32 {
        self.scale * self.file_scale
    }

    fn glyph_scale(&self) -> f32 {
        self.drawn_scale() * GLYPH_SCALE
    }

    /// The widest its edge may be drawn to stay clear of files that stand still.
    pub(super) fn edge_room(&self) -> f32 {
        2.0 * planner::EDGE_MARGIN * self.drawn_scale()
    }

    pub(super) fn radius(&self) -> f32 {
        NODE_RADIUS * self.drawn_scale()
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
    /// The renamed file that glides from each seat, a seat's own glide first.
    glides: BTreeMap<u64, u64>,
    /// The content tick shown, and whether the last frame already showed it.
    shown: Option<u64>,
    held: bool,
    file_index: HashMap<String, u64>,
    file_index_capacity: usize,
    next_id: u64,
    revision: u64,
    pub repositories: Vec<RepositoryRegion>,
    placed: bool,
    /// Whether this tick shows files where drawings put them, not where their slots do.
    posed: bool,
    refitted: Vec<(usize, Vec2, f32)>,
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
            glides,
            file_index,
            file_index_capacity,
            repositories,
            refitted,
            released,
        ) = retained_fields!(self, Self {
            dirs, dir_index, files, fading, glides, file_index, file_index_capacity,
            repositories, refitted, released;
            next_id, revision, placed, posed, script, shown, held,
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
            + tree_bytes::<u64, u64>(glides.len())
            + hash_table_bytes::<String, u64>(*file_index_capacity)
            + file_index
                .keys()
                .map(|path| path.capacity() as u128)
                .sum::<u128>()
            + buffer_bytes::<RepositoryRegion>(repositories.capacity())
            + repositories
                .iter()
                .map(RepositoryRegion::replay_bytes)
                .sum::<u128>()
            + buffer_bytes::<(usize, Vec2, f32)>(refitted.capacity())
            + buffer_bytes::<Release>(released.as_ref().map_or(0, Vec::capacity))
    }
}

/// The parts of [`Layout::step_observed`], in the order it runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepPart {
    Fade,
    Prune,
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
}

impl StepCounts {
    fn count(&mut self, layout: &Layout, files: FileMotion) {
        self.directories += layout.dirs.len();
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
    fn empty() -> Self {
        Self {
            dirs: vec![Dir::new(String::new(), None, 0, 0)],
            dir_index: HashMap::from([(String::new(), 0)]),
            files: BTreeMap::new(),
            fading: BTreeSet::new(),
            glides: BTreeMap::new(),
            shown: None,
            held: false,
            file_index: HashMap::new(),
            file_index_capacity: 0,
            next_id: 0,
            revision: 0,
            repositories: Vec::new(),
            placed: false,
            posed: false,
            refitted: Vec::new(),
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

    /// Every file, without the seats that renamed ones glide from.
    pub(super) fn files(&self) -> impl Iterator<Item = (u64, &File)> {
        let files = self.files.iter().map(|(&id, file)| (id, file));
        files.filter(|(_, file)| !file.is_seat())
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

    /// Where a file's slot puts it, whatever a drawing or a glide makes of that.
    pub(super) fn target(&self, id: u64) -> Option<Vec2> {
        let file = self.files.get(&id)?;
        let dir = &self.dirs[file.dir];
        Some(dir.position + planner::offset(file.slot) * dir.file_scale)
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
                slot_offset: planner::offset(slot),
                previous_slot: None,
                seat: None,
                position: self.dirs[dir].position
                    + planner::offset(slot) * self.dirs[dir].file_scale,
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

    /// A rename keeps its identity and glides to a new parent.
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
        if self.files[&id].dir != dir {
            self.reseat(id, dir);
        }
        let file = self.files.get_mut(&id).expect("indexed files exist");
        to.clone_into(&mut file.path);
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

    /// Gives file `id` a slot in `dir`, and its old one to an unseen file that leaves
    /// once `id` has glided from there.
    fn reseat(&mut self, id: u64, dir: usize) {
        let seat = self.next_id;
        self.next_id += 1;
        let slot = self.claim_slot(dir);
        self.dirs[dir].slots[slot] = Some(id);
        self.dirs[dir].files += 1;
        let file = self.files.get_mut(&id).expect("indexed files exist");
        let old = File {
            path: String::new(),
            presence: 0.0,
            state: Presence::Leaving,
            delay: Pace::CROSSING,
            ..file.clone()
        };
        file.dir = dir;
        file.slot = slot;
        file.slot_offset = planner::offset(slot);
        file.previous_slot = None;
        file.seat = Some(seat);
        self.dirs[old.dir].slots[old.slot] = Some(seat);
        // A glide under way goes on under the seat that the next one leaves from.
        if let Some(glider) = old.seat.and_then(|from| self.glides.get_mut(&from)) {
            *glider = seat;
        }
        self.glides.insert(seat, id);
        self.files.insert(seat, old);
        self.fading.insert(seat);
    }

    /// Moves each renamed file between the places that its two directories give it.
    fn glide_files(&mut self) {
        let files = &mut self.files;
        self.glides
            .retain(|seat, id| files.contains_key(id) && files.contains_key(seat));
        for (seat, id) in &self.glides {
            let (from, left) = (files[seat].position, files[seat].delay);
            let file = files.get_mut(id).expect("a gliding file");
            let dir = &mut self.dirs[file.dir];
            dir.unsettle();
            let to = dir.position + file.offset() * dir.file_scale;
            let t = (1.0 - left / Pace::CROSSING).min(1.0);
            file.position = from.lerp(to, t * t * (3.0 - 2.0 * t));
        }
    }

    /// How strongly each directory's edge and name show: as strongly as the strongest file
    /// under it, or as much of the way as one that has moved elsewhere has yet to go.
    pub(super) fn edge_presence(&self) -> Vec<f32> {
        let mut shown = vec![0.0_f32; self.dirs.len()];
        let mut fading = vec![0; self.dirs.len()];
        for file in self.fading.iter().filter_map(|id| self.files.get(id)) {
            let left = if file.is_seat() {
                (file.delay / Pace::CROSSING).max(0.0)
            } else {
                file.presence
            };
            shown[file.dir] = shown[file.dir].max(left);
            fading[file.dir] += 1;
        }
        for (index, dir) in self.dirs.iter().enumerate().rev() {
            if dir.files > fading[index] {
                shown[index] = 1.0;
            }
            if let Some(parent) = dir.parent {
                shown[parent] = shown[parent].max(shown[index]);
            }
        }
        shown
    }

    /// The seat that file `id` glides from, with the two places it glides between.
    #[cfg(test)]
    pub(super) fn glide(&self, id: u64) -> Option<(u64, [Vec2; 2])> {
        let file = &self.files[&id];
        let seat = file.seat.filter(|seat| self.glides.contains_key(seat))?;
        let dir = &self.dirs[file.dir];
        let to = dir.local_position + file.offset() * dir.file_scale;
        Some((seat, [self.files[&seat].local_position, to]))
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
        counts: Option<&mut StepCounts>,
        mut done: impl FnMut(StepPart),
    ) {
        self.revision += 1;
        self.fade_files(dt);
        for dir in &mut self.dirs {
            dir.arrival = dir.arrival.and_then(|arrival| arrival.step(dt));
        }
        done(StepPart::Fade);
        self.prune_empty();
        for dir in &mut self.dirs {
            dir.reach = Some(dir.slot_reach());
        }
        done(StepPart::Prune);
        if let Some(counts) = counts {
            counts.count(self, files);
        }
        if files == FileMotion::Hold {
            done(StepPart::Files);
            return;
        }
        for file in self.files.values_mut() {
            let dir = &self.dirs[file.dir];
            if dir.drawn.is_none() {
                file.position = dir.position + file.offset() * dir.file_scale;
            }
        }
        self.glide_files();
        done(StepPart::Files);
    }

    // The displayed pose must never feed back into compaction or a later birth.
    fn restore_refits(&mut self) {
        for (id, point, scale) in self.refitted.drain(..) {
            let dir = &mut self.dirs[id];
            dir.position = point;
            dir.file_scale = scale;
        }
        self.posed = false;
    }

    /// Puts the files of each directory that no drawing shows any more on their slots.
    fn leave_drawings(&mut self) {
        for dir in &mut self.dirs {
            let Some(drawn) = &mut dir.drawn else {
                continue;
            };
            if std::mem::take(&mut drawn.shown) {
                continue;
            }
            dir.drawn = None;
            for id in dir.slots.iter().flatten() {
                let file = self.files.get_mut(id).expect("settled slot");
                file.slot_offset = planner::offset(file.slot);
                file.previous_slot = None;
                file.position = dir.position + file.slot_offset * dir.file_scale;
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
        match files {
            FileMotion::Hold => {
                // Regions move on without the files, so their places go stale.
                self.dirs.iter_mut().for_each(Dir::unsettle);
                return self.restore_refits();
            }
            FileMotion::Glide => {
                if placed {
                    for file in self.files.values_mut() {
                        file.position = file.local_position;
                    }
                }
                return self.restore_refits();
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
        self.restore_refits();
    }

    /// Completes pending fades and runs `steps` ticks, for history before playback.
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
            self.step(dt);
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
        let held = self.held;
        let files = &mut self.files;
        let dirs = &mut self.dirs;
        self.fading.retain(|id| {
            let Some(file) = files.get_mut(id) else {
                return false;
            };
            // A glide waits with the rest of the layout, or its seat goes too soon.
            if held && file.is_seat() {
                return true;
            }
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
        self.held = self.shown.replace(tick) == Some(tick);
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

    fn free_slot(&mut self, dir: usize, slot: usize) {
        let entry = &mut self.dirs[dir];
        entry.reach = None;
        entry.unsettle();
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
        // Parents come before their children, so one pass retires a whole branch.
        for index in (0..self.dirs.len()).rev() {
            let dir = &mut self.dirs[index];
            // A repository keeps its root, as its files can come back.
            let Some(parent) = dir.parent else {
                continue;
            };
            if dir.live && dir.files == 0 && dir.children == 0 {
                dir.live = false;
                self.dirs[parent].children -= 1;
                if let Some(released) = &mut self.released {
                    released.push(Release::Dir(index));
                }
            }
        }
    }

    fn claim_slot(&mut self, dir: usize) -> usize {
        let dir = &mut self.dirs[dir];
        dir.reach = None;
        dir.unsettle();
        let slots = &mut dir.slots;
        let free = || slots.iter().position(Option::is_none);
        if let Some(free) = (dir.files < slots.len()).then(free).flatten() {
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
                let dir = &mut self.dirs[index];
                dir.live = true;
                dir.position = dir.home;
                dir.arrival = dir.parent.and(arrival);
                dir.has_landed_file = false;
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

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    #[test]
    fn crossing_a_tile_takes_as_long_whatever_the_size_of_the_drawing() {
        for side in [3.0, 77.0, 900.0] {
            let pace = Pace::across(side);
            assert_eq!(pace.ticks(side), 150);
            assert_eq!(pace.ticks(0.5 * side), 75);
            assert_eq!(pace.ticks(0.0), Pace::least());
        }
    }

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
    fn a_file_keeps_its_layout_size_while_it_arrives_or_leaves() {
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
    fn a_rename_between_directories_takes_the_next_free_place() {
        let mut layout = Layout::planned_paths(&["source/a", "target/occupied"], 0);
        let kept = layout.add("source/a", 0.0, 0);
        layout.add("target/occupied", 0.0, 0);
        assert_eq!(layout.rename("source/a", "target/moved", 0), kept);
        assert_eq!(layout.files[&kept].slot, 1);
        assert_eq!(layout.files[&kept].slot_offset, planner::offset(1));
        assert_eq!(layout.rename("target/moved", "target/renamed", 0), kept);
        assert_eq!(layout.files[&kept].slot, 1);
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
    fn rename_keeps_identity_and_glides_between_directories() {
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
        let mut previous = before;
        for _ in 0..240 {
            layout.step(DT);
            let position = layout.file(id).expect("renamed file exists").position;
            assert!(position.distance(previous) < 0.5, "file jumped");
            previous = position;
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

    /// The edges of `a` and of `a/b` on each tick until both have gone.
    fn emptied(change: impl FnOnce(&mut Layout)) -> Vec<[f32; 2]> {
        let mut layout = Layout::planned_paths(&["root", "a/b/file", "file"], 0);
        for path in ["root", "a/b/file"] {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, DT);
        change(&mut layout);
        let dirs = ["a", "a/b"].map(|path| layout.dir_index[path]);
        let mut shown = Vec::new();
        while dirs.iter().any(|&dir| layout.dirs[dir].live) {
            let presence = layout.edge_presence();
            shown.push(dirs.map(|dir| presence[dir]));
            layout.step(DT);
        }
        assert_eq!(layout.dirs().count(), 1);
        assert_eq!(layout.files.len(), layout.dirs[0].files);
        shown
    }

    #[test]
    fn a_directory_fades_with_its_last_file_and_goes_when_that_has_gone() {
        let deleted = emptied(|layout| {
            layout.remove("a/b/file", 0.0, 0);
        });
        let renamed = emptied(|layout| {
            layout.rename("a/b/file", "file", 0);
        });
        for (shown, seconds) in [(deleted, LEAVE_SECONDS), (renamed, Pace::CROSSING)] {
            assert_eq!(shown[0], [1.0; 2]);
            assert!(shown.is_sorted_by(|a, b| a[1] >= b[1] && a[1] - b[1] < 0.02));
            assert!(
                shown
                    .iter()
                    .all(|[outer, inner]| outer.to_bits() == inner.to_bits())
            );
            assert!(shown[shown.len() - 1][1] < 0.02);
            let ticks = crate::model::count(shown.len());
            assert!((ticks * DT - seconds).abs() < 0.05, "{ticks} ticks");
        }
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
