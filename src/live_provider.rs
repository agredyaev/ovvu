//! Application-side text provider boundary. Provider auth, catalog trust,
//! history encoding and transport remain adapter-owned. No core dependency.
#[cfg(unix)]
use ovvu::{
    journal::Event,
    provider_wire::ModelChoices,
    runtime::{Effort, Usage},
};
#[cfg(unix)]
use std::sync::Arc;
use std::{io, path::Path};

#[cfg(not(feature = "claude-api"))]
pub(super) const OFFLINE_HINT: &str = "No provider selected; use tui-chatgpt";
#[cfg(feature = "claude-api")]
pub(super) const OFFLINE_HINT: &str = "No provider selected; use tui-chatgpt or tui-claude";

#[cfg(unix)]
pub(super) trait TextRequest: Send {
    /// An independent, local interruption handle, not a remote receipt.
    fn interrupt(&self) -> impl FnMut() + use<Self>;
    /// Success means a verified text-only terminal outcome.
    fn generate(self, emit: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>>;
}

pub(super) trait TextConnection: Sized {
    const NOTICE: &'static str;
    const SUPPORTS_EFFORT: bool = true;
    fn valid_model(model: &str) -> bool;

    #[cfg(unix)]
    fn supports_effort(&self) -> bool {
        Self::SUPPORTS_EFFORT
    }

    #[cfg(all(unix, not(feature = "fixtures")))]
    fn open_managed(
        _: super::launcher::Provider,
        _: &Path,
        _: impl FnOnce(&ModelChoices) -> io::Result<Option<usize>>,
    ) -> io::Result<Option<Self>> {
        Err(io::Error::other("provider unavailable"))
    }

    #[cfg(all(unix, not(feature = "fixtures")))]
    fn restore_managed(_: super::launcher::Provider, _: &Path, _: &str) -> io::Result<Self> {
        Err(io::Error::other("provider unavailable"))
    }

    #[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
    fn memory_connection(&mut self) -> Option<&mut ovvu::chatgpt_plan::live::Connection> {
        None
    }

