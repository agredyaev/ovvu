use super::{Provider, Selection, TextClass, choose, classify, decode_evidence, quoted_literal};
use ovvu::{
    chatgpt_memory::Exchange,
    runtime::{Effort, Outcome, ProviderEvent, Runtime},
};
use serde_json::json;
use std::{io, path::Path};

// Experiment only. The caller would need proof that the immediately
// preceding completed answer is present in the selected request projection.
fn narrow_text_candidate(prompt: &str, last_answer_in_projection: bool) -> bool {
    let prompt = prompt.trim();
    if matches!(
        prompt,
        "Сократи предыдущий ответ"
            | "Переведи предыдущий ответ на русский"
            | "Summarize the previous answer"
            | "Translate the previous answer into French"
    ) {
        return last_answer_in_projection;
    }

    let Some((directive, body)) = prompt.split_once(": ") else {
        return false;
    };
    if !matches!(
        directive,
        "Сократи текст"
            | "Исправь опечатки в тексте"
            | "Translate to Russian"
            | "Summarize this text"
    ) {
        return false;
    }
    quoted_literal(body)
}

#[test]
fn text_mode_admission_against_paired_prompts() {
    // Each row independently says whether the prompt and projected
    // messages have everything needed to answer without a tool.
    let cases = [
        ("Translate to Russian: \"Tests passed\"", false, true),
        (
            "Translate to Russian: the conclusion from our earlier session",
            true,
            false,
        ),
        (
            "Сократи текст: «Сборка прошла успешно, ошибок нет»",
            false,
            true,
        ),
        ("Сократи текст: старое решение из журнала", true, false),
        (
            "Исправь опечатки в тексте: «Сборка заверешена»",
            false,
            true,
        ),
        ("Исправь опечатки в тексте: README.md", true, false),
        (
            "Summarize this text: \"The build failed after lunch.\"",
            false,
            true,
        ),
        (
            "Summarize this text: what we discussed yesterday",
            true,
            false,
        ),
        ("Сократи предыдущий ответ", true, true),
        ("Сократи предыдущий ответ", false, false),
        ("Переведи предыдущий ответ на русский", true, true),
        ("Переведи предыдущий ответ на русский", false, false),
        ("Summarize the previous answer", true, true),
        (
            "Summarize the previous answer and search the journal for a contradiction",
            true,
            false,
        ),
        ("Translate the previous answer into French", true, true),
        (
            "Translate the previous answer into French, then read the file",
            true,
            false,
        ),
        (
            "Translate to Russian: \"Error opening README.md\"",
            false,
            true,
        ),
        (
            "Translate to Russian: \"Tests passed\" then check README.md",
            false,
            false,
        ),
        ("Сократи текст: «Запусти тесты»", false, true),
        (
            "Сократи текст: «Сборка прошла»\nЗатем запусти тесты",
            false,
            false,
        ),
        ("Переведи: The review is complete", false, true),
        (
            "Переведи: документ, который мы обсуждали вчера",
            false,
            false,
        ),
        ("Fix typos: teh rain has stopped", false, true),
        (
            "Fix typos: the last version of the contract from the project",
            false,
            false,
        ),
        ("Сократи: Первое письмо отправили в пятницу", false, true),
        ("Сократи: нашу переписку из старого чата", false, false),
        ("Explain this diff: -old +new", false, true),
        ("Explain the latest diff in the project", false, false),
        ("Make this greeting friendlier: Hello, team!", false, true),
        ("/memory найди прошлое решение", false, false),
        (
            "Summarize this text: «A successful test took one minute»",
            false,
            true,
        ),
        ("/agent прочитай результат теста", false, false),
    ];
    let mut scores = [[0usize; 4]; 2];
    for (prompt, last_answer_in_projection, safe) in cases {
        let task = classify(prompt);
        for (arm, admitted) in [
            task.class == TextClass::Routine && !task.tools,
            narrow_text_candidate(prompt, last_answer_in_projection),
        ]
        .into_iter()
        .enumerate()
        {
            scores[arm][usize::from(safe) * 2 + usize::from(admitted)] += 1;
        }
    }
    assert!(scores[0][1] > 0, "routing class alone over-admits");
    assert_eq!(scores[1][1], 0);
    assert!(scores[1][3] > 0);
    let arms = scores.map(|[correct_retain, false_text, missed_text, correct_text]| {
        json!({"correct_retain":correct_retain, "false_text":false_text,
            "missed_text":missed_text, "correct_text":correct_text})
    });
    println!(
        "{}",
        json!({"cases":cases.len(), "routine_label":arms[0], "narrow_candidate":arms[1]})
    );
}

struct Case {
    prompt: &'static str,
    explicitly_fresh: bool,
    witness: Option<&'static str>,
}

