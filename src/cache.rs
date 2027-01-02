use std::{
    ffi::OsString,
    fs,
    io::{self, BufWriter, Read, Write},
    path::Component,
    path::{Path, PathBuf},
};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};

use crate::{history, timeline};

#[cfg(test)]
pub(super) fn test_directory() -> io::Result<tempfile::TempDir> {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)
}

pub(super) struct ConfinedFile {
    directory: Dir,
    name: OsString,
}

impl ConfinedFile {
    pub(super) fn at(path: &Path, create: bool) -> io::Result<Self> {
        let absolute = std::path::absolute(path)?;
        let mut anchor = PathBuf::new();
        let mut parts = Vec::new();
        for component in absolute.components() {
            match component {
                Component::Prefix(prefix) => {
                    #[cfg(windows)]
                    if !matches!(
                        prefix.kind(),
                        std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
                    ) {
                        return Err(io::Error::other(
                            "network and device paths are not allowed",
                        ));
                    }
                    anchor.push(prefix.as_os_str());
                }
                Component::RootDir => anchor.push(component.as_os_str()),
                Component::Normal(part) => parts.push(part.to_owned()),
                Component::CurDir => (),
                Component::ParentDir => {
                    return Err(io::Error::other("parent traversal is not allowed"));
                }
            }
        }
        let name = parts
            .pop()
            .ok_or_else(|| io::Error::other("expected a file path"))?;
        let mut directory =
            Dir::open_ambient_dir(anchor, cap_std::ambient_authority())?;
        for part in parts {
            if create {
                match directory.create_dir(&part) {
                    Ok(()) => (),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(error) => return Err(error),
                }
            }
            directory = directory.open_dir_nofollow(part)?;
        }
        Ok(Self { directory, name })
    }

    pub(super) fn open(&self) -> io::Result<fs::File> {
        let file = self.directory.open_with(
            &self.name,
            OpenOptions::new()
                .read(true)
                .follow(FollowSymlinks::No)
                .nonblock(true),
        )?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        Ok(file.into_std())
    }

    pub(super) fn write(
        &self,
        write: impl FnOnce(&mut cap_std::fs::File) -> io::Result<()>,
    ) -> io::Result<()> {
        static NEXT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let temporary = format!(
            ".codestrand-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let mut file = self.directory.open_with(
            &temporary,
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .follow(FollowSymlinks::No),
        )?;
        let result = write(&mut file).and_then(|()| file.flush());
        drop(file);
        let result = result.and_then(|()| {
            self.directory
                .rename(&temporary, &self.directory, &self.name)
        });
        if result.is_err() {
            let _ = self.directory.remove_file(&temporary);
        }
        result
    }
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    tip: String,
    /// Links settled into the boundary event; each repository caches one range.
    skip: usize,
    /// Links read, oldest first; `None` reads through the tip.
    end: Option<usize>,
    events: Vec<timeline::Event>,
}

const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;

struct SnapshotWriter<W> {
    inner: W,
    remaining: u64,
}

impl<W: Write> Write for SnapshotWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::other("snapshot byte limit reached"));
        }
        let written = self.inner.write(bytes)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn valid_snapshot(snapshot: &Snapshot, tip: &str, skip: usize) -> bool {
    let oid = |value: &str| {
        value.len() == 40
            && value
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    };
    if snapshot.version != timeline::CACHE_VERSION
        || snapshot.tip != tip
        || snapshot.skip != skip
        || !oid(&snapshot.tip)
        || snapshot.events.len() > 1_000_000
    {
        return false;
    }
    let mut changes = 0usize;
    let mut commits = std::collections::HashSet::new();
    for (index, event) in snapshot.events.iter().enumerate() {
        let boundary = index == 0 && skip > 0;
        if !oid(&event.commit)
            || !commits.insert(&event.commit)
            || event.author.name.len() > 4096
            || event.author.email.len() > 4096
            || event.co_authors.len() > timeline::MAX_CO_AUTHORS
            || event.co_authors.iter().any(|identity| {
                identity.email.is_empty()
                    || identity.email.len() > timeline::MAX_IDENTITY_BYTES
                    || identity.name.len() > timeline::MAX_IDENTITY_BYTES
            })
            || !(-62_135_596_800..=253_402_300_799).contains(&event.seconds)
        {
            return false;
        }
        changes = changes.saturating_add(event.changes.len());
        if changes > 2_000_000 || (event.changes.is_empty() && !boundary) {
            return false;
        }
        let mut samples = 0usize;
        let path = |path: &str| {
            !path.is_empty()
                && path.len() <= 16_384
                && !path.starts_with('/')
                && !path.split('/').any(|part| part == ".." || part.is_empty())
        };
        for change in &event.changes {
            if !path(&change.path)
                || matches!(&change.kind, timeline::Kind::Moved { from } if !path(from))
                || change.samples.len() > crate::diff_samples::PER_FILE
                || u64::from(change.insertions) + u64::from(change.removals)
                    > 20_000_000
                || (crate::diff_samples::sensitive_path(change.path.as_bytes())
                    && !change.samples.is_empty())
            {
                return false;
            }
            samples += change.samples.len();
            for sample in &change.samples {
                let mut checked = Vec::new();
                crate::diff_samples::consider(
                    &mut checked,
                    sample.text.as_bytes(),
                    sample.added,
                );
                if checked.as_slice() != std::slice::from_ref(sample) {
                    return false;
                }
            }
        }
        if samples > crate::diff_samples::PER_COMMIT {
            return false;
        }
    }
    true
}

