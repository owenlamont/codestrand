#![forbid(unsafe_code)]
#![deny(
    clippy::all,
    clippy::pedantic,
    clippy::cargo,
    clippy::cognitive_complexity,
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason
)]
#![expect(
    clippy::multiple_crate_versions,
    reason = "Bevy's platform backends require incompatible transitive crate versions"
)]

#[cfg(test)]
mod agent_skill;
mod archives;
mod avatars;
mod cache;
mod camera;
mod camera_path;
mod config;
mod contributors;
mod diff_samples;
mod display_name;
mod encoder;
mod export;
mod github;
mod history;
mod layout;
mod model;
mod playback_dates;
mod progress;
mod repositories;
mod resolution;
mod scene;
mod small_file;
mod theme;
mod tile_planner;
mod timeline;

use std::{sync::mpsc, time::Instant};

fn terminal_escape(value: &str) -> String {
    escape_except(value, &[])
}

fn terminal_escape_layout(value: &str) -> String {
    escape_except(value, &['\n', '\t'])
}

fn escape_except(value: &str, kept: &[char]) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if (character.is_control() && !kept.contains(&character))
            || matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}

#[cfg(test)]
mod terminal_tests {
    #[test]
    fn multiline_diagnostics_keep_layout_and_escape_controls() {
        assert_eq!(
            super::terminal_escape_layout("error:\n\ttip\r\u{1b}[31m\u{202e}"),
            "error:\n\ttip\\r\\u{1b}[31m\\u{202e}"
        );
    }

    #[test]
    fn error_chains_cannot_forge_lines() {
        let error = anyhow::anyhow!("bad path a\nError: forged\tx").context("import");
        assert_eq!(
            super::terminal_escape(&format!("{error:#}")),
            "import: bad path a\\nError: forged\\tx"
        );
    }

    #[test]
    fn escapes_paths_and_dependency_error_chains() {
        let error = anyhow::anyhow!("gix: bad path \u{1b}[31mfile\u{7}")
            .context("import repository");
        let diagnostic = super::terminal_escape(&format!("{error:#}"));
        assert!(!diagnostic.chars().any(char::is_control));
        assert!(diagnostic.contains("gix: bad path"));
        assert!(diagnostic.contains("\\u{1b}"));
    }
}

use std::path::{Path, PathBuf};

use clap::{CommandFactory, Parser, Subcommand};
use progress::{Progress, Stage};

#[derive(Parser)]
#[command(version, about = "Git history inspection and playback")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum TestInput {
    Synthetic,
}

#[derive(clap::Args)]
struct LabelOptions {
    /// Show live item counts, snake ranks and move locks over files and directory trees in the default overview.
    #[arg(long, value_enum, default_value = "off")]
    tile_labels: scene::TileLabels,
}

impl LabelOptions {
    fn insert_for_export(self, app: &mut bevy::app::App, camera_path: Option<&Path>) {
        if camera_path.is_none() {
            app.insert_resource(self.tile_labels);
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Measure tick-sampled layout quality without starting a renderer.
    #[command(hide = true)]
    LayoutQuality {
        #[command(flatten)]
        source: Source,
        /// Write per-tick measurements and a summary as JSON Lines.
        output: PathBuf,
        #[arg(long)]
        treemap: bool,
    },
    /// Inspect local history as JSON; merge changes compare against the first parent.
    Inspect {
        repository: PathBuf,
        #[arg(long, default_value = "HEAD")]
        revision: String,
    },
    /// Play history in a loop as planning progresses; [ halves and ] doubles live speed (0.125x–8x).
    #[command(
        after_help = "Camera: overhead by default; pitch clamps to ±90° and the eye stays above the file plane. Right drag orbits. With settings closed, C or a left viewport click captures the mouse to aim; while captured, hold left / right buttons to move up / down. C or Escape releases capture; Escape otherwise closes preview. W/S move along the aim, A/D strafe horizontally, scroll zooms, Tab cycles visible contributors, Space restores overhead. Orbit, captured aim and zoom retain follow; WASD and button elevation release it. F10 toggles settings for display and playback; F11 toggles borderless fullscreen."
    )]
    Preview {
        #[arg(long, value_enum, default_value = "neon")]
        theme: theme::ThemeName,
        #[command(flatten)]
        labels: LabelOptions,
        #[command(flatten)]
        source: Source,
    },
    /// Write PNG frames or video as planning progresses, with a manifest in a new directory.
    Export {
        #[arg(long, value_enum, default_value = "neon")]
        theme: theme::ThemeName,
        directory: PathBuf,
        /// Native output size; each side 64–8192, at most 33,554,432 pixels.
        #[arg(long, default_value_t = resolution::Resolution::default())]
        resolution: resolution::Resolution,
        /// TOML camera keyframes, with semantic targets resolved at every frame.
        #[arg(long)]
        camera_path: Option<PathBuf>,
        #[command(flatten)]
        labels: LabelOptions,
        #[command(flatten)]
        source: Source,
        /// Frames to write; defaults to the whole playback.
        #[arg(long, value_parser = clap::value_parser!(u32).range(2..))]
        frames: Option<u32>,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u16).range(1..=240))]
        fps: u16,
        #[command(flatten)]
        encoding: encoder::Options,
    },
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum WindowOverride {
    Whole,
    Seconds(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum FetchService {
    Github,
}

#[derive(Clone, Copy, clap::ValueEnum, serde::Serialize)]
enum ContributorTravel {
    Auto,
    Walk,
}

impl ContributorTravel {
    fn cap(self) -> model::TravelCap {
        match self {
            Self::Auto => model::TravelCap::Seconds(0.4),
            Self::Walk => model::TravelCap::None,
        }
    }
}

#[derive(clap::Args, serde::Serialize)]
struct Source {
    /// Seconds to plan each tile event, and each change to a repository's directory
    /// layout with the move to it (0.01–86400, both endpoints inclusive). Finding a
    /// legal layout can take longer. Time left goes to improvements; directory layouts
    /// share a fixed amount of work. Results can vary between machines at the limit.
    #[arg(long, default_value_t = 5.0, value_parser = positive_seconds, help_heading = "Advanced settings")]
    max_planning_time: f32,
    /// Planner memory limit in MiB (1–1048576, both endpoints inclusive).
    /// The effective limit is the smaller of this and available physical RAM. Planning stops if its estimate exceeds the limit.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=1_048_576), help_heading = "Advanced settings")]
    max_memory: Option<u64>,
    #[arg(skip)]
    #[serde(skip)]
    preview_selection: Option<mpsc::Sender<scene::Selection>>,
    /// Assume departure after this many calendar days; default 60 marks two quiet months.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=36500))]
    contributor_inactivity_days: u32,
    /// Repository caption colour treatment.
    #[arg(long, value_enum, default_value = "bar")]
    caption_style: model::caption::Style,
    /// Local repository to play; repeat for a shared timeline; default discovers the current repository.
    #[arg(long)]
    repository: Vec<PathBuf>,
    /// TOML repository list with optional playback date corrections.
    /// Relative paths resolve beside the TOML file.
    #[arg(long)]
    repositories_file: Option<PathBuf>,
    /// TOML options keyed by flag name and an optional [[repositories]] list; paths resolve beside it; flags override it.
    #[arg(long, value_name = "FILE")]
    #[serde(skip)]
    config: Option<PathBuf>,
    #[arg(long, hide = true, value_enum, conflicts_with_all = ["repository", "repositories_file"])]
    #[serde(skip)]
    test_input: Option<TestInput>,
    /// Repository tile boundary treatment.
    #[arg(long, value_enum, default_value = "glass")]
    repository_boundary: repositories::Boundary,
    /// Revision resolved independently in every repository.
    #[arg(long, default_value = "HEAD")]
    revision: String,
    /// Skip reads and writes of the history cache and the cache of fetched data.
    #[arg(long)]
    no_cache: bool,
    /// Hide changed source lines in preview and exported frames.
    #[arg(long)]
    no_diff_samples: bool,
    /// Contributor TOML file; defaults to the Codestrand user configuration directory.
    #[arg(long)]
    contributors: Option<PathBuf>,
    /// Services to fetch from before playback; github supplies contributor avatars and which repositories are archived.
    #[arg(long, value_enum, value_delimiter = ',', value_name = "SERVICE")]
    fetch: Vec<FetchService>,
    /// Begin at the first commit on or after this UTC date, inclusive, from the tree before it.
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = start_date)]
    start_date: Option<i64>,
    /// End at the last commit on or before this UTC date, inclusive of the whole day.
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = start_date)]
    end_date: Option<i64>,
    /// Canonical timeline seconds per calendar day; live speed keys leave the timeline fixed.
    #[arg(long, default_value_t = 0.5, value_parser = positive_seconds)]
    seconds_per_day: f32,
    /// Maximum canonical timeline seconds between commits, compressing idle gaps.
    #[arg(long, default_value_t = 1.0, value_parser = idle_seconds)]
    max_idle_seconds: f32,
    /// Contributors: auto walks short trips and fades longer ones; walk always walks.
    #[arg(long, value_enum, default_value = "auto")]
    contributor_travel: ContributorTravel,
    #[cfg(test)]
    #[arg(skip)]
    #[serde(skip)]
    window_override: Option<WindowOverride>,
    #[arg(skip = model::Trace::from_env())]
    #[serde(skip)]
    trace: model::Trace,
    /// Bot travel policy: fade across or walk the shortest gutter route.
    #[arg(long, value_enum, default_value = "fade")]
    bot_travel: model::BotTravel,
    /// Maximum avatar travel speed in world units per second.
    #[arg(long, default_value_t = 31.4, value_parser = avatar_speed)]
    avatar_max_speed: f32,
    /// Avatar disc diameter relative to the original size, in both playback modes (0.5–2).
    #[arg(long, default_value_t = 2.0, value_parser = avatar_size)]
    avatar_scale: f32,
    /// Visible spacing between repository tiles in 1280×720 reference pixels (0–20).
    #[arg(long, default_value_t = 4.0, value_parser = gutter_pixels)]
    gutter: f32,

    /// Maximum displayed commits to defer a tile reorder (0–4294967295, both inclusive).
    /// Zero reorders eagerly. At 4294967295, the default, there is no forced deadline. At a finite deadline, commits to moving tiles wait while in-flight rays
    /// land and the tiles move. Other tiles can still serve commits in order.
    /// The deadline is best effort when the planning limit prevents a ranked route.
    #[arg(long, default_value_t = u32::MAX, value_name = "COMMITS")]
    max_reorder_lag: u32,
    /// Minimum time to keep a settled tile order (0–86400 seconds inclusive).
    /// Zero allows another reorder immediately. Fractions round up to the next 1/60 s.
    #[arg(long, default_value_t = f64::from(tile_planner::DEFAULT_ORDER_HOLD_SECONDS), value_parser = tile_seconds, value_name = "SECONDS")]
    #[serde(skip_serializing_if = "default_order_hold")]
    min_tile_order_hold: f64,
    /// Pause budget per overdue tile move in seconds (0–86400 inclusive).
    /// Below 1/60 s no pause is allowed. At 1/60 s or more, Codestrand skips
    /// the no-wait check and a commit can be delayed longer than the budget.
    #[arg(long, default_value_t = 0.0, value_parser = tile_seconds, value_name = "SECONDS")]
    max_overdue_tile_pause: f64,
    /// A tile becomes overdue after more than this many commits outside one ideal rank range (0–4294967295 inclusive).
    #[arg(long, default_value_t = 1, value_name = "COMMITS", value_parser = clap::value_parser!(u64).range(0..=4_294_967_295))]
    overdue_tile_commits: u64,
    /// Commits the target rank must hold after moving (1–18446744073709551615 inclusive).
    /// Must exceed --overdue-tile-commits. Defaults to four times its value (normally 4). Supply a positive minimum for a zero threshold.
    #[arg(long, value_name = "COMMITS")]
    min_stable_rank_commits: Option<u64>,
    /// Tile move speed; each move takes its default duration divided by this (0.25–2, both inclusive).
    #[arg(long, default_value_t = 1.0, value_parser = tile_motion_speed, value_name = "FACTOR")]
    tile_motion_speed: f32,

    /// File heat half-life in canonical playback seconds.
    #[arg(long, default_value_t = 3.0, value_parser = positive_seconds)]
    heat_half_life: f32,
    /// Diff fragment speed relative to the default; 1 crosses a beam in about 0.9 playback seconds (0.25–2, inclusive).
    #[arg(long, default_value_t = 1.0, value_parser = fragment_speed)]
    fragment_speed: f32,
}

