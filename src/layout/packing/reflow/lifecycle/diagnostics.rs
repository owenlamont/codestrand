//! The ignored layout-quality capture keeps one state per requested window and
//! the accepted full plan's reference geometry. Every replay runs the compiler
//! from that state with the original planning horizon and repository indices.

use std::{
    cell::{Cell, RefCell},
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, ensure};
use bevy::math::Vec2;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{
    Action, CompileChoice, Cursor, Layout, LifecycleEvent, Phase, Program, ReflowTimes,
};
use crate::layout::packing::{
    Input, Packing, Sample, Space, Tile,
    reflow::{opening, retirement},
};

thread_local! {
    static EXCHANGES_DISABLED: Cell<bool> = const { Cell::new(false) };
    static CAPTURE: RefCell<Option<Recorder>> = const { RefCell::new(None) };
    static REPAIR_PROBE: RefCell<Option<Vec<RepairOpportunity>>> = const { RefCell::new(None) };
}

pub(crate) fn without_exchanges<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            EXCHANGES_DISABLED.set(self.0);
        }
    }

    let _restore = Restore(EXCHANGES_DISABLED.replace(true));
    run()
}

pub(super) fn exchanges_enabled() -> bool {
    !EXCHANGES_DISABLED.get()
}

#[derive(Serialize)]
struct RepairOpportunity {
    tick: usize,
    aspect_excess: f32,
    complete_excess: Option<f32>,
    partial_excess: Option<f32>,
    over_cap: Vec<(usize, f32)>,
    partial_survivors: Vec<(usize, f32)>,
    targeted_partial: Vec<(usize, f32)>,
}

pub(super) fn repair_opportunity(
    tick: usize,
    layout: &Layout,
    space: Space,
    weights: &[f32],
    duration: usize,
) {
    REPAIR_PROBE.with_borrow_mut(|probe| {
        let Some(probe) = probe else {
            return;
        };
        let aspect_excess = opening::aspect_excess(layout);
        if aspect_excess <= 1e-6 {
            return;
        }
        let complete =
            retirement::best_slide(layout, space, duration, Some(weights), |layout| {
                -opening::aspect_excess(layout)
            });
        let partial = retirement::probe_partial_repair(
            layout,
            space,
            duration,
            weights,
            |layout| -opening::aspect_excess(layout),
        );
        let survivors = over_cap(layout);
        let targeted_partial = survivors
            .iter()
            .filter_map(|&(repository, _)| {
                let aspect =
                    |layout: &Layout| layout.tiles[repository].map_or(1.0, tile_aspect);
                let repaired = retirement::probe_partial_repair(
                    layout,
                    space,
                    duration,
                    weights,
                    |layout| -aspect(layout),
                )?;
                Some((repository, aspect(&repaired)))
            })
            .collect();
        probe.push(RepairOpportunity {
            tick,
            aspect_excess,
            complete_excess: complete.as_ref().map(opening::aspect_excess),
            partial_excess: partial.as_ref().map(opening::aspect_excess),
            over_cap: survivors,
            partial_survivors: partial.as_ref().map_or_else(Vec::new, over_cap),
            targeted_partial,
        });
    });
}

fn tile_aspect(tile: Tile) -> f32 {
    let ratio = tile.ground_aspect();
    ratio.max(ratio.recip())
}

fn over_cap(layout: &Layout) -> Vec<(usize, f32)> {
    layout
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(repo, tile)| {
            let aspect = tile_aspect((*tile)?);
            (aspect > super::super::super::BOUND).then_some((repo, aspect))
        })
        .collect()
}

#[derive(Deserialize)]
struct Specification {
    output: PathBuf,
    windows: Vec<Window>,
}

#[derive(Deserialize)]
struct Window {
    name: String,
    start: Start,
    end: usize,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Start {
    Tick(usize),
    BeforeBirth { before_birth: String },
}

struct Recorder {
    specification: Specification,
    attempt: Option<Attempt>,
}

struct Attempt {
    choice: CompileChoice,
    events: Vec<LifecycleEvent>,
    pending: usize,
    windows: Vec<(usize, Option<Seed>)>,
}

struct Seed {
    cursor: Cursor,
    pending: usize,
    layout: Layout,
}

#[derive(Debug)]
struct Captured;

impl std::fmt::Display for Captured {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("flat layout capture complete")
    }
}

impl std::error::Error for Captured {}

