//! Synthetic provider/model choices; not a catalogue of live entitlements.
//! Static dispatch, no network, auth or provider objects.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Model {
    Generic,
    Copilot,
    #[default]
    Claude,
    Codex,
    AmazonQuick,
}

impl Model {
    pub const CHOICES: [Self; 4] = [Self::Copilot, Self::Claude, Self::Codex, Self::AmazonQuick];

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "copilot" | "copilot/mock" => Self::Copilot,
            "claude" | "claude/mock" => Self::Claude,
            "codex" | "codex/mock" => Self::Codex,
            "quick" | "quick/mock" => Self::AmazonQuick,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Generic => "Generic",
            Self::Copilot => "Copilot",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::AmazonQuick => "Amazon Quick",
        }
    }

    pub fn command(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Copilot => "copilot",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::AmazonQuick => "quick",
        }
    }

    // Attribution is in the recorded synthetic output, not a Core column.
    pub fn first_delta(self) -> &'static str {
        match self {
            Self::Generic => "mock: ",
            Self::Copilot => "Copilot / mock\n# Plan\n- Check the shared tool boundary.",
            Self::Claude => "Claude / mock\n# Review\n- Inspect the selected local workflow.",
            Self::Codex => {
                "Codex / mock\n# Implementation\n- Exercise the common Runtime and MCP path."
            }
            Self::AmazonQuick => {
                "Amazon Quick / mock\n# Analysis\n- Use a synthetic result, not enterprise data."
            }
        }
    }

    pub fn last_delta(self) -> &'static str {
        match self {
            Self::Generic => "finished",
            _ => "Synthetic turn finished. No remote request.",
        }
    }
}

/// Finite mock workflow; no provider objects, queue or retained tool results.
/// Each transition is driven by the committed result notification.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Step {
    Single,
    Collect,
    Verify,
    Summarize,
    Done,
    CompletedWorkflow,
    Denied,
    Failed,
}

impl Step {
    pub const MAX_REQUESTS: u8 = 3;

    pub fn action(self) -> Option<&'static str> {
        Some(match self {
            Self::Single | Self::Collect => r#"mock.echo: {"text":"hello"}"#,
            Self::Verify => r#"mock.echo: {"text":"verify"}"#,
            Self::Summarize => r#"mock.echo: {"text":"summary"}"#,
            _ => return None,
        })
    }

    pub fn delta(self) -> Option<&'static str> {
        Some(match self {
            Self::Verify => {
                "Collection result received.\n# Verify\n- Request an independent synthetic check."
            }
            Self::Summarize => {
                "Verification result received.\n# Summarize\n- Request a synthetic summary."
            }
            _ => return None,
        })
    }

    pub fn result(self, result: &str) -> Self {
        // This is the deliberately narrow synthetic server contract, not
        // a general MCP content schema or a real verification of evidence.
        let expected = match self {
            Self::Single | Self::Collect => r#"{"content":[{"text":"hello","type":"text"}]}"#,
            Self::Verify => r#"{"content":[{"text":"verify","type":"text"}]}"#,
            Self::Summarize => r#"{"content":[{"text":"summary","type":"text"}]}"#,
            _ => return Self::Failed,
        };
        if result != expected {
            return Self::Failed;
        }
        match self {
            Self::Collect => Self::Verify,
            Self::Verify => Self::Summarize,
            Self::Single => Self::Done,
            Self::Summarize => Self::CompletedWorkflow,
            _ => Self::Failed,
        }
    }

    pub fn denied(self) -> Self {
        if self == Self::Single {
            Self::Done
        } else {
            Self::Denied
        }
    }

    pub fn terminal(self, model: Model) -> &'static str {
        match self {
            Self::CompletedWorkflow => "Workflow completed: all three synthetic results received.",
            Self::Denied => "Workflow stopped: tool denied. Remaining tools were not requested.",
            Self::Failed => "Workflow failed: unexpected synthetic result.",
            _ => model.last_delta(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_byte_model_and_explicit_mock_choices() {
        assert_eq!(std::mem::size_of::<Model>(), 1);
        for model in Model::CHOICES {
            assert_eq!(Model::parse(model.command()), Some(model));
            assert_eq!(
                Model::parse(&format!("{}/mock", model.command())),
                Some(model)
            );
            assert!(model.first_delta().starts_with(model.name()));
        }
        assert!(Model::parse("claude/live").is_none());
    }
    #[test]
    fn workflow_is_one_byte_and_advances_only_on_expected_results() {
        assert_eq!(std::mem::size_of::<Step>(), 1);
        let mut step = Step::Collect;
        for (text, expected) in [
            ("hello", Step::Verify),
            ("verify", Step::Summarize),
            ("summary", Step::CompletedWorkflow),
        ] {
            assert!(step.action().is_some());
            let response = format!(r#"{{"content":[{{"text":"{text}","type":"text"}}]}}"#);
            assert_eq!(step.result(&response), expected);
            assert_eq!(step.result(r#"{"content":[]}"#), Step::Failed);
            assert_eq!(step.denied(), Step::Denied);
            step = expected;
        }
        assert!(step.action().is_none());
        assert!(Step::Failed.action().is_none());
        assert!(Step::Denied.action().is_none());
        assert_eq!(Step::Single.denied(), Step::Done);
    }
}