impl Source {
    fn tile_motion(&self) -> anyhow::Result<tile_planner::MotionOptions> {
        use num_traits::ToPrimitive as _;

        let overdue = self.overdue_tile_commits;
        let stable = self.min_stable_rank_commits.unwrap_or(4 * overdue);
        if self.min_stable_rank_commits.is_none() && overdue == 0 {
            anyhow::bail!(
                "--min-stable-rank-commits defaults to four times --overdue-tile-commits (4 × 0 = 0); supply a positive minimum"
            );
        }
        anyhow::ensure!(
            stable > overdue,
            "--min-stable-rank-commits {stable} must exceed --overdue-tile-commits {overdue}"
        );
        let rate = f64::from(model::TICK_RATE);
        // Check the remainder in seconds since 4.15 × 60 rounds just above 249.
        let whole_hold_ticks = (self.min_tile_order_hold * rate).floor();
        let ticks = |whole: f64| whole.to_usize().expect("bounded tile duration");
        Ok(tile_planner::MotionOptions {
            stable_commits: stable,
            speed: tile_planner::MotionSpeed(self.tile_motion_speed),
            max_reorder_lag: self.max_reorder_lag,
            overdue_commits: usize::try_from(overdue)
                .expect("bounded commit threshold"),
            order_hold_ticks: ticks(whole_hold_ticks)
                + usize::from(self.min_tile_order_hold > whole_hold_ticks / rate),
            pause_ticks: ticks((self.max_overdue_tile_pause * rate).floor()),
        })
    }

    /// Date selection needs corrected headers and a pinned tip for each import.
    fn scan_chains(
        &self,
        repositories: &[repositories::Repository],
    ) -> anyhow::Result<(Vec<String>, Vec<Vec<history::Link>>)> {
        let mut tips = Vec::new();
        let mut chains = Vec::new();
        if self.start_date.is_some() || self.end_date.is_some() {
            let started = std::time::Instant::now();
            for repository in repositories {
                let (repo, tip) = history::resolve(&repository.path, &self.revision)?;
                let mut links = history::links(&repo, tip)?;
                repository
                    .playback_dates
                    .apply_links(&mut links)
                    .require_all(repository)?;
                chains.push(links);
                tips.push(tip.to_string());
            }
            if self.trace.on() {
                eprintln!("scan_seconds={:.6}", started.elapsed().as_secs_f64());
            }
        }
        Ok((tips, chains))
    }

    /// Imports the selected range of every repository, led by the boundary events that
    /// settle the state before it, and returns where the selection lies and what the
    /// import left unread.
    fn events(
        &self,
        cache_root: Option<&std::path::Path>,
        repositories: &[repositories::Repository],
        progress: &Progress,
    ) -> anyhow::Result<(Vec<timeline::Event>, std::ops::Range<usize>, model::Unread)>
    {
        if repositories.is_empty() {
            let events = timeline::synthetic();
            let range = self.resolve_range(&seconds(&events))?;
            return Ok((events, range, model::Unread::default()));
        }
        let (tips, chains) = self.scan_chains(repositories)?;
        let (ranges, selected) = if chains.is_empty() {
            (Vec::new(), None)
        } else {
            let (ranges, range) = self.select(&chains)?;
            (ranges, Some(range))
        };
        let mut boundaries = Vec::new();
        let mut histories = Vec::new();
        let count = repositories.len();
        for (index, repository) in repositories.iter().enumerate() {
            progress.report(Stage::History, index as u64, count as u64);
            let started = std::time::Instant::now();
            let revision = tips.get(index).unwrap_or(&self.revision);
            let (repo, tip) = history::resolve(&repository.path, revision)?;
            let range = ranges.get(index);
            let mut events = cache::load_range(
                &repo,
                tip,
                chains.get(index).map(Vec::as_slice).zip(range),
                self.end_date,
                cache_root.filter(|_| !self.no_cache),
                |links| {
                    repository.playback_dates.apply_links(links);
                    if let [repository] = repositories
                        && self.preview_selection.is_some()
                    {
                        self.report_preview_selection(
                            repository.name(),
                            links.iter().map(|link| link.seconds),
                        );
                    }
                },
                |done, total| {
                    progress.report_part(Stage::History, 1, index, count, done, total);
                },
            )?;
            let unmatched = repository.playback_dates.apply_events(&mut events);
            if range.is_none() {
                unmatched.require_all(repository)?;
            }
            if self.trace.on() {
                eprintln!(
                    "repository={} import_seconds={:.6} events={}",
                    terminal_escape(&repository.name()),
                    started.elapsed().as_secs_f64(),
                    events.len()
                );
            }
            if repositories.len() > 1 {
                repositories::namespace(&mut events, index);
            }
            if self.no_diff_samples {
                for change in events.iter_mut().flat_map(|event| &mut event.changes) {
                    change.samples.clear();
                }
            }
            if range.is_some_and(|range| range.start > 0) && !events.is_empty() {
                boundaries.push(events.remove(0));
            }
            histories.push(events);
        }
        let mut events = boundaries;
        events.sort_by_key(|event| event.seconds);
        let settled = events.len();
        if histories.len() == 1 {
            events.append(&mut histories[0]);
        } else {
            events.extend(repositories::merge(histories));
        }
        let Some(selected) = selected else {
            let range = self.resolve_range(&seconds(&events))?;
            return Ok((events, range, model::Unread::default()));
        };
        let unread = model::Unread {
            before: selected.start - settled,
            after: chains
                .iter()
                .zip(&ranges)
                .map(|(links, range)| links.len() - range.end)
                .collect(),
        };
        let range = settled..(settled + selected.len()).min(events.len());
        Ok((events, range, unread))
    }