pub(crate) fn capture(
    specification: &Path,
    run: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let specification: Specification = read_json(specification)?;
    ensure!(!specification.windows.is_empty(), "no capture windows");
    let mut names = std::collections::BTreeSet::new();
    for window in &specification.windows {
        ensure!(
            !window.name.is_empty()
                && window
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && names.insert(&window.name),
            "invalid or duplicate window name {:?}",
            window.name
        );
    }
    ensure!(!capturing(), "nested layout capture");
    CAPTURE.set(Some(Recorder {
        specification,
        attempt: None,
    }));
    let result = run();
    CAPTURE.set(None);
    match result {
        Err(error) if error.is::<Captured>() => Ok(()),
        Ok(()) => anyhow::bail!("no certified flat layout was captured"),
        Err(error) => Err(error),
    }
}

pub(crate) fn capturing() -> bool {
    CAPTURE.with_borrow(Option::is_some)
}

pub(super) fn attempt(
    choice: CompileChoice,
    events: &[LifecycleEvent],
    labels: &[String],
) {
    CAPTURE.with_borrow_mut(|capture| {
        if let Some(recorder) = capture {
            recorder.attempt = Some(Attempt {
                choice,
                events: events.to_vec(),
                pending: 0,
                windows: recorder
                    .specification
                    .windows
                    .iter()
                    .map(|window| {
                        let tick = match &window.start {
                            Start::Tick(tick) => *tick,
                            Start::BeforeBirth { before_birth } => events
                                .iter()
                                .find(|event| {
                                    event.birth
                                        && labels[event.repository] == *before_birth
                                })
                                .map_or(usize::MAX, |event| {
                                    event.start.saturating_sub(1)
                                }),
                        };
                        (tick, None)
                    })
                    .collect(),
            });
        }
    });
}

pub(super) fn pending_event(index: usize) {
    CAPTURE.with_borrow_mut(|capture| {
        if let Some(attempt) =
            capture.as_mut().and_then(|record| record.attempt.as_mut())
        {
            attempt.pending = index;
        }
    });
}

pub(super) fn checkpoint(cursor: Cursor, layout: &Layout) {
    CAPTURE.with_borrow_mut(|capture| {
        if let Some(attempt) =
            capture.as_mut().and_then(|record| record.attempt.as_mut())
        {
            for (tick, seed) in &mut attempt.windows {
                if cursor.tick <= *tick {
                    *seed = Some(Seed {
                        cursor,
                        pending: attempt.pending,
                        layout: layout.clone(),
                    });
                }
            }
        }
    });
}

pub(in crate::layout::packing) fn finish(
    packing: &Packing,
    program: &Program,
    times: ReflowTimes<'_>,
) -> anyhow::Result<()> {
    let Some(recorder) = CAPTURE.take() else {
        return Ok(());
    };
    let attempt = recorder
        .attempt
        .context("no lifecycle compiler attempt to capture")?;
    let directory = &recorder.specification.output;
    fs::create_dir_all(directory)?;
    write_json(
        &directory.join("phases.json"),
        &phase_trace(packing, program, times.live_files),
    )?;
    let last = times.live_files.len() - 1;
    let episodes: Vec<_> = program
        .aspect_episodes(last)
        .into_iter()
        .map(|episode| {
            serde_json::json!({
                "repository": packing.labels[episode.repository],
                "start": episode.start,
                "end": episode.end,
                "peak": episode.peak,
            })
        })
        .collect();
    write_json(&directory.join("archive-episodes.json"), &episodes)?;
    for (window, (requested, seed)) in
        recorder.specification.windows.iter().zip(attempt.windows)
    {
        ensure!(
            requested <= window.end && window.end <= last,
            "invalid span for {}",
            window.name
        );
        let seed =
            seed.with_context(|| format!("no checkpoint for {}", window.name))?;
        let path = directory.join(&window.name);
        fs::create_dir_all(&path)?;
        let saved = Snapshot::new(
            packing,
            times,
            &seed,
            attempt.choice,
            &attempt.events,
            requested,
            window.end,
        );
        write_json(&path.join("snapshot.json"), &saved)?;
        write_json(
            &path.join("phases.json"),
            &phase_signatures(program, saved.cursor.tick, saved.end),
        )?;
        write_geometry(
            &path.join("geometry.bin"),
            program,
            saved.cursor.tick,
            saved.end,
        )?;
    }
    Err(Captured.into())
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    cursor: Cursor,
    requested: usize,
    end: usize,
    horizon: usize,
    first_row: usize,
    labels: Vec<String>,
    gutter_scale: f32,
    growth: f32,
    choice: CompileChoice,
    events: Vec<LifecycleEvent>,
    layout: Geometry,
    live_files: Vec<Vec<f32>>,
    writes: Vec<Vec<usize>>,
    input_changes: Vec<InputChange>,
}