    #[cfg(unix)]
    type Prepared<'a>: TextRequest + 'a
    where
        Self: 'a;
    #[cfg(unix)]
    fn open(profile: &Path, model: &str) -> io::Result<Self>;
    #[cfg(unix)]
    fn open_picker(
        profile: &Path,
        model: &str,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self>;
    #[cfg(unix)]
    fn choose_model(
        &mut self,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()>;
    #[cfg(unix)]
    fn model(&self) -> Arc<str>;
    /// Prepare without sending inference. Borrow only this admitted connection;
    /// the selected journal visitor and draft cannot escape in the request.
    #[cfg(unix)]
    fn prepare<'a>(
        &'a mut self,
        prompt: &str,
        effort: Effort,
        visit: impl FnMut(&mut dyn FnMut(Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    ) -> io::Result<Self::Prepared<'a>>;
}

#[cfg(all(unix, feature = "chatgpt-plan"))]
pub(super) use ovvu::chatgpt_plan::live::Connection as SelectedConnection;

#[cfg(all(unix, feature = "chatgpt-plan"))]
impl TextConnection for SelectedConnection {
    const NOTICE: &'static str = "Using ChatGPT plan. Completed turns from the selected journal are sent with each prompt. Manage usage: https://chatgpt.com/settings/usage";

    fn valid_model(model: &str) -> bool {
        ovvu::chatgpt_plan::valid_model_id(model)
    }
    type Prepared<'a> = ovvu::chatgpt_plan::live::Prepared<'a>;
    fn open(profile: &Path, model: &str) -> io::Result<Self> {
        Self::open(profile, model)
    }
    fn open_picker(
        profile: &Path,
        model: &str,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Self::open_picker(profile, model, choose)
    }
    fn choose_model(
        &mut self,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        self.choose_model(choose)
    }
    fn model(&self) -> Arc<str> {
        self.model()
    }
    fn prepare<'a>(
        &'a mut self,
        prompt: &str,
        effort: Effort,
        visit: impl FnMut(&mut dyn FnMut(Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    ) -> io::Result<Self::Prepared<'a>> {
        self.prepare_history_effort(prompt, effort, visit)
    }
}
#[cfg(all(unix, feature = "chatgpt-plan"))]
impl<'a> TextRequest for ovvu::chatgpt_plan::live::Prepared<'a> {
    fn interrupt(&self) -> impl FnMut() + use<'a> {
        self.interrupt()
    }
    fn generate(self, emit: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>> {
        self.generate_usage(emit)
    }
}

#[cfg(all(unix, feature = "claude-api"))]
impl TextConnection for ovvu::claude_api::Connection {
    const NOTICE: &'static str = "Using Claude metered API (workspace credits). Completed turns from the selected journal are sent with each prompt; up to 4096 output tokens per turn.";
    const SUPPORTS_EFFORT: bool = false;

    fn valid_model(model: &str) -> bool {
        ovvu::claude_api::valid_model(model)
    }
    type Prepared<'a> = ovvu::claude_api::Prepared<'a>;
    fn open(profile: &Path, model: &str) -> io::Result<Self> {
        Self::open(profile, model)
    }
    fn open_picker(
        profile: &Path,
        model: &str,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Self::open_picker(profile, model, choose)
    }
    fn choose_model(
        &mut self,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        self.choose_model(choose)
    }
    fn model(&self) -> Arc<str> {
        self.model()
    }
    fn prepare<'a>(
        &'a mut self,
        prompt: &str,
        effort: Effort,
        visit: impl FnMut(&mut dyn FnMut(Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    ) -> io::Result<Self::Prepared<'a>> {
        self.prepare_history(prompt, effort, visit)
    }
}

#[cfg(all(unix, feature = "claude-api"))]
impl<'a> TextRequest for ovvu::claude_api::Prepared<'a> {
    fn interrupt(&self) -> impl FnMut() + use<'a> {
        self.interrupt()
    }
    fn generate(self, emit: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>> {
        self.generate_usage(emit)
    }
}

// Offline builds have no possible connection or request instance. A selected
// provider in such a build is rejected; no dummy transport or allocation.
#[cfg(all(not(feature = "fixtures"), not(all(unix, feature = "chatgpt-plan"))))]
pub(super) enum SelectedConnection {}
#[cfg(all(not(feature = "fixtures"), not(all(unix, feature = "chatgpt-plan"))))]
impl TextConnection for SelectedConnection {
    const NOTICE: &'static str = "";
    const SUPPORTS_EFFORT: bool = false;
    fn valid_model(_: &str) -> bool {
        false
    }

    #[cfg(unix)]
    type Prepared<'a> = std::convert::Infallible;
    #[cfg(unix)]
    fn open(_: &Path, _: &str) -> io::Result<Self> {
        Err(io::Error::other("provider is not compiled in"))
    }
    #[cfg(unix)]
    fn open_picker(
        _: &Path,
        _: &str,
        _: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Err(io::Error::other("provider is not compiled in"))
    }
    #[cfg(unix)]
    fn choose_model(
        &mut self,
        _: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        match *self {}
    }
    #[cfg(unix)]
    fn model(&self) -> Arc<str> {
        match *self {}
    }
    #[cfg(unix)]
    fn prepare<'a>(
        &'a mut self,
        _: &str,
        _: Effort,
        _: impl FnMut(&mut dyn FnMut(Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    ) -> io::Result<Self::Prepared<'a>> {
        match *self {}
    }
}
#[cfg(all(unix, not(feature = "fixtures"), not(feature = "chatgpt-plan")))]
impl TextRequest for std::convert::Infallible {
    fn interrupt(&self) -> impl FnMut() + use<> {
        || {}
    }
    fn generate(self, _: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>> {
        match self {}
    }
}

// The normal shell selects one adapter in process. No second Runtime,
// transport registry or independent credential copy.
#[cfg(all(
    unix,
    not(feature = "fixtures"),
    any(feature = "chatgpt-plan", feature = "claude-api")
))]
pub(super) enum ManagedConnection {
    #[cfg(feature = "chatgpt-plan")]
    ChatGpt(ovvu::chatgpt_plan::live::Connection),
    #[cfg(feature = "claude-api")]
    Claude(ovvu::claude_api::Connection),
}

#[cfg(all(
    unix,
    not(feature = "fixtures"),
    any(feature = "chatgpt-plan", feature = "claude-api")
))]
pub(super) enum ManagedRequest<'a> {
    #[cfg(feature = "chatgpt-plan")]
    ChatGpt(ovvu::chatgpt_plan::live::Prepared<'a>),
    #[cfg(feature = "claude-api")]
    Claude(ovvu::claude_api::Prepared<'a>),
}

#[cfg(all(
    unix,
    not(feature = "fixtures"),
    any(feature = "chatgpt-plan", feature = "claude-api")
))]
impl<'a> TextRequest for ManagedRequest<'a> {
    fn interrupt(&self) -> impl FnMut() + use<'a> {
        #[cfg(feature = "chatgpt-plan")]
        let mut chatgpt = match self {
            Self::ChatGpt(p) => Some(p.interrupt()),
            #[cfg(feature = "claude-api")]
            _ => None,
        };
        #[cfg(feature = "claude-api")]
        let mut claude = match self {
            Self::Claude(p) => Some(p.interrupt()),
            #[cfg(feature = "chatgpt-plan")]
            _ => None,
        };
        move || {
            #[cfg(feature = "chatgpt-plan")]
            if let Some(interrupt) = &mut chatgpt {
                interrupt();
            }
            #[cfg(feature = "claude-api")]
            if let Some(interrupt) = &mut claude {
                interrupt();
            }
        }
    }
    fn generate(self, emit: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>> {
        match self {
            #[cfg(feature = "chatgpt-plan")]
            Self::ChatGpt(p) => p.generate_usage(emit),
            #[cfg(feature = "claude-api")]
            Self::Claude(p) => p.generate_usage(emit),
        }
    }
}

