pub mod acceptance;
pub mod catalog;
pub mod chatgpt_plan;
pub mod columns;
pub mod composer;
pub mod journal;
pub mod matrix;
pub mod mcp;
pub mod mcp_http;
pub mod mcp_stdio;
#[cfg(unix)]
pub mod process;
#[cfg(any(test, feature = "fixtures"))]
pub mod provider;
#[cfg(all(unix, feature = "chatgpt-plan"))]
mod provider_support;
pub mod runtime;
mod skills;
mod sse;
pub mod transcript;
pub mod transport;
pub mod viewport;
