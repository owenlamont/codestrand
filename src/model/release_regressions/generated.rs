use super::{
    replay::{Fault, Replay, TickLimit, replay, replay_checked},
    *,
};
use proptest::{
    prelude::*,
    test_runner::{Config, RngSeed, TestError, TestRunner},
};
use std::{fmt::Write, ops::RangeInclusive};

const CI_TICK_LIMIT: u32 = 3_600;

#[test]
fn glyph_ratio_dense_tile_growth() {
    let shallow = |file| format!("group-{}/file-{file}.rs", file % 6);
    let deep =
        |file| format!("group-{}/node-{}/leaf/file-{file}.rs", file % 6, file / 32);
    let event = |repo, day, changes| {
        let name = ["sparse", "dense", "control"][repo];
        namespaced_event(
            repo,
            day,
            Identity::new(name, &format!("{name}@example.invalid")),
            changes,
        )
    };
    let events = vec![
        event(
            0,
            0,
            (0..6).map(|i| change(&shallow(i), Kind::Added)).collect(),
        ),
        event(
            1,
            5,
            (0..24).map(|i| change(&deep(i), Kind::Added)).collect(),
        ),
        event(
            2,
            10,
            (0..24).map(|i| change(&shallow(i), Kind::Added)).collect(),
        ),
        event(
            1,
            16,
            (24..216).map(|i| change(&deep(i), Kind::Added)).collect(),
        ),
        event(2, 33, vec![change(&shallow(0), Kind::Modified)]),
        event(1, 42, vec![change(&deep(0), Kind::Modified)]),
    ];
    let options = Options {
        seconds_per_day: 1.0,
        max_idle_seconds: 8.0,
        ..Options::default()
    };
    let report = replay(
        events,
        &["sparse".into(), "dense".into(), "control".into()],
        &options,
        CI_TICK_LIMIT,
        Fault::None,
    )
    .unwrap();
    assert!(report.comparable_glyph_frames > 0);
    println!("dense tile glyphs: {report:?}");
    report.check_glyph_exemptions().unwrap();
}

#[test]
fn glyph_ratio_distant_directory_growth() {
    let events = vec![
        write(0, 0, (0..7).map(|dir| format!("early/{dir}/initial.rs"))),
        write(1, 1, (0..7).map(|dir| format!("stable/{dir}/initial.rs"))),
        write(0, 30, (0..350).map(|dir| format!("future/{dir}/new.rs"))),
    ];
    let options = Options {
        seconds_per_day: 0.6,
        max_idle_seconds: 20.0,
        travel_window_seconds: Some(8.0),
        ..Options::default()
    };
    let report = replay(
        events,
        &["Growth".into(), "Stable".into()],
        &options,
        CI_TICK_LIMIT,
        Fault::None,
    )
    .unwrap();
    assert!(report.comparable_glyph_frames > 0);
    println!("distant directory glyphs: {report:?}");
    report.check_glyph_exemptions().unwrap();
}

#[test]
fn ongoing_directory_growth_cannot_extend_a_glyph_exemption() {
    let events = (0..=18)
        .map(|day| write(0, day, (0..8).map(|file| format!("group-{day}/{file}.rs"))))
        .collect();
    let report = replay(
        events,
        &["Growing".into()],
        &Options {
            seconds_per_day: 1.0,
            max_idle_seconds: 1.0,
            ..Options::default()
        },
        CI_TICK_LIMIT,
        Fault::None,
    )
    .unwrap();
    assert!(
        report.longest_glyph_exemption <= Time::seconds(10.0).ticks(true),
        "continuous glyph exemption lasted {} ticks",
        report.longest_glyph_exemption
    );
}

fn seam_history(extra_files: u8, fault: Fault) -> Result<Replay, TestCaseError> {
    let events = vec![
        write(0, 0, ["first.rs".into()]),
        write(1, 1, ["src/second.rs".into()]),
        write(
            0,
            2,
            (0..=extra_files).map(|file| format!("more/{file}.rs")),
        ),
    ];
    replay(
        events,
        &["First".into(), "Second".into()],
        &Options {
            seconds_per_day: 0.75,
            max_idle_seconds: 0.75,
            travel_window_seconds: Some(0.5),
            ..Options::default()
        },
        CI_TICK_LIMIT,
        fault,
    )
}

#[test]
fn a_long_replay_keeps_its_tick_budget_while_commits_advance() {
    let events = (0..10)
        .map(|day| write(0, day, ["main.rs".into()]))
        .collect();
    let options = Options {
        seconds_per_day: 1.0,
        max_idle_seconds: 1.0,
        ..Options::default()
    };
    let report = replay(
        events,
        &["one".into()],
        &options,
        TickLimit::WithoutCommit(300),
        Fault::None,
    )
    .unwrap();
    assert!(report.ticks > 300);
}

#[test]
fn a_live_arrival_survives_the_planning_window_boundary() {
    let report = seam_history(0, Fault::None).unwrap();
    assert!(report.windows > 0);
    assert!(report.arrivals_at_seam > 0);
}

#[test]
fn a_foreign_tile_ray_at_the_window_boundary_fails_and_shrinks() {
    let mut runner = TestRunner::new(Config {
        cases: 1,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(234),
        ..Config::default()
    });
    let first = std::cell::Cell::new(None);
    let failure = runner.run(&(0_u8..16), |extra| {
        if first.get().is_none() {
            first.set(Some(extra));
        }
        seam_history(extra, Fault::ForeignRayAtSeam).map(|_| ())
    });
    let first = first.get().unwrap();
    assert!(first > 0);
    match failure {
        Err(TestError::Fail(reason, 0)) => {
            assert!(
                reason.to_string().contains("crossed repository"),
                "{reason}"
            );
            println!(
                "Shrank {first} extra files to 0: repo 0 adds first.rs, repo 1 adds src/second.rs, repo 0 adds more/0.rs. {reason}"
            );
        }
        other => panic!("expected the three-commit seam history, got {other:?}"),
    }
}

#[derive(Clone, Copy, Debug)]
enum Skew {
    Balanced,
    Dominant,
    ChangingRank,
}

#[derive(Clone, Copy, Debug)]
struct TreeShape {
    branches: u8,
    max_depth: u8,
    suffix_offset: u8,
}

impl TreeShape {
    fn path(self, file: u16, segments: &[String]) -> String {
        const SUFFIXES: &[&str] = &[
            "", ".rs", ".py", ".toml", ".json", ".yaml", ".md", ".sh", ".svg", ".png",
            ".bin", ".tar.gz", ".TS",
        ];
        let file = usize::from(file);
        let offset = usize::from(self.suffix_offset);
        let depth = (file + offset) % (usize::from(self.max_depth) + 1);
        let branch = file % usize::from(self.branches);
        let segment = |index: usize| &segments[index % segments.len()];
        let mut path = String::new();
        for level in 0..depth {
            write!(path, "{}/", segment(level * 31 + branch)).unwrap();
        }
        let suffix = SUFFIXES[(file + offset) % SUFFIXES.len()];
        write!(path, "{} {file}{suffix}", segment(file)).unwrap();
        path
    }
}

#[derive(Clone, Copy, Debug)]
struct PlaybackVariation {
    contributors_per_repo: u8,
    seconds_per_day: f32,
    max_idle_seconds: f32,
    avatar_max_speed: f32,
    avatar_size: f32,
    gutter: f32,
    fragment_speed: f32,
    bot_travel: BotTravel,
    uncapped_walk: bool,
    shared_bot: bool,
}

impl PlaybackVariation {
    fn apply(self, options: &mut Options) {
        options.seconds_per_day = self.seconds_per_day;
        options.max_idle_seconds = self.max_idle_seconds;
        options.avatar_max_speed = self.avatar_max_speed;
        options.avatar_size = self.avatar_size;
        options.gutter = self.gutter;
        options.fragment_speed = self.fragment_speed;
        options.bot_travel = self.bot_travel;
        if self.uncapped_walk {
            options.travel_cap = TravelCap::None;
        }
    }