impl Snapshot {
    fn new(
        packing: &Packing,
        times: ReflowTimes<'_>,
        seed: &Seed,
        choice: CompileChoice,
        events: &[LifecycleEvent],
        requested: usize,
        end: usize,
    ) -> Self {
        let horizon = times.live_files.len() - 1;
        let first_row = seed
            .cursor
            .tick
            .saturating_sub(1)
            .min(seed.cursor.settled_at.unwrap_or(usize::MAX));
        let events = &events[seed.pending..];
        // Keep the original horizon and enough look-ahead for exchange slots and
        // the last birth's forecasts, including a chain of overlapping births.
        let mut ready = end;
        for event in events
            .iter()
            .take_while(|event| event.start <= end || event.birth)
        {
            if event.birth {
                if event.start > ready {
                    break;
                }
                ready = ready.max(event.end);
            }
        }
        let last_row = (ready + 3 * super::timing::reflow_ticks()).min(horizon);
        let mut previous = vec![None; packing.labels.len()];
        let mut input_changes = Vec::new();
        for (tick, row) in packing
            .inputs
            .iter()
            .enumerate()
            .take(last_row + 1)
            .skip(first_row)
        {
            for (repository, input) in row.iter().enumerate() {
                let input = WireInput::from(input);
                if previous[repository].as_ref() != Some(&input) {
                    previous[repository] = Some(input.clone());
                    input_changes.push(InputChange {
                        tick,
                        repository,
                        input,
                    });
                }
            }
        }
        Self {
            cursor: seed.cursor,
            requested,
            end,
            horizon,
            first_row,
            labels: packing.labels.to_vec(),
            gutter_scale: packing.gutter_scale,
            growth: packing.growth,
            choice,
            events: events.to_vec(),
            layout: Geometry::from(&seed.layout),
            live_files: times.live_files[first_row..=last_row].to_vec(),
            writes: times.writes.to_vec(),
            input_changes,
        }
    }

    fn pack(&self) -> Packing {
        let mut inputs = if self.input_changes.is_empty() {
            Vec::new()
        } else {
            vec![Vec::new(); self.horizon + 1]
        };
        let mut changes = self.input_changes.iter().peekable();
        let mut latest = vec![None; self.labels.len()];
        for (tick, row) in inputs
            .iter_mut()
            .enumerate()
            .skip(self.first_row)
            .take(self.live_files.len())
        {
            while changes.peek().is_some_and(|change| change.tick == tick) {
                let change = changes.next().expect("peeked change");
                latest[change.repository] = Some(&change.input);
            }
            *row = latest
                .iter()
                .map(|input| Input::from(input.expect("initial input per repository")))
                .collect();
        }
        Packing {
            gutter_scale: self.gutter_scale,
            growth: self.growth,
            labels: self.labels.clone().into(),
            inputs: inputs.into(),
            samples: vec![
                Sample {
                    items: Vec::new(),
                    presence: Vec::new()
                };
                self.horizon + 1
            ]
            .into(),
            rotated: vec![false; self.labels.len()],
            ..Packing::default()
        }
    }
}

#[derive(Serialize, Deserialize)]
struct InputChange {
    tick: usize,
    repository: usize,
    input: WireInput,
}

type Point = [u32; 2];

fn encode(point: Vec2) -> Point {
    point.to_array().map(f32::to_bits)
}

