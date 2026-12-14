//! Application-side text provider boundary. Provider auth, catalog trust,
//! history encoding and transport remain adapter-owned. No core dependency.
#[cfg(unix)]
use ovvu::{
    journal::Event,
    runtime::{Effort, Usage},
};
#[cfg(unix)]
use std::sync::Arc;
use std::{io, path::Path};

pub(super) const OFFLINE_HINT: &str = "No provider selected; use tui-chatgpt";

#[cfg(unix)]
pub(super) trait TextRequest: Send {
    /// An independent, local interruption handle, not a remote receipt.
    fn interrupt(&self) -> impl FnMut() + use<Self>;
    /// Success means a verified text-only terminal outcome.
    fn generate(self, emit: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>>;
}

pub(super) trait TextConnection: Sized {
    const NOTICE: &'static str;
    fn valid_model(model: &str) -> bool;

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
        choose: impl FnOnce(&[Arc<str>], usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self>;
    #[cfg(unix)]
    fn choose_model(
        &mut self,
        choose: impl FnOnce(&[Arc<str>], usize) -> io::Result<Option<usize>>,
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
        choose: impl FnOnce(&[Arc<str>], usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Self::open_picker(profile, model, choose)
    }
    fn choose_model(
        &mut self,
        choose: impl FnOnce(&[Arc<str>], usize) -> io::Result<Option<usize>>,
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

// Offline builds have no possible connection or request instance. A selected
// provider in such a build is rejected; no dummy transport or allocation.
#[cfg(not(all(unix, feature = "chatgpt-plan")))]
pub(super) enum SelectedConnection {}
#[cfg(not(all(unix, feature = "chatgpt-plan")))]
impl TextConnection for SelectedConnection {
    const NOTICE: &'static str = "";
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
        _: impl FnOnce(&[Arc<str>], usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Err(io::Error::other("provider is not compiled in"))
    }
    #[cfg(unix)]
    fn choose_model(
        &mut self,
        _: impl FnOnce(&[Arc<str>], usize) -> io::Result<Option<usize>>,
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
#[cfg(all(unix, not(feature = "chatgpt-plan")))]
impl TextRequest for std::convert::Infallible {
    fn interrupt(&self) -> impl FnMut() + use<> {
        || {}
    }
    fn generate(self, _: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>> {
        match self {}
    }
}