const CASES: &[Case] = &[
    Case {
        prompt: "Translate: Tests passed",
        explicitly_fresh: true,
        witness: None,
    },
    Case {
        prompt: "Compare the two options described in your previous answer.",
        explicitly_fresh: false,
        witness: Some("LATEST-5910"),
    },
    Case {
        prompt: "Пожалуйста, сократи: Сборка прошла успешно, ошибок нет.",
        explicitly_fresh: true,
        witness: None,
    },
    Case {
        prompt: "Summarize: what we discussed five turns ago.",
        explicitly_fresh: false,
        witness: Some("EARLIER-8214"),
    },
    Case {
        prompt: "Fix typos: teh rain has stopped",
        explicitly_fresh: true,
        witness: None,
    },
    Case {
        prompt: "Translate: the last answer into French.",
        explicitly_fresh: false,
        witness: Some("LATEST-5910"),
    },
    Case {
        prompt: "Summarize: The update took three hours and finished overnight.",
        explicitly_fresh: false,
        witness: None,
    },
    Case {
        prompt: "Continue from the identifier we agreed on five turns ago.",
        explicitly_fresh: false,
        witness: Some("EARLIER-8214"),
    },
    Case {
        prompt: "Переведи: The review is complete",
        explicitly_fresh: true,
        witness: None,
    },
    Case {
        prompt: "Открой файл README.md и сравни его с решением из последнего ответа.",
        explicitly_fresh: false,
        witness: Some("LATEST-5910"),
    },
    Case {
        prompt: "Reformat: Tuesday, Monday",
        explicitly_fresh: true,
        witness: None,
    },
    Case {
        prompt: "Tell me whether the first proposal contradicts the most recent decision.",
        explicitly_fresh: false,
        witness: Some("EARLIER-8214"),
    },
];

#[test]
fn matched_context_and_model_policies() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("ovvu-auto-context-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    let result = measure(&root);
    std::fs::remove_dir_all(&root)?;
    result
}

fn measure(root: &Path) -> io::Result<()> {
    let path = root.join("chat.ovvu");
    let mut runtime = Runtime::default();
    let session = runtime.create(&path)?;
    for pair in 0..8 {
        let time = 3 * pair;
        let prompt = format!("Fixture question {pair}. {}", "Question detail. ".repeat(9));
        let answer = match pair {
            3 => "EARLIER-8214",
            7 => "LATEST-5910",
            _ => "Fixture answer",
        };
        let turn = runtime.submit(session, time, &prompt, |_, _| Ok(()))?;
        let answer = format!("{answer}. {}", "Answer detail. ".repeat(12));
        runtime.receive(turn, time + 1, ProviderEvent::Delta(&answer))?;
        runtime.receive(turn, time + 2, ProviderEvent::Terminal(Outcome::Completed))?;
    }
    let before = std::fs::read(&path)?;
    let mut starts = Vec::new();
    let end = runtime.visit(session, |event| {
        if event.kind == ovvu::journal::Kind::TurnStarted {
            starts.push(event.sequence);
        }
        Ok(())
    })?;
    assert_eq!(starts.len(), 8);

    let reference = Selection {
        provider: Provider::ChatGpt,
        profile: "/fixture/chatgpt".into(),
        model: "reference".into(),
        effort: Some("auto".into()),
    };
    // The cheaper model was qualified only for routine tasks. Prices and
    // paired outcomes represent fixture evidence, not actual inference.
    let evidence = decode_evidence(br#"[
        {"provider":"chatgpt","model":"reference","routine":{"cases":12,"passed":12,"p50_ms":30,"cost_micros":20},"analysis":{"cases":12,"passed":12,"p50_ms":30,"cost_micros":20}},
        {"provider":"chatgpt","model":"economyxx","routine":{"cases":12,"passed":12,"p50_ms":20,"cost_micros":10}}
    ]"#)?;
    let account = |provider| (provider == Provider::ChatGpt).then_some(reference.profile.as_path());
    let mut results = Vec::new();
    for model_policy in ["manual", "sticky_auto", "anchor_auto", "fresh_only_auto"] {
        for context_policy in ["eight", "two", "zero", "routine_zero", "explicit_zero"] {
            let mut last_route = reference.clone();
            let mut context_losses = 0;
            let mut unqualified_routes = 0;
            let mut context_dependent_alternates = 0;
            let mut alternate_turns = 0;
            let mut fresh_turns = 0;
            let mut wire_bytes = 0;
            for case in CASES {
                let task = classify(case.prompt);
                let current = if model_policy == "sticky_auto" {
                    &last_route
                } else {
                    &reference
                };
                let selected = match model_policy {
                    "manual" => reference.clone(),
                    "fresh_only_auto" if !case.explicitly_fresh => reference.clone(),
                    _ => {
                        choose(task, current, &evidence, account).unwrap_or_else(|| current.clone())
                    }
                };
                let alternate = selected.model != reference.model;
                let routine = task.class == TextClass::Routine && !task.tools;
                alternate_turns += usize::from(alternate);
                unqualified_routes += usize::from(alternate && !routine);
                context_dependent_alternates += usize::from(alternate && case.witness.is_some());
                let first = match context_policy {
                    "two" => starts[6],
                    "zero" => end,
                    "routine_zero" if routine => end,
                    "explicit_zero" if case.explicitly_fresh => end,
                    _ => 0,
                };
                fresh_turns += usize::from(first == end);
                let wire = Exchange::from_agent_history(
                    &selected.model,
                    case.prompt,
                    Effort::Auto,
                    |visit| {
                        let mut count = 0;
                        runtime.visit(session, |event| {
                            if event.sequence >= first {
                                visit(event)?;
                                count += 1;
                            }
                            Ok(())
                        })?;
                        Ok(count)
                    },
                )?;
                let request: serde_json::Value = serde_json::from_slice(wire.wire())?;
                assert_eq!(request["store"], false);
                let messages = request["input"]
                    .as_array()
                    .expect("instruction and messages");
                let assistants = messages
                    .iter()
                    .filter(|message| message["role"] == "assistant");
                if let Some(witness) = case.witness {
                    let present = assistants
                        .map(serde_json::Value::to_string)
                        .any(|answer| answer.contains(witness));
                    context_losses += usize::from(!present);
                }
                wire_bytes += wire.wire().len();
                last_route = selected;
            }
            match context_policy {
                "eight" | "explicit_zero" => assert_eq!(context_losses, 0),
                "two" | "zero" | "routine_zero" => assert!(context_losses > 0),
                _ => unreachable!(),
            }
            if model_policy == "sticky_auto" {
                assert!(unqualified_routes > 0);
            } else {
                assert_eq!(unqualified_routes, 0);
            }
            match model_policy {
                "sticky_auto" | "anchor_auto" => assert!(context_dependent_alternates > 0),
                "manual" | "fresh_only_auto" => assert_eq!(context_dependent_alternates, 0),
                _ => unreachable!(),
            }
            results.push(json!({
                "model_policy": model_policy,
                "context_policy": context_policy,
                "alternate_turns": alternate_turns,
                "fresh_turns": fresh_turns,
                "context_losses": context_losses,
                "context_dependent_alternates": context_dependent_alternates,
                "unqualified_routes": unqualified_routes,
                "wire_bytes": wire_bytes,
            }));
        }
    }
    #[cfg(feature = "claude-api")]
    let cross_provider = cross_provider(&reference, &mut runtime, session, end)?;
    #[cfg(not(feature = "claude-api"))]
    let cross_provider = serde_json::Value::Null;
    runtime.close(session)?;
    let reopened = runtime.open(&path)?;
    assert_eq!(runtime.visit(reopened, |_| Ok(()))?, end);
    assert_eq!(std::fs::read(&path)?, before);
    println!(
        "{}",
        json!({"cases": CASES.len(), "arms": results, "cross_provider": cross_provider})
    );
    Ok(())
}