fn decode(point: Point) -> Vec2 {
    Vec2::from_array(point.map(f32::from_bits))
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct WireInput {
    low: Point,
    high: Point,
    outline: Vec<Point>,
    height: u32,
    live: bool,
}

impl From<&Input> for WireInput {
    fn from(input: &Input) -> Self {
        Self {
            low: encode(input.low),
            high: encode(input.high),
            outline: input.outline.iter().copied().map(encode).collect(),
            height: input.height.to_bits(),
            live: input.live,
        }
    }
}

impl From<&WireInput> for Input {
    fn from(input: &WireInput) -> Self {
        Self {
            low: decode(input.low),
            high: decode(input.high),
            outline: input.outline.iter().copied().map(decode).collect(),
            height: f32::from_bits(input.height),
            live: input.live,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Geometry {
    tiles: Vec<Option<[Point; 2]>>,
    gutters: Vec<Option<[Point; 2]>>,
}

impl From<&Layout> for Geometry {
    fn from(layout: &Layout) -> Self {
        let encode_tiles = |tiles: &[Option<Tile>]| {
            tiles
                .iter()
                .map(|tile| tile.map(|tile| [encode(tile.low), encode(tile.high)]))
                .collect()
        };
        Self {
            tiles: encode_tiles(&layout.tiles),
            gutters: encode_tiles(&layout.gutters),
        }
    }
}

impl From<&Geometry> for Layout {
    fn from(geometry: &Geometry) -> Self {
        let decode_tiles = |tiles: &[Option<[Point; 2]>]| {
            tiles
                .iter()
                .map(|tile| {
                    tile.map(|[low, high]| Tile {
                        low: decode(low),
                        high: decode(high),
                    })
                })
                .collect()
        };
        Self {
            tiles: decode_tiles(&geometry.tiles),
            gutters: decode_tiles(&geometry.gutters),
        }
    }
}

pub(crate) fn replay(directory: &Path, verify: bool) -> anyhow::Result<()> {
    let mut paths = fs::read_dir(directory)?.collect::<std::io::Result<Vec<_>>>()?;
    paths.sort_by_key(fs::DirEntry::file_name);
    let mut windows = 0;
    for entry in paths {
        let path = entry.path();
        if path.join("snapshot.json").is_file() {
            replay_window(&path, verify)
                .with_context(|| format!("replaying {}", path.display()))?;
            windows += 1;
        }
    }
    ensure!(
        windows > 0,
        "no captured windows in {}",
        directory.display()
    );
    Ok(())
}

fn replay_window(path: &Path, verify: bool) -> anyhow::Result<()> {
    let started = Instant::now();
    let saved: Snapshot = read_json(&path.join("snapshot.json"))?;
    let packing = saved.pack();
    let mut live_files = vec![Vec::new(); saved.horizon + 1];
    for (row, saved) in live_files
        .iter_mut()
        .skip(saved.first_row)
        .zip(saved.live_files.iter().cloned())
    {
        *row = saved;
    }
    if let Some(start) = std::env::var_os("CODESTRAND_REBALANCE_AT") {
        return replay_rebalance(
            path,
            &saved,
            packing,
            &live_files,
            start.to_string_lossy().parse()?,
        );
    }
    REPAIR_PROBE.set(Some(Vec::new()));
    let program = Program::compile_from(
        &packing,
        Layout::from(&saved.layout),
        &saved.events,
        ReflowTimes {
            live_files: &live_files,
            writes: &saved.writes,
        },
        saved.choice,
        saved.cursor,
        saved.end + 1,
    );
    let repair = REPAIR_PROBE.take().expect("active repair probe");
    let program = program.context("restart has no certified flat schedule")?;
    let phases = phase_signatures(&program, saved.cursor.tick, saved.end);
    if verify {
        verify_reference(path, &program, &phases, saved.cursor.tick, saved.end)?;
        write_json(&path.join("repair-opportunities.json"), &repair)?;
        write_json(
            &path.join("replayed-phases.json"),
            &phase_trace(&packing, &program, &live_files),
        )?;
    } else {
        write_json(&path.join("candidate-repair-opportunities.json"), &repair)?;
        write_json(
            &path.join("candidate-phases.json"),
            &phase_trace(&packing, &program, &live_files),
        )?;
        write_geometry(
            &path.join("candidate-geometry.bin"),
            &program,
            saved.cursor.tick,
            saved.end,
        )?;
    }
    let seconds = started.elapsed().as_secs_f64();
    eprintln!(
        "{} requested={} checkpoint={} end={} repositories={} phases={} seconds={seconds:.3}",
        path.file_name().context("window name")?.to_string_lossy(),
        saved.requested,
        saved.cursor.tick,
        saved.end,
        saved.labels.len(),
        phases.len()
    );
    Ok(())
}

fn read_layout_at(
    path: &Path,
    saved: &Snapshot,
    start: usize,
) -> anyhow::Result<Layout> {
    let mut reader = BufReader::new(File::open(path.join("geometry.bin"))?);
    let mut from = Layout::from(&saved.layout);
    for _ in saved.cursor.tick..=start {
        for tile in from.tiles.iter_mut().chain(&mut from.gutters) {
            let mut present = [0];
            reader.read_exact(&mut present)?;
            *tile = if present[0] == 0 {
                None
            } else {
                let mut bytes = [0; 16];
                reader.read_exact(&mut bytes)?;
                let values: Vec<_> = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect();
                Some(Tile {
                    low: Vec2::new(values[0], values[1]),
                    high: Vec2::new(values[2], values[3]),
                })
            };
        }
    }
    Ok(from)
}

fn minimum_content_scale(
    packing: &Packing,
    start: usize,
    end: usize,
) -> anyhow::Result<f32> {
    let mut smallest_scale = f32::INFINITY;
    for tick in start..=end {
        let fitted = packing.fit_rows(tick, tick, &[]);
        for (i, placement) in fitted.iter().enumerate() {
            if placement.tile.is_some() {
                ensure!(
                    placement.scale.is_finite() && placement.scale > 0.0,
                    "invisible contents at {tick}/{i}"
                );
                smallest_scale = smallest_scale.min(placement.scale);
            }
        }
    }
    Ok(smallest_scale)
}

fn replay_rebalance(
    path: &Path,
    saved: &Snapshot,
    mut packing: Packing,
    live: &[Vec<f32>],
    start: usize,
) -> anyhow::Result<()> {
    use super::super::{glide::Glide, partition};
    let from = read_layout_at(path, saved, start)?;
    let mut remaining = super::super::glide::CANDIDATES;
    let glide = partition::candidates(
        &from,
        &live[start],
        &packing.labels,
        packing.gutter_scale,
    )
    .into_iter()
    .filter_map(|to| Glide::plan(&from, to, &mut remaining))
    .find(|route| {
        let end = start + route.duration();
        end < live.len()
            && partition::admits(
                &from,
                &route.sample(route.duration()),
                &live[start..=end],
            )
            && saved
                .events
                .iter()
                .all(|event| event.end <= start || event.start >= end)
    })
    .context("no history-compatible rebalance")?;
    let end = start + glide.duration();
    let target = glide.sample(glide.duration());
    let events: Vec<_> = saved
        .events
        .iter()
        .copied()
        .filter(|event| event.start >= end)
        .collect();
    let mut suffix = Program::compile_from(
        &packing,
        target,
        &events,
        ReflowTimes {
            live_files: live,
            writes: &saved.writes,
        },
        saved.choice,
        Cursor {
            available: end,
            tick: end,
            no_exchanges: true,
            ..Cursor::default()
        },
        saved.end + 1,
    )
    .context("rebalance suffix has no certified schedule")?;
    suffix.opening = from;
    suffix.phases.insert(
        0,
        Phase {
            start,
            end,
            action: Action::Glide(Box::new(glide)),
        },
    );
    ensure!(
        suffix.counts()
            == (
                events.iter().filter(|e| e.birth).count(),
                events.iter().filter(|e| !e.birth).count()
            ),
        "lost lifecycle event"
    );
    write_geometry(
        &path.join("rebalance-geometry.bin"),
        &suffix,
        start,
        saved.end,
    )?;
    write_json(
        &path.join("rebalance-phases.json"),
        &phase_trace(&packing, &suffix, live),
    )?;
    packing.lifecycle = Some(std::sync::Arc::new(suffix));
    ensure!(
        saved.first_row == 0,
        "content-fit probe requires prefix inputs"
    );
    packing.inputs = packing.inputs[..saved.live_files.len()].to_vec().into();
    packing.content_scales = packing.plan_content_scales();
    let smallest_scale = minimum_content_scale(&packing, start, end)?;
    let writes = saved
        .writes
        .iter()
        .flatten()
        .filter(|&&tick| (start..=end).contains(&tick))
        .count();
    ensure!(writes > 0, "idle-only witness");
    eprintln!(
        "warm rebalance start={start} end={end} ticks={} writes={writes} minimum_scale={smallest_scale} suffix_end={}",
        end - start,
        saved.end
    );
    Ok(())
}

fn verify_reference(
    path: &Path,
    program: &Program,
    phases: &[(usize, usize, String)],
    start: usize,
    end: usize,
) -> anyhow::Result<()> {
    let reference: Vec<(usize, usize, String)> = read_json(&path.join("phases.json"))?;
    ensure!(phases == reference, "phase mismatch");
    let mut geometry = BufReader::new(File::open(path.join("geometry.bin"))?);
    for tick in start..=end {
        let actual = geometry_at(program, tick);
        let mut expected = vec![0; actual.len()];
        geometry
            .read_exact(&mut expected)
            .with_context(|| format!("reference geometry at tick {tick}"))?;
        ensure!(
            actual == expected,
            "tile or gutter geometry differs at tick {tick}"
        );
    }
    ensure!(geometry.read(&mut [0])? == 0, "trailing reference geometry");
    Ok(())
}

fn phase_signatures(
    program: &Program,
    start: usize,
    end: usize,
) -> Vec<(usize, usize, String)> {
    program
        .phases
        .iter()
        .filter(|phase| (start..=end).contains(&phase.start))
        .map(|phase| (phase.start, phase.end, format!("{:?}", phase.action)))
        .collect()
}

fn geometry_at(program: &Program, tick: usize) -> Vec<u8> {
    let layout = program.sample(tick, &[]);
    let mut bytes = Vec::with_capacity(34 * layout.tiles.len());
    for tile in layout.tiles.into_iter().chain(layout.gutters) {
        bytes.push(u8::from(tile.is_some()));
        if let Some(tile) = tile {
            for bits in encode(tile.low).into_iter().chain(encode(tile.high)) {
                bytes.extend(bits.to_le_bytes());
            }
        }
    }
    bytes
}

fn write_geometry(
    path: &Path,
    program: &Program,
    start: usize,
    end: usize,
) -> anyhow::Result<()> {
    let mut geometry = BufWriter::new(File::create(path)?);
    for tick in start..=end {
        geometry.write_all(&geometry_at(program, tick))?;
    }
    geometry.flush()?;
    Ok(())
}

fn phase_trace(
    packing: &Packing,
    program: &Program,
    live: &[Vec<f32>],
) -> Vec<serde_json::Value> {
    program
        .phases
        .iter()
        .map(|phase| trace_phase(packing, program, live, phase))
        .collect()
}

fn trace_phase(
    packing: &Packing,
    program: &Program,
    live: &[Vec<f32>],
    phase: &Phase,
) -> serde_json::Value {
    let Phase { start, end, action } = phase;
    let before_tick = start.saturating_sub(1);
    let before_frame = program.sample(before_tick, &[]);
    let before = program.sample(*start, &[]);
    let settled = action.sample(1.0);
    let (kind, members, host) = match action {
        Action::Birth(birth) => {
            let (kind, host) = birth.trace_cut();
            (kind, vec![birth.guest], host)
        }
        Action::Births(_) => (
            "batch_birth",
            settled
                .tiles
                .iter()
                .zip(&before.tiles)
                .enumerate()
                .filter_map(|(repo, (settled, before))| {
                    (settled.is_some() && before.is_none()).then_some(repo)
                })
                .collect(),
            None,
        ),
        Action::Archive(archive) => ("archive", archive.departing().to_vec(), None),
        Action::Shift { .. } => ("seam", Vec::new(), None),
        Action::Glide(_) => ("rebalance", Vec::new(), None),
    };
    let after_files = &live[(*end).min(live.len() - 1)];
    let before_files = &live[before_tick];
    let actual_after = program.sample(*end, &[]);
    let (before_area, before_count) = packing_totals(&before, before_files);
    let (settled_area, _) = packing_totals(&settled, after_files);
    let field = retirement::rectangle_bounds(&before.tiles);
    let changes: Vec<_> = before.tiles.iter().copied().zip(settled.tiles.iter().copied()).enumerate().filter_map(|(repository, (before, settled))| {
        if before == settled { return None; }
        let edges = |tile: Tile| [tile.low.to_array(), tile.high.to_array()];
        let depth = before.zip(settled).map(|(a, b)| {
            let scale = crate::model::framing::VIEWPORT * 0.5;
            [(b.low - a.low).max(Vec2::ZERO) * scale, (a.high - b.high).max(Vec2::ZERO) * scale].map(|edge| edge.to_array())
        });
        let target = before.zip(field).filter(|_| before_count > 0.0).map(|(tile, field)| {
            crate::model::geometric_floor::minimum_area(tile, field)
                .max(before_area * before_files[repository] / before_count)
        });
        Some(serde_json::json!({
            "repository": packing.labels[repository],
            "before": before.map(edges),
            "settled": settled.map(edges),
            "before_area": before.map(Tile::area),
            "settled_area": settled.map(Tile::area),
            "before_share": before.filter(|_| before_area > 0.0).map(|tile| tile.area() / before_area),
            "settled_share": settled.filter(|_| settled_area > 0.0).map(|tile| tile.area() / settled_area),
            "before_files": before_files[repository],
            "settled_files": after_files[repository],
            "before_target_area": target,
            "inward_depth_px": depth,
        }))
    }).collect();
    serde_json::json!({
        "kind": kind, "start": start, "end": end, "before_tick": before_tick,
        "members": members.iter().map(|&repo| &packing.labels[repo]).collect::<Vec<_>>(),
        "host": host.map(|repo| &packing.labels[repo]),
        "before_error_mean_worst": density(&before_frame, before_files),
        "settled_error_mean_worst": density(&actual_after, after_files),
        "changes": changes,
    })
}

fn density(layout: &Layout, files: &[f32]) -> (f32, f32) {
    retirement::rectangle_bounds(&layout.tiles).map_or((0.0, 0.0), |field| {
        opening::settled_density_error(layout, field, files)
    })
}

fn packing_totals(layout: &Layout, files: &[f32]) -> (f32, f32) {
    layout
        .tiles
        .iter()
        .zip(files)
        .filter_map(|(tile, &files)| {
            tile.filter(|_| files > 0.0)
                .map(|tile| (tile.area(), files))
        })
        .fold((0.0, 0.0), |(area, total), (a, n)| (area + a, total + n))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let reader = BufReader::new(File::open(path)?);
    serde_json::from_reader(reader)
        .with_context(|| format!("reading {}", path.display()))
}

fn write_json(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let mut writer = BufWriter::new(File::create(path)?);
    serde_json::to_writer(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}

#[test]
fn restart_preserves_a_rebalance_and_its_cooldown() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let spec = directory.path().join("spec.json");
    let pixels = crate::model::framing::VIEWPORT * 0.5;
    let field = Tile {
        low: Vec2::new(-180.0, -280.0) / pixels,
        high: Vec2::new(180.0, 280.0) / pixels,
    };
    let mut cells = [field, field];
    cells[0].high.x = 0.0;
    cells[1].low.x = 0.0;
    let padding = Vec2::splat(4.0) / crate::model::framing::VIEWPORT;
    let opening = Layout {
        tiles: cells
            .map(|cell| Some(super::glass_in_cell(cell, field, field, padding)))
            .into(),
        gutters: cells.map(Some).into(),
    };
    let packing = Packing {
        gutter_scale: 4.0,
        growth: 1.0,
        labels: vec!["a".to_owned(), "b".to_owned()].into(),
        ..Packing::default()
    };
    let initial = vec![1.0, 4.0];
    let opening = opening::plan_shift(
        packing.space(),
        &opening,
        &initial,
        super::timing::reflow_ticks(),
    )
    .context("fixture has no initial seam")?;
    let live_files = vec![initial; 601];
    let writes = [vec![1], vec![]];
    let times = ReflowTimes {
        live_files: &live_files,
        writes: &writes,
    };
    let reference = Program::compile(
        &packing,
        opening.clone(),
        &[],
        times,
        super::CompilePolicy::Serial,
        usize::MAX,
        true,
    )
    .context("fixture has no plan")?;
    let (start, end, ..) = reference
        .swap_gaps()
        .next()
        .context("fixture has no rebalance")?;
    write_json(
        &spec,
        &serde_json::json!({"output":directory.path(),"windows":[
            {"name":"in-rebalance","start":start+1,"end":end-1},
            {"name":"after-rebalance","start":end+1,"end":599}
        ]}),
    )?;
    capture(&spec, || {
        let program = Program::compile(
            &packing,
            opening,
            &[],
            times,
            super::CompilePolicy::Serial,
            usize::MAX,
            true,
        )
        .context("fixture has no plan")?;
        let (start, end, ..) = program
            .swap_gaps()
            .next()
            .context("fixture has no exchange")?;
        assert!(end > start && end - start <= 480);
        finish(&packing, &program, times)
    })?;
    replay(directory.path(), true)
}