    /// Chooses the range from commit headers alone, the way `resolve_range` chooses it
    /// from imported events, and returns the links of each repository it covers,
    /// starting after the ones settled before it.
    fn select(
        &self,
        chains: &[Vec<history::Link>],
    ) -> anyhow::Result<(Vec<std::ops::Range<usize>>, std::ops::Range<usize>)> {
        let merged = repositories::merge_by(
            chains
                .iter()
                .enumerate()
                .map(|(index, links)| {
                    links.iter().map(|link| (link.seconds, index)).collect()
                })
                .collect(),
            |&(seconds, _)| seconds,
        );
        let seconds: Vec<_> = merged.iter().map(|&(seconds, _)| seconds).collect();
        let range = self.resolve_range(&seconds)?;
        let mut ranges = vec![0..0; chains.len()];
        for (position, &(_, index)) in merged[..range.end].iter().enumerate() {
            ranges[index].end += 1;
            if position < range.start {
                ranges[index].start += 1;
            }
        }
        Ok((ranges, range))
    }

    /// Merges commit emails of one GitHub account into one contributor, sets portraits
    /// for the selected commits and returns what GitHub says about archiving.
    fn resolve_github(
        &self,
        events: &mut [timeline::Event],
        mappings: &mut contributors::Mappings,
        repositories: &[repositories::Repository],
        range: std::ops::Range<usize>,
    ) -> Vec<Option<archives::Archive>> {
        let fetch =
            self.fetch.contains(&FetchService::Github) && !repositories.is_empty();
        let mut network = fetch.then(github::Http::new);
        let root = cache::root().filter(|_| !self.no_cache);
        let now = github::now();
        let remotes: Vec<_> = repositories
            .iter()
            .map(|repository| github::repository(&repository.path))
            .collect();
        // Few requests that change the playback go before many that decorate it.
        let archives = archives::find(
            &mut network,
            &github::Cache {
                root: root.clone(),
                folder: "archives-v1",
            },
            fetch,
            now,
            repositories,
            &remotes,
        );
        let mut resolver = avatars::Resolver::new(network, root, fetch, now);
        let selected = range.start.min(events.len())..range.end.min(events.len());
        if repositories.is_empty() {
            resolver.accounts(&events[selected.clone()], None);
        }
        for (index, remote) in remotes.iter().enumerate() {
            resolver.accounts(
                events[selected.clone()]
                    .iter()
                    .filter(|event| event.repository == index),
                remote.as_deref(),
            );
        }
        mappings.infer(resolver.found());
        mappings.apply(events);
        resolver.portraits(&mut events[selected]);
        archives
    }

    /// The `--repository` paths, or the repository holding the current directory when
    /// no repository, manifest or test input is named.
    fn repositories(&self) -> anyhow::Result<Vec<PathBuf>> {
        Ok(
            if self.repository.is_empty()
                && self.repositories_file.is_none()
                && self.test_input.is_none()
            {
                vec![repositories::discover(&std::env::current_dir()?)?]
            } else {
                self.repository.clone()
            },
        )
    }

    fn load(&self, progress: &Progress) -> anyhow::Result<(model::Simulation, String)> {
        #[cfg(not(test))]
        let available_memory = model::available_memory(&self.trace)?;
        #[cfg(test)]
        let available_memory = if layout::packing::capturing() {
            model::available_memory(&self.trace)?
        } else {
            model::Options::default().available_memory
        };
        self.load_with_memory(progress, available_memory)
    }

    fn load_with_memory(
        &self,
        progress: &Progress,
        available_memory: u64,
    ) -> anyhow::Result<(model::Simulation, String)> {
        let tile_motion = self.tile_motion()?;
        let paths = self.repositories()?;
        let file = self.repositories_file.as_deref();
        let repositories = if self.config.is_some()
            && self.config == self.repositories_file
        {
            repositories::inputs_with(&paths, file, repositories::Keys::AlsoOptions)?
        } else {
            repositories::inputs(&paths, file)?
        };
        let mut mappings = contributors::load(self.contributors.as_deref())?;
        let (mut events, range, unread) = self.load_events(&repositories, progress)?;
        for warning in playback_dates::warnings(&events[range.clone()], &repositories) {
            eprintln!("warning: {warning}");
        }
        mappings.apply(&mut events);
        let archives = self.resolve_github(
            &mut events,
            &mut mappings,
            &repositories,
            range.clone(),
        );
        let (repository_ends, repository_archived) =
            archives::endings(&repositories, &archives)?;
        let names: Vec<_> = repositories
            .iter()
            .map(repositories::Repository::name)
            .collect();
        let title = if names.is_empty() {
            "Synthetic history".to_owned()
        } else {
            names.join(" | ")
        };
        let mut options = model::Options {
            search: crate::layout::Search::default(),
            available_memory: self.max_memory.map_or(available_memory, |limit| {
                available_memory.min(limit * 1024 * 1024)
            }),
            memory_cap: self.max_memory.map(|limit| limit * 1024 * 1024),
            planning_time: if cfg!(test)
                && std::env::var_os("CODESTRAND_PACKING_HISTORY").is_none()
            {
                None
            } else {
                Some(std::time::Duration::from_secs_f32(self.max_planning_time))
            },
            contributor_inactivity_days: self.contributor_inactivity_days,
            repository_ends,
            repository_archived,
            heat_half_life: self.heat_half_life,
            seconds_per_day: self.seconds_per_day,
            max_idle_seconds: self.max_idle_seconds,
            start: range.start,
            commits: range.len(),
            unread,
            travel_cap: self.contributor_travel.cap(),
            travel_window_seconds: None,
            replay: None,
            #[cfg(test)]
            eager_windows: false,
            #[cfg(test)]
            window_hook: None,
            #[cfg(test)]
            advance_all_files: false,
            #[cfg(test)]
            walk_in_override: model::WalkInOverride::Apply,
            replay_everything: false,
            region_threads: 0,
            bot_travel: self.bot_travel,
            avatar_max_speed: self.avatar_max_speed
                / model::framing::WORLD_UNITS_PER_REFERENCE_PIXEL,
            avatar_size: self.avatar_scale,
            gutter: self.gutter,
            tile_motion,
            fragment_speed: self.fragment_speed,
            progress: progress.clone(),
            trace: self.trace.clone(),
        };
        if self.preview_selection.is_some() {
            options.retain_preview_windows();
        }
        options.choose_window(&events);
        #[cfg(test)]
        if let Some(window) = self.window_override {
            options.travel_window_seconds = match window {
                WindowOverride::Whole => None,
                WindowOverride::Seconds(seconds) => Some(seconds),
            };
        }
        let mut simulation = Self::playback(events, &options, &mappings, &names)?;
        simulation.repository_boundary = self.repository_boundary;
        simulation.caption_style = self.caption_style;
        Ok((simulation, title))
    }