    /// Spreads commits over days, starting every repository on day 0 when
    /// `simultaneous_births` holds, and draws author names from `authors`.
    fn vary_contributors(
        self,
        events: &mut [Event],
        shared: bool,
        (authors, simultaneous_births, repositories): (&[String], bool, usize),
    ) {
        for (index, event) in events.iter_mut().enumerate() {
            let sequence = i64::try_from(index).unwrap();
            event.seconds = if simultaneous_births && index < repositories {
                0
            } else {
                (sequence + sequence / 7 * 3) * 86_400
            };
            let count = usize::from(self.contributors_per_repo);
            let local = |seat| {
                let id = event.repository * 16 + seat % count + 1;
                let suffix = if id % 11 == 10 { "[bot]" } else { "" };
                Identity::new(
                    &format!("{}{suffix}", authors[id % authors.len()]),
                    &format!("contributor-{id}@example.test"),
                )
            };
            event.author = if shared && index % 7 == 0 {
                if self.shared_bot {
                    Identity::new("Shared contributor[bot]", "shared-bot@example.test")
                } else {
                    contributor(0)
                }
            } else {
                local(index)
            };
            event.co_authors.clear();
            if index % 3 == 1 {
                event.co_authors.push(local(index + 1));
            }
        }
    }
}

/// Pieces names are built from: ASCII, accents, a combining mark, CJK, emoji with a
/// zero-width joiner, right-to-left letters, spaces and dots.
const NAME_PIECES: &[&str] = &[
    "a",
    "Z",
    "7",
    " ",
    ".",
    "-",
    "_",
    "é",
    "ñ",
    "e\u{301}",
    "漢",
    "字",
    "🚀",
    "👩\u{200d}💻",
    "ש",
    "ל",
    "م",
    "Ω",
];

fn name(pieces: RangeInclusive<usize>) -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(NAME_PIECES), pieces)
        .prop_map(|pieces| pieces.concat())
}

#[derive(Clone, Debug)]
struct Names {
    labels: Vec<String>,
    segments: Vec<String>,
    authors: Vec<String>,
}

/// Repository labels up to about 64 pieces and path segments up to about 40, both
/// growing with `PROPTEST_CASES`; one label in eight runs past 100 pieces.
fn names() -> impl Strategy<Value = Names> {
    let size = |short, full| crate::tile_planner::property_size(4, short, full);
    let label = prop_oneof![
        7 => name(1..=size(64, 200)),
        1 => name(100..=size(120, 400)),
    ];
    let segment = name(1..=size(40, 120))
        .prop_filter("a Git path segment", |segment| {
            !matches!(segment.as_str(), "." | ".." | ".git")
        });
    (
        prop::collection::vec(label, 40),
        prop::collection::vec(segment, 1..=16),
        prop::collection::vec(name(1..=size(32, 100)), 1..=16),
    )
        .prop_map(|(labels, segments, authors)| Names {
            labels,
            segments,
            authors,
        })
}

#[derive(Clone, Debug)]
struct Variation {
    tree: TreeShape,
    playback: PlaybackVariation,
    names: Names,
    simultaneous_births: bool,
    window_seconds: Option<f32>,
    max_reorder_lag: u32,
}

fn variations() -> impl Strategy<Value = Variation> {
    let size = |short, full| crate::tile_planner::property_size(4, short, full);
    let trees = (1..=size(4, 16), 0..=size(3, 12), 0..13_usize).prop_map(
        |(branches, max_depth, suffix_offset)| TreeShape {
            branches: u8::try_from(branches).unwrap(),
            max_depth: u8::try_from(max_depth).unwrap(),
            suffix_offset: u8::try_from(suffix_offset).unwrap(),
        },
    );
    (
        trees,
        playback_variations(),
        names(),
        any::<bool>(),
        prop_oneof![Just(None), Just(Some(3.5_f32)), Just(Some(8.0_f32))],
        prop::sample::select(vec![0, 2, u32::MAX]),
    )
        .prop_map(
            |(
                tree,
                playback,
                names,
                simultaneous_births,
                window_seconds,
                max_reorder_lag,
            )| {
                Variation {
                    tree,
                    playback,
                    names,
                    simultaneous_births,
                    window_seconds,
                    max_reorder_lag,
                }
            },
        )
}

fn contributor(id: usize) -> Identity {
    let suffix = if id % 11 == 10 { "[bot]" } else { "" };
    Identity::new(
        &format!("Contributor {id}{suffix}"),
        &format!("contributor-{id}@example.test"),
    )
}

#[derive(Debug)]
struct History {
    repositories: u8,
    files_per_repo: u16,
    skew: Skew,
    archive: u8,
    shared_contributor: bool,
    writes: Vec<u8>,
}

impl History {
    fn replay(&self, tick_limit: u32) -> Result<Replay, TestCaseError> {
        self.replay_variant(tick_limit, None)
    }

    fn replay_variant(
        &self,
        tick_limit: impl Into<TickLimit>,
        variation: Option<&Variation>,
    ) -> Result<Replay, TestCaseError> {
        let (events, labels, options) = self.scenario(variation);
        replay(events, &labels, &options, tick_limit, Fault::None)
    }

    fn scenario(
        &self,
        variation: Option<&Variation>,
    ) -> (Vec<Event>, Vec<String>, Options) {
        let repositories = usize::from(self.repositories);
        let labels: Vec<_> = (0..repositories)
            .map(|id| {
                variation.map_or_else(
                    || format!("Repo {id}"),
                    |variation| {
                        let labels = &variation.names.labels;
                        format!("{} {id}", labels[id % labels.len()])
                    },
                )
            })
            .collect();
        let active = self.repositories - self.archive.min(self.repositories - 2);
        let tree =
            variation.map(|variation| (variation.tree, &variation.names.segments[..]));
        let mut events = self.events(active, tree);
        let mut options = Options {
            repository_ends: vec![None; repositories],
            repository_archived: (0..self.repositories)
                .map(|repo| repo >= active)
                .collect(),
            seconds_per_day: 0.25,
            max_idle_seconds: 0.25,
            travel_window_seconds: Some(if tree.is_some() { 8.0 } else { 3.5 }),
            ..Options::default()
        };
        if let Some(variation) = variation {
            variation.playback.apply(&mut options);
            variation.playback.vary_contributors(
                &mut events,
                self.shared_contributor,
                (
                    &variation.names.authors,
                    variation.simultaneous_births,
                    repositories,
                ),
            );
            options.travel_window_seconds = variation.window_seconds;
            options.tile_motion.max_reorder_lag = variation.max_reorder_lag;
        }
        (events, labels, options)
    }

    fn events(&self, active: u8, tree: Option<(TreeShape, &[String])>) -> Vec<Event> {
        let source_path = |file| {
            tree.map_or_else(
                || format!("wide/{}/deep/tree/{file}.rs", file % 4),
                |(shape, segments)| shape.path(file, segments),
            )
        };
        let moved_path = if tree.is_some() {
            "relocated/retained.txt"
        } else {
            "moved.rs"
        };
        let mut events = Vec::new();
        for repo in 0..self.repositories {
            let count = match (self.skew, repo) {
                (Skew::Dominant | Skew::ChangingRank, 0) => self.files_per_repo * 3,
                _ => self.files_per_repo,
            };
            append(
                &mut events,
                repo,
                false,
                std::iter::once(change("anchor.rs", Kind::Added))
                    .chain(
                        (0..count).map(|file| change(&source_path(file), Kind::Added)),
                    )
                    .collect(),
            );
        }

        append(
            &mut events,
            1,
            self.shared_contributor,
            vec![change(
                moved_path,
                Kind::Moved {
                    from: source_path(0),
                },
            )],
        );
        let burst = match self.skew {
            Skew::ChangingRank => self.files_per_repo * 3,
            _ => 1,
        };
        append(
            &mut events,
            1,
            self.shared_contributor,
            (0..burst)
                .map(|file| {
                    let path = tree.map_or_else(
                        || format!("{file}.rs"),
                        |(shape, segments)| shape.path(file, segments),
                    );
                    change(&format!("burst/{path}"), Kind::Added)
                })
                .collect(),
        );
        let mut transient = vec![Vec::new(); usize::from(active)];
        let mut deleted = vec![Vec::new(); usize::from(active)];
        for (index, &repo) in self.writes.iter().enumerate() {
            let repo = if tree.is_some() && index % 3 != 2 {
                u8::try_from((index / 12) % usize::from(active.min(3))).unwrap()
            } else {
                repo % active
            };
            let write = tree.map_or_else(
                || change("anchor.rs", Kind::Modified),
                |tree| {
                    let repo = usize::from(repo);
                    self.tree_write(
                        index,
                        tree,
                        (&mut transient[repo], &mut deleted[repo]),
                    )
                },
            );
            append(&mut events, repo, self.shared_contributor, vec![write]);
        }
        append(
            &mut events,
            1,
            false,
            vec![change(moved_path, Kind::Deleted)],
        );
        events
    }

