//! Foreground-only routing. Account opt-in and matched evidence are supplied
//! by the launcher. This module has no network or history authority.
use super::launcher::{Provider, Selection};

#[cfg(all(test, feature = "chatgpt-plan"))]
mod context_ab;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TextClass {
    Routine,
    Analysis,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Task {
    pub class: TextClass,
    pub tools: bool,
}

pub(super) enum AutoTurn {
    Text,
    Standard(Option<Selection>),
}

pub(super) enum TextSource {
    Literal,
    PreviousAnswer,
}

fn quoted_literal(body: &str) -> bool {
    body.strip_prefix('«')
        .and_then(|text| text.strip_suffix('»'))
        .or_else(|| {
            body.strip_prefix('"')
                .and_then(|text| text.strip_suffix('"'))
        })
        .is_some_and(|text| {
            !text.trim().is_empty()
                && !text
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '«' | '»' | '"'))
        })
}

pub(super) fn automatic_text(selection: &Selection, prompt: &str) -> Option<TextSource> {
    if selection.provider != Provider::ChatGpt || selection.model != "gpt-6-luna" {
        return None;
    }
    let prompt = prompt.trim();
    if one_of(
        prompt,
        &[
            "переведи предыдущий ответ на русский",
            "translate the previous answer into french",
        ],
    ) {
        return Some(TextSource::PreviousAnswer);
    }
    let (directive, body) = prompt.split_once(": ")?;
    (one_of(directive, &["translate to russian", "переведи на русский"]) && quoted_literal(body))
        .then_some(TextSource::Literal)
}

impl Task {
    pub fn label(self) -> &'static str {
        match (self.tools, self.class) {
            (true, _) => "tools",
            (false, TextClass::Routine) => "routine",
            (false, TextClass::Analysis) => "analysis",
        }
    }
}

