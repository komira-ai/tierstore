//! The answers of the S3 upstream refused for their size, for the cache's `/metricz`: the cap of
//! each kind of answer the client reads whole, a gauge, and the answers refused for being over
//! it, a counter, each with a `kind` label (`list`, `parts`, `uploads`, `create`, `complete`,
//! `copy`, `object`). The caps are those of `objstore-s3`'s `s3/answer.rs`. An upstream that is
//! not an S3 store has no such caps, and shows neither family.

use std::fmt::Write as _;

use crate::{ANSWER_KINDS, ShortObjects};

/// The families, each with a `# TYPE` line, written out for `docs/metrics.md`.
const LIMIT: &str = "tierstore_upstream_answer_limit_bytes";
const REFUSED: &str = "tierstore_upstream_answers_refused_total";

/// The two families of `short`, one series for each kind of answer: an upstream that is not an S3
/// store has no caps, and its limits read 0.
pub(super) fn render(short: &ShortObjects) -> String {
    let mut text = format!("# TYPE {LIMIT} gauge\n");
    for (kind, limit) in ANSWER_KINDS.iter().zip(short.answer_limits) {
        let _ = writeln!(text, "{LIMIT}{{kind=\"{kind}\"}} {limit}");
    }
    let _ = writeln!(text, "# TYPE {REFUSED} counter");
    for (kind, refused) in ANSWER_KINDS.iter().zip(short.answers_refused) {
        let _ = writeln!(text, "{REFUSED}{{kind=\"{kind}\"}} {refused}");
    }
    text
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// Asserts the text in full for an S3 upstream: the cap of each kind as a gauge and the
    /// answers refused as a counter, one series per kind, the limits first.
    #[test]
    fn each_kind_has_its_cap_and_its_refusals() {
        let limits = [16, 16, 16, 1, 1, 1, 256];
        let short = ShortObjects {
            answer_limits: limits,
            answers_refused: [1, 2, 3, 4, 5, 6, 7],
            ..ShortObjects::default()
        };
        let mut want = String::from("# TYPE tierstore_upstream_answer_limit_bytes gauge\n");
        for (kind, limit) in ANSWER_KINDS.iter().zip(limits) {
            let _ = writeln!(
                want,
                "tierstore_upstream_answer_limit_bytes{{kind=\"{kind}\"}} {limit}"
            );
        }
        want.push_str("# TYPE tierstore_upstream_answers_refused_total counter\n");
        for (kind, count) in ANSWER_KINDS.iter().zip(1..) {
            let _ = writeln!(
                want,
                "tierstore_upstream_answers_refused_total{{kind=\"{kind}\"}} {count}"
            );
        }
        assert_eq!(render(&short), want);
        assert_eq!(want.lines().count(), 2 + 2 * ANSWER_KINDS.len());
    }

    /// Asserts that an upstream with no caps (not an S3 store) shows both families, every limit
    /// and every count 0.
    #[test]
    fn an_upstream_with_no_caps_shows_its_limits_as_0() {
        let text = render(&ShortObjects::default());
        assert_eq!(text.lines().count(), 2 + 2 * ANSWER_KINDS.len(), "{text}");
        assert!(
            text.lines()
                .filter(|line| !line.starts_with('#'))
                .all(|line| line.ends_with(" 0")),
            "{text}"
        );
    }
}