    /// Adds, moves, deletes and later re-adds files, so paths disappear and reappear.
    fn tree_write(
        &self,
        index: usize,
        (tree, segments): (TreeShape, &[String]),
        (transient, deleted): (&mut Vec<String>, &mut Vec<String>),
    ) -> FileChange {
        let file = u16::try_from(index).unwrap();
        match index % 8 {
            0 | 4 => {
                let path = format!("growth/{}", tree.path(file, segments));
                transient.push(path.clone());
                return change(&path, Kind::Added);
            }
            2 => {
                if let Some(existing) = transient.last_mut() {
                    let path = format!("relocated/{}", tree.path(file, segments));
                    let from = std::mem::replace(existing, path.clone());
                    return change(&path, Kind::Moved { from });
                }
            }
            3 | 7 => {
                if let Some(path) = transient.pop() {
                    deleted.push(path.clone());
                    return change(&path, Kind::Deleted);
                }
            }
            6 => {
                if let Some(path) = deleted.pop() {
                    transient.push(path.clone());
                    return change(&path, Kind::Added);
                }
            }
            _ => {}
        }
        if self.files_per_repo > 1 {
            let retained = 1 + file % (self.files_per_repo - 1);
            return change(&tree.path(retained, segments), Kind::Modified);
        }
        change("anchor.rs", Kind::Modified)
    }
}

fn change(path: &str, kind: Kind) -> FileChange {
    FileChange {
        path: path.into(),
        kind,
        insertions: 1,
        ..FileChange::default()
    }
}

fn append(events: &mut Vec<Event>, repo: u8, shared: bool, changes: Vec<FileChange>) {
    let contributor = if shared { 0 } else { u16::from(repo) + 1 };
    let mut event = namespaced_event(
        usize::from(repo),
        i64::try_from(events.len()).unwrap(),
        Identity::new(
            &format!("Author {contributor}"),
            &format!("a{contributor}@example.test"),
        ),
        changes,
    );
    if shared && repo == 1 {
        event
            .co_authors
            .push(Identity::new("Author 2", "a2@example.test"));
    }
    events.push(event);
}

fn histories(
    repositories: RangeInclusive<u8>,
    files: RangeInclusive<u16>,
    archives: RangeInclusive<u8>,
    writes: RangeInclusive<usize>,
) -> impl Strategy<Value = History> {
    let last_repository = *repositories.end();
    (
        repositories,
        files,
        prop_oneof![
            Just(Skew::Balanced),
            Just(Skew::Dominant),
            Just(Skew::ChangingRank)
        ],
        archives,
        any::<bool>(),
        prop::collection::vec(0..last_repository, writes),
    )
        .prop_map(
            |(
                repositories,
                files_per_repo,
                skew,
                archive,
                shared_contributor,
                writes,
            )| {
                History {
                    repositories,
                    files_per_repo,
                    skew,
                    archive,
                    shared_contributor,
                    writes,
                }
            },
        )
}

pub(super) fn property_config(default_cases: u32) -> Config {
    let config = crate::tile_planner::property_config(default_cases);
    let seed = match config.rng_seed {
        RngSeed::Random => RngSeed::Fixed(234),
        seed @ RngSeed::Fixed(_) => seed,
    };
    Config {
        max_shrink_iters: config.max_shrink_iters.min(64),
        rng_seed: seed,
        ..config
    }
}

fn playback_variations() -> impl Strategy<Value = PlaybackVariation> {
    (
        2..=12_u8,
        prop::sample::select(vec![0.2, 0.25, 0.35]),
        prop::sample::select(vec![0.25, 0.5, 0.75]),
        prop::sample::select(vec![360.0, 480.0, 720.0]),
        prop::sample::select(vec![1.0, 2.0, 0.5]),
        prop::sample::select(vec![0.0, 4.0, 12.0, 20.0]),
        prop::sample::select(vec![0.75, 1.0, 1.5]),
        prop::sample::select(vec![BotTravel::Fade, BotTravel::Walk]),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(
                contributors_per_repo,
                seconds_per_day,
                max_idle_seconds,
                avatar_max_speed,
                avatar_size,
                gutter,
                fragment_speed,
                bot_travel,
                uncapped_walk,
                shared_bot,
            )| {
                PlaybackVariation {
                    contributors_per_repo,
                    seconds_per_day,
                    max_idle_seconds,
                    avatar_max_speed,
                    avatar_size,
                    gutter,
                    fragment_speed,
                    bot_travel,
                    uncapped_walk,
                    shared_bot,
                }
            },
        )
}

#[test]
#[ignore = "Area per live item is a best-effort target"]
fn settled_layout_meets_density_target() {
    let config = property_config(8);
    let seed = config.rng_seed;
    TestRunner::new(config)
        .run(&histories(2..=5, 1..=8, 0..=2, 6..=12), |history| {
            history.replay(CI_TICK_LIMIT)?.check_density_target()
        })
        .unwrap_or_else(|error| panic!("layout quality seed {seed:?}: {error}"));
}

#[test]
fn toga_can_keep_casting_during_the_share_resize_after_commit_336() {
    let events = vec![
        write(0, 0, ["app.py".into(), "window.py".into()]),
        write(1, 0, ["main.py".into()]),
        write(0, 1, (0..8).map(|file| format!("widget{file}.py"))),
        write(0, 2, ["app.py".into()]),
    ];
    let options = Options {
        seconds_per_day: 0.5,
        max_idle_seconds: 0.5,
        ..Options::default()
    };
    let result = replay(
        events,
        &["toga".into(), "other".into()],
        &options,
        CI_TICK_LIMIT,
        Fault::None,
    )
    .unwrap();
    assert!(result.rays_on_resizing_tiles > 0);
}

#[test]
fn replay_reports_glyph_coverage_when_a_neighbour_arrives() {
    let history = History {
        repositories: 2,
        files_per_repo: 2,
        skew: Skew::Dominant,
        archive: 0,
        shared_contributor: false,
        writes: vec![0; 4],
    };
    let (events, labels, mut options) = history.scenario(None);
    options.tile_motion.max_reorder_lag = 5;
    let held = replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
    let spread = held.glyph_coverage_spread().unwrap();
    assert!(spread.is_finite() && spread > 1.0, "{spread}");
}

#[test]
fn default_tile_pacing_preserves_cover_speed_and_local_rays() {
    use clap::Parser as _;
    let Some(crate::Command::Preview { source, .. }) =
        crate::Cli::parse_from(["codestrand", "preview"]).command
    else {
        unreachable!()
    };
    let (events, labels, mut options) = super::rank_swap_scenario(0);
    options.tile_motion = source.tile_motion().unwrap();
    let sim = Simulation::with_repositories(
        events.clone(),
        &options,
        &Theme::neon(),
        &Mappings::default(),
        &labels,
    );
    sim.packing.verify_tile_cover().unwrap();
    let report = replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
    assert!(
        report.max_tile_step_px <= options.tile_motion.speed.jump_px(),
        "{report:?}"
    );
}

#[test]
fn rays_stay_local_while_other_repositories_reorder() {
    let cast = |repository, day, files: std::ops::Range<usize>| {
        namespaced_event(
            repository,
            day,
            Identity::new("Ada", "ada@example.test"),
            files
                .map(|id| change(&format!("file-{id}.rs"), Kind::Added))
                .collect(),
        )
    };
    let mut events: Vec<_> = [12, 11, 10, 9]
        .into_iter()
        .enumerate()
        .map(|(repo, size)| cast(repo, 0, 0..size))
        .collect();
    events.push(cast(3, 60, 9..12));
    for day in 61..81 {
        let mut event = cast(0, day, 0..1);
        event.changes[0].kind = Kind::Modified;
        events.push(event);
    }
    let mut options = Options {
        seconds_per_day: 0.2,
        max_idle_seconds: 12.0,
        ..Options::default()
    };
    options.tile_motion.max_reorder_lag = u32::MAX;
    let labels = ["Busy", "Second", "Third", "Growing"].map(String::from);
    let report = replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
    assert!(report.ray_during_independent_move);
}

