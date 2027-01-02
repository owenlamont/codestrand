use std::collections::BTreeMap;

use gix::ObjectId;
use serde::Deserialize;

use crate::{history::Link, model::date, repositories::Repository, timeline::Event};

const DAY: i64 = 86_400;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(try_from = "BTreeMap<String, String>")]
pub(super) struct Overrides(BTreeMap<ObjectId, i64>);

impl TryFrom<BTreeMap<String, String>> for Overrides {
    type Error = String;

    fn try_from(entries: BTreeMap<String, String>) -> Result<Self, Self::Error> {
        let mut dates = BTreeMap::new();
        for (key, day) in entries {
            let id = key
                .parse::<ObjectId>()
                .ok()
                .filter(|_| !key.bytes().any(|byte| byte.is_ascii_uppercase()))
                .ok_or_else(|| {
                    format!(
                        "playback-dates key '{key}' must be a full lowercase commit ID"
                    )
                })?;
            let midnight = crate::start_date(&day)
                .map_err(|reason| format!("playback-dates.{key}: {reason}"))?;
            dates.insert(id, midnight);
        }
        Ok(Self(dates))
    }
}

impl Overrides {
    pub(super) fn apply_links(&self, links: &mut [Link]) -> Self {
        self.apply(links.iter_mut().map(|link| (link.id, &mut link.seconds)))
    }

    pub(super) fn apply_events(&self, events: &mut [Event]) -> Self {
        self.apply(events.iter_mut().map(|event| {
            let id = event
                .commit
                .parse()
                .expect("Git and validated cache entries have full commit IDs");
            (id, &mut event.seconds)
        }))
    }

    /// Return unmatched overrides so a complete chain can reject them even when only a
    /// range of events will be imported.
    fn apply<'a>(
        &self,
        mut commits: impl Iterator<Item = (ObjectId, &'a mut i64)>,
    ) -> Self {
        let mut unmatched = self.clone();
        while !unmatched.0.is_empty() {
            let Some((id, seconds)) = commits.next() else {
                break;
            };
            if let Some(midnight) = unmatched.0.remove(&id) {
                *seconds = midnight + seconds.rem_euclid(DAY);
            }
        }
        unmatched
    }

    pub(super) fn require_all(&self, repository: &Repository) -> anyhow::Result<()> {
        if let Some(id) = self.0.keys().next() {
            anyhow::bail!(
                "playback-dates.{id} in '{}' must name a first-parent commit that changes the tree in the selected revision",
                repository.name(),
            );
        }
        Ok(())
    }
}

pub(super) fn warnings(events: &[Event], repositories: &[Repository]) -> Vec<String> {
    if repositories.is_empty() {
        return Vec::new();
    }
    let mut backwards = events
        .array_windows()
        .filter(|[from, to]| from.seconds.div_euclid(DAY) > to.seconds.div_euclid(DAY));
    let mut warnings = Vec::new();
    for [from, to] in backwards.by_ref().take(5) {
        warnings.push(format!(
            "playback date goes backwards in '{}' from {} ({} UTC) to {} ({} UTC). Check [repositories.playback-dates]",
            crate::terminal_escape(&repositories[to.repository].name()),
            from.commit, date(from.seconds), to.commit, date(to.seconds),
        ));
    }
    let omitted = backwards.count();
    if omitted > 0 {
        warnings.push(format!(
            "additional backwards date steps omitted: {omitted}"
        ));
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrected_dates_keep_the_utc_clock_before_the_epoch() {
        let mut event = Event::at(-1, vec![]);
        event.commit = "a".repeat(40);
        let dates: Overrides =
            toml::from_str(&format!("{}='1970-01-01'", event.commit)).unwrap();
        dates.apply_events(std::slice::from_mut(&mut event));
        assert_eq!(event.seconds, DAY - 1);
    }

    #[test]
    fn only_a_backwards_day_warns_and_names_both_commits() {
        let mut events = [DAY - 1, 0, 0, -1, -DAY].map(|time| Event::at(time, vec![]));
        events[2].commit = "a".repeat(40);
        events[3].commit = "b".repeat(40);
        let mut repository: Repository = toml::from_str("path='repo'").unwrap();
        repository.label = Some("demo\n\u{1b}".into());
        let messages = warnings(&events, &[repository]);
        assert_eq!(messages.len(), 1);
        let message = &messages[0];
        assert!(!message.chars().any(char::is_control));
        assert!(message.contains("demo\\n\\u{1b}"));
        assert!(message.contains(&format!("{} (1970-01-01 UTC)", events[2].commit)));
        assert!(message.contains(&format!("{} (1969-12-31 UTC)", events[3].commit)));
    }

    #[test]
    fn warnings_count_reversals_after_the_first_five() {
        let events: Vec<_> = (0..8).map(|day| Event::at(-day * DAY, vec![])).collect();
        let repository = toml::from_str("path='repo'").unwrap();
        let messages = warnings(&events, &[repository]);
        assert_eq!(messages.len(), 6);
        assert_eq!(messages[5], "additional backwards date steps omitted: 2");
    }
}