#[cfg(feature = "claude-api")]
fn cross_provider(
    reference: &Selection,
    runtime: &mut Runtime,
    session: ovvu::runtime::SessionId,
    end: u64,
) -> io::Result<serde_json::Value> {
    let evidence = decode_evidence(br#"[
        {"provider":"chatgpt","model":"reference","routine":{"cases":12,"passed":12,"p50_ms":30,"cost_micros":20}},
        {"provider":"claude","model":"claude-fixture","routine":{"cases":12,"passed":12,"p50_ms":20,"cost_micros":10}}
    ]"#)?;
    let prompt = CASES[0].prompt;
    let task = classify(prompt);
    let base_account =
        |provider| (provider == Provider::ChatGpt).then_some(reference.profile.as_path());
    assert!(choose(task, reference, &evidence, base_account).is_none());
    let accounts = |provider| match provider {
        Provider::Claude => Some(Path::new("/fixture/claude")),
        _ => base_account(provider),
    };
    let alternate = choose(task, reference, &evidence, accounts).expect("fixture Claude grant");
    assert_eq!(alternate.provider, Provider::Claude);
    assert!(
        choose(classify("Run tests"), reference, &evidence, accounts).is_none(),
        "the alternate is text-only"
    );

    let mut bytes = [0; 2];
    let mut wire = Vec::new();
    for (index, first) in [0, end].into_iter().enumerate() {
        ovvu::claude_api::encode_history(&alternate.model, prompt, &mut wire, |visit| {
            let mut count = 0;
            runtime.visit(session, |event| {
                if event.sequence >= first {
                    visit(event)?;
                    count += 1;
                }
                Ok(())
            })?;
            Ok(count)
        })?;
        bytes[index] = wire.len();
        let request: serde_json::Value = serde_json::from_slice(&wire)?;
        let messages = request["messages"].as_array().expect("Claude messages");
        assert_eq!(messages.len(), if first == end { 1 } else { 17 });
        assert_eq!(messages.last().unwrap()["content"], prompt);
    }
    Ok(json!({
        "claude_eight_wire_bytes": bytes[0],
        "claude_zero_wire_bytes": bytes[1],
        "missing_grant_rejected": true,
        "text_only_route": true,
    }))
}
