//! Optional acceptance predicate. The caller is the trusted local boundary,
//! not the model. No retained gate registry, policy engine or artifact store.
use std::{borrow::Cow, io};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan<'a> {
    candidate: &'a str,
    checks: Vec<&'a str>,
    #[serde(borrow)]
    brief: Cow<'a, str>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Review<'a> {
    candidate: &'a str,
    verdict: Verdict,
    #[serde(borrow)]
    blockers: Vec<Cow<'a, str>>,
    #[serde(borrow)]
    evidence: Cow<'a, str>,
}

#[derive(serde::Deserialize, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}

/// Actual observations supplied by trusted execution code. Never construct
/// these from model output. Each receipt belongs to one immutable candidate.
#[derive(serde::Serialize)]
pub struct CheckReceipt<'a> {
    pub candidate: &'a str,
    pub check: &'a str,
    pub exit_code: Option<i32>,
}

/// Caller must verify candidate identity independently and keep the snapshot
/// immutable throughout evaluation and recording. A revision ID is not a
/// substitute for verifying the actual artifact under review.
pub struct Evidence<'a> {
    pub current_candidate: &'a str,
    pub checks: &'a [CheckReceipt<'a>],
}

fn valid_candidate(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn valid_check(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(serde::Serialize)]
pub(crate) struct Decision<'a> {
    pub accepted: bool,
    pub reason: &'static str,
    candidate: &'a str,
    current_candidate: &'a str,
    checks: &'a [CheckReceipt<'a>],
}

pub(crate) fn evaluate<'a>(
    brief: &'a str,
    review: Option<&str>,
    evidence: Evidence<'a>,
) -> io::Result<Decision<'a>> {
    let plan: Plan<'_> =
        serde_json::from_str(brief).map_err(|_| invalid("invalid frozen acceptance plan"))?;
    if !valid_candidate(plan.candidate)
        || plan.brief.trim().is_empty()
        || plan.checks.is_empty()
        || plan.checks.len() > 32
        || plan
            .checks
            .iter()
            .enumerate()
            .any(|(i, check)| !valid_check(check) || plan.checks[..i].contains(check))
    {
        return Err(invalid("invalid candidate or required checks"));
    }
    if !valid_candidate(evidence.current_candidate)
        || evidence.checks.len() > 32
        || evidence
            .checks
            .iter()
            .any(|c| !valid_candidate(c.candidate) || !valid_check(c.check))
    {
        return Err(invalid("invalid trusted evidence envelope"));
    }

    // At most 32 x 32 comparisons; no maps or retained pass flags. Every required
    // check has exactly one receipt, all receipts refer to the current candidate.
    let reason = if plan.candidate != evidence.current_candidate {
        "candidate-changed"
    } else if evidence.checks.len() != plan.checks.len()
        || plan.checks.iter().any(|check| {
            let mut matching = evidence.checks.iter().filter(|r| r.check == *check);
            !matches!(matching.next(), Some(r) if r.candidate == plan.candidate && r.exit_code == Some(0))
                || matching.next().is_some()
        })
    {
        "required-check-not-proven"
    } else {
        match review.and_then(|s| serde_json::from_str::<Review<'_>>(s).ok()) {
            Some(r) if r.candidate == plan.candidate
                && r.verdict == Verdict::Pass
                && r.blockers.is_empty()
                && !r.evidence.trim().is_empty() => "accepted",
            _ => "independent-review-not-proven",
        }
    };
    Ok(Decision {
        accepted: reason == "accepted",
        reason,
        candidate: plan.candidate,
        current_candidate: evidence.current_candidate,
        checks: evidence.checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn exact_candidate_and_all_required_checks_are_mandatory() {
        let plan = format!(
            r#"{{"candidate":"{A}","checks":["test","lint"],"brief":"Review invariant"}} "#
        );
        let review = format!(
            r#"{{"candidate":"{A}","verdict":"PASS","blockers":[],"evidence":"Independent findings"}} "#
        );
        let ok = [
            CheckReceipt {
                candidate: A,
                check: "test",
                exit_code: Some(0),
            },
            CheckReceipt {
                candidate: A,
                check: "lint",
                exit_code: Some(0),
            },
        ];
        let result =
            |current_candidate: &str, checks: &[CheckReceipt<'_>], review: Option<&str>| {
                evaluate(
                    &plan,
                    review,
                    Evidence {
                        current_candidate,
                        checks,
                    },
                )
                .unwrap()
                .accepted
            };
        assert!(result(A, &ok, Some(&review)));
        assert!(!result(B, &ok, Some(&review)));
        assert!(!result(A, &ok[..1], Some(&review)));
        assert!(!result(A, &ok, None));
        for (candidate, check, exit_code) in [
            (B, "lint", Some(0)),
            (A, "test", Some(0)),
            (A, "lint", Some(1)),
            (A, "lint", None),
        ] {
            let checks = [
                CheckReceipt {
                    candidate: A,
                    check: "test",
                    exit_code: Some(0),
                },
                CheckReceipt {
                    candidate,
                    check,
                    exit_code,
                },
            ];
            assert!(!result(A, &checks, Some(&review)));
        }
        for text in [
            review.replace("PASS", "FAIL"),
            review.replace("PASS", "INCONCLUSIVE"),
            review.replace("[]", r#"["unresolved"]"#),
            review.replace(A, B),
            review.replace("Independent findings", ""),
            format!(
                r#"{{"candidate":"{A}","verdict":"FAIL","verdict":"PASS","blockers":[],"evidence":"text"}}"#
            ),
            "PASS".to_owned(),
        ] {
            assert!(!result(A, &ok, Some(&text)), "{text}");
        }
    }

    #[test]
    fn invalid_or_duplicate_criteria_cannot_pass() {
        for checks in [r#"[]"#, r#"["test","test"]"#, r#"[""]"#] {
            let plan = format!(r#"{{"candidate":"{A}","checks":{checks},"brief":"Review"}}"#);
            assert!(
                evaluate(
                    &plan,
                    None,
                    Evidence {
                        current_candidate: A,
                        checks: &[]
                    }
                )
                .is_err()
            );
        }
    }
}