fn exchange_timing_scenario(write_delay: i64) -> (Vec<Event>, Vec<String>, Options) {
    let history = History {
        repositories: 6,
        files_per_repo: 2,
        skew: Skew::ChangingRank,
        archive: 2,
        shared_contributor: true,
        writes: vec![5, 3, 4, 3, 2, 2],
    };
    let (mut events, labels, mut options) = history.scenario(None);
    events.truncate(12);
    events.last_mut().unwrap().seconds += write_delay;
    options.seconds_per_day = 3.5;
    options.max_idle_seconds = 3.5;
    (events, labels, options)
}

fn check_motion_events(
    (events, labels, mut options): (Vec<Event>, Vec<String>, Options),
) -> Result<(usize, usize), TestCaseError> {
    options.eager_windows = true;
    let expected_writes = events.len();
    let exchanged = Simulation::try_with_repositories(
        events,
        &options,
        &Theme::neon(),
        &Mappings::default(),
        &labels,
    )
    .map_err(|error| TestCaseError::fail(format!("initial planning: {error:#}")))?;
    prop_assert_eq!(
        exchanged.schedule.commit_ticks().count(),
        expected_writes,
        "write count"
    );
    Ok((
        exchanged.packing.exchange_count(),
        exchanged.packing.strip_birth_count(),
    ))
}

fn shared_author_switch() -> History {
    History {
        repositories: 4,
        files_per_repo: 6,
        skew: Skew::Balanced,
        archive: 0,
        shared_contributor: true,
        writes: vec![0],
    }
}

#[test]
fn shared_author_finishes_arrivals_before_switching_repositories() {
    shared_author_switch().replay(CI_TICK_LIMIT).unwrap();
}

#[test]
fn whole_history_keeps_the_shared_author_until_arrivals_land() {
    let (mut events, labels, mut options) = shared_author_switch().scenario(None);
    // The trailing deletion changes the swap timing when planned all at once.
    events.pop();
    options.travel_window_seconds = None;
    replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
}

#[test]
fn a_completed_cast_adds_no_wait_to_the_return_trip() {
    let events = [0, 1, 1, 0]
        .into_iter()
        .zip(0..)
        .map(|(repo, day)| {
            namespaced_event(
                repo,
                day,
                contributor(0),
                vec![change(&format!("{day}.rs"), Kind::Added)],
            )
        })
        .collect();
    let mut options = Options {
        travel_cap: TravelCap::Seconds(0.0),
        ..Options::default()
    };
    options.tile_motion.max_reorder_lag = u32::MAX;
    let mut sim = Simulation::with_repositories(
        events,
        &options,
        &Theme::neon(),
        &Mappings::default(),
        &["A".into(), "B".into()],
    );
    let due = sim.clock.history.commit_ticks().last().unwrap();
    sim.advance_to(u32::try_from(due - 1).unwrap(), 60);
    assert_eq!(sim.state.next_event, 3);
    assert!(sim.state.avatars[0].arrivals_land < sim.seconds());
    assert_eq!(sim.schedule.commit_ticks().last(), Some(due));
}