pub(super) fn root() -> Option<PathBuf> {
    dirs::cache_dir().map(|path| path.join("codestrand"))
}

#[cfg(test)]
pub(super) fn load_whole(
    path: &Path,
    revision: &str,
    cache_root: Option<&Path>,
) -> Result<Vec<timeline::Event>, history::Error> {
    let (repo, tip) = history::resolve(path, revision)?;
    load_range(&repo, tip, None, None, cache_root, |_| {}, |_, _| {})
}

/// Loads the events of the links in `range`, led by a boundary event when it skips any;
/// `None` loads the whole history without scanning first. `end_date` only bounds the
/// start dates a budget refusal suggests.
pub(super) fn load_range(
    repo: &gix::Repository,
    tip: gix::ObjectId,
    range: Option<(&[history::Link], &std::ops::Range<usize>)>,
    end_date: Option<i64>,
    cache_root: Option<&Path>,
    scanned_links: impl FnOnce(&mut [history::Link]),
    report: impl FnMut(usize, usize),
) -> Result<Vec<timeline::Event>, history::Error> {
    let skip = range.map_or(0, |(_, range)| range.start);
    let end =
        range.and_then(|(links, range)| (range.end < links.len()).then_some(range.end));
    let entry = cache_root
        .filter(|_| repo.objects.store_ref().replacements().next().is_none())
        .and_then(|root| entry_path(root, repo));
    let tip_text = tip.to_string();
    if let Some(events) = entry
        .as_deref()
        .and_then(|path| read(path, &tip_text, skip, end))
    {
        return Ok(events);
    }
    let mut scanned;
    let links = if let Some((links, range)) = range {
        &links[..range.end]
    } else {
        scanned = history::links(repo, tip)?;
        scanned_links(&mut scanned);
        &scanned
    };
    let history = history::import(repo, tip, links, skip, end_date, report)?;
    let snapshot = Snapshot {
        version: timeline::CACHE_VERSION,
        tip: tip_text,
        skip,
        end,
        events: timeline::from_history(&history),
    };
    if let Some(path) = entry {
        let _ = store(&path, &snapshot);
    }
    Ok(snapshot.events)
}

fn entry_path(root: &Path, repo: &gix::Repository) -> Option<PathBuf> {
    let canonical = repo.common_dir().canonicalize().ok()?;
    let mut hash = gix::hash::hasher(gix::hash::Kind::Sha1);
    hash.update(canonical.as_os_str().as_encoded_bytes());
    let namespace = hash.try_finalize().ok()?.to_string();
    Some(root.join(namespace).join("timeline.json"))
}

fn read(
    path: &Path,
    tip: &str,
    skip: usize,
    end: Option<usize>,
) -> Option<Vec<timeline::Event>> {
    let file = ConfinedFile::at(path, false).ok()?.open().ok()?;
    if file.metadata().ok()?.len() > MAX_SNAPSHOT_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_SNAPSHOT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SNAPSHOT_BYTES {
        return None;
    }
    let snapshot: Snapshot = serde_json::from_slice(&bytes).ok()?;
    (valid_snapshot(&snapshot, tip, skip)
        && snapshot.end == end
        && serde_json::to_vec(&snapshot).ok()? == bytes)
        .then_some(snapshot.events)
}

#[cfg(test)]
pub(crate) fn read_pinned(path: &Path, tip: &str) -> Option<Vec<timeline::Event>> {
    read(path, tip, 0, None)
}