fn one_of(value: &str, choices: &[&str]) -> bool {
    choices.iter().any(|choice| {
        if value.is_ascii() {
            value.eq_ignore_ascii_case(choice)
        } else {
            value
                .chars()
                .flat_map(char::to_lowercase)
                .eq(choice.chars())
        }
    })
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

fn verb(directive: &str) -> &str {
    words(directive)
        .find(|word| {
            !one_of(
                word,
                &[
                    "can",
                    "could",
                    "would",
                    "you",
                    "please",
                    "just",
                    "kindly",
                    "пожалуйста",
                    "можешь",
                    "можете",
                    "мне",
                    "нужно",
                    "чтобы",
                    "ты",
                    "кратко",
                ],
            )
        })
        .unwrap_or("")
}

fn refers_to_path(token: &str) -> bool {
    let token = token.trim_matches(|c: char| {
        matches!(
            c,
            '\'' | '"' | '`' | '«' | '»' | '“' | '”' | '(' | ')' | '[' | ']' | ',' | '.' | ':'
        )
    });
    token.starts_with('/')
        || token.starts_with("~/")
        || token.contains('/')
        || token.rsplit_once('.').is_some_and(|(_, ext)| {
            one_of(
                ext,
                &[
                    "rs", "md", "txt", "toml", "json", "yaml", "yml", "log", "csv", "py", "js",
                    "ts", "sh", "sql", "go", "html", "ini",
                ],
            )
        })
}

fn local_source(directive: &str) -> bool {
    directive.split_whitespace().any(refers_to_path)
        || words(directive).any(|word| {
            one_of(
                word,
                &[
                    "file",
                    "files",
                    "repo",
                    "repository",
                    "workspace",
                    "journal",
                    "checkout",
                    "branch",
                    "commit",
                    "cargo",
                    "git",
                    "файл",
                    "файлы",
                    "файла",
                    "файлов",
                    "репозиторий",
                    "репозитории",
                    "журнал",
                    "журналу",
                    "ветка",
                    "ветке",
                    "сессии",
                ],
            )
        })
}

fn requests_tools(directive: &str, supplied: bool) -> bool {
    let action = verb(directive);
    if one_of(
        action,
        &[
            "run",
            "execute",
            "apply",
            "fix",
            "edit",
            "delegate",
            "test",
            "запусти",
            "выполни",
            "примени",
            "почини",
            "исправь",
            "измени",
            "делегируй",
        ],
    ) {
        return true;
    }
    let source = local_source(directive);
    if one_of(
        action,
        &[
            "inspect",
            "read",
            "review",
            "open",
            "check",
            "find",
            "открой",
            "прочитай",
            "проверь",
            "найди",
            "посмотри",
            "достань",
        ],
    ) {
        let reasoning = words(directive).any(|word| {
            one_of(
                word,
                &["claim", "argument", "reasoning", "вывод", "рассуждение"],
            )
        });
        return source || (!supplied && !reasoning);
    }
    source
        && one_of(
            action,
            &[
                "compare",
                "make",
                "send",
                "translate",
                "summarize",
                "extract",
                "сравни",
                "сделай",
                "переведи",
                "извлеки",
                "покажи",
            ],
        )
}

fn routine_transform(directive: &str) -> bool {
    let action = verb(directive);
    if one_of(
        action,
        &[
            "translate",
            "summarize",
            "rephrase",
            "rewrite",
            "extract",
            "proofread",
            "shorten",
            "trim",
            "переведи",
            "сократи",
            "переформулируй",
            "извлеки",
            "вытащи",
            "выпиши",
            "перепиши",
            "перескажи",
        ],
    ) {
        return true;
    }
    // A generic action needs an explicit bounded textual target.
    let text_target = words(directive).any(|word| {
        one_of(
            word,
            &[
                "typo",
                "spelling",
                "grammar",
                "wording",
                "shorter",
                "concise",
                "json",
                "csv",
                "list",
                "checklist",
                "bullets",
                "number",
                "total",
                "опечатку",
                "грамматику",
                "орфографию",
                "фразу",
                "фразе",
                "короче",
                "краткий",
                "пересказ",
                "вежливее",
                "список",
                "номер",
                "сумму",
            ],
        )
    });
    text_target
        && one_of(
            action,
            &[
                "fix",
                "correct",
                "convert",
                "format",
                "make",
                "give",
                "find",
                "simplify",
                "исправь",
                "сделай",
                "преврати",
                "составь",
                "проверь",
                "отредактируй",
                "найди",
            ],
        )
}

pub(super) fn classify(prompt: &str) -> Task {
    let prompt = prompt.trim();
    let (directive, payload) = prompt
        .split_once([':', '\n', '"', '«', '“', '`'])
        .map_or((prompt, ""), |(head, body)| (head, body.trim()));
    // A path where supplied material was expected still refers to local data.
    let payload_path = payload
        .split_whitespace()
        .next()
        .is_some_and(refers_to_path);
    let supplied = !payload.is_empty() && !payload_path;
    let routine = supplied && routine_transform(directive) && !local_source(directive);
    let tools = prompt == "/agent"
        || prompt.starts_with("/agent ")
        || prompt == "/memory"
        || prompt.starts_with("/memory ")
        || (payload_path && routine_transform(directive))
        || (!routine
            && directive
                .split(['?', ';'])
                .flat_map(|clause| clause.split(" then "))
                .flat_map(|clause| clause.split(" затем "))
                .any(|clause| requests_tools(clause, supplied)));
    Task {
        tools,
        class: if routine && !tools {
            TextClass::Routine
        } else {
            TextClass::Analysis
        },
    }
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Score {
    cases: u16,
    passed: u16,
    p50_ms: u32,
    cost_micros: Option<u32>,
    pass_mask: Option<u64>,
}

impl Score {
    fn valid(self) -> bool {
        self.cases >= 10
            && self.passed <= self.cases
            && self.p50_ms != 0
            && self.pass_mask.is_none_or(|mask| {
                self.cases <= 64
                    && (self.cases == 64 || mask.checked_shr(u32::from(self.cases)) == Some(0))
                    && mask.count_ones() == u32::from(self.passed)
            })
    }

    fn meets_floor(self) -> bool {
        self.valid() && u32::from(self.passed) * 10 >= u32::from(self.cases) * 9
    }
    fn covers(self, reference: Self) -> bool {
        if self.cases != reference.cases || self.passed < reference.passed {
            return false;
        }
        // A perfect candidate covers every case. Otherwise use matched
        // per-case outcomes, since aggregate scores can hide substitutions.
        self.passed == self.cases
            || matches!(
                (self.pass_mask, reference.pass_mask),
                (Some(candidate), Some(baseline)) if baseline & !candidate == 0
            )
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Evidence {
    provider: Provider,
    model: String,
    routine: Option<Score>,
    analysis: Option<Score>,
}

impl Evidence {
    pub fn valid(&self) -> bool {
        !self.model.is_empty()
            && self.model.len() <= 256
            && self.model.bytes().all(|b| b.is_ascii_graphic())
            && [self.routine, self.analysis]
                .into_iter()
                .flatten()
                .all(Score::valid)
    }

    fn score(&self, class: TextClass) -> Option<Score> {
        match class {
            TextClass::Routine => self.routine,
            TextClass::Analysis => self.analysis,
        }
    }
}

pub(super) fn decode_evidence(bytes: &[u8]) -> std::io::Result<Vec<Evidence>> {
    let invalid = || std::io::Error::other("invalid Auto evidence");
    let rows: Vec<Evidence> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if rows.len() > 32
        || rows.iter().enumerate().any(|(i, row)| {
            !row.valid()
                || rows[..i]
                    .iter()
                    .any(|old| old.provider == row.provider && old.model == row.model)
        })
    {
        return Err(invalid());
    }
    // A report represents one matched corpus per class.
    for class in [TextClass::Routine, TextClass::Analysis] {
        let mut scores = rows.iter().filter_map(|row| row.score(class));
        if let Some(first) = scores.next()
            && scores.any(|score| score.cases != first.cases)
        {
            return Err(invalid());
        }
    }
    Ok(rows)
}

pub(super) fn choose<'a>(
    task: Task,
    current: &Selection,
    evidence: &[Evidence],
    account: impl Fn(Provider) -> Option<&'a std::path::Path>,
) -> Option<Selection> {
    let eligible = |provider: Provider| {
        provider.blocked().is_none() && (!task.tools || provider == Provider::ChatGpt)
    };
    let current_entry = evidence
        .iter()
        .find(|row| row.provider == current.provider && row.model == current.model);
    let reference = current_entry.and_then(|row| row.score(task.class));
    // Keep an eligible current route until it has a matched measurement.
    if eligible(current.provider) && reference.is_none() {
        return None;
    }
    let comparable_prices = evidence
        .iter()
        .filter(|row| eligible(row.provider) && account(row.provider).is_some())
        .filter_map(|row| row.score(task.class))
        .all(|score| score.cost_micros.is_some());
    let mut chosen: Option<(&Evidence, Score, &std::path::Path)> = None;
    for row in evidence {
        if !eligible(row.provider)
            || (row.provider == current.provider && row.model == current.model)
        {
            continue;
        }
        let Some(score) = row.score(task.class).filter(|s| s.meets_floor()) else {
            continue;
        };
        let benchmark = if eligible(current.provider) {
            reference
        } else {
            None
        };
        if let Some(baseline) = benchmark {
            if baseline.cases != score.cases {
                continue;
            }
            if task.class == TextClass::Routine {
                let (Some(baseline_cost), Some(cost)) = (baseline.cost_micros, score.cost_micros)
                else {
                    continue;
                };
                if !score.covers(baseline)
                    || cost > baseline_cost
                    || !better(task.class, score, baseline, true)
                {
                    continue;
                }
            } else if baseline.meets_floor()
                && !better(task.class, score, baseline, comparable_prices)
            {
                continue;
            }
        }
        let Some(profile) = account(row.provider) else {
            continue;
        };
        if chosen.as_ref().is_none_or(|(_, previous, _)| {
            previous.cases == score.cases
                && better(
                    task.class,
                    score,
                    *previous,
                    task.class == TextClass::Routine || comparable_prices,
                )
        }) {
            chosen = Some((row, score, profile));
        }
    }
    chosen.map(|(row, _, profile)| Selection {
        provider: row.provider,
        profile: profile.to_owned(),
        model: row.model.clone(),
        effort: (row.provider == Provider::ChatGpt).then(|| "auto".into()),
    })
}

fn better(class: TextClass, a: Score, b: Score, comparable_prices: bool) -> bool {
    // All compared rows have the same measured case count. Missing prices
    // don't enter the ordering. A tie keeps the existing selection.
    let price = match (comparable_prices, a.cost_micros, b.cost_micros) {
        (true, Some(a), Some(b)) => b.cmp(&a),
        _ => std::cmp::Ordering::Equal,
    };
    let quality = a.passed.cmp(&b.passed);
    let latency = b.p50_ms.cmp(&a.p50_ms);
    match class {
        TextClass::Routine => price.then(quality).then(latency).is_gt(),
        TextClass::Analysis => quality.then(price).then(latency).is_gt(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(feature = "chatgpt-plan", feature = "claude-api"))]
    use std::path::Path;

    #[test]
    fn auto_classifies_scope_before_treating_text_as_routine() {
        for (prompt, class, tools) in [
            ("Переведи: hello", TextClass::Routine, false),
            (
                "Пожалуйста, сократи:\nподанный текст",
                TextClass::Routine,
                false,
            ),
            (
                "Summarize: run tests was written on a sign",
                TextClass::Routine,
                false,
            ),
            ("Translate this file: notes.txt", TextClass::Analysis, true),
            ("Explain this diff:\n-old\n+new", TextClass::Analysis, false),
            (
                "Review this supplied excerpt: text",
                TextClass::Analysis,
                false,
            ),
            ("Почини тесты", TextClass::Analysis, true),
            ("Открой файл README.md", TextClass::Analysis, true),
            ("/agent переведи: hello", TextClass::Analysis, true),
            ("/memory прежнее обсуждение", TextClass::Analysis, true),
            ("Разберись, что произошло", TextClass::Analysis, false),
        ] {
            assert_eq!(classify(prompt), Task { class, tools }, "{prompt}");
        }
    }

    #[cfg(all(feature = "chatgpt-plan", feature = "claude-api"))]
    #[test]
    fn auto_routes_matched_work_by_quality_price_and_capability() {
        let baseline = Selection {
            provider: Provider::ChatGpt,
            profile: "/accounts/chatgpt".into(),
            model: "reference".into(),
            effort: Some("auto".into()),
        };
        let report = decode_evidence(br#"[
            {"provider":"chatgpt","model":"reference","routine":{"cases":20,"passed":18,"p50_ms":11,"cost_micros":20,"pass_mask":262143},"analysis":{"cases":20,"passed":20,"p50_ms":45,"cost_micros":20}},
            {"provider":"claude","model":"peer","routine":{"cases":20,"passed":19,"p50_ms":17,"cost_micros":20,"pass_mask":524287},"analysis":{"cases":20,"passed":18,"p50_ms":32,"cost_micros":20}},
            {"provider":"quick","model":"unqualified","routine":{"cases":20,"passed":20,"p50_ms":1,"cost_micros":0}}
        ]"#).unwrap();
        let permitted = |provider| match provider {
            Provider::ChatGpt => Some(Path::new("/accounts/chatgpt")),
            Provider::Claude => Some(Path::new("/accounts/claude")),
            _ => None,
        };
        let routine = classify("Translate: a text");
        let text = choose(routine, &baseline, &report, permitted).unwrap();
        assert_eq!(text.provider, Provider::Claude);
        assert!(
            choose(
                classify("Explain the trade-off"),
                &baseline,
                &report,
                permitted
            )
            .is_none()
        );
        assert_eq!(
            choose(classify("Run tests"), &text, &report, permitted)
                .unwrap()
                .provider,
            Provider::ChatGpt
        );
        assert!(choose(routine, &baseline, &report, |_| None).is_none());
        assert!(choose(routine, &baseline, &[], permitted).is_none());
    }

    #[test]
    #[cfg(all(feature = "chatgpt-plan", feature = "claude-api"))]
    fn auto_matched_corpus_compares_with_fixed_route() {
        let baseline = Selection {
            provider: Provider::ChatGpt,
            profile: "/accounts/chatgpt".into(),
            model: "reference".into(),
            effort: Some("auto".into()),
        };
        let report = decode_evidence(br#"[
            {"provider":"chatgpt","model":"reference","routine":{"cases":20,"passed":18,"p50_ms":40,"cost_micros":20,"pass_mask":262143},"analysis":{"cases":20,"passed":20,"p50_ms":45,"cost_micros":20}},
            {"provider":"claude","model":"peer","routine":{"cases":20,"passed":19,"p50_ms":60,"cost_micros":20,"pass_mask":524287},"analysis":{"cases":20,"passed":18,"p50_ms":32,"cost_micros":20}}
        ]"#).unwrap();
        let corpus = [
            ("Translate: a source sentence", Provider::Claude),
            ("Переведи: переданный абзац", Provider::Claude),
            ("Summarize: fixture observations", Provider::Claude),
            ("Переформулируй:\nтекст", Provider::Claude),
            (
                "Explain why results contradict each other",
                Provider::ChatGpt,
            ),
            ("Why was I/O unexpectedly slow?", Provider::ChatGpt),
            ("Примени правку", Provider::ChatGpt),
            ("Переведи этот файл: note.md", Provider::ChatGpt),
            ("Run tests", Provider::ChatGpt),
            ("/agent delegate a review", Provider::ChatGpt),
        ];
        let accounts = |provider| match provider {
            Provider::ChatGpt => Some(Path::new("/accounts/chatgpt")),
            Provider::Claude => Some(Path::new("/accounts/claude")),
            _ => None,
        };
        let fixed = corpus
            .iter()
            .filter(|(_, expected)| *expected == baseline.provider)
            .count();
        let routed = corpus
            .iter()
            .filter(|(prompt, expected)| {
                choose(classify(prompt), &baseline, &report, accounts)
                    .map_or(baseline.provider, |route| route.provider)
                    == *expected
            })
            .count();
        assert_eq!((fixed, routed), (6, 10));
        println!(
            "synthetic_route_oracle_cases={} fixed_matches={fixed} auto_matches={routed}",
            corpus.len()
        );
    }

    #[test]
    #[cfg(all(feature = "chatgpt-plan", feature = "claude-api"))]
    fn auto_routine_savings_require_comparable_price_and_no_lost_cases() {
        let baseline = Selection {
            provider: Provider::ChatGpt,
            profile: "/accounts/chatgpt".into(),
            model: "reference".into(),
            effort: Some("auto".into()),
        };
        let report = decode_evidence(br#"[
            {"provider":"chatgpt","model":"reference","routine":{"cases":20,"passed":18,"p50_ms":20,"cost_micros":30,"pass_mask":262143}},
            {"provider":"claude","model":"would-regress","routine":{"cases":20,"passed":19,"p50_ms":5,"cost_micros":1,"pass_mask":1048574}},
            {"provider":"claude","model":"unknown-price","routine":{"cases":20,"passed":20,"p50_ms":5}},
            {"provider":"claude","model":"more-expensive","routine":{"cases":20,"passed":20,"p50_ms":5,"cost_micros":31}},
            {"provider":"claude","model":"cheaper","routine":{"cases":20,"passed":18,"p50_ms":24,"cost_micros":25,"pass_mask":262143}}
        ]"#).unwrap();
        let task = classify("Translate: this phrase");
        let account = |provider| match provider {
            Provider::ChatGpt => Some(Path::new("/accounts/chatgpt")),
            Provider::Claude => Some(Path::new("/accounts/claude")),
            _ => None,
        };
        assert!(choose(task, &baseline, &report[..4], account).is_none());
        assert_eq!(
            choose(task, &baseline, &report, account).unwrap().model,
            "cheaper"
        );
    }

    #[test]
    fn auto_evidence_rejects_duplicate_and_unmatched_rows() {
        for wire in [
            r#"[{"provider":"claude","model":"m"},{"provider":"claude","model":"m"}]"#,
            r#"[{"provider":"claude","model":"m","routine":{"cases":10,"passed":11,"p50_ms":20}}]"#,
            r#"[{"provider":"claude","model":"m","routine":{"cases":10,"passed":9,"p50_ms":20,"pass_mask":1534}}]"#,
            r#"[{"provider":"claude","model":"m","routine":{"cases":10,"passed":10,"p50_ms":20}},{"provider":"chatgpt","model":"m","routine":{"cases":20,"passed":20,"p50_ms":20}}]"#,
        ] {
            assert!(decode_evidence(wire.as_bytes()).is_err());
        }
    }
}
