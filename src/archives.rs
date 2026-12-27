//! When GitHub says a repository was archived, for repositories whose file leaves it open.

use std::{collections::HashMap, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    github::{Cache, Network, Response, TTL},
    model::Unread,
    repositories::{Repository, last_dates, parse_ended},
    timeline::Event,
};

/// Repositories one GraphQL query asks about.
const BATCH: usize = 50;
/// Archive lookups stop while this much of the fetch budget remains, so account lookups
/// and portraits still get a share.
const AVATAR_RESERVE: Duration = Duration::from_secs(20);

/// GitHub's answer for one repository, as cached.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Archive {
    checked: u64,
    archived: bool,
    /// The UTC day of archiving, `YYYY-MM-DD`; absent when only the flag is known.
    ended: Option<String>,
}

#[derive(Deserialize)]
struct RestRepository {
    archived: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlRepository {
    is_archived: bool,
    archived_at: Option<String>,
}

#[derive(Deserialize)]
struct GraphqlReply {
    data: Option<HashMap<String, Option<GraphqlRepository>>>,
}

/// Finds the archive state of each repository whose file neither dates its ending nor
/// says `archived = false`: from the cache or, when fetching, from GitHub. `remotes` holds
/// each repository's `owner/name` on github.com.
pub(super) fn find(
    network: &mut impl Network,
    cache: &Cache,
    fetch: bool,
    now: u64,
    repositories: &[Repository],
    remotes: &[Option<String>],
) -> Vec<Option<Archive>> {
    let wanted: Vec<_> = repositories
        .iter()
        .zip(remotes)
        .map(|(repository, remote)| {
            (repository.ended.is_none() && repository.archived != Some(false))
                .then(|| remote.as_ref().map(|remote| remote.to_ascii_lowercase()))
        })
        .collect();
    let mut found = HashMap::<String, Archive>::new();
    let mut pending = Vec::new();
    for remote in wanted.iter().flatten().flatten() {
        if found.contains_key(remote) || pending.contains(remote) {
            continue;
        }
        let cached = cache.read::<Archive>(&key(remote)).filter(|archive| {
            archive
                .ended
                .as_ref()
                .is_none_or(|ended| parse_ended(ended).is_ok())
        });
        let fresh = cached.as_ref().is_some_and(|archive| {
            let could_gain_a_date =
                archive.archived && archive.ended.is_none() && network.authenticated();
            now.saturating_sub(archive.checked) < TTL && !could_gain_a_date
        });
        if fetch && !fresh {
            pending.push(remote.clone());
        }
        if let Some(cached) = cached {
            found.insert(remote.clone(), cached);
        }
    }
    let batch = if network.authenticated() { BATCH } else { 1 };
    for remotes in pending.chunks(batch) {
        if network.remaining() <= AVATAR_RESERVE {
            break;
        }
        let answers = if network.authenticated() {
            graphql(network, remotes, now)
        } else {
            vec![rest(network, &remotes[0], now)]
        };
        for (remote, answer) in remotes.iter().zip(answers) {
            let Some(mut answer) = answer else { continue };
            if answer.archived && answer.ended.is_none() {
                answer.ended = found.get(remote).and_then(|old| old.ended.clone());
            }
            let _ = cache.store(&key(remote), &answer);
            found.insert(remote.clone(), answer);
        }
    }
    let archives: Vec<_> = wanted
        .iter()
        .map(|remote| found.get(remote.as_ref()?.as_ref()?).cloned())
        .collect();
    let count = |test: fn(&Option<String>) -> bool| {
        wanted
            .iter()
            .flatten()
            .filter(|remote| test(remote))
            .count()
    };
    network.summary(&format!(
        "archives: repositories={} archived={} unresolved={} unsupported_remotes={}",
        count(|_| true),
        archives
            .iter()
            .flatten()
            .filter(|found| found.archived)
            .count(),
        count(Option::is_some) - archives.iter().flatten().count(),
        count(Option::is_none),
    ));
    archives
}

fn key(remote: &str) -> String {
    format!("github.com/{remote}")
}

/// The archive state from the REST API, which has no date.
fn rest(network: &mut impl Network, remote: &str, now: u64) -> Option<Archive> {
    let url = format!("https://api.github.com/repos/{remote}");
    let Response::Found(bytes) = network.get(&url, true) else {
        return None;
    };
    let RestRepository { archived } = serde_json::from_slice(&bytes).ok()?;
    Some(Archive {
        checked: now,
        archived,
        ended: None,
    })
}

/// The archive state of each of `remotes`, `None` where GitHub gave no usable answer.
fn graphql(
    network: &mut impl Network,
    remotes: &[String],
    now: u64,
) -> Vec<Option<Archive>> {
    // A remote holds only letters, digits, `-`, `_` and `.`, which need no escaping.
    let fields: Vec<_> = remotes
        .iter()
        .enumerate()
        .filter_map(|(index, remote)| {
            let (owner, name) = remote.split_once('/')?;
            Some(format!(
                r#"r{index}:repository(owner:"{owner}",name:"{name}"){{isArchived archivedAt}}"#
            ))
        })
        .collect();
    let mut data = match network.graphql(&format!("{{{}}}", fields.join(" "))) {
        Response::Found(bytes) => serde_json::from_slice::<GraphqlReply>(&bytes)
            .ok()
            .and_then(|reply| reply.data),
        Response::Missing | Response::Unavailable | Response::RateLimited => None,
    }
    .unwrap_or_default();
    (0..remotes.len())
        .map(|index| {
            let repository = data.remove(&format!("r{index}"))??;
            let ended = match repository.archived_at {
                Some(time) if repository.is_archived => Some(utc_day(&time)?),
                _ => None,
            };
            Some(Archive {
                checked: now,
                archived: repository.is_archived,
                ended,
            })
        })
        .collect()
}

/// The day of a GraphQL `DateTime` such as `2026-04-18T09:30:00Z`.
fn utc_day(time: &str) -> Option<String> {
    let (day, _) = time.strip_suffix('Z')?.split_once('T')?;
    parse_ended(day).ok()?;
    Some(day.to_owned())
}

/// Each repository's exclusive ending time, and whether it otherwise ends after its last
/// commit. The file's `ended` wins; a fetched date that a later commit contradicts is
/// reported and dropped, leaving the last commit to end the repository.
pub(super) fn endings(
    repositories: &[Repository],
    archives: &[Option<Archive>],
    events: &[Event],
    unread: &Unread,
) -> anyhow::Result<(Vec<Option<i64>>, Vec<bool>)> {
    let last = last_dates(events, repositories.len());
    let latest = last.iter().copied().max().unwrap_or(i64::MIN);
    let mut dates = Vec::new();
    let mut undated = Vec::new();
    for (index, (repository, archive)) in repositories.iter().zip(archives).enumerate()
    {
        let archive = archive.as_ref().filter(|archive| archive.archived);
        undated.push(archive.is_some() || repository.archived == Some(true));
        if let Some(ended) = &repository.ended {
            dates.push(Some(parse_ended(ended)?));
            continue;
        }
        let Some(day) = archive.and_then(|archive| archive.ended.as_ref()) else {
            dates.push(None);
            continue;
        };
        let date = parse_ended(day)?;
        let unread_is_later = unread.after(index) > 0 && latest >= date;
        let contradicted = last[index] >= date || unread_is_later;
        if contradicted {
            eprintln!(
                "archives: '{}' has a commit after the end of {day} UTC, the day GitHub archived it; ending it after its last commit",
                crate::terminal_escape(&repository.name())
            );
        }
        dates.push((!contradicted).then_some(date));
    }
    Ok((dates, undated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::tests::{Fake, Local, serve_body};

    const DAY: i64 = 86_400;

    fn repository(archived: Option<bool>, ended: Option<&str>) -> Repository {
        Repository {
            path: "repo".into(),
            label: None,
            archived,
            ended: ended.map(str::to_owned),
        }
    }

    fn answer(archived: bool, ended: Option<&str>) -> Archive {
        Archive {
            checked: 100,
            archived,
            ended: ended.map(str::to_owned),
        }
    }

    fn found(body: &str) -> Response {
        Response::Found(body.as_bytes().to_vec())
    }

    fn online(authenticated: bool, replies: Vec<Response>) -> Fake {
        Fake {
            authenticated,
            ..Fake::new(replies)
        }
    }

    fn cache(root: Option<&tempfile::TempDir>) -> Cache {
        Cache {
            root: root.map(|root| root.path().to_owned()),
            folder: "archives-v1",
        }
    }

    /// Looks up `remotes`, whose files say nothing about an ending, at `now`.
    fn look_up(
        network: &mut impl Network,
        root: Option<&tempfile::TempDir>,
        fetch: bool,
        now: u64,
        remotes: &[&str],
    ) -> Vec<Option<Archive>> {
        let repositories: Vec<_> =
            remotes.iter().map(|_| repository(None, None)).collect();
        let remotes: Vec<_> = remotes
            .iter()
            .map(|remote| Some((*remote).to_owned()))
            .collect();
        find(network, &cache(root), fetch, now, &repositories, &remotes)
    }

    #[test]
    fn graphql_batches_repositories_and_takes_the_utc_day() {
        let mut network = online(
            true,
            vec![found(
                r#"{"data":{
                    "r0":{"isArchived":true,"archivedAt":"2026-04-18T23:59:59Z"},
                    "r1":{"isArchived":false,"archivedAt":null},
                    "r2":{"isArchived":true,"archivedAt":null}}}"#,
            )],
        );
        assert_eq!(
            look_up(&mut network, None, true, 100, &["Own/a", "own/b", "own/c"]),
            [
                Some(answer(true, Some("2026-04-18"))),
                Some(answer(false, None)),
                Some(answer(true, None)),
            ]
        );
        assert_eq!(
            network.calls[0].0,
            concat!(
                r#"{r0:repository(owner:"own",name:"a"){isArchived archivedAt} "#,
                r#"r1:repository(owner:"own",name:"b"){isArchived archivedAt} "#,
                r#"r2:repository(owner:"own",name:"c"){isArchived archivedAt}}"#
            )
        );
    }

    #[test]
    fn a_long_list_splits_into_batches() {
        let names: Vec<_> = (0..=BATCH).map(|index| format!("own/{index}")).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let first = r#"{"data":{"r0":{"isArchived":false}}}"#;
        let last = r#"{"data":{"r0":{"isArchived":true}}}"#;
        let mut network = online(true, vec![found(first), found(last)]);
        let archives = look_up(&mut network, None, true, 100, &names);
        assert_eq!(archives[0], Some(answer(false, None)));
        assert_eq!(archives[1], None);
        assert_eq!(archives[BATCH], Some(answer(true, None)));
    }

    #[test]
    fn without_a_token_rest_finds_the_flag_alone_once_per_remote() {
        let mut network = online(false, vec![found(r#"{"archived":true}"#)]);
        assert_eq!(
            look_up(&mut network, None, true, 100, &["own/a", "OWN/a"]),
            [Some(answer(true, None)), Some(answer(true, None))]
        );
        assert_eq!(
            network.calls,
            [("https://api.github.com/repos/own/a".to_owned(), true)]
        );
    }

    #[test]
    fn a_file_that_settles_the_ending_is_never_looked_up() {
        let repositories = [
            repository(Some(false), None),
            repository(None, Some("2026-05-01")),
            repository(Some(true), Some("2026-05-01")),
            repository(Some(true), None),
            repository(None, None),
        ];
        let mut remotes = vec![Some("own/a".to_owned()); 4];
        remotes.push(None);
        let mut network = online(false, vec![found(r#"{"archived":true}"#)]);
        let archives = find(
            &mut network,
            &cache(None),
            true,
            100,
            &repositories,
            &remotes,
        );
        assert_eq!(archives, [None, None, None, Some(answer(true, None)), None]);
        assert_eq!(network.calls.len(), 1);
    }

    #[test]
    fn hostile_replies_leave_the_file_in_charge() {
        let entry = |time: &str| {
            format!(r#"{{"data":{{"r0":{{"isArchived":true,"archivedAt":{time}}}}}}}"#)
        };
        for reply in [
            entry("7"),
            entry(r#""2026-02-30T00:00:00Z""#),
            entry(r#""0000-01-01T00:00:00Z""#),
            entry(r#""12026-01-01T00:00:00Z""#),
            entry(r#""2026-04-18T00:00:00+08:00""#),
            entry(r#""2026-04-18""#),
            r#"{"data":{"r0":{"isArchived":"yes"}}}"#.to_owned(),
            r#"{"data":{"r0":null},"errors":[{"type":"NOT_FOUND"}]}"#.to_owned(),
            r#"{"data":{"r1":{"isArchived":true}}}"#.to_owned(),
            r#"{"data":[]}"#.to_owned(),
            r#"{"errors":[]}"#.to_owned(),
            "[".repeat(10_000),
        ] {
            let mut network = online(true, vec![found(&reply)]);
            let archives = look_up(&mut network, None, true, 100, &["own/a"]);
            assert_eq!(archives, [None], "{reply}");
        }
        for reply in [r#"{"archived":"yes"}"#, "{}", "[]", ""] {
            let mut network = online(false, vec![found(reply)]);
            let archives = look_up(&mut network, None, true, 100, &["own/a"]);
            assert_eq!(archives, [None], "{reply}");
        }
    }

    #[test]
    fn cached_answers_expire_after_seven_days_and_outlive_failures() {
        let root = crate::cache::test_directory().unwrap();
        let dated = r#"{"data":{"r0":{"isArchived":true,"archivedAt":"2026-04-18T00:00:00Z"}}}"#;
        let expected = [Some(answer(true, Some("2026-04-18")))];
        let run = |fetch, now, replies: Vec<Response>| {
            let mut network = online(true, replies);
            let archives = look_up(&mut network, Some(&root), fetch, now, &["own/a"]);
            assert!(network.replies.is_empty());
            archives
        };
        assert_eq!(run(true, 100, vec![found(dated)]), expected);
        assert_eq!(run(true, 100 + TTL - 1, vec![]), expected);
        assert_eq!(run(false, 100 + TTL, vec![]), expected);
        for failure in [
            Response::RateLimited,
            Response::Unavailable,
            Response::Missing,
        ] {
            assert_eq!(run(true, 100 + TTL, vec![failure]), expected);
        }
        let open = found(r#"{"data":{"r0":{"isArchived":false}}}"#);
        let reopened = run(true, 100 + TTL, vec![open]).remove(0).unwrap();
        assert!(!reopened.archived);
        assert_eq!(reopened.ended, None);
    }

    #[test]
    fn a_token_dates_a_fresh_undated_answer_and_rest_keeps_that_date() {
        let root = crate::cache::test_directory().unwrap();
        let undated = || found(r#"{"archived":true}"#);
        let mut rest = online(false, vec![undated()]);
        look_up(&mut rest, Some(&root), true, 100, &["own/a"]);
        let mut graphql = online(
            true,
            vec![found(
                r#"{"data":{"r0":{"isArchived":true,"archivedAt":"2026-04-18T00:00:00Z"}}}"#,
            )],
        );
        look_up(&mut graphql, Some(&root), true, 101, &["own/a"]);
        let mut later = online(false, vec![undated()]);
        let archives = look_up(&mut later, Some(&root), true, 101 + TTL, &["own/a"]);
        assert_eq!(
            archives[0].as_ref().unwrap().ended.as_deref(),
            Some("2026-04-18")
        );
        assert!(later.replies.is_empty());
    }

    #[test]
    fn a_tampered_cache_date_is_ignored() {
        let root = crate::cache::test_directory().unwrap();
        cache(Some(&root))
            .store(&key("own/a"), &answer(true, Some("never")))
            .unwrap();
        let mut offline = online(false, vec![]);
        assert_eq!(
            look_up(&mut offline, Some(&root), false, 100, &["own/a"]),
            [None]
        );
    }

    #[test]
    fn lookups_leave_the_avatar_reserve() {
        let mut network = online(false, vec![]);
        network.remaining = AVATAR_RESERVE;
        assert_eq!(look_up(&mut network, None, true, 100, &["own/a"]), [None]);
    }

    #[test]
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        reason = "local HTTP test server"
    )]
    fn the_graphql_query_carries_a_token_the_cache_never_holds() {
        let root = crate::cache::test_directory().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let reply = br#"{"data":{"r0":{"isArchived":true}}}"#;
            let head = serve_body(&listener, 200, reply);
            assert!(head.starts_with("POST /graphql "));
            assert!(head.contains("Bearer secret-token"));
        });
        let mut network = Local::new(base, "secret-token");
        let archives = look_up(&mut network, Some(&root), true, 100, &["own/a"]);
        server.join().unwrap();
        assert_eq!(archives, [Some(answer(true, None))]);
        let path = cache(Some(&root)).path(&key("own/a")).unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            r#"{"checked":100,"archived":true,"ended":null}"#
        );
    }

    fn commit(repository: usize, seconds: i64) -> Event {
        Event {
            repository,
            ..Event::at(seconds, Vec::new())
        }
    }

    #[test]
    fn the_file_wins_over_github_and_github_dates_a_bare_archived() {
        let github = Some(answer(true, Some("1970-01-05")));
        for (archived, ended, archive, expected) in [
            (None, Some("1970-01-02"), None, (Some(2 * DAY), false)),
            (Some(false), None, None, (None, false)),
            (Some(true), None, None, (None, true)),
            (Some(true), None, github.clone(), (Some(5 * DAY), true)),
            (None, None, github, (Some(5 * DAY), true)),
            (None, None, Some(answer(true, None)), (None, true)),
            (None, None, Some(answer(false, None)), (None, false)),
        ] {
            let (dates, flags) = endings(
                &[repository(archived, ended)],
                &[archive],
                &[commit(0, 0)],
                &Unread::default(),
            )
            .unwrap();
            assert_eq!((dates[0], flags[0]), expected, "{archived:?} {ended:?}");
        }
    }

    #[test]
    fn a_reply_time_ends_the_repository_with_its_utc_day() {
        let reply = r#"{"data":{"r0":{"isArchived":true,"archivedAt":"2026-04-18T09:04:52Z"}}}"#;
        let mut network = online(true, vec![found(reply)]);
        let archives = look_up(&mut network, None, true, 100, &["own/a"]);
        let (dates, _) = endings(
            &[repository(None, None)],
            &archives,
            &[commit(0, 0)],
            &Unread::default(),
        )
        .unwrap();
        let ending = dates[0].unwrap();
        assert_eq!(crate::model::date(ending - 1), "2026-04-18");
        assert_eq!(crate::model::date(ending), "2026-04-19");
    }

    #[test]
    fn a_commit_after_a_fetched_date_ends_the_repository_at_its_last_commit() {
        let repositories = [repository(None, None), repository(None, None)];
        let archives = [Some(answer(true, Some("1970-01-02"))), None];
        let unread = |after| Unread {
            before: 0,
            after: vec![after, 0],
        };
        for (events, after, date) in [
            (vec![commit(0, 2 * DAY - 1)], 0, Some(2 * DAY)),
            (vec![commit(0, 2 * DAY)], 0, None),
            (vec![commit(0, 0), commit(1, 2 * DAY)], 0, Some(2 * DAY)),
            (vec![commit(1, 2 * DAY), commit(0, 0)], 0, None),
            (vec![commit(0, 0)], 1, Some(2 * DAY)),
            (vec![commit(0, 0), commit(1, 2 * DAY)], 1, None),
        ] {
            let (dates, flags) =
                endings(&repositories, &archives, &events, &unread(after)).unwrap();
            assert_eq!(dates, [date, None], "{events:?}");
            assert_eq!(flags, [true, false]);
            let options = crate::model::Options {
                repository_ends: dates,
                repository_archived: flags,
                ..crate::model::Options::default()
            };
            let names = ["First".to_owned(), "Second".to_owned()];
            crate::model::Simulation::check_repository_plan(&events, &options, &names)
                .unwrap();
        }
    }
}