fn store(path: &Path, snapshot: &Snapshot) -> Option<()> {
    ConfinedFile::at(path, true)
        .ok()?
        .write(|file| {
            let mut writer = SnapshotWriter {
                inner: BufWriter::new(file),
                remaining: MAX_SNAPSHOT_BYTES,
            };
            serde_json::to_writer(&mut writer, snapshot)?;
            writer.flush()
        })
        .ok()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use clap::Parser;

    use super::*;

    fn load(
        path: &Path,
        revision: &str,
        cache_root: Option<&Path>,
    ) -> Result<Vec<timeline::Event>, history::Error> {
        load_whole(path, revision, cache_root)
    }

    pub(crate) fn directory_link(target: &Path, link: &Path) {
        #[cfg(windows)]
        assert!(
            Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap()
                .status
                .success()
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn linked_cache_namespace_cannot_redirect_reads_or_writes() {
        let repo = fixture();
        let root = crate::cache::test_directory().unwrap();
        let outside = crate::cache::test_directory().unwrap();
        let path = entry(root.path(), repo.path());
        directory_link(outside.path(), path.parent().unwrap());
        load(repo.path(), "HEAD", Some(root.path())).unwrap();
        assert!(!outside.path().join("timeline.json").exists());
        let events = load(repo.path(), "HEAD", None).unwrap();
        fs::write(
            outside.path().join("timeline.json"),
            serde_json::to_vec(&Snapshot {
                version: timeline::CACHE_VERSION,
                tip: git(repo.path(), &["rev-parse", "HEAD"]),
                skip: 0,
                end: None,
                events,
            })
            .unwrap(),
        )
        .unwrap();
        remove_blob(repo.path());
        assert!(load(repo.path(), "HEAD", Some(root.path())).is_err());
    }

    #[test]
    fn cache_root_and_ancestors_reject_directory_links() {
        let scratch = crate::cache::test_directory().unwrap();
        let outside = crate::cache::test_directory().unwrap();
        directory_link(outside.path(), &scratch.path().join("linked"));
        for suffix in ["file.json", "nested/file.json"] {
            let path = scratch.path().join("linked").join(suffix);
            assert!(ConfinedFile::at(&path, true).is_err());
            assert!(ConfinedFile::at(&path, false).is_err());
        }
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn padded_and_forged_snapshots_are_cache_misses() {
        let repo = fixture();
        let root = crate::cache::test_directory().unwrap();
        let expected = load(repo.path(), "HEAD", Some(root.path())).unwrap();
        let path = entry(root.path(), repo.path());
        let original = fs::read(&path).unwrap();
        let mut forged: serde_json::Value = serde_json::from_slice(&original).unwrap();
        forged["events"][0]["commit"] = "=FORGED(),extra".into();
        let mut padded = vec![b' '; 2 * 1024 * 1024];
        padded.extend(serde_json::to_vec(&forged).unwrap());
        fs::write(&path, padded).unwrap();
        assert_eq!(
            load(repo.path(), "HEAD", Some(root.path())).unwrap(),
            expected
        );
        fs::write(&path, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert_eq!(
            load(repo.path(), "HEAD", Some(root.path())).unwrap(),
            expected
        );
    }

    #[test]
    fn oversized_snapshot_is_rebuilt_without_reading_the_padding() {
        let repo = fixture();
        let root = crate::cache::test_directory().unwrap();
        let expected = load(repo.path(), "HEAD", Some(root.path())).unwrap();
        let path = entry(root.path(), repo.path());
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_SNAPSHOT_BYTES + 1)
            .unwrap();
        assert_eq!(
            load(repo.path(), "HEAD", Some(root.path())).unwrap(),
            expected
        );
        assert!(fs::metadata(path).unwrap().len() < MAX_SNAPSHOT_BYTES);
    }

    #[test]
    fn skipped_line_detail_round_trips_through_snapshot_validation() {
        let repo = fixture();
        let root = crate::cache::test_directory().unwrap();
        load(repo.path(), "HEAD", Some(root.path())).unwrap();
        let path = entry(root.path(), repo.path());
        let mut snapshot: Snapshot =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let change = &mut snapshot.events[0].changes[0];
        change.insertions = 0;
        change.removals = 0;
        change.samples.clear();
        assert!(valid_snapshot(&snapshot, &snapshot.tip, 0));
        store(&path, &snapshot).unwrap();
        assert_eq!(
            read(&path, &snapshot.tip, 0, None).unwrap(),
            snapshot.events
        );
    }

    #[test]
    fn snapshot_domains_and_lengths_are_validated() {
        let repo = fixture();
        let root = crate::cache::test_directory().unwrap();
        load(repo.path(), "HEAD", Some(root.path())).unwrap();
        let path = entry(root.path(), repo.path());
        let bytes = fs::read(path).unwrap();
        let snapshot: Snapshot = serde_json::from_slice(&bytes).unwrap();
        let tip = snapshot.tip.clone();
        assert!(valid_snapshot(&snapshot, &tip, 0));
        for (pointer, invalid) in [
            ("/version", serde_json::json!(0)),
            ("/tip", serde_json::json!("0".repeat(40))),
            ("/events/0/commit", serde_json::json!("=FORGED(),extra")),
            ("/events/0/seconds", serde_json::json!(i64::MAX)),
            ("/events/0/changes/0/path", serde_json::json!("../outside")),
            (
                "/events/0/changes/0/insertions",
                serde_json::json!(u32::MAX),
            ),
            (
                "/events/0/changes/0/path",
                serde_json::json!("x".repeat(16_385)),
            ),
        ] {
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            *value.pointer_mut(pointer).unwrap() = invalid;
            assert!(
                !valid_snapshot(&serde_json::from_value(value).unwrap(), &tip, 0),
                "{pointer}"
            );
        }
        let identity = |name: usize, email: usize| serde_json::json!({"name": vec![b'n'; name], "email": vec![b'e'; email]});
        for (co_authors, valid) in [
            (vec![identity(1, 1); timeline::MAX_CO_AUTHORS], true),
            (vec![identity(1, 1); timeline::MAX_CO_AUTHORS + 1], false),
            (vec![identity(1, 0)], false),
            (vec![identity(timeline::MAX_IDENTITY_BYTES + 1, 1)], false),
            (vec![identity(1, timeline::MAX_IDENTITY_BYTES + 1)], false),
        ] {
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value["events"][0]["co_authors"] = co_authors.into();
            let snapshot = serde_json::from_value(value).unwrap();
            assert_eq!(valid_snapshot(&snapshot, &tip, 0), valid);
        }
    }

    fn git(path: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        for (key, _) in std::env::vars_os()
            .filter(|(key, _)| key.to_string_lossy().starts_with("GIT_"))
        {
            command.env_remove(key);
        }
        let output = command
            .arg("-C")
            .arg(path)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_AUTHOR_NAME", "Author")
            .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
            .env("GIT_COMMITTER_NAME", "Author")
            .env("GIT_COMMITTER_EMAIL", "author@example.invalid")
            .output()
            .expect("Git can start");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("fixture Git output is UTF-8")
            .trim()
            .to_owned()
    }

    fn fixture() -> tempfile::TempDir {
        let scratch = empty_fixture();
        commit(scratch.path(), "first\n");
        scratch
    }

    fn empty_fixture() -> tempfile::TempDir {
        let scratch =
            crate::cache::test_directory().expect("temporary directory is available");
        git(scratch.path(), &["init", "--initial-branch=main"]);
        git(scratch.path(), &["config", "commit.gpgsign", "false"]);
        git(
            scratch.path(),
            &["config", "core.hooksPath", "unused-hooks"],
        );
        scratch
    }

    fn commit(path: &Path, text: &str) {
        fs::write(path.join("file.txt"), text).expect("fixture is writable");
        git(path, &["add", "file.txt"]);
        git(path, &["commit", "-m", "fixture"]);
    }

    fn dated_commit(path: &Path, date: &str, change: &[&str]) {
        git(path, change);
        git(
            path,
            &["commit", "--allow-empty", "-m", date, "--date", date],
        );
    }

    /// Commit order with out-of-order author dates, an empty commit, and a rename as the
    /// first commit on or after 2026-05-03.
    fn dated_fixture(name: &str) -> tempfile::TempDir {
        let repo = empty_fixture();
        let path = repo.path();
        fs::write(path.join(format!("{name}.txt")), "a\n").unwrap();
        dated_commit(path, "2026-05-01T12:00:00Z", &["add", "."]);
        dated_commit(path, "2026-05-02T12:00:00Z", &["status"]);
        fs::create_dir(path.join("moved")).unwrap();
        dated_commit(
            path,
            "2026-05-04T12:00:00Z",
            &["mv", &format!("{name}.txt"), "moved/"],
        );
        commit(path, "edited out of order\n");
        git(
            path,
            &[
                "commit",
                "--amend",
                "-m",
                "edit",
                "--date",
                "2026-05-03T12:00:00Z",
            ],
        );
        fs::write(path.join("late.txt"), "late\n").unwrap();
        dated_commit(path, "2026-05-06T12:00:00Z", &["add", "late.txt"]);
        repo
    }

    fn present(events: &[timeline::Event]) -> std::collections::BTreeSet<String> {
        let mut paths = std::collections::BTreeSet::new();
        for change in events.iter().flat_map(|event| &event.changes) {
            if let timeline::Kind::Moved { from } = &change.kind {
                paths.remove(from);
            }
            if change.kind == timeline::Kind::Deleted {
                paths.remove(&change.path);
            } else {
                paths.insert(change.path.clone());
            }
        }
        paths
    }

    #[test]
    fn late_start_reads_from_the_boundary_and_keeps_full_selection() {
        use clap::Parser;

        let early = empty_fixture();
        fs::write(early.path().join("early.txt"), "early\n").unwrap();
        dated_commit(early.path(), "2026-05-01T00:00:00Z", &["add", "."]);
        let fixtures = [dated_fixture("one"), dated_fixture("two"), early];
        for chosen in [vec![0], vec![0, 1], vec![0, 2]] {
            let fixtures: Vec<_> =
                chosen.iter().map(|&index| &fixtures[index]).collect();
            let count = fixtures.len();
            let mut args = vec!["codestrand", "preview", "--start-date", "2026-05-03"];
            for repo in &fixtures {
                args.extend(["--repository", repo.path().to_str().unwrap()]);
            }
            let Some(crate::Command::Preview { source, .. }) =
                crate::Cli::parse_from(args).command
            else {
                panic!("preview")
            };
            let repositories =
                crate::repositories::inputs(&source.repository, None).unwrap();
            let mut whole: Vec<_> = fixtures
                .iter()
                .map(|repo| load(repo.path(), "HEAD", None).unwrap())
                .collect();
            if count > 1 {
                for (index, events) in whole.iter_mut().enumerate() {
                    crate::repositories::namespace(events, index);
                }
            }
            let whole = crate::repositories::merge(whole);
            let selected = source.resolve_range(&crate::seconds(&whole)).unwrap();
            let cache = crate::cache::test_directory().unwrap();
            for _ in 0..2 {
                let (events, range, _) = source
                    .events(
                        Some(cache.path()),
                        &repositories,
                        &crate::progress::Progress::default(),
                    )
                    .unwrap();
                assert_eq!(range, count..count + selected.len());
                assert!(events[..count].is_sorted_by_key(|event| event.seconds));
                assert_eq!(events[range], whole[selected.clone()]);
                assert_eq!(
                    present(&events[..count]),
                    present(&whole[..selected.start])
                );
                assert!(events[count].changes.iter().any(|change| {
                    matches!(&change.kind, timeline::Kind::Moved { from } if from.ends_with("one.txt"))
                }));
            }
            let cached: Snapshot = serde_json::from_slice(
                &fs::read(entry(cache.path(), fixtures[0].path())).unwrap(),
            )
            .unwrap();
            assert_eq!(cached.skip, 1);
        }
    }

    fn preview(fixtures: &[&tempfile::TempDir], dates: &[&str]) -> crate::Source {
        use clap::Parser;

        let mut args = vec!["codestrand", "preview"];
        args.extend(dates);
        for repo in fixtures {
            args.extend(["--repository", repo.path().to_str().unwrap()]);
        }
        let Some(crate::Command::Preview { source, .. }) =
            crate::Cli::parse_from(args).command
        else {
            panic!("preview")
        };
        source
    }

    fn merged_whole(fixtures: &[&tempfile::TempDir]) -> Vec<timeline::Event> {
        let mut whole: Vec<_> = fixtures
            .iter()
            .map(|repo| load(repo.path(), "HEAD", None).unwrap())
            .collect();
        if whole.len() > 1 {
            for (index, events) in whole.iter_mut().enumerate() {
                crate::repositories::namespace(events, index);
            }
        }
        crate::repositories::merge(whole)
    }

    fn ends_before(events: &[timeline::Event], repository: usize, end: usize) -> bool {
        events
            .iter()
            .rposition(|event| event.repository == repository)
            .is_some_and(|last| last < end)
    }

    /// Imports `source`'s range twice, the second time from the cache, and compares
    /// commit numbers and repository endings with the whole history's.
    fn assert_numbered_as_whole(source: &crate::Source, whole: &[timeline::Event]) {
        let repositories = crate::repositories::inputs(
            &source.repository,
            source.repositories_file.as_deref(),
        )
        .unwrap();
        let selected = source.resolve_range(&crate::seconds(whole)).unwrap();
        let cache = crate::cache::test_directory().unwrap();
        for _ in 0..2 {
            let (events, range, unread) = source
                .events(
                    Some(cache.path()),
                    &repositories,
                    &crate::progress::Progress::default(),
                )
                .unwrap();
            let after: usize = unread.after.iter().sum();
            assert_eq!(events[range.clone()], whole[selected.clone()]);
            for boundary in &events[..range.start] {
                let original = whole
                    .iter()
                    .find(|event| {
                        event.repository == boundary.repository
                            && event.commit == boundary.commit
                    })
                    .unwrap();
                assert_eq!(boundary.seconds, original.seconds);
            }
            assert_eq!(range.start + unread.before, selected.start);
            assert_eq!(events.len() + unread.before + after, whole.len());
            assert_eq!(
                range.end == events.len() && after == 0,
                selected.end == whole.len()
            );
            for (repository, &unread_after) in unread.after.iter().enumerate() {
                assert_eq!(
                    unread_after == 0 && ends_before(&events, repository, range.end),
                    ends_before(whole, repository, selected.end),
                );
            }
        }
    }

    fn correct_dates(path: &Path, expected: &mut [timeline::Event]) -> PathBuf {
        let manifest = path.join("playback.toml");
        fs::write(
            &manifest,
            format!(
                "[[repositories]]\npath='.'\n[repositories.playback-dates]\n\
                 {}='2026-05-04'\n{}='2026-05-04'\n",
                expected[0].commit, expected[2].commit,
            ),
        )
        .unwrap();
        expected[0].seconds = expected[1].seconds;
        expected[2].seconds = expected[1].seconds;
        manifest
    }

    #[test]
    fn playback_dates_leave_cached_author_times_intact() {
        let repo = dated_fixture("one");
        let cache = test_directory().unwrap();
        let original = load(repo.path(), "HEAD", None).unwrap();
        let mut corrected = original.clone();
        let manifest = correct_dates(repo.path(), &mut corrected);
        let repositories = crate::repositories::inputs(&[], Some(&manifest)).unwrap();
        let play = |bounds: &[&str]| {
            preview(&[], bounds)
                .events(
                    Some(cache.path()),
                    &repositories,
                    &crate::progress::Progress::default(),
                )
                .unwrap()
                .0
        };
        assert_eq!(play(&["--end-date", "2026-05-04"]), corrected[..3]);
        let tip = git(repo.path(), &["rev-parse", "HEAD"]);
        let raw = read(&entry(cache.path(), repo.path()), &tip, 0, Some(3)).unwrap();
        assert_eq!(raw, original[..3]);

        assert_eq!(play(&[]), corrected);
        remove_object(repo.path(), "HEAD:moved/one.txt");
        assert_eq!(play(&[]), corrected);
        assert_eq!(
            load(repo.path(), "HEAD", Some(cache.path())).unwrap(),
            original
        );
    }

    #[test]
    fn playback_dates_select_and_merge_in_the_same_order() {
        let a = dated_fixture("a");
        let b = dated_fixture("b");
        let mut first = load(a.path(), "HEAD", None).unwrap();
        let mut second = load(b.path(), "HEAD", None).unwrap();
        let manifest = correct_dates(b.path(), &mut second);
        crate::repositories::namespace(&mut first, 0);
        crate::repositories::namespace(&mut second, 1);
        let whole = [&first[..3], &second[..3], &first[3..], &second[3..]].concat();
        for bounds in [
            &[][..],
            &["--start-date", "2026-05-04", "--end-date", "2026-05-04"],
            &["--start-date", "2026-05-06"],
        ] {
            let mut source = preview(&[&a], bounds);
            source.repositories_file = Some(manifest.clone());
            assert_numbered_as_whole(&source, &whole);
        }
    }

    #[test]
    fn playback_dates_reject_commits_that_do_not_change_the_tree() {
        let repo = dated_fixture("one");
        let empty = git(repo.path(), &["rev-parse", "HEAD~3"]);
        let manifest = repo.path().join("playback.toml");
        fs::write(
            &manifest,
            format!(
                "[[repositories]]\npath='.'\nlabel='Demo'\n[repositories.playback-dates]\n\
                 {empty}='2026-05-04'\n",
            ),
        )
        .unwrap();
        let repositories = crate::repositories::inputs(&[], Some(&manifest)).unwrap();
        for bounds in [&[][..], &["--start-date", "2026-05-06"]] {
            let message = preview(&[], bounds)
                .events(None, &repositories, &crate::progress::Progress::default())
                .expect_err("an empty commit has no playback date")
                .to_string();
            assert!(message.contains(&empty));
            assert!(message.contains("Demo"));
            assert!(message.contains("changes the tree"));
        }
    }

    #[test]
    fn date_ranges_number_and_end_as_the_whole_history_does() {
        let early = empty_fixture();
        fs::write(early.path().join("early.txt"), "early\n").unwrap();
        dated_commit(early.path(), "2026-05-01T00:00:00Z", &["add", "."]);
        let late = empty_fixture();
        fs::write(late.path().join("late.txt"), "late\n").unwrap();
        dated_commit(late.path(), "2026-05-07T00:00:00Z", &["add", "."]);
        let fixtures = [dated_fixture("one"), dated_fixture("two"), early, late];
        for chosen in [vec![0], vec![0, 1], vec![0, 2], vec![0, 3]] {
            let fixtures: Vec<_> =
                chosen.iter().map(|&index| &fixtures[index]).collect();
            let whole = merged_whole(&fixtures);
            for dates in [
                &["--end-date", "2026-05-04"][..],
                &["--start-date", "2026-05-03", "--end-date", "2026-05-04"],
                &["--start-date", "2026-05-02", "--end-date", "2026-05-03"],
                &["--start-date", "2026-05-03"],
            ] {
                assert_numbered_as_whole(&preview(&fixtures, dates), &whole);
            }
        }
    }

    #[test]
    fn a_cached_range_serves_only_its_own_end() {
        let repo = dated_fixture("one");
        let cache = crate::cache::test_directory().unwrap();
        let ranged = |end| {
            let source = preview(&[&repo], &["--end-date", end]);
            let repositories =
                crate::repositories::inputs(&source.repository, None).unwrap();
            source
                .events(
                    Some(cache.path()),
                    &repositories,
                    &crate::progress::Progress::default(),
                )
                .map(|(events, ..)| events)
        };
        let wider = ranged("2026-05-04").unwrap();
        remove_object(repo.path(), "HEAD:moved/one.txt");
        assert_eq!(ranged("2026-05-04").unwrap(), wider);
        assert!(ranged("2026-05-01").is_err());
        assert!(load(repo.path(), "HEAD", Some(cache.path())).is_err());
    }

    fn entry(root: &Path, path: &Path) -> PathBuf {
        let (repo, _) = history::resolve(path, "HEAD").expect("fixture resolves");
        entry_path(root, &repo).expect("fixture path is canonical")
    }

    fn remove_blob(path: &Path) {
        remove_object(path, "HEAD:file.txt");
    }

    fn remove_object(path: &Path, revision: &str) {
        let object = git(path, &["rev-parse", revision]);
        fs::remove_file(
            path.join(".git/objects")
                .join(&object[..2])
                .join(&object[2..]),
        )
        .expect("fixture object is loose");
    }

    #[test]
    fn opt_out_clears_samples_on_cache_hits_for_preview_and_export() {
        use clap::Parser;

        let repo = fixture();
        let cache = crate::cache::test_directory().unwrap();
        let original = load(repo.path(), "HEAD", Some(cache.path())).unwrap();
        assert_ne!(original[0].changes[0].samples, []);
        for command in [vec!["preview"], vec!["export", "frames"]] {
            let mut args = vec!["codestrand"];
            args.extend(command);
            args.extend([
                "--repository",
                repo.path().to_str().unwrap(),
                "--no-diff-samples",
            ]);
            let cli = crate::Cli::parse_from(args);
            let (crate::Command::Preview { source, .. }
            | crate::Command::Export { source, .. }) = cli.command.unwrap()
            else {
                panic!("playback command")
            };
            let repositories =
                crate::repositories::inputs(&source.repository, None).unwrap();
            let events = source
                .events(
                    Some(cache.path()),
                    &repositories,
                    &crate::progress::Progress::default(),
                )
                .unwrap()
                .0;
            assert!(
                events
                    .iter()
                    .flat_map(|event| &event.changes)
                    .all(|change| change.samples.is_empty())
            );
            assert_eq!(
                events[0].changes[0].insertions,
                original[0].changes[0].insertions
            );
        }
        assert_eq!(
            load(repo.path(), "HEAD", Some(cache.path())).unwrap(),
            original
        );
    }

    #[test]
    fn sensitive_paths_and_renames_keep_counts_without_samples() {
        let repo = fixture();
        for path in [".env.local", "server.pem", "server.key", "id_rsa_backup"] {
            fs::write(repo.path().join(path), "let ordinary = calculate();\n").unwrap();
        }
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "sensitive paths"]);
        git(repo.path(), &["mv", ".env.local", "ordinary.txt"]);
        git(repo.path(), &["commit", "-m", "rename"]);
        let events = load(repo.path(), "HEAD", None).unwrap();
        assert_eq!(events[1].changes.len(), 4);
        assert!(
            events[1]
                .changes
                .iter()
                .all(|change| change.samples.is_empty() && change.insertions == 1)
        );
        assert!(
            events[2]
                .changes
                .iter()
                .all(|change| change.samples.is_empty())
        );
    }

    #[test]
    fn hit_returns_identical_events_without_importing_git() {
        let repo = fixture();
        let cache =
            crate::cache::test_directory().expect("cache directory is available");
        let events =
            load(repo.path(), "HEAD", Some(cache.path())).expect("miss imports");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].changes[0].insertions, 1);
        assert!(entry(cache.path(), repo.path()).is_file());
        let tip = git(repo.path(), &["rev-parse", "HEAD"]);
        remove_blob(repo.path());
        assert!(load(repo.path(), "HEAD", None).is_err());
        assert_eq!(
            load(repo.path(), "HEAD", Some(cache.path())).expect("hit needs no blob"),
            events
        );
        assert_eq!(
            load(repo.path(), &tip, Some(cache.path())).expect("resolved tip hits"),
            events
        );
    }

    #[test]
    fn changed_contributors_file_applies_on_a_cache_hit() {
        let repo = fixture();
        let cache = crate::cache::test_directory().unwrap();
        let config = cache.path().join("contributors.toml");
        let cli = crate::Cli::parse_from([
            "codestrand",
            "preview",
            "--repository",
            repo.path().to_str().unwrap(),
            "--contributors",
            config.to_str().unwrap(),
        ]);
        let Some(crate::Command::Preview { source, .. }) = cli.command else {
            panic!("preview command parsed")
        };
        for name in ["First", "Changed"] {
            let text = format!(
                r#"
[[contributor]]
name = "{name}"
emails = ["author@example.invalid"]
"#
            );
            fs::write(&config, text).unwrap();
            let mappings =
                crate::contributors::load(source.contributors.as_deref()).unwrap();
            let events = source
                .events(
                    Some(cache.path()),
                    &crate::repositories::inputs(
                        &source.repository,
                        source.repositories_file.as_deref(),
                    )
                    .unwrap(),
                    &crate::progress::Progress::default(),
                )
                .unwrap()
                .0;
            assert_eq!(events[0].author.name, b"Author");
            assert_eq!(events[0].author.email, b"author@example.invalid");
            assert!(events[0].contributor.is_none());
            let mut sim = crate::model::Simulation::new(
                events,
                &crate::model::Options::default(),
                &crate::theme::Theme::neon(),
                &mappings,
            );
            sim.advance_to(30, 30);
            assert_eq!(sim.avatars()[0].name, name);
            if name == "First" {
                remove_blob(repo.path());
                assert!(load(repo.path(), "HEAD", None).is_err());
            }
        }
    }

    #[test]
    fn new_commit_misses_and_replaces_snapshot() {
        let repo = fixture();
        let cache =
            crate::cache::test_directory().expect("cache directory is available");
        load(repo.path(), "HEAD", Some(cache.path())).expect("first import");
        commit(repo.path(), "first\nsecond\n");
        let events =
            load(repo.path(), "HEAD", Some(cache.path())).expect("new tip imports");
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].changes[0].insertions, 1);
        remove_blob(repo.path());
        assert_eq!(
            load(repo.path(), "HEAD", Some(cache.path())).expect("new tip cached"),
            events
        );
    }

    #[test]
    #[ignore = "requires CODESTRAND_MEASURE_REPOSITORY and CODESTRAND_MEASURE_OUTPUT"]
    fn measure_sample_cache_growth() {
        let repository = std::env::var("CODESTRAND_MEASURE_REPOSITORY").unwrap();
        let output = PathBuf::from(std::env::var("CODESTRAND_MEASURE_OUTPUT").unwrap());
        let (repo, tip) =
            history::resolve(Path::new(&repository), "origin/main").unwrap();
        let history = history::import_all(&repo, tip).unwrap();
        let snapshot = Snapshot {
            version: timeline::CACHE_VERSION,
            tip: history.tip.clone(),
            skip: 0,
            end: None,
            events: timeline::from_history(&history),
        };
        let after = serde_json::to_vec(&snapshot).unwrap();
        let mut old = serde_json::to_value(&snapshot).unwrap();
        old["version"] = 3.into();
        for event in old["events"].as_array_mut().unwrap() {
            for change in event["changes"].as_array_mut().unwrap() {
                change.as_object_mut().unwrap().remove("samples");
            }
        }
        let before = serde_json::to_vec(&old).unwrap();
        fs::write(output.join("cache-v3.json"), &before).unwrap();
        fs::write(output.join("cache-samples.json"), &after).unwrap();
        eprintln!(
            "tip={}, events={}, before_bytes={}, after_bytes={}",
            snapshot.tip,
            snapshot.events.len(),
            before.len(),
            after.len()
        );
        for event in &snapshot.events {
            assert!(
                event
                    .changes
                    .iter()
                    .map(|change| change.samples.len())
                    .sum::<usize>()
                    <= crate::diff_samples::PER_COMMIT
            );
        }
    }

    #[test]
    fn version_three_without_samples_reimports_actual_diff_lines() {
        let repo = fixture();
        commit(repo.path(), "first\nlet previous = 1;\n");
        commit(repo.path(), "first\nlet current = 2;\n");
        let cache = crate::cache::test_directory().unwrap();
        let events = load(repo.path(), "HEAD", Some(cache.path())).unwrap();
        let samples = &events.last().unwrap().changes[0].samples;
        assert!(
            samples
                .iter()
                .any(|sample| sample.added && sample.text == "let current = 2;")
        );
        assert!(
            samples
                .iter()
                .any(|sample| !sample.added && sample.text == "let previous = 1;")
        );
        assert!(samples.iter().all(|sample| sample.text != "first"));
        let path = entry(cache.path(), repo.path());
        let mut old: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        old["version"] = 3.into();
        for event in old["events"].as_array_mut().unwrap() {
            for change in event["changes"].as_array_mut().unwrap() {
                change.as_object_mut().unwrap().remove("samples");
            }
        }
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(
            load(repo.path(), "HEAD", Some(cache.path())).unwrap(),
            events
        );
        let rebuilt: serde_json::Value =
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(rebuilt["version"], timeline::CACHE_VERSION);
    }

    #[test]
    fn large_commit_keeps_twelve_short_samples_and_cache_hits_preserve_them() {
        let repo = fixture();
        for index in 0..128 {
            fs::write(
                repo.path().join(format!("file-{index:03}.rs")),
                "\n}\nlet alpha = 1;\nlet beta = 2;\nlet gamma = 3;\n",
            )
            .unwrap();
        }
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "crowded"]);
        let cache = crate::cache::test_directory().unwrap();
        let events = load(repo.path(), "HEAD", Some(cache.path())).unwrap();
        let changes = &events.last().unwrap().changes;
        assert_eq!(changes.len(), 128);
        assert_eq!(
            changes
                .iter()
                .map(|change| change.samples.len())
                .sum::<usize>(),
            crate::diff_samples::PER_COMMIT
        );
        assert!(
            changes
                .iter()
                .all(|change| change.samples.len() <= crate::diff_samples::PER_FILE)
        );
        remove_blob(repo.path());
        assert_eq!(
            load(repo.path(), "HEAD", Some(cache.path())).unwrap(),
            events
        );
    }

    #[test]
    fn mismatched_or_corrupt_entries_regenerate() {
        let repo = fixture();
        let cache =
            crate::cache::test_directory().expect("cache directory is available");
        let events =
            load(repo.path(), "HEAD", Some(cache.path())).expect("first import");
        let path = entry(cache.path(), repo.path());
        let valid = fs::read(&path).expect("snapshot exists");
        let mut wrong_version: serde_json::Value =
            serde_json::from_slice(&valid).expect("valid JSON");
        wrong_version["version"] = (timeline::CACHE_VERSION + 1).into();
        wrong_version["events"] = serde_json::json!([]);
        let mut wrong_tip = wrong_version.clone();
        wrong_tip["version"] = timeline::CACHE_VERSION.into();
        wrong_tip["tip"] = "other-tip".into();
        for invalid in [
            serde_json::to_vec(&wrong_version).unwrap(),
            serde_json::to_vec(&wrong_tip).unwrap(),
            b"{interrupted".to_vec(),
        ] {
            fs::write(&path, invalid).expect("snapshot is writable");
            assert_eq!(
                load(repo.path(), "HEAD", Some(cache.path()))
                    .expect("miss regenerates"),
                events
            );
            assert_eq!(fs::read(&path).expect("snapshot replaced"), valid);
        }
    }

    #[test]
    fn unavailable_cache_is_nonfatal() {
        let repo = fixture();
        let scratch =
            crate::cache::test_directory().expect("temporary directory is available");
        let root = scratch.path().join("file");
        fs::write(&root, "not a directory").expect("fixture is writable");
        assert_eq!(
            load(repo.path(), "HEAD", Some(&root))
                .expect("cache failure imports")
                .len(),
            1
        );
    }

    #[test]
    fn replacement_objects_cannot_reuse_or_overwrite_a_snapshot() {
        let repo = fixture();
        let cache =
            crate::cache::test_directory().expect("cache directory is available");
        let original = git(repo.path(), &["rev-parse", "HEAD"]);
        let events =
            load(repo.path(), &original, Some(cache.path())).expect("first import");
        commit(repo.path(), "replacement\ncontent\n");
        let replacement = git(
            repo.path(),
            &["commit-tree", "HEAD^{tree}", "-m", "replacement"],
        );
        git(repo.path(), &["replace", &original, &replacement]);
        let replaced = load(repo.path(), &original, Some(cache.path()))
            .expect("replacement imports");
        assert_ne!(replaced, events);
        assert_eq!(
            replaced,
            load(repo.path(), &original, None).expect("uncached replacement imports")
        );
        git(repo.path(), &["replace", "-d", &original]);
        remove_blob(repo.path());
        assert_eq!(
            load(repo.path(), &original, Some(cache.path()))
                .expect("original snapshot retained"),
            events
        );
    }

    #[test]
    fn bypass_flag_skips_reads_and_writes() {
        let repo = fixture();
        let cache =
            crate::cache::test_directory().expect("cache directory is available");
        let cli = crate::Cli::parse_from([
            "codestrand",
            "preview",
            "--repository",
            repo.path().to_str().unwrap(),
            "--no-cache",
        ]);
        let Some(crate::Command::Preview { source, .. }) = cli.command else {
            panic!("preview command parsed")
        };
        let events = source
            .events(
                Some(cache.path()),
                &crate::repositories::inputs(
                    &source.repository,
                    source.repositories_file.as_deref(),
                )
                .unwrap(),
                &crate::progress::Progress::default(),
            )
            .expect("bypass imports");
        assert!(!entry(cache.path(), repo.path()).exists());
        load(repo.path(), "HEAD", Some(cache.path())).expect("seed cache");
        let before =
            fs::read(entry(cache.path(), repo.path())).expect("snapshot exists");
        assert_eq!(
            source
                .events(
                    Some(cache.path()),
                    &crate::repositories::inputs(
                        &source.repository,
                        source.repositories_file.as_deref()
                    )
                    .unwrap(),
                    &crate::progress::Progress::default()
                )
                .expect("bypass imports again"),
            events
        );
        assert_eq!(
            fs::read(entry(cache.path(), repo.path())).expect("snapshot exists"),
            before
        );
        remove_blob(repo.path());
        assert!(
            source
                .events(
                    Some(cache.path()),
                    &crate::repositories::inputs(
                        &source.repository,
                        source.repositories_file.as_deref()
                    )
                    .unwrap(),
                    &crate::progress::Progress::default()
                )
                .is_err()
        );
    }
}
