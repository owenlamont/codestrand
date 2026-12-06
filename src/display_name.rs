//! Display-only shortening of long repository titles, file names and contributor names.
//! Logs, errors and identities keep the full name.

use std::borrow::Cow;

use unicode_segmentation::UnicodeSegmentation;

/// Grapheme clusters a repository title shows, ellipsis included.
pub(crate) const TITLE_GRAPHEMES: usize = 40;
/// Grapheme clusters a file name shows, ellipsis included.
pub(crate) const FILE_GRAPHEMES: usize = 32;
/// Grapheme clusters a contributor name shows, ellipsis included.
pub(crate) const CONTRIBUTOR_GRAPHEMES: usize = 32;

/// `name` with its middle replaced by `…` once it has more than `cap` grapheme clusters,
/// keeping whole clusters from its start and end; the result has at most `cap`
/// clusters. Names within the cap come back unchanged. Segmenting reads the name once,
/// so callers shorten before layout and drawing work only on the shortened text.
pub(crate) fn middle_ellipsis(name: &str, cap: usize) -> Cow<'_, str> {
    debug_assert!(cap >= 3, "a middle ellipsis needs a cluster at each end");
    let starts: Vec<_> = name
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .collect();
    if starts.len() <= cap {
        return Cow::Borrowed(name);
    }
    let kept = cap - 1;
    let head = kept.div_ceil(2);
    let tail = starts[starts.len() - (kept - head)];
    Cow::Owned(format!("{}…{}", &name[..starts[head]], &name[tail..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const PIECES: &[&str] = &[
        "a",
        "Z",
        "7",
        " ",
        ".",
        "é",
        "e\u{301}",
        "漢",
        "🚀",
        "👩\u{200d}💻",
        "ש",
        "م",
        "🇦🇺",
        "\u{1112}\u{1161}\u{11ab}",
    ];

    fn names() -> impl Strategy<Value = String> {
        let longest = crate::tile_planner::property_size(64, 120, 2000);
        prop::collection::vec(prop::sample::select(PIECES), 0..=longest)
            .prop_map(|pieces| pieces.concat())
    }

    fn clusters(text: &str) -> Vec<&str> {
        text.graphemes(true).collect()
    }

    proptest! {
        #![proptest_config(crate::tile_planner::property_config(64))]

        #[test]
        fn a_shortened_name_keeps_whole_clusters_from_both_ends(
            name in names(),
            cap in prop::sample::select(vec![3, TITLE_GRAPHEMES, FILE_GRAPHEMES]),
        ) {
            let shown = middle_ellipsis(&name, cap);
            let original = clusters(&name);
            if original.len() <= cap {
                prop_assert_eq!(shown.as_ref(), name.as_str());
                return Ok(());
            }
            let parts = clusters(&shown);
            prop_assert!(parts.len() <= cap);
            let ellipsis = parts.iter().position(|cluster| *cluster == "…").unwrap();
            prop_assert!(ellipsis > 0 && ellipsis < parts.len() - 1);
            prop_assert_eq!(&parts[..ellipsis], &original[..ellipsis]);
            let tail = parts.len() - ellipsis - 1;
            prop_assert_eq!(&parts[ellipsis + 1..], &original[original.len() - tail..]);
        }
    }

    #[test]
    fn names_sharing_a_long_prefix_stay_apart() {
        let shared = "briefcase-template-for-a-very-long-project-";
        let [one, two] = ["alpha", "omega"].map(|end| format!("{shared}{end}"));
        assert_ne!(middle_ellipsis(&one, 32), middle_ellipsis(&two, 32));
        assert!(middle_ellipsis(&one, 32).starts_with("briefcase-"));
    }

    #[test]
    fn a_name_of_only_combining_marks_is_one_cluster() {
        let name = format!("e{}", "\u{301}".repeat(10_000));
        assert_eq!(middle_ellipsis(&name, 3), name);
    }
}
