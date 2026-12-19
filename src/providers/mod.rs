//! Shared provider codecs, history projection and optional profile support.
//! Provider authorization and transport remain with the individual adapters.

pub(crate) mod history;
#[cfg(any(test, feature = "fixtures"))]
pub mod mock;
#[cfg(all(
    unix,
    any(
        feature = "chatgpt-plan",
        feature = "copilot-direct",
        feature = "claude-api"
    )
))]
pub(crate) mod support;
pub mod wire;
