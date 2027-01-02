//! Whether GitHub has archived a repository, for repositories whose file leaves it open.

use std::{collections::HashMap, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    github::{Cache, Network, Response, TTL},
    repositories::{Repository, parse_ended},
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
}

#[derive(Deserialize)]
struct RestRepository {
    archived: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlRepository {
    is_archived: bool,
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
        let cached = cache.read::<Archive>(&key(remote));
        let fresh = cached
            .as_ref()
            .is_some_and(|archive| now.saturating_sub(archive.checked) < TTL);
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
            let Some(answer) = answer else { continue };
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

/// The archive state from the REST API, which needs no token.
fn rest(network: &mut impl Network, remote: &str, now: u64) -> Option<Archive> {
    let url = format!("https://api.github.com/repos/{remote}");
    let Response::Found(bytes) = network.get(&url, true) else {
        return None;
    };
    let RestRepository { archived } = serde_json::from_slice(&bytes).ok()?;
    Some(Archive {
        checked: now,
        archived,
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
                r#"r{index}:repository(owner:"{owner}",name:"{name}"){{isArchived}}"#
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
            Some(Archive {
                checked: now,
                archived: repository.is_archived,
            })
        })
        .collect()
}

/// Each repository's exclusive ending time from the file's `ended`, and whether it
/// otherwise ends after its last commit.
pub(super) fn endings(
    repositories: &[Repository],
    archives: &[Option<Archive>],
) -> anyhow::Result<(Vec<Option<i64>>, Vec<bool>)> {
    let dates = repositories
        .iter()
        .map(|repository| repository.ended.as_deref().map(parse_ended).transpose())
        .collect::<anyhow::Result<_>>()?;
    let undated = repositories
        .iter()
        .zip(archives)
        .map(|(repository, archive)| {
            repository.archived == Some(true)
                || archive.as_ref().is_some_and(|archive| archive.archived)
        })
        .collect();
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
            playback_dates: crate::playback_dates::Overrides::default(),
        }
    }

    fn answer(archived: bool) -> Archive {
        Archive {
            checked: 100,
            archived,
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
    fn graphql_batches_repositories() {
        let mut network = online(
            true,
            vec![found(
                r#"{"data":{
                    "r0":{"isArchived":true},
                    "r1":{"isArchived":false}}}"#,
            )],
        );
        assert_eq!(
            look_up(&mut network, None, true, 100, &["Own/a", "own/b"]),
            [Some(answer(true)), Some(answer(false))]
        );
        assert_eq!(
            network.calls[0].0,
            concat!(
                r#"{r0:repository(owner:"own",name:"a"){isArchived} "#,
                r#"r1:repository(owner:"own",name:"b"){isArchived}}"#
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
        assert_eq!(archives[0], Some(answer(false)));
        assert_eq!(archives[1], None);
        assert_eq!(archives[BATCH], Some(answer(true)));
    }

    #[test]
    fn without_a_token_rest_asks_once_per_remote() {
        let mut network = online(false, vec![found(r#"{"archived":true}"#)]);
        assert_eq!(
            look_up(&mut network, None, true, 100, &["own/a", "OWN/a"]),
            [Some(answer(true)), Some(answer(true))]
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
        assert_eq!(archives, [None, None, None, Some(answer(true)), None]);
        assert_eq!(network.calls.len(), 1);
    }

    #[test]
    fn hostile_replies_leave_the_file_in_charge() {
        for reply in [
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
        let body = r#"{"data":{"r0":{"isArchived":true}}}"#;
        let expected = [Some(answer(true))];
        let run = |fetch, now, replies: Vec<Response>| {
            let mut network = online(true, replies);
            let archives = look_up(&mut network, Some(&root), fetch, now, &["own/a"]);
            assert!(network.replies.is_empty());
            archives
        };
        assert_eq!(run(true, 100, vec![found(body)]), expected);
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
        assert_eq!(archives, [Some(answer(true))]);
        let path = cache(Some(&root)).path(&key("own/a")).unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            r#"{"checked":100,"archived":true}"#
        );
    }

    #[test]
    fn the_file_wins_over_github_and_an_archived_repository_ends_undated() {
        for (archived, ended, archive, expected) in [
            (None, Some("1970-01-02"), None, (Some(2 * DAY), false)),
            (Some(false), None, None, (None, false)),
            (Some(true), None, None, (None, true)),
            (Some(true), None, Some(answer(false)), (None, true)),
            (None, None, Some(answer(true)), (None, true)),
            (None, None, Some(answer(false)), (None, false)),
        ] {
            let (dates, flags) =
                endings(&[repository(archived, ended)], &[archive]).unwrap();
            assert_eq!((dates[0], flags[0]), expected, "{archived:?} {ended:?}");
        }
    }
}