    fn load_events(
        &self,
        repositories: &[repositories::Repository],
        progress: &Progress,
    ) -> anyhow::Result<(Vec<timeline::Event>, std::ops::Range<usize>, model::Unread)>
    {
        #[cfg(test)]
        if let Some(path) = std::env::var_os("CODESTRAND_PACKING_HISTORY") {
            return self.load_pinned_events(repositories, Path::new(&path));
        }
        let root = cache::root();
        if self.preview_selection.is_none() {
            return self.events(root.as_deref(), repositories, progress);
        }
        let name = match repositories {
            [repository] => repository.name(),
            _ => "This history".to_owned(),
        };
        self.report_preview_selection(name.clone(), std::iter::empty());
        let (events, range, unread) =
            self.events(root.as_deref(), repositories, progress)?;
        self.report_preview_selection(
            name,
            events[range.clone()].iter().map(|event| event.seconds),
        );
        Ok((events, range, unread))
    }

    #[cfg(test)]
    fn load_pinned_events(
        &self,
        repositories: &[repositories::Repository],
        path: &Path,
    ) -> anyhow::Result<(Vec<timeline::Event>, std::ops::Range<usize>, model::Unread)>
    {
        use anyhow::Context;

        let sources: Vec<(PathBuf, Option<String>)> =
            serde_json::from_reader(std::fs::File::open(path)?)?;
        anyhow::ensure!(
            sources.len() == repositories.len(),
            "pinned repository count"
        );
        let histories = sources
            .into_iter()
            .zip(repositories)
            .enumerate()
            .map(|(index, ((path, tip), repository))| {
                let mut events: Vec<timeline::Event> = if let Some(tip) = tip {
                    cache::read_pinned(&path, &tip).with_context(|| {
                        format!("invalid snapshot for {}", repository.name())
                    })?
                } else {
                    serde_json::from_reader(std::fs::File::open(path)?)?
                };
                repositories::namespace(&mut events, index);
                if self.no_diff_samples {
                    for change in events.iter_mut().flat_map(|event| &mut event.changes)
                    {
                        change.samples.clear();
                    }
                }
                Ok(events)
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let events = repositories::merge(histories);
        let dates = events.iter().map(|event| event.seconds).collect::<Vec<_>>();
        let range = self.resolve_range(&dates)?;
        Ok((events, range, model::Unread::default()))
    }

    fn report_preview_selection(
        &self,
        name: String,
        seconds: impl ExactSizeIterator<Item = i64> + Clone,
    ) {
        if let Some(sender) = &self.preview_selection {
            let start_date = self.suggest_preview_start(seconds);
            let _ = sender.send(scene::Selection {
                name,
                start_date,
                replace_start_date: self.start_date.is_some(),
            });
        }
    }

    fn suggest_preview_start(
        &self,
        seconds: impl ExactSizeIterator<Item = i64> + Clone,
    ) -> Option<String> {
        const TARGET_COMMITS: usize = 1_000;
        const DAY: i64 = 86_400;
        const FIRST_DAY: i64 = -719_162; // 0001-01-01
        const LAST_DAY: i64 = 2_932_896; // 9999-12-31
        let total = seconds.len();
        if total <= TARGET_COMMITS {
            return None;
        }
        let last_matching_day = seconds
            .clone()
            .filter(|&time| self.end_date.is_none_or(|end| time < end + DAY))
            .max()?
            .div_euclid(DAY)
            .min(LAST_DAY);
        let earliest = self
            .start_date
            .map_or(FIRST_DAY, |start| start.div_euclid(DAY) + 1);
        let mut days = seconds.map(|time| time.div_euclid(DAY));
        let mut latest = days.next()?;
        let mut best = None;
        for (index, day) in days.enumerate() {
            let candidate = (latest + 1).max(earliest);
            // Each record day can be the first inclusive match for a later start.
            if candidate <= day && candidate <= last_matching_day {
                let remaining = total - index - 1;
                let score = (remaining.abs_diff(TARGET_COMMITS), candidate);
                best = Some(best.map_or(score, |previous| score.min(previous)));
            }
            latest = latest.max(day);
        }
        best.map(|(_, day)| model::date(day * DAY))
    }

    fn resolve_range(&self, seconds: &[i64]) -> anyhow::Result<std::ops::Range<usize>> {
        let start_label = self
            .start_date
            .map_or_else(|| "beginning of history".to_owned(), model::date);
        let end_label = self
            .end_date
            .map_or_else(|| "end of history".to_owned(), model::date);
        anyhow::ensure!(
            self.start_date
                .zip(self.end_date)
                .is_none_or(|(start, end)| end >= start),
            "inclusive date range {start_label} through {end_label}: end precedes start"
        );
        if (self.start_date.is_some() || self.end_date.is_some())
            && !seconds.iter().any(|&time| {
                self.start_date.is_none_or(|start| time >= start)
                    && self.end_date.is_none_or(|end| time < end + 86_400)
            })
        {
            let last = seconds.last().map_or_else(
                || "history is empty".to_owned(),
                |&time| format!("last commit date is {} UTC", model::date(time)),
            );
            anyhow::bail!(
                "inclusive date range {start_label} through {end_label} contains no commits; {last}"
            );
        }
        let start = self.start_date.map_or(0, |date| {
            seconds
                .iter()
                .position(|&time| time >= date)
                .unwrap_or(seconds.len())
        });
        let end = self.end_date.map_or(seconds.len(), |end| {
            seconds
                .iter()
                .rposition(|&time| time < end + 86_400)
                .map_or(0, |last| last + 1)
        });
        anyhow::ensure!(
            start <= end,
            "inclusive date range {start_label} through {end_label} contains no commits"
        );
        Ok(start..end)
    }

    fn playback(
        mut events: Vec<timeline::Event>,
        options: &model::Options,
        mappings: &contributors::Mappings,
        names: &[String],
    ) -> anyhow::Result<model::Simulation> {
        let names = if names.is_empty() {
            vec!["Synthetic history".to_owned()]
        } else {
            names.to_vec()
        };
        if names.len() == 1 {
            repositories::namespace(&mut events, 0);
        }
        model::Simulation::try_with_repositories(
            events,
            options,
            &theme::Theme::neon(),
            mappings,
            &names,
        )
    }

    /// Reports planning until the first window is ready through `report`, with
    /// each update at most once per `interval` and `None` every 50 ms between them.
    fn load_reporting(
        &self,
        interval: std::time::Duration,
        report: impl FnMut(Option<progress::Update>),
    ) -> anyhow::Result<(model::Simulation, String)> {
        Self::report_loading(interval, report, |progress| self.load(progress))
    }

    fn report_loading(
        interval: std::time::Duration,
        mut report: impl FnMut(Option<progress::Update>),
        load: impl FnOnce(&Progress) -> anyhow::Result<(model::Simulation, String)> + Send,
    ) -> anyhow::Result<(model::Simulation, String)> {
        let (progress, updates) = Progress::channel(interval);
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || load(&progress));
            while !worker.is_finished() {
                match updates.recv_timeout(std::time::Duration::from_millis(50)) {
                    Ok(update) => report(Some(update)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => report(None),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            for update in updates.try_iter() {
                report(Some(update));
            }
            worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }
}

fn seconds(events: &[timeline::Event]) -> Vec<i64> {
    events.iter().map(|event| event.seconds).collect()
}
fn start_date(value: &str) -> Result<i64, String> {
    let invalid = || "expected a valid UTC date in YYYY-MM-DD format".to_owned();
    if value.len() != 10
        || !value.bytes().enumerate().all(|(index, byte)| {
            if index == 4 || index == 7 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        return Err(invalid());
    }
    gix::date::parse(value, None)
        .map(|date| date.seconds)
        .map_err(|_| invalid())
}

#[cfg(test)]
mod single_source_tests {
    #[test]
    fn cli_single_multi_and_synthetic_share_camera_and_caption_columns() {
        for (names, expected) in [
            (vec![], "Synthetic history"),
            (vec!["One".to_owned()], "One"),
            (vec!["One".to_owned(), "Two".to_owned()], "Two"),
        ] {
            let events = if names.len() > 1 {
                crate::repositories::merge(
                    (0..names.len())
                        .map(|index| {
                            let mut events = crate::timeline::synthetic();
                            crate::repositories::namespace(&mut events, index);
                            events
                        })
                        .collect(),
                )
            } else {
                crate::timeline::synthetic()
            };
            let mut sim = super::Source::playback(
                events,
                &crate::model::Options::default(),
                &crate::contributors::Mappings::default(),
                &names,
            )
            .unwrap();
            let commit = usize::from(names.len() > 1);
            let tick = sim.scheduled_starts()[commit].ticks(true);
            sim.advance_to(u32::try_from(tick).unwrap(), 60);
            assert_eq!(
                sim.planner_view(),
                (bevy::math::Vec3::ZERO, crate::model::framing::DISTANCE)
            );
            assert_eq!(crate::model::caption::Columns::new(&sim).layout().len(), 6);
            let repository = sim.caption_repository().unwrap().1;
            assert_eq!(repository, expected);
        }
    }

    #[test]
    fn small_single_repository_keeps_frame_sized_discs_and_clear_text() {
        let mut events = crate::timeline::synthetic();
        events.truncate(5);
        for (i, event) in events.iter_mut().enumerate() {
            event.seconds = [0, 3, 10, 13, 16][i] * 86_400;
            event.author.name = if i % 2 == 0 {
                b"Alice".to_vec()
            } else {
                b"Bob".to_vec()
            };
            event.author.email = event.author.name.clone();
            event.contributor = None;
            event.changes.truncate(1);
            event.changes[0].path = format!("src/file-{i}.rs");
            event.changes[0].kind = crate::timeline::Kind::Added;
        }
        let options = crate::model::Options {
            seconds_per_day: 2.0,
            max_idle_seconds: 6.0,
            search: crate::layout::Search::FULL,
            ..Default::default()
        };
        let mut sim = super::Source::playback(
            events,
            &options,
            &crate::contributors::Mappings::default(),
            &["Small".to_owned()],
        )
        .unwrap();
        let mut audit = crate::model::occlusion::Audit::default();
        for frame in 0..=crate::model::frames_for(sim.duration(), 60).unwrap() {
            sim.advance_to(frame, 60);
            audit.observe(&sim);
        }
        assert!(audit.maximum_avatar_radius <= 17.0, "{audit:?}");
        assert_eq!(audit.avatar_text_observations, 0, "{audit:?}");
        assert_eq!(audit.parked_avatar_observations, 0, "{audit:?}");
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference to skip_serializing_if"
)]
fn default_order_hold(seconds: &f64) -> bool {
    seconds.to_bits() == f64::from(tile_planner::DEFAULT_ORDER_HOLD_SECONDS).to_bits()
}

fn tile_seconds(value: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|s| (0.0..=86400.0).contains(s))
        .ok_or_else(|| "expected seconds between 0 and 86400 inclusive".to_owned())
}

fn positive_seconds(value: &str) -> Result<f32, String> {
    match value.parse::<f32>() {
        Ok(seconds) if (0.01..=86_400.0).contains(&seconds) => Ok(seconds),
        _ => Err("expected seconds between 0.01 and 86400".to_owned()),
    }
}

fn idle_seconds(value: &str) -> Result<f32, String> {
    let seconds = positive_seconds(value)?;
    if seconds < model::tick_seconds() {
        return Err(
            "idle cap must be at least one simulation tick (1/60 second)".to_owned(),
        );
    }
    Ok(seconds)
}

fn avatar_speed(value: &str) -> Result<f32, String> {
    let speed = positive_seconds(value)?;
    if speed >= 0.1 {
        Ok(speed)
    } else {
        Err("avatar speed must be at least 0.1 world units per second".to_owned())
    }
}

fn avatar_size(value: &str) -> Result<f32, String> {
    between(value, 0.5, 2.0, "avatar scale")
}

fn tile_motion_speed(value: &str) -> Result<f32, String> {
    between(value, 0.25, 2.0, "tile motion speed")
}

fn fragment_speed(value: &str) -> Result<f32, String> {
    let speeds = model::FRAGMENT_SPEEDS;
    between(value, *speeds.start(), *speeds.end(), "fragment speed")
}

fn between(value: &str, low: f32, high: f32, name: &str) -> Result<f32, String> {
    value
        .parse::<f32>()
        .ok()
        .filter(|parsed| (low..=high).contains(parsed))
        .ok_or_else(|| format!("{name} must be between {low} and {high}, inclusive"))
}

fn main() -> std::process::ExitCode {
    termination(run())
}

fn termination(result: anyhow::Result<()>) -> std::process::ExitCode {
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if let Some(usage) = error.downcast_ref::<clap::Error>() {
                eprint!("{}", terminal_escape_layout(&usage.to_string()));
                std::process::ExitCode::from(2)
            } else {
                eprintln!("Error: {}", terminal_escape(&format!("{error:#}")));
                std::process::ExitCode::FAILURE
            }
        }
    }
}

/// Opens the preview window while a worker thread loads and plans `source`.
fn preview(
    mut source: Source,
    theme: theme::ThemeName,
    tile_labels: scene::TileLabels,
    launched: Instant,
) -> anyhow::Result<()> {
    // Outside a repository, fail before a window opens.
    source.repository = source.repositories()?;
    let (progress, updates) = Progress::channel(std::time::Duration::from_millis(50));
    let (selection, selections) = mpsc::channel();
    source.preview_selection = Some(selection);
    let theme = theme.build();
    let worker = std::thread::spawn(move || {
        let (mut simulation, title) = source.load(&progress)?;
        simulation.set_theme(theme);
        Ok((simulation, title))
    });
    scene::preview(
        scene::Loading::new(updates, selections, worker, launched),
        tile_labels,
    )
}

fn run() -> anyhow::Result<()> {
    let launched = Instant::now();
    let cli =
        match Cli::try_parse_from(config::arguments(std::env::args_os().collect())?) {
            Ok(cli) => cli,
            Err(error) if error.use_stderr() => return Err(error.into()),
            Err(error) => {
                print!("{error}");
                return Ok(());
            }
        };
    dispatch(cli, launched)
}

fn dispatch(cli: Cli, launched: Instant) -> anyhow::Result<()> {
    match cli.command {
        Some(Command::LayoutQuality {
            source,
            output,
            treemap,
        }) => {
            let started = std::time::Instant::now();
            let (mut simulation, _) = source.load(&Progress::default())?;
            eprintln!("load_plan_seconds={:.6}", started.elapsed().as_secs_f64());
            let started = std::time::Instant::now();
            let mut writer = std::io::BufWriter::new(std::fs::File::create(output)?);
            serde_json::to_writer(
                &mut writer,
                &serde_json::json!({
                    "schema": 2, "source": source,
                    "history_events": simulation.total(),
                    "duration_seconds": simulation.duration().lossy_secs_f32(), "tick_rate": model::TICK_RATE,
                }),
            )?;
            std::io::Write::write_all(&mut writer, b"\n")?;
            if treemap {
                let hold_ticks = source.tile_motion()?.order_hold_ticks;
                model::treemap::run(&mut simulation, &mut writer, hold_ticks)?;
            } else {
                model::quality::run(&mut simulation, &mut writer)?;
            }
            std::io::Write::flush(&mut writer)?;
            eprintln!(
                "replay_report_seconds={:.6}",
                started.elapsed().as_secs_f64()
            );
        }
        Some(Command::Inspect {
            repository,
            revision,
        }) => {
            let (repo, tip) = history::resolve(&repository, &revision)?;
            let history = history::import_all(&repo, tip)?;
            serde_json::to_writer_pretty(std::io::stdout().lock(), &history)?;
        }
        Some(Command::Preview {
            source,
            theme,
            labels,
        }) => {
            preview(source, theme, labels.tile_labels, launched)?;
        }
        Some(Command::Export {
            theme,
            directory,
            labels,
            source,
            frames,
            fps,
            encoding,
            resolution,
            camera_path: camera_file,
        }) => {
            export::check(&directory)?;
            let camera_path = camera_file
                .as_deref()
                .map(camera_path::CameraPath::read)
                .transpose()?;
            encoding.check(fps, resolution)?;
            let mut loading = export::report::Loading::new(std::time::Instant::now());
            let (mut simulation, title) =
                source.load_reporting(std::time::Duration::from_secs(1), |update| {
                    if let Some(line) =
                        loading.observe(std::time::Instant::now(), update)
                    {
                        eprintln!("{line}");
                    }
                })?;
            simulation.set_theme(theme.build());

            let camera_path =
                camera_path.map(|path| path.bind(&simulation)).transpose()?;
            if let Some(path) = &camera_path {
                path.pose(&simulation, 0, fps)?;
            }
            let encoder = encoding.start(fps, resolution)?;
            export::prepare(&directory)?;
            let (mut app, target) = scene::headless(simulation, title, fps, resolution);
            labels.insert_for_export(&mut app, camera_file.as_deref());
            export::render(
                &directory,
                (app, target),
                frames,
                fps,
                encoder,
                camera_path.as_ref(),
            )?;
        }
        None => Cli::command().print_help()?,
    }
    Ok(())
}

fn gutter_pixels(value: &str) -> Result<f32, String> {
    let pixels: f32 = value.parse().map_err(|_| "gutter must be a number")?;
    if pixels.is_finite() && (0.0..=20.0).contains(&pixels) {
        Ok(pixels)
    } else {
        Err("gutter must be between 0 and 20 pixels".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "renders developer-supplied pinned history with the native exporter"]
    fn warm_render() -> anyhow::Result<()> {
        use super::*;

        anyhow::ensure!(std::env::var_os("CODESTRAND_PACKING_HISTORY").is_some());
        let args: Vec<String> =
            serde_json::from_str(&std::env::var("CODESTRAND_PACKING_ARGUMENTS")?)?;
        let cli = Cli::try_parse_from(args)?;
        let Some(Command::Export {
            theme,
            directory,
            labels,
            source,
            frames,
            fps,
            encoding,
            resolution,
            camera_path,
        }) = cli.command
        else {
            anyhow::bail!("warm render requires export arguments");
        };
        anyhow::ensure!(camera_path.is_none());
        export::check(&directory)?;
        encoding.check(fps, resolution)?;
        let available = model::available_memory(&source.trace)?;
        let (mut simulation, title) = Source::report_loading(
            std::time::Duration::from_secs(2),
            |update| {
                if let Some(update) = update {
                    eprintln!("{update}");
                }
            },
            |progress| source.load_with_memory(progress, available),
        )?;
        simulation.set_theme(theme.build());
        let encoder = encoding.start(fps, resolution)?;
        export::prepare(&directory)?;
        let (mut app, target) = scene::headless(simulation, title, fps, resolution);
        labels.insert_for_export(&mut app, camera_path.as_deref());
        export::render(&directory, (app, target), frames, fps, encoder, None)
    }

    #[test]
    #[ignore = "replays developer-supplied pinned history through native ray planning"]
    fn warm_playback() -> anyhow::Result<()> {
        use super::*;

        anyhow::ensure!(std::env::var_os("CODESTRAND_PACKING_HISTORY").is_some());
        let args: Vec<String> =
            serde_json::from_str(&std::env::var("CODESTRAND_PACKING_ARGUMENTS")?)?;
        let cli = Cli::try_parse_from(args)?;
        let Some(Command::LayoutQuality { source, .. }) = cli.command else {
            anyhow::bail!("warm playback requires layout-quality source arguments");
        };
        let started = Instant::now();
        let available = model::available_memory(&source.trace)?;
        let (mut simulation, _) = Source::report_loading(
            std::time::Duration::from_secs(2),
            |update| {
                if let Some(update) = update {
                    eprintln!("{update}");
                }
            },
            |progress| source.load_with_memory(progress, available),
        )?;
        eprintln!("warm native initial planning {:?}", started.elapsed());
        for frame in 0..18_000 {
            simulation.advance_to(frame, 30);
            simulation.report_order(frame);
        }
        let rays = simulation.audit_visible_rays(18_000)?;
        eprintln!(
            "warm native 18000 ticks rays={rays} elapsed={:?}",
            started.elapsed()
        );
        Ok(())
    }

    #[test]
    #[ignore = "captures or replays developer-supplied layout-quality inputs"]
    fn packing_windows() -> anyhow::Result<()> {
        use super::*;

        if let Some(directory) = std::env::var_os("CODESTRAND_PACKING_REPLAY") {
            let verify = std::env::var_os("CODESTRAND_PACKING_EXPERIMENT").as_deref()
                != Some(std::ffi::OsStr::new("1"));
            return layout::packing::replay(Path::new(&directory), verify);
        }
        let specification = std::env::var("CODESTRAND_PACKING_CAPTURE")?;
        let args: Vec<String> =
            serde_json::from_str(&std::env::var("CODESTRAND_PACKING_ARGUMENTS")?)?;
        let cli = Cli::try_parse_from(args)?;
        anyhow::ensure!(matches!(cli.command, Some(Command::LayoutQuality { .. })));
        layout::packing::capture(Path::new(&specification), || {
            dispatch(cli, Instant::now())
        })
    }

    #[test]
    fn export_inserts_count_labels_only_without_a_camera_path() {
        let args = ["codestrand", "export", "frames", "--tile-labels=counts"];
        for (path, expected) in [
            (None, Some(scene::TileLabels::Counts)),
            (Some("--camera-path=camera.toml"), None),
        ] {
            let cli = Cli::try_parse_from(args.into_iter().chain(path)).unwrap();
            let Some(Command::Export {
                labels,
                camera_path,
                ..
            }) = cli.command
            else {
                panic!("export")
            };
            let mut app = bevy::app::App::new();
            labels.insert_for_export(&mut app, camera_path.as_deref());
            assert_eq!(
                app.world().get_resource::<scene::TileLabels>(),
                expected.as_ref()
            );
        }
    }

    #[test]
    fn layout_quality_rejects_tile_labels() {
        let error = Cli::try_parse_from([
            "codestrand",
            "layout-quality",
            "quality.jsonl",
            "--tile-labels",
            "counts",
        ])
        .err()
        .expect("tile labels require a renderer");
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        assert!(error.to_string().contains("--tile-labels"));
    }

    #[test]
    fn date_cli_rejects_positions_and_invalid_dates() {
        for command in [
            vec!["preview"],
            vec!["export", "frames"],
            vec!["layout-quality", "quality.jsonl"],
        ] {
            let args = [vec!["codestrand"], command].concat();
            for value in ["2026/05/01", "2026-5-01", "2026-02-30", "today"] {
                let error = Cli::try_parse_from(
                    [args.clone(), vec!["--start-date", value]].concat(),
                )
                .err()
                .expect("invalid date");
                assert!(error.to_string().contains("YYYY-MM-DD"));
            }
            let error = Cli::try_parse_from(
                [
                    args.clone(),
                    vec!["--start-date", "2026-05-01", "--start", "0"],
                ]
                .concat(),
            )
            .err()
            .expect("removed positional option");
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
            assert!(error.to_string().contains("--start"));
            assert!(
                Cli::try_parse_from(
                    [args, vec!["--start-date", "2026-05-01"]].concat(),
                )
                .is_ok()
            );
        }
    }

    #[test]
    fn preview_suggests_an_inclusive_start_for_single_and_merged_histories() {
        let cli = Cli::try_parse_from(["codestrand", "preview"]).unwrap();
        let Some(Command::Preview { mut source, .. }) = cli.command else {
            panic!("preview")
        };
        let midnight = start_date("2023-02-08").unwrap();
        let times: Vec<_> = (midnight..midnight + 999).collect();
        let single = [&[midnight - 1, midnight][..], &times].concat();
        let merged = repositories::merge_by(
            vec![vec![midnight - 1, midnight], times],
            |&seconds| seconds,
        );
        for history in [single, merged] {
            let date = source
                .suggest_preview_start(history.iter().copied())
                .unwrap();
            assert_eq!(date, "2023-02-08");
            source.start_date = Some(start_date(&date).unwrap());
            let selected = source.resolve_range(&history).unwrap();
            assert_eq!(selected, 1..1_001);
            assert_eq!(history[selected.start], midnight);
            source.start_date = None;
        }
    }

    #[test]
    fn preview_omits_a_start_that_would_not_shorten_the_selection() {
        let cli = Cli::try_parse_from(["codestrand", "preview"]).unwrap();
        let Some(Command::Preview { mut source, .. }) = cli.command else {
            panic!("preview")
        };
        let midnight = start_date("2023-02-08").unwrap();
        let short = vec![midnight; 1_000];
        let same_day = vec![midnight; 1_001];
        assert_eq!(source.suggest_preview_start(short.iter().copied()), None);
        assert_eq!(source.suggest_preview_start(same_day.iter().copied()), None);

        let long = [&[midnight - 1][..], &short].concat();
        for start in [midnight, midnight + 86_400] {
            source.start_date = Some(start);
            assert_eq!(source.suggest_preview_start(long.iter().copied()), None);
        }
    }

    #[test]
    fn preview_keeps_the_recent_suffix_when_commit_dates_run_backwards() {
        let cli = Cli::try_parse_from(["codestrand", "preview"]).unwrap();
        let Some(Command::Preview { mut source, .. }) = cli.command else {
            panic!("preview")
        };
        let midnight = start_date("2023-02-08").unwrap();
        let mut history = vec![midnight - 60, midnight, midnight - 1];
        history.extend(midnight + 1..midnight + 1_000);
        let date = source
            .suggest_preview_start(history.iter().copied())
            .unwrap();
        assert_eq!(date, "2023-02-08");
        source.start_date = Some(start_date(&date).unwrap());
        assert_eq!(source.resolve_range(&history).unwrap(), 1..1_002);
    }

    #[test]
    fn preview_chooses_the_closest_suffix_after_an_early_date_spike() {
        let cli = Cli::try_parse_from(["codestrand", "preview"]).unwrap();
        let Some(Command::Preview { mut source, .. }) = cli.command else {
            panic!("preview")
        };
        let midnight = start_date("2023-02-08").unwrap();
        let mut history = vec![midnight - 1, midnight];
        history.extend(std::iter::repeat_n(midnight - 1, 2_001));
        history.extend(std::iter::repeat_n(midnight + 86_400, 999));

        let date = source
            .suggest_preview_start(history.iter().copied())
            .unwrap();
        assert_eq!(date, "2023-02-09");
        source.start_date = Some(start_date(&date).unwrap());
        assert_eq!(source.resolve_range(&history).unwrap().len(), 999);
    }

    #[test]
    fn start_date_resolves_boundaries_in_single_and_merged_history_order() {
        let cli = Cli::try_parse_from([
            "codestrand",
            "preview",
            "--start-date",
            "2026-05-02",
        ])
        .unwrap();
        let Some(Command::Preview { mut source, .. }) = cli.command else {
            panic!("preview")
        };
        let midnight = start_date("2026-05-02").unwrap();
        let event = |seconds| {
            let mut event = timeline::synthetic().remove(0);
            event.seconds = seconds;
            event
        };
        for histories in [
            vec![vec![
                event(midnight - 1),
                event(midnight),
                event(midnight + 86_400),
            ]],
            vec![
                vec![event(midnight - 1), event(midnight + 86_400)],
                vec![event(midnight)],
            ],
        ] {
            let events = repositories::merge(histories);
            for (date, expected) in
                [("2026-05-01", 0), ("2026-05-02", 1), ("2026-05-03", 2)]
            {
                source.start_date = Some(start_date(date).unwrap());
                assert_eq!(
                    source.resolve_range(&seconds(&events)).unwrap().start,
                    expected
                );
            }
            source.start_date = Some(start_date("2026-05-04").unwrap());
            assert!(
                source
                    .resolve_range(&seconds(&events))
                    .unwrap_err()
                    .to_string()
                    .contains("inclusive date range 2026-05-04 through end of history contains no commits; last commit date is 2026-05-03 UTC")
            );
        }
        source.start_date = Some(midnight);
        assert_eq!(
            source
                .resolve_range(&seconds(&[event(midnight - 1), event(midnight + 1)]))
                .unwrap()
                .start,
            1
        );
        let reversed = vec![event(midnight + 1), event(midnight - 1)];
        assert_eq!(source.resolve_range(&seconds(&reversed)).unwrap().start, 0);
        let merged = repositories::merge(vec![reversed, vec![event(midnight - 2)]]);
        assert_eq!(source.resolve_range(&seconds(&merged)).unwrap().start, 1);
    }

    #[test]
    fn planner_memory_cap_is_optional() {
        for command in [vec!["preview"], vec!["export", "frames"]] {
            let cli =
                Cli::try_parse_from([vec!["codestrand"], command].concat()).unwrap();
            let (Command::Preview { source, .. } | Command::Export { source, .. }) =
                cli.command.unwrap()
            else {
                panic!("expected playback command");
            };
            assert_eq!(source.max_memory, None);
        }
    }

    #[test]
    fn advanced_budgets_accept_inclusive_limits_and_reject_invalid_values() {
        for (option, valid, invalid) in [
            (
                "--max-planning-time",
                ["0.01", "86400"],
                ["0", "86401", "NaN"],
            ),
            ("--max-memory", ["1", "1048576"], ["0", "1048577", "-1"]),
        ] {
            for command in [vec!["preview"], vec!["export", "frames"]] {
                for value in valid {
                    let args =
                        [vec!["codestrand"], command.clone(), vec![option, value]]
                            .concat();
                    assert!(Cli::try_parse_from(args).is_ok(), "{option}={value}");
                }
                for value in invalid {
                    let args =
                        [vec!["codestrand"], command.clone(), vec![option, value]]
                            .concat();
                    assert!(Cli::try_parse_from(args).is_err(), "{option}={value}");
                }
            }
        }
    }
    #[test]
    fn diff_reveal_uses_the_same_fixed_distance_in_preview_and_export() {
        for command in [vec!["preview"], vec!["export", "frames"]] {
            let args = [vec!["codestrand"], command].concat();
            assert!(
                Cli::try_parse_from(
                    [args.clone(), vec!["--diff-text-distance", "4"]].concat()
                )
                .is_err()
            );
            let cli =
                Cli::try_parse_from([args, vec!["--test-input", "synthetic"]].concat())
                    .unwrap();
            let (Command::Preview { source, .. } | Command::Export { source, .. }) =
                cli.command.unwrap()
            else {
                panic!("playback command")
            };
            let (simulation, _) = source.load(&Progress::default()).unwrap();
            assert_eq!(simulation.diff_text_distance, 1.0);
        }
    }

    #[test]
    fn pacing_flags_reach_the_loaded_schedule() {
        let cli = Cli::try_parse_from([
            "codestrand",
            "preview",
            "--seconds-per-day",
            "2",
            "--max-idle-seconds",
            "5",
            "--test-input",
            "synthetic",
        ])
        .unwrap();
        let Some(Command::Preview { source, .. }) = cli.command else {
            panic!("preview")
        };
        let (simulation, _) =
            source.load(&crate::progress::Progress::default()).unwrap();
        let starts = |rate, idle| {
            model::schedule::Schedule::new(&timeline::synthetic(), rate, idle).starts
        };
        assert_eq!(simulation.scheduled_starts(), starts(2.0, 5.0));
        assert_ne!(starts(2.0, 5.0), starts(1.0, 5.0));
        assert_ne!(starts(2.0, 5.0), starts(2.0, 1.0));
    }

    #[test]
    fn export_planning_reports_every_stage_and_plans_the_same_playback() {
        let places = |simulation: &model::Simulation| -> Vec<_> {
            simulation
                .avatars()
                .iter()
                .map(|avatar| (avatar.position, avatar.presence))
                .collect()
        };
        let (finished, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            for window in [None, Some(2.0)] {
                let cli = Cli::try_parse_from([
                    "codestrand",
                    "export",
                    "unused",
                    "--test-input",
                    "synthetic",
                ])
                .unwrap();
                let Some(Command::Export { mut source, .. }) = cli.command else {
                    panic!("export")
                };
                source.window_override = window.map(WindowOverride::Seconds);
                let mut lines = Vec::new();
                let (mut reported, title) = source
                    .load_reporting(std::time::Duration::ZERO, |update| {
                        lines.extend(update.map(|update| update.to_string()));
                    })
                    .unwrap();
                for stage in [
                    "planning directories 0%",
                    "replaying layout 0%",
                    "planning travel 0%",
                    "planning travel 100%",
                ] {
                    let line = format!("Planning: {stage}");
                    assert!(lines.contains(&line), "missing {line:?}");
                }
                assert_eq!(reported.planning_complete(), window.is_none());

                let (mut quiet, quiet_title) =
                    source.load(&crate::progress::Progress::default()).unwrap();
                assert_eq!(title, quiet_title);
                for frame in [0, 90, 300, 600] {
                    reported.prepare_frame(frame, 60, true).unwrap();
                    quiet.prepare_frame(frame, 60, true).unwrap();
                    reported.advance_to(frame, 60);
                    quiet.advance_to(frame, 60);
                    assert_eq!(reported.commit(), quiet.commit());
                    assert_eq!(reported.beams().len(), quiet.beams().len());
                    assert_eq!(places(&reported), places(&quiet));
                }
            }
            finished.send(()).unwrap();
        });
        completion
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect(
                "export progress must return while later windows are still planned",
            );
        worker.join().unwrap();
    }

    #[test]
    fn gutter_accepts_zero_and_rejects_nonfinite_or_out_of_range_values() {
        for value in ["0", "4", "20"] {
            assert!(super::gutter_pixels(value).is_ok());
        }
        for value in ["-1", "21", "NaN", "inf", "bad"] {
            assert!(super::gutter_pixels(value).is_err());
        }
    }

    use super::*;

    #[test]
    fn video_cli_requires_video_for_encoder_options() {
        for option in ["--ffmpeg=somewhere", "--ffmpeg-arg=-crf"] {
            assert!(
                Cli::try_parse_from(["codestrand", "export", "frames", option])
                    .is_err()
            );
            assert!(
                Cli::try_parse_from([
                    "codestrand",
                    "export",
                    "frames",
                    "--video=out.mp4",
                    option,
                ])
                .is_ok()
            );
        }
        assert!(
            Cli::try_parse_from([
                "codestrand",
                "export",
                "frames",
                "--video=out.mp4",
                "--ffmpeg-arg=-c:v",
                "--ffmpeg-arg=ffv1",
            ])
            .is_ok()
        );
    }

    #[test]
    fn heat_half_life_is_shared_by_preview_and_export_and_rejects_invalid_values() {
        for command in [vec!["preview"], vec!["export", "frames"]] {
            for value in ["0", "-1", "NaN", "inf", "86401"] {
                let mut args = vec!["codestrand"];
                args.extend(command.clone());
                args.extend(["--heat-half-life", value]);
                assert!(Cli::try_parse_from(args).is_err());
            }
            let mut args = vec!["codestrand"];
            args.extend(command);
            args.extend(["--heat-half-life", "2"]);
            let cli = Cli::try_parse_from(args).unwrap();
            let (Command::Preview { source, .. } | Command::Export { source, .. }) =
                cli.command.unwrap()
            else {
                panic!("playback command")
            };
            assert_eq!(source.heat_half_life, 2.0);
        }
    }

    #[test]
    fn fragment_speed_is_shared_by_preview_and_export_within_inclusive_bounds() {
        for command in [vec!["preview"], vec!["export", "frames"]] {
            for (value, expected) in
                [(None, 1.0), (Some("0.25"), 0.25), (Some("2"), 2.0)]
            {
                let mut args = vec!["codestrand"];
                args.extend(command.clone());
                args.extend(
                    value
                        .map(|value| ["--fragment-speed", value])
                        .into_iter()
                        .flatten(),
                );
                let cli = Cli::try_parse_from(args).unwrap();
                let (Command::Preview { source, .. } | Command::Export { source, .. }) =
                    cli.command.unwrap()
                else {
                    panic!("playback command")
                };
                assert_eq!(source.fragment_speed, expected);
            }
        }
        for value in ["0", "0.24", "2.01", "NaN", "inf"] {
            assert_eq!(
                fragment_speed(value).unwrap_err(),
                "fragment speed must be between 0.25 and 2, inclusive"
            );
        }
    }

    #[test]
    fn cli_combines_repeated_repositories_and_a_manifest() {
        let cli = Cli::try_parse_from([
            "codestrand",
            "preview",
            "--repository",
            "first",
            "--repository",
            "second",
            "--repositories-file",
            "repos.toml",
            "--repository-boundary",
            "glass",
        ])
        .unwrap();
        let Some(Command::Preview { source, .. }) = cli.command else {
            panic!("preview")
        };
        assert_eq!(
            source.repository,
            [PathBuf::from("first"), PathBuf::from("second")]
        );
        assert_eq!(source.repositories_file, Some(PathBuf::from("repos.toml")));
        assert!(matches!(
            source.repository_boundary,
            repositories::Boundary::Glass
        ));
    }

    #[test]
    fn cli_selects_registered_themes_for_preview_and_export() {
        use theme::ThemeName;
        for (name, expected) in [
            ("neon", ThemeName::Neon),
            ("phosphor", ThemeName::Phosphor),
            ("outrun", ThemeName::Outrun),
            ("blueprint", ThemeName::Blueprint),
            ("retro-desktop", ThemeName::RetroDesktop),
            ("atlas", ThemeName::Atlas),
            ("forge", ThemeName::Forge),
        ] {
            let cli = Cli::try_parse_from(["codestrand", "preview", "--theme", name])
                .unwrap();
            let Some(Command::Preview { theme, .. }) = cli.command else {
                panic!("preview")
            };
            assert_eq!(theme, expected);
            assert_eq!(theme.build().name, theme);
            let cli = Cli::try_parse_from([
                "codestrand",
                "export",
                "frames",
                "--theme",
                name,
            ])
            .unwrap();
            let Some(Command::Export {
                theme: exported, ..
            }) = cli.command
            else {
                panic!("export")
            };
            assert_eq!(theme, exported);
        }
        for command in [
            vec!["codestrand", "preview", "--theme", "unknown"],
            vec!["codestrand", "export", "frames", "--theme", "unknown"],
        ] {
            assert!(Cli::try_parse_from(command).is_err());
        }
        let cli = Cli::try_parse_from(["codestrand", "preview"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Preview {
                theme: theme::ThemeName::Neon,
                ..
            })
        ));
    }

    #[test]
    fn minimum_idle_cap_is_accepted_by_cli() {
        let cap = model::tick_seconds().to_string();
        assert!(
            Cli::try_parse_from(["codestrand", "preview", "--max-idle-seconds", &cap])
                .is_ok()
        );
    }

    #[test]
    fn window_length_is_not_a_cli_option() {
        assert!(
            Cli::try_parse_from([
                "codestrand",
                "preview",
                "--travel-window-seconds",
                "15"
            ])
            .is_err()
        );
    }

    #[test]
    fn frame_count_uses_the_supported_frame_index_range() {
        for value in ["2", "1000001", "4294967295"] {
            assert!(
                Cli::try_parse_from([
                    "codestrand",
                    "export",
                    "unused",
                    "--frames",
                    value
                ])
                .is_ok()
            );
        }
        for value in ["0", "1", "4294967296"] {
            assert!(
                Cli::try_parse_from([
                    "codestrand",
                    "export",
                    "unused",
                    "--frames",
                    value
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn avatar_scale_defaults_to_two_and_accepts_the_original_size() {
        for (flags, expected) in [(vec![], 2.0), (vec!["--avatar-scale", "1"], 1.0)] {
            let cli =
                Cli::try_parse_from([vec!["codestrand", "preview"], flags].concat())
                    .unwrap();
            let Some(Command::Preview { source, .. }) = cli.command else {
                panic!("preview")
            };
            assert_eq!(source.avatar_scale, expected);
        }
        for value in ["0", "-1", "NaN", "inf", "2.1"] {
            assert!(avatar_size(value).is_err());
        }
    }

    #[test]
    fn cli_accepts_walking_contributors_and_bots_without_numeric_budgets() {
        let cli = Cli::try_parse_from([
            "codestrand",
            "preview",
            "--contributor-travel",
            "walk",
            "--bot-travel",
            "walk",
        ])
        .unwrap();
        let Some(Command::Preview { source, .. }) = cli.command else {
            panic!("preview")
        };
        assert_eq!(source.contributor_travel.cap(), model::TravelCap::None);
        assert_eq!(source.bot_travel, model::BotTravel::Walk);
        for value in ["0.4", "none", "NaN", "inf", "-1", "3601", "unlimited"] {
            assert!(
                Cli::try_parse_from(["codestrand", "preview", "--travel-cap", value])
                    .is_err()
            );
            assert!(
                Cli::try_parse_from([
                    "codestrand",
                    "preview",
                    "--contributor-travel",
                    value
                ])
                .is_err()
            );
        }
        assert_eq!(
            ContributorTravel::Auto.cap(),
            model::TravelCap::Seconds(0.4)
        );
    }

    #[test]
    fn inclusive_date_ranges_keep_both_days_and_reject_empty_or_reversed_ranges() {
        let day = start_date("2026-05-02").unwrap();
        let events: Vec<_> = [-1, 0, 86_399, 86_400, 172_800]
            .map(|offset| {
                let mut event = timeline::synthetic().remove(0);
                event.seconds = day + offset;
                event
            })
            .into();
        for (start, end, expected) in [
            ("2026-05-02", "2026-05-02", Some(1..3)),
            ("2026-05-02", "2026-05-03", Some(1..4)),
            ("2026-05-03", "2026-05-02", None),
            ("2026-05-05", "2026-05-06", None),
        ] {
            let cli = Cli::try_parse_from([
                "codestrand",
                "preview",
                "--start-date",
                start,
                "--end-date",
                end,
            ])
            .unwrap();
            let Some(Command::Preview { source, .. }) = cli.command else {
                panic!("preview")
            };
            let actual = source.resolve_range(&seconds(&events));
            if let Some(expected) = expected {
                assert_eq!(actual.unwrap(), expected);
            } else {
                let error = actual.unwrap_err().to_string();
                assert!(error.contains(start) && error.contains(end), "{error}");
            }
        }
    }
}