fn check_overlapping_casts(replace: &str, seconds_per_day: f32, ticks: [u64; 6]) {
    let service = |repo, day, team: &[&str], changes| {
        let mut authors = team.iter().map(|name| {
            Identity::new(&format!("{name}[bot]"), &format!("{name}@example.test"))
        });
        let mut event = namespaced_event(repo, day, authors.next().unwrap(), changes);
        event.co_authors.extend(authors);
        event
    };
    let swap = |old, new| vec![change(old, Kind::Deleted), change(new, Kind::Added)];
    let edit = || vec![change("anchor", Kind::Modified)];
    let seed = || vec!["anchor".into(), "one".into(), "two".into()];
    let events = vec![
        write(0, 0, seed()),
        write(1, 1, seed()),
        service(1, 2, &["Wen", "Zoe"], swap("one", "first")),
        service(0, 3, &["Xia", "Qin"], swap("one", "first")),
        service(1, 4, &["Yui"], swap(replace, "second")),
        service(0, 5, &["Vic"], swap("two", "second")),
        service(0, 6, &["Xia", "Wen", "Yui"], edit()),
        service(1, 7, &["Xia", "Vic"], edit()),
    ];
    let options = Options {
        start: 2,
        seconds_per_day,
        ..Options::default()
    };
    replay_checked(
        events,
        &["A".into(), "B".into()],
        &options,
        (CI_TICK_LIMIT, Fault::None),
        |sim| {
            assert_eq!(sim.schedule.commit_ticks().collect::<Vec<_>>(), ticks);
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn a_later_participation_does_not_restart_an_earlier_flight() {
    check_overlapping_casts("two", 0.05, [30, 33, 36, 39, 106, 109]);
}

#[test]
fn cancelling_one_flight_leaves_only_the_other_switch_waiting() {
    check_overlapping_casts("first", 0.05, [30, 33, 36, 39, 94, 109]);
}

#[test]
fn a_fade_waits_for_the_last_tick_of_the_previous_flight() {
    check_overlapping_casts("two", 0.115, [30, 37, 44, 51, 106, 113]);
}

#[test]
fn balanced_history_preserves_every_write() {
    let history = History {
        repositories: 4,
        files_per_repo: 8,
        skew: Skew::Balanced,
        archive: 1,
        shared_contributor: true,
        writes: vec![2, 0, 3, 4, 4, 4, 2, 4, 2],
    };
    check_motion_events(history.scenario(None)).unwrap();
}

#[test]
fn a_rebalance_preserves_shared_services() {
    check_motion_events(exchange_timing_scenario(0)).unwrap();
}

#[test]
fn exchanges_preserve_generated_writes() {
    let config = property_config(8);
    let seed = config.rng_seed;
    let exchanges = std::cell::Cell::new(0);
    let strips = std::cell::Cell::new(0);
    let scenarios = (histories(2..=5, 1..=8, 0..=2, 6..=12), 0..=2_880_i64);
    TestRunner::new(config)
        .run(&scenarios, |(history, write_delay)| {
            let regular = check_motion_events(history.scenario(None))?;
            let idle = check_motion_events(exchange_timing_scenario(write_delay))?;
            let pair = check_motion_events(super::rank_swap_scenario(write_delay))?;
            exchanges.set(exchanges.get() + regular.0 + idle.0 + pair.0);
            strips.set(strips.get() + regular.1 + idle.1);
            Ok(())
        })
        .unwrap_or_else(|error| panic!("motion event seed {seed:?}: {error}"));
    assert!(
        exchanges.get() > 0,
        "motion event seed {seed:?}: no exchanges"
    );
    assert!(
        strips.get() > 0,
        "motion event seed {seed:?}: no strip births"
    );
    println!(
        "Generated histories accepted {} exchanges and {} strip births",
        exchanges.get(),
        strips.get()
    );
}

#[derive(Debug)]
enum Case {
    History(History, Variation),
    /// Four repositories that settle at `counts` files after one held `initial`, whose
    /// file glyphs must then be comparable.
    GlyphSettling {
        counts: [usize; 4],
        initial: [usize; 4],
        steady_edits: bool,
    },
}

impl Case {
    fn scenario(&self) -> (Vec<Event>, Vec<String>, Options, Option<[usize; 4]>) {
        match self {
            Self::History(history, variation) => {
                let (events, labels, options) = history.scenario(Some(variation));
                (events, labels, options, None)
            }
            Self::GlyphSettling {
                counts,
                initial,
                steady_edits,
            } => {
                let (events, labels, options) =
                    crate::model::quality::tests::glyph_settling_scenario(
                        *counts,
                        *initial,
                        *steady_edits,
                    );
                (events, labels, options, Some(*counts))
            }
        }
    }
}

fn glyph_settling() -> impl Strategy<Value = Case> {
    let size = |short, full| crate::tile_planner::property_size(4, short, full);
    (6..=size(10, 40), 0_usize..4, 2_usize..=3, any::<bool>()).prop_map(
        |(files_per_group, deleted_from, multiplier, steady_edits)| {
            let counts = [4 * files_per_group; 4];
            let mut initial = counts;
            initial[deleted_from] *= multiplier;
            Case::GlyphSettling {
                counts,
                initial,
                steady_edits,
            }
        },
    )
}

fn history_repositories(cases: u32) -> RangeInclusive<u8> {
    let most = crate::tile_planner::property_size_for_cases(cases, 4, 4, 48);
    2..=u8::try_from(most).unwrap()
}

#[test]
fn scaled_generated_histories_reach_forty_eight_repositories() {
    assert_eq!(history_repositories(4), 2..=4);
    assert!(history_repositories(576).contains(&48));
}

/// Every invariant the replay audit checks, on every tick of generated histories whose
/// repositories, commits, tree depth and names grow with `PROPTEST_CASES`.
#[test]
fn generated_histories_keep_every_playback_invariant() {
    let config = property_config(4);
    let seed = config.rng_seed;
    TestRunner::new(config.clone())
        .run(&histories(2..=5, 1..=8, 0..=2, 6..=12), |history| {
            history.replay(CI_TICK_LIMIT).map(drop)
        })
        .unwrap_or_else(|error| {
            panic!("unmodified contributors seed {seed:?}: {error}")
        });
    let size = |short, full| crate::tile_planner::property_size(4, short, full);
    let narrow = |short, full| u8::try_from(size(short, full)).unwrap();
    let histories = histories(
        history_repositories(config.cases),
        1..=u16::try_from(size(6, 40)).unwrap(),
        0..=narrow(1, 8),
        6..=size(12, 400),
    );
    let largest = std::cell::Cell::new([0_usize; 4]);
    let settling = std::cell::Cell::new(0);
    let density = std::cell::Cell::new(0.0_f32);
    let coverage = std::cell::Cell::new(None::<f32>);
    let longest_out_of_cap = std::cell::Cell::new(0);
    let out_of_cap_tile_ticks = std::cell::Cell::new(0);
    let cases = prop_oneof![
        1 => (histories, variations())
            .prop_map(|(history, variation)| Case::History(history, variation)),
        1 => glyph_settling(),
    ];
    TestRunner::new(config)
        .run(&cases, |case| {
            let (events, labels, options, settled) = case.scenario();
            settling.set(settling.get() + usize::from(settled.is_some()));
            let depth = events
                .iter()
                .flat_map(|event| &event.changes)
                .map(|change| change.path.split('/').count())
                .max()
                .unwrap_or(0);
            let name = labels
                .iter()
                .map(|label| label.chars().count())
                .max()
                .unwrap_or(0);
            let reached = [labels.len(), events.len(), depth, name];
            largest.set(std::array::from_fn(|i| largest.get()[i].max(reached[i])));
            let limit = (TickLimit::WithoutCommit(12_000), Fault::None);
            let report = replay_checked(events, &labels, &options, limit, |sim| {
                let violation = settled.and_then(|counts| {
                    crate::model::quality::tests::incomparable_glyphs(sim, &counts)
                });
                prop_assert!(violation.is_none(), "file glyph widths: {violation:?}");
                Ok(())
            })?;
            density.set(density.get().max(report.density_error()));
            if let Some(spread) = report.glyph_coverage_spread() {
                coverage.set(Some(
                    coverage.get().map_or(spread, |worst| worst.max(spread)),
                ));
            }
            longest_out_of_cap
                .set(longest_out_of_cap.get().max(report.longest_out_of_cap));
            out_of_cap_tile_ticks
                .set(out_of_cap_tile_ticks.get() + report.out_of_cap_tile_ticks);
            report.check_glyph_exemptions()
        })
        .unwrap_or_else(|error| panic!("generated playback seed {seed:?}: {error}"));
    let [repositories, commits, depth, name] = largest.get();
    if let Some(spread) = coverage.get() {
        println!("Worst settled glyph coverage spread {spread:.2}×");
    }
    println!(
        "Largest generated history: {repositories} repositories, {commits} commits, \
         path depth {depth}, label {name} characters; {} glyph-settling cases",
        settling.get()
    );
    println!(
        "Worst settled density error {:.1}%; out of aspect during motion: {} tile-ticks, \
         longest stretch {} ticks",
        100.0 * density.get(),
        out_of_cap_tile_ticks.get(),
        longest_out_of_cap.get()
    );
}

#[test]
fn parked_avatars_follow_moving_berths_during_archive_reflow() {
    let report = History {
        repositories: 4,
        files_per_repo: 8,
        skew: Skew::Balanced,
        archive: 1,
        shared_contributor: false,
        writes: vec![1, 1, 0, 1, 1, 1],
    }
    .replay(CI_TICK_LIMIT)
    .unwrap();
    assert!(report.max_carried_step > 0.0);
}

#[test]
fn a_fast_berth_leaves_its_parked_contributor_speed_limited() {
    let history = History {
        repositories: 4,
        files_per_repo: 1,
        skew: Skew::Balanced,
        archive: 0,
        shared_contributor: true,
        writes: vec![0, 0, 0, 0, 0, 2],
    };
    history.replay(CI_TICK_LIMIT).unwrap();
    let (events, labels, options) = history.scenario(None);
    let error = replay(
        events,
        &labels,
        &options,
        CI_TICK_LIMIT,
        Fault::FastContributor,
    )
    .unwrap_err();
    assert!(error.to_string().contains("relative to dock"), "{error}");
}

#[test]
fn archive_and_rank_change_under_sustained_writes() {
    let history = History {
        repositories: 3,
        files_per_repo: 4,
        skew: Skew::ChangingRank,
        archive: 1,
        shared_contributor: true,
        writes: (0..2).cycle().take(32).collect(),
    };
    let (events, labels, mut options) = history.scenario(None);
    options.travel_window_seconds = Some(0.75);
    let report = replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
    println!("{report:?}");
    assert!(report.windows > 0);
    assert!(report.cross_repo_services > 0);
    assert!(report.arrivals_at_seam > 0);
    assert!(report.max_carried_step > 0.0);
    assert!(report.final_gap <= 1e-5, "settled gutter gap: {report:?}");
}

#[test]
fn a_generated_late_birth_and_overlapping_exits_use_flat_cells() {
    TestRunner::new(property_config(8))
        .run(&(1..=4_u8, any::<bool>()), |(files, shared)| {
            check_overlapping_exits(files, shared)
        })
        .unwrap();
}

#[test]
fn a_shared_author_keeps_its_transfer_cast_during_overlapping_exits() {
    check_overlapping_exits(1, true).unwrap();
}

fn check_overlapping_exits(files: u8, shared: bool) -> Result<(), TestCaseError> {
    let author = |repo: usize| {
        let id = if shared { 0 } else { repo };
        Identity::new(&format!("Author {id}"), &format!("a{id}@example.test"))
    };
    let mut events = Vec::new();
    for (repo, day) in [(0, 0), (1, 1), (2, 6), (3, 9)] {
        let changes = (0..files)
            .map(|file| change(&format!("dir/{file}.rs"), Kind::Added))
            .collect();
        events.push(namespaced_event(repo, day, author(repo), changes));
    }
    for day in 10..=30 {
        let repo = usize::try_from(day % 2).unwrap();
        events.push(namespaced_event(
            repo,
            day,
            author(repo),
            vec![change(&format!("live/{day}.rs"), Kind::Added)],
        ));
    }
    let labels = ["One", "Two", "Third", "Fourth"].map(str::to_owned);
    let report = replay(
        events,
        &labels,
        &Options {
            start: 2,
            seconds_per_day: 0.5,
            max_idle_seconds: 1.5,
            travel_window_seconds: Some(0.75),
            repository_ends: vec![None, None, Some(12 * 86_400), Some(16 * 86_400)],
            repository_archived: vec![false, false, true, true],
            ..Options::default()
        },
        CI_TICK_LIMIT,
        Fault::None,
    )?;
    prop_assert_eq!(
        report.flat_lifecycles,
        (1, 2),
        "replay fell back to slicing: {:?}",
        report
    );
    prop_assert!(report.overlapping_exits && report.arrivals_at_seam > 0);
    prop_assert!(
        report.max_tile_step_px <= Options::default().tile_motion.speed.jump_px()
            && report.final_gap <= 1e-5,
        "{:?}",
        report
    );
    Ok(())
}

#[test]
fn overlapping_archive_reflows_leave_later_services_a_live_tile() {
    let mut events: Vec<_> = [0, 3, 6, 7]
        .into_iter()
        .enumerate()
        .map(|(repo, day)| {
            namespaced_event(
                repo,
                day,
                Identity::new(
                    &format!("Author {repo}"),
                    &format!("a{repo}@example.test"),
                ),
                vec![change("root.rs", Kind::Added)],
            )
        })
        .collect();
    events.push(namespaced_event(
        3,
        30,
        Identity::new("Author 3", "a3@example.test"),
        vec![change("root.rs", Kind::Modified)],
    ));
    let labels = ["First", "Second", "Third", "Survivor"].map(str::to_owned);
    let report = replay(
        events,
        &labels,
        &Options {
            seconds_per_day: 1.0,
            max_idle_seconds: 30.0,
            travel_window_seconds: Some(3.5),
            repository_ends: vec![None; 4],
            repository_archived: vec![true, true, true, false],
            ..Options::default()
        },
        CI_TICK_LIMIT,
        Fault::None,
    )
    .unwrap();
    assert!(report.windows > 0);
    assert!(
        report.last_archive_tick > 0
            && report.last_service_tile_tick >= report.last_archive_tick,
        "the surviving repository wrote during a close: {report:?}"
    );
}

#[test]
#[ignore = "opt-in CPU stress replay"]
fn beeware_scale_playback() {
    stress(&History {
        repositories: 80,
        files_per_repo: 4,
        skew: Skew::Dominant,
        archive: 37,
        shared_contributor: false,
        writes: (0..43).collect(),
    });
}

#[test]
#[ignore = "opt-in CPU stress replay"]
fn high_live_count_playback() {
    stress(&History {
        repositories: 3,
        files_per_repo: 256,
        skew: Skew::ChangingRank,
        archive: 1,
        shared_contributor: true,
        writes: (0..2).cycle().take(32).collect(),
    });
}

fn stress(history: &History) {
    let started = std::time::Instant::now();
    let report = history
        .replay(7_200)
        .unwrap_or_else(|error| panic!("{history:?}: {error}"));
    println!(
        "{} repositories, {} base files each: {report:?}, wall {:?}",
        history.repositories,
        history.files_per_repo,
        started.elapsed()
    );
}

#[test]
fn a_coauthor_circle_casts_across_windows() {
    let mut first = write(0, 0, ["src/nested/main.rs".into()]);
    first
        .co_authors
        .push(Identity::new("Pair", "pair@example.test"));
    let report = replay(
        vec![first, write(1, 1, ["other.rs".into()])],
        &["First".into(), "Second".into()],
        &Options {
            seconds_per_day: 3.0,
            travel_window_seconds: Some(0.5),
            ..Options::default()
        },
        CI_TICK_LIMIT,
        Fault::None,
    )
    .unwrap();
    assert!(report.windows > 0);
    assert!(report.ring_seams > 0);
}

#[test]
fn a_fair_four_repository_opening_preserves_two_archives() {
    let history = History {
        repositories: 4,
        files_per_repo: 2,
        skew: Skew::Balanced,
        archive: 2,
        shared_contributor: false,
        writes: vec![0; 11],
    };
    check_motion_events(history.scenario(None)).unwrap();
    history.replay(CI_TICK_LIMIT).unwrap();
}

/// Two contributors share the name "Bo"; the second arrives where Ann is parked and
/// casts commit 2 from a seat in her ring, so commit 2 places no slot of its own.
#[test]
fn a_contributor_seated_in_another_ring_casts_from_that_seat() {
    let history = History {
        repositories: 2,
        files_per_repo: 1,
        skew: Skew::Balanced,
        archive: 0,
        shared_contributor: false,
        writes: vec![0; 6],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 1,
            max_depth: 0,
            suffix_offset: 0,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 2,
            seconds_per_day: 0.2,
            max_idle_seconds: 0.25,
            avatar_max_speed: 360.0,
            avatar_size: 1.0,
            gutter: 0.0,
            fragment_speed: 0.75,
            bot_travel: BotTravel::Fade,
            uncapped_walk: false,
            shared_bot: false,
        },
        names: Names {
            labels: vec!["One".into(), "Two".into()],
            segments: vec!["src".into()],
            authors: vec!["Ann".into(), "Bo".into()],
        },
        simultaneous_births: true,
        window_seconds: None,
        max_reorder_lag: 0,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
}

/// On an 8-second window, commit 25's envelope is frozen from the first window, whose
/// replay sampled the ticks past its boundary on a layout the next window re-plans.
#[test]
fn a_frozen_envelope_covers_its_targets_after_the_window_boundary() {
    let history = History {
        repositories: 7,
        files_per_repo: 1,
        skew: Skew::Balanced,
        archive: 0,
        shared_contributor: false,
        writes: vec![0, 0, 0, 0, 9, 2, 1, 3, 5, 10, 7, 8, 5, 7, 10, 2, 4, 6, 6, 9],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 1,
            max_depth: 2,
            suffix_offset: 6,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 6,
            seconds_per_day: 0.2,
            max_idle_seconds: 0.25,
            avatar_max_speed: 720.0,
            avatar_size: 0.5,
            gutter: 20.0,
            fragment_speed: 0.75,
            bot_travel: BotTravel::Fade,
            uncapped_walk: false,
            shared_bot: false,
        },
        names: Names {
            labels: vec!["Repository".into()],
            segments: vec!["src".into()],
            authors: vec!["Contributor".into()],
        },
        simultaneous_births: true,
        window_seconds: Some(8.0),
        max_reorder_lag: u32::MAX,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    replay(
        events,
        &labels,
        &options,
        TickLimit::WithoutCommit(12_000),
        Fault::None,
    )
    .unwrap();
}

/// On a 3.5-second window, commit 10's author walks in before casting, which delays its
/// arrivals; the envelope replay, whose avatars do not move, must delay them as much.
#[test]
fn an_envelope_replays_the_walk_in_that_delays_its_arrivals() {
    let (events, labels, options) = walk_in_history();
    replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
}

#[test]
fn unsettled_walk_ins_keep_the_targets_playback_showed() {
    let (events, labels, mut options) = walk_in_history();
    options.walk_in_override = crate::model::WalkInOverride::Ignore;
    replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
}

fn walk_in_history() -> (Vec<Event>, Vec<String>, Options) {
    let history = History {
        repositories: 2,
        files_per_repo: 2,
        skew: Skew::Balanced,
        archive: 0,
        shared_contributor: false,
        writes: vec![0; 9],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 4,
            max_depth: 4,
            suffix_offset: 9,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 6,
            seconds_per_day: 0.35,
            max_idle_seconds: 0.25,
            avatar_max_speed: 480.0,
            avatar_size: 2.0,
            gutter: 4.0,
            fragment_speed: 0.75,
            bot_travel: BotTravel::Fade,
            uncapped_walk: true,
            shared_bot: true,
        },
        names: Names {
            labels: vec!["Repository".into()],
            segments: (0..16).map(|i| format!("s{i}")).collect(),
            authors: vec!["Ann".into(), "Bo".into(), "Cy".into()],
        },
        simultaneous_births: false,
        window_seconds: Some(3.5),
        max_reorder_lag: 0,
    };
    history.scenario(Some(&variation))
}

/// Eight authors commit in turn to one small tile. A walk that parked avatars held
/// back used to cut across the tile to catch up.
#[test]
fn a_walk_past_parked_avatars_stays_out_of_its_tile() {
    let paths = |files: u16| {
        (0..files)
            .map(|file| change(&format!("{}/{file}.rs", file % 9), Kind::Added))
            .collect()
    };
    let mut events = Vec::new();
    for repo in 0..10 {
        append(
            &mut events,
            repo,
            false,
            paths(if repo < 3 { 300 } else { 1 }),
        );
    }
    for turn in 0..22 {
        let file = change(&format!("new/{turn}.rs"), Kind::Added);
        append(&mut events, 9, false, vec![file]);
        events.last_mut().unwrap().author = contributor(turn % 8);
    }
    let labels: Vec<_> = (0..10).map(|repo| format!("Repo {repo}")).collect();
    let options = Options {
        seconds_per_day: 1.0,
        max_idle_seconds: 0.25,
        avatar_size: 1.0,
        repository_ends: vec![None; 10],
        repository_archived: vec![false; 10],
        ..Options::default()
    };
    replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
}

#[test]
fn full_co_author_circles_pass_the_interior_audit() {
    let mut events = Vec::new();
    for turn in 0..3 {
        let file = change(&format!("{turn}.rs"), Kind::Added);
        append(&mut events, 0, false, vec![file]);
        let event = events.last_mut().unwrap();
        event.author = contributor(9 * turn);
        event.co_authors = (1..9).map(|n| contributor(9 * turn + n)).collect();
    }
    let options = Options {
        repository_ends: vec![None],
        repository_archived: vec![false],
        ..Options::default()
    };
    replay(
        events,
        &["Repo".into()],
        &options,
        CI_TICK_LIMIT,
        Fault::None,
    )
    .unwrap();
}

/// At 32.58 s a contributor takes a new seat; its old name fades at its old place with
/// the old text and scale, not the new placement's wider ones, which ran 31 px off the
/// right edge of the view.
#[test]
fn a_leaving_name_fades_with_the_text_and_scale_it_had() {
    let history = History {
        repositories: 9,
        files_per_repo: 3,
        skew: Skew::ChangingRank,
        archive: 1,
        shared_contributor: false,
        writes: vec![1, 5, 7, 4, 7, 9, 6, 2, 0, 5, 5, 1, 5, 1, 3, 2, 5, 10, 8],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 7,
            max_depth: 4,
            suffix_offset: 9,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 6,
            seconds_per_day: 0.35,
            max_idle_seconds: 0.25,
            avatar_max_speed: 480.0,
            avatar_size: 2.0,
            gutter: 4.0,
            fragment_speed: 0.75,
            bot_travel: BotTravel::Fade,
            uncapped_walk: true,
            shared_bot: true,
        },
        names: Names {
            labels: vec!["Repository".into()],
            segments: (0..16).map(|i| format!("s{i}")).collect(),
            authors: (0..12)
                .map(|i| format!("Contributor named at length {i:02}"))
                .collect(),
        },
        simultaneous_births: false,
        window_seconds: Some(3.5),
        max_reorder_lag: 0,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    replay(events, &labels, &options, CI_TICK_LIMIT, Fault::None).unwrap();
}

/// On an 8-second window, the last commit's pulse shows until 73.28 s, past the
/// duration its window plans to; its envelope replay must sample it until it ends.
#[test]
fn a_pulse_shown_past_the_plan_duration_is_sampled_until_it_ends() {
    let history = History {
        repositories: 8,
        files_per_repo: 1,
        skew: Skew::ChangingRank,
        archive: 2,
        shared_contributor: true,
        writes: vec![
            9, 1, 8, 8, 1, 2, 8, 2, 0, 9, 1, 8, 1, 1, 4, 4, 9, 1, 7, 6, 9, 9, 3, 7, 7,
            1, 5,
        ],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 9,
            max_depth: 8,
            suffix_offset: 0,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 4,
            seconds_per_day: 0.35,
            max_idle_seconds: 0.5,
            avatar_max_speed: 360.0,
            avatar_size: 0.5,
            gutter: 12.0,
            fragment_speed: 0.75,
            bot_travel: BotTravel::Walk,
            uncapped_walk: false,
            shared_bot: false,
        },
        names: Names {
            labels: vec!["Repository".into()],
            segments: (0..16).map(|i| format!("s{i}")).collect(),
            authors: (0..32).map(|i| format!("Author {i}")).collect(),
        },
        simultaneous_births: true,
        window_seconds: Some(8.0),
        max_reorder_lag: 2,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    replay(
        events,
        &labels,
        &options,
        TickLimit::WithoutCommit(12_000),
        Fault::None,
    )
    .unwrap();
}

/// From tick 3690, author 0's seat moves with its tile faster than the author may walk;
/// the author rides the seat and never crosses tile 1.
#[test]
fn an_author_keeps_a_seat_that_moves_faster_than_it_may_walk() {
    let history = History {
        repositories: 8,
        files_per_repo: 1,
        skew: Skew::ChangingRank,
        archive: 2,
        shared_contributor: true,
        writes: vec![
            9, 1, 8, 8, 1, 2, 8, 2, 0, 9, 1, 8, 1, 1, 4, 4, 9, 1, 7, 6, 9, 9, 3, 7, 7,
            1, 5,
        ],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 9,
            max_depth: 8,
            suffix_offset: 0,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 4,
            seconds_per_day: 0.35,
            max_idle_seconds: 0.5,
            avatar_max_speed: 360.0,
            avatar_size: 0.5,
            gutter: 12.0,
            fragment_speed: 0.75,
            bot_travel: BotTravel::Walk,
            uncapped_walk: false,
            shared_bot: false,
        },
        names: Names {
            labels: (0..8)
                .map(|k| format!("Repository {k} with a title too long to show whole"))
                .collect(),
            segments: vec![
                "segment with a long name, segment with a long name".into(),
                "another long segment, another long segment".into(),
            ],
            authors: (0..4).map(|i| format!("Author {i}")).collect(),
        },
        simultaneous_births: true,
        window_seconds: Some(8.0),
        max_reorder_lag: 2,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    replay(
        events,
        &labels,
        &options,
        TickLimit::WithoutCommit(12_000),
        Fault::None,
    )
    .unwrap();
}

/// Thirteen repositories trade rank without reorder lag, so playback animates while
/// commits pause.
fn replay_changing_ranks(tree: TreeShape) {
    let history = History {
        repositories: 13,
        files_per_repo: 21,
        skew: Skew::ChangingRank,
        archive: 2,
        shared_contributor: false,
        writes: vec![
            13, 0, 5, 13, 14, 9, 4, 8, 15, 13, 10, 8, 5, 2, 2, 14, 12, 3, 9, 11, 13, 1,
            15, 0, 13, 13, 6, 13, 13, 1, 8, 0, 15, 0, 11, 6, 11, 5, 14, 14,
        ],
    };
    let variation = Variation {
        tree,
        playback: PlaybackVariation {
            contributors_per_repo: 12,
            seconds_per_day: 0.35,
            max_idle_seconds: 0.75,
            avatar_max_speed: 480.0,
            avatar_size: 0.5,
            gutter: 20.0,
            fragment_speed: 1.0,
            bot_travel: BotTravel::Walk,
            uncapped_walk: false,
            shared_bot: true,
        },
        names: Names {
            labels: (0..13).map(|i| format!("R{i}")).collect(),
            segments: (0..6).map(|i| format!("s{i}")).collect(),
            authors: (0..11).map(|i| format!("A{i}")).collect(),
        },
        simultaneous_births: false,
        window_seconds: Some(8.0),
        max_reorder_lag: 0,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    let limit = (TickLimit::WithoutCommit(12_000), Fault::None);
    replay_checked(events, &labels, &options, limit, |_| Ok(())).unwrap();
}

/// Files land one at a time and in a group while their repository turns half round with
/// its files resized, as its tile gives way to a neighbour.
#[test]
fn arrivals_keep_their_rays_while_a_turning_repository_shrinks_its_files() {
    use crate::layout::packing::refit::script::{SIZE, Turn, turn_next};
    let files = |dir: &'static str, range: std::ops::Range<usize>| {
        range.map(move |i| format!("{dir}/{i}.rs"))
    };
    let tree = ["root.rs".to_owned()].into_iter();
    let tree = tree.chain(files("a", 0..4)).chain(files("b", 0..4));
    let events = vec![
        write(0, 0, tree.chain(files("b/c", 0..4))),
        write(1, 0, files("near", 0..30)),
        write(0, 20, files("a", 4..5)),
        write(1, 20, files("near", 30..90)),
        write(0, 40, files("b/c", 4..29)),
        write(1, 40, files("near", 90..200)),
        write(0, 60, ["root.rs".into()]),
    ];
    turn_next(&[
        Turn {
            commit: 2,
            angle: 2.5,
            scale: 0.5,
        },
        Turn {
            commit: 4,
            angle: 0.0,
            scale: 0.8,
        },
    ]);
    let options = Options {
        seconds_per_day: 0.5,
        max_idle_seconds: 20.0,
        ..Options::default()
    };
    let labels = ["turning".into(), "near".into()];
    let limit = (TickLimit::WithoutCommit(12_000), Fault::None);
    let report = replay_checked(events, &labels, &options, limit, |sim| {
        let root = sim.layout().dir(0);
        let file_scale = root.radius() / (root.scale * crate::layout::NODE_RADIUS);
        prop_assert!(
            (file_scale - 0.8 * SIZE).abs() < 1e-3,
            "the script was not shown"
        );
        Ok(())
    });
    assert!(report.unwrap().rays_on_resizing_tiles > 0);
}

/// Files deleted while their repository turns go at their usual time, long before it
/// lands.
#[test]
fn a_file_deleted_during_a_move_fades_before_the_move_lands() {
    use crate::layout::packing::refit::script::{Turn, turn_next};
    let names: Vec<_> = (0..8).map(|i| format!("a/{i}.rs")).collect();
    let mut deletion = write(0, 10, names[..3].iter().cloned());
    for change in &mut deletion.changes {
        change.kind = Kind::Deleted;
    }
    let events = vec![
        write(0, 0, names.clone()),
        deletion,
        write(0, 13, ["a/7.rs".to_owned()]),
    ];
    turn_next(&[Turn {
        commit: 2,
        angle: 3.0,
        scale: 1.0,
    }]);
    let options = Options {
        max_idle_seconds: 20.0,
        ..Options::default()
    };
    let (theme, people) = (Theme::neon(), Mappings::default());
    let mut sim = Simulation::new(events, &options, &theme, &people);
    let shown = |sim: &Simulation| {
        let files = sim.layout().files().filter(|(_, file)| file.presence > 0.0);
        files.count()
    };
    let mut gone_in_flight = false;
    let mut before = shown(&sim);
    for tick in 0..4_000 {
        sim.advance_to(tick, 60);
        let now = shown(&sim);
        gone_in_flight |= before == 8 && now == 5 && sim.flies(0);
        before = now;
    }
    assert!(gone_in_flight, "deleted files stay until the move lands");
}

#[test]
fn a_deep_tree_keeps_its_poses_through_changing_ranks() {
    replay_changing_ranks(TreeShape {
        branches: 15,
        max_depth: 5,
        suffix_offset: 10,
    });
}

#[test]
fn a_tiny_tile_keeps_file_ownership_within_placement_rounding() {
    replay_changing_ranks(TreeShape {
        branches: 4,
        max_depth: 2,
        suffix_offset: 0,
    });
}

/// At tick 2540 tile 0 grows towards the bot seated on its top edge by 10 px a tick,
/// faster than the bot may walk.
#[test]
fn a_seated_avatar_rides_a_tile_edge_that_outruns_its_walking_speed() {
    let history = History {
        repositories: 15,
        files_per_repo: 5,
        skew: Skew::Balanced,
        archive: 2,
        shared_contributor: true,
        writes: vec![
            6, 11, 2, 7, 9, 13, 14, 10, 7, 7, 11, 5, 12, 3, 13, 1, 6, 0, 14,
        ],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 5,
            max_depth: 11,
            suffix_offset: 0,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 9,
            seconds_per_day: 0.35,
            max_idle_seconds: 0.5,
            avatar_max_speed: 480.0,
            avatar_size: 2.0,
            gutter: 12.0,
            fragment_speed: 0.75,
            bot_travel: BotTravel::Fade,
            uncapped_walk: true,
            shared_bot: true,
        },
        names: Names {
            labels: (0..40).map(|i| format!("R{i}")).collect(),
            segments: (0..13).map(|i| format!("s{i}")).collect(),
            authors: (0..13).map(|i| format!("A{i}")).collect(),
        },
        simultaneous_births: false,
        window_seconds: None,
        max_reorder_lag: 2,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    let limit = (TickLimit::WithoutCommit(12_000), Fault::None);
    replay_checked(events, &labels, &options, limit, |_| Ok(())).unwrap();
}

/// Windowed planning starts each window from files that the window before left
/// waiting on a release.
#[test]
fn a_window_holds_the_shown_tick_below_a_commit_past_its_boundary() {
    let history = History {
        repositories: 13,
        files_per_repo: 11,
        skew: Skew::Dominant,
        archive: 4,
        shared_contributor: false,
        writes: vec![
            10, 3, 8, 0, 1, 4, 8, 0, 9, 11, 2, 10, 4, 15, 13, 12, 7, 14, 7, 13, 8, 10,
            12, 12, 10, 4, 2, 8, 9, 5, 11, 10, 6, 5, 6, 14, 7, 7, 11, 12, 0, 7, 6, 14,
            5, 7,
        ],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 11,
            max_depth: 2,
            suffix_offset: 0,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 4,
            seconds_per_day: 0.25,
            max_idle_seconds: 0.75,
            avatar_max_speed: 480.0,
            avatar_size: 1.0,
            gutter: 12.0,
            fragment_speed: 1.0,
            bot_travel: BotTravel::Walk,
            uncapped_walk: false,
            shared_bot: false,
        },
        names: Names {
            labels: (0..40).map(|i| format!("R{i}")).collect(),
            segments: (0..5).map(|i| format!("s{i}")).collect(),
            authors: (0..10).map(|i| format!("A{i}")).collect(),
        },
        simultaneous_births: true,
        window_seconds: Some(3.5),
        max_reorder_lag: 0,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    let limit = (TickLimit::WithoutCommit(12_000), Fault::None);
    replay_checked(events, &labels, &options, limit, |_| Ok(())).unwrap();
}

#[test]
fn a_party_keeps_the_dock_a_member_still_casts_from() {
    let history = History {
        repositories: 16,
        files_per_repo: 6,
        skew: Skew::Dominant,
        archive: 3,
        shared_contributor: true,
        writes: vec![
            10, 8, 4, 14, 0, 3, 12, 7, 13, 5, 10, 5, 8, 8, 2, 7, 7, 2, 14, 11, 1, 4, 0,
            15, 4, 9, 14,
        ],
    };
    let variation = Variation {
        tree: TreeShape {
            branches: 6,
            max_depth: 10,
            suffix_offset: 4,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 2,
            seconds_per_day: 0.35,
            max_idle_seconds: 0.25,
            avatar_max_speed: 360.0,
            avatar_size: 0.5,
            gutter: 0.0,
            fragment_speed: 1.5,
            bot_travel: BotTravel::Walk,
            uncapped_walk: true,
            shared_bot: true,
        },
        names: Names {
            labels: (0..40).map(|i| format!("R{i}")).collect(),
            segments: (0..16).map(|i| format!("s{i}")).collect(),
            authors: (0..15).map(|i| format!("A{i}")).collect(),
        },
        simultaneous_births: true,
        window_seconds: Some(3.5),
        max_reorder_lag: u32::MAX,
    };
    let (events, labels, options) = history.scenario(Some(&variation));
    let limit = (TickLimit::WithoutCommit(12_000), Fault::None);
    replay_checked(events, &labels, &options, limit, |_| Ok(())).unwrap();
}

#[test]
fn a_file_deleted_mid_arrival_fades_before_its_directory_retires() {
    let history = History {
        repositories: 2,
        files_per_repo: 8,
        skew: Skew::Balanced,
        archive: 2,
        shared_contributor: false,
        writes: vec![
            10, 13, 13, 10, 0, 6, 12, 13, 15, 3, 4, 6, 15, 6, 9, 13, 2, 8, 6, 8, 13,
            12, 0, 8, 8, 8, 1, 12, 4, 8, 8, 1, 9, 1, 6, 8, 14, 4, 8, 11, 7, 3, 9, 14,
            4, 8,
        ],
    };
    let mut variation = Variation {
        tree: TreeShape {
            branches: 7,
            max_depth: 11,
            suffix_offset: 11,
        },
        playback: PlaybackVariation {
            contributors_per_repo: 6,
            seconds_per_day: 0.2,
            max_idle_seconds: 0.75,
            avatar_max_speed: 480.0,
            avatar_size: 1.0,
            gutter: 0.0,
            fragment_speed: 1.5,
            bot_travel: BotTravel::Fade,
            uncapped_walk: true,
            shared_bot: false,
        },
        names: Names {
            labels: (0..40).map(|i| format!("R{i}")).collect(),
            segments: (0..15).map(|i| format!("s{i}")).collect(),
            authors: (0..13).map(|i| format!("A{i}")).collect(),
        },
        simultaneous_births: false,
        window_seconds: Some(3.5),
        max_reorder_lag: u32::MAX,
    };
    // The second width sends a co-author back to a casting circle they had left.
    for gutter in [0.0, 9e-5] {
        variation.playback.gutter = gutter;
        let (events, labels, options) = history.scenario(Some(&variation));
        let limit = (TickLimit::WithoutCommit(12_000), Fault::None);
        replay_checked(events, &labels, &options, limit, |_| Ok(())).unwrap();
    }
}