#[cfg(all(
    unix,
    not(feature = "fixtures"),
    any(feature = "chatgpt-plan", feature = "claude-api")
))]
impl TextConnection for ManagedConnection {
    const NOTICE: &'static str = "";
    const SUPPORTS_EFFORT: bool = false;
    type Prepared<'a> = ManagedRequest<'a>;
    #[cfg(feature = "chatgpt-plan")]
    fn memory_connection(&mut self) -> Option<&mut ovvu::chatgpt_plan::live::Connection> {
        match self {
            Self::ChatGpt(c) => Some(c),
            #[cfg(feature = "claude-api")]
            _ => None,
        }
    }
    fn valid_model(_: &str) -> bool {
        false
    }
    fn supports_effort(&self) -> bool {
        match self {
            #[cfg(feature = "chatgpt-plan")]
            Self::ChatGpt(_) => true,
            #[cfg(feature = "claude-api")]
            Self::Claude(_) => false,
        }
    }
    fn open_managed(
        provider: super::launcher::Provider,
        path: &Path,
        choose: impl FnOnce(&ModelChoices) -> io::Result<Option<usize>>,
    ) -> io::Result<Option<Self>> {
        use super::launcher::Provider;
        match provider {
            #[cfg(feature = "chatgpt-plan")]
            Provider::ChatGpt => {
                ovvu::chatgpt_plan::live::Connection::open_initial_picker(path, choose)
                    .map(|c| c.map(Self::ChatGpt))
            }
            #[cfg(feature = "claude-api")]
            Provider::Claude => ovvu::claude_api::Connection::open_initial_picker(path, choose)
                .map(|c| c.map(Self::Claude)),
            _ => Err(io::Error::other("provider unavailable")),
        }
    }
    fn restore_managed(
        provider: super::launcher::Provider,
        path: &Path,
        model: &str,
    ) -> io::Result<Self> {
        use super::launcher::Provider;
        match provider {
            #[cfg(feature = "chatgpt-plan")]
            Provider::ChatGpt => {
                ovvu::chatgpt_plan::live::Connection::open(path, model).map(Self::ChatGpt)
            }
            #[cfg(feature = "claude-api")]
            Provider::Claude => ovvu::claude_api::Connection::open(path, model).map(Self::Claude),
            _ => Err(io::Error::other("provider unavailable")),
        }
    }
    fn open(_: &Path, _: &str) -> io::Result<Self> {
        Err(io::Error::other("select a managed provider first"))
    }
    fn open_picker(
        _: &Path,
        _: &str,
        _: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Err(io::Error::other("select a managed provider first"))
    }
    fn choose_model(
        &mut self,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        match self {
            #[cfg(feature = "chatgpt-plan")]
            Self::ChatGpt(c) => c.choose_model(choose),
            #[cfg(feature = "claude-api")]
            Self::Claude(c) => c.choose_model(choose),
        }
    }
    fn model(&self) -> Arc<str> {
        match self {
            #[cfg(feature = "chatgpt-plan")]
            Self::ChatGpt(c) => c.model(),
            #[cfg(feature = "claude-api")]
            Self::Claude(c) => c.model(),
        }
    }
    fn prepare<'a>(
        &'a mut self,
        prompt: &str,
        effort: Effort,
        visit: impl FnMut(&mut dyn FnMut(Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    ) -> io::Result<Self::Prepared<'a>> {
        match self {
            #[cfg(feature = "chatgpt-plan")]
            Self::ChatGpt(c) => c
                .prepare_history_effort(prompt, effort, visit)
                .map(ManagedRequest::ChatGpt),
            #[cfg(feature = "claude-api")]
            Self::Claude(c) => c
                .prepare_history(prompt, effort, visit)
                .map(ManagedRequest::Claude),
        }
    }
}
