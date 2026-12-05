//! What `/server` manages: the process of a local model server.
//!
//! The lifecycle itself, finding `llama-server`, downloading a GGUF, spawning
//! the process detached in its own group, recording its PID so a later stop
//! kills that process and never an unrelated one, is llama.cpp's
//! (`crate::llm::providers::llamacpp::server`). What stays here is the
//! *shape* of "something that starts and stops a local model server" and the
//! sentences core owns: [`not_managed`] for a provider with no such process.
//! A descriptor says whether its backend has one
//! (`ProviderDescriptor::manages_local_server`); [`local_server`] is the one
//! that runs it.

use async_trait::async_trait;

use crate::config::ProviderConfig;
use crate::platform::progress::Progress;

/// Something that owns a local model server's process.
///
/// Three questions, because three is what `/server` asks, and the three that
/// a user asks return a *sentence* rather than a status enum. That is
/// deliberate and it is most of why this is a trait rather than four free
/// functions behind a `#[cfg]`. `Health::Loading`, a state a boolean cannot
/// carry, means "the GGUF is still being read off disk":
/// a fact about llama.cpp's startup, not about local servers in general. A core
/// enum carrying it would be core describing one backend's internals, and the
/// next backend to register here would have to either misreport itself or make
/// core grow a variant for it. The plugin knows what it is running, so the
/// plugin writes the line.
///
/// The surface still decides *where* the line goes, the TUI's transcript, a
/// chat message, the window's log, and, for [`LocalServer::start`], whether to
/// await it or spawn it. That split is why `start` takes an owned [`Progress`]
/// sink: the TUI runs it on a detached task so the composer keeps accepting
/// keystrokes through a multi-gigabyte download.
#[async_trait]
pub trait LocalServer: Send + Sync {
    /// One line about whether the server for `provider` is up, and about
    /// whether this process is the one that started it.
    async fn status(&self, provider: &ProviderConfig) -> String;

    /// Whether nothing is answering at `provider`'s address right now.
    ///
    /// The one place a surface needs a fact rather than a sentence, and it is
    /// not `/server`: switching the active provider to a local backend
    /// auto-starts its server, and the surface has to know whether it is about
    /// to do that before it says so. A tri-state would push llama.cpp's
    /// "loading" back into core for one caller that treats loading and ready
    /// identically, both mean "do not start a second one".
    async fn is_down(&self, provider: &ProviderConfig) -> bool;

    /// Bring the server for `provider` up, reporting slow work through
    /// `progress`, and answer with what to tell the user.
    ///
    /// `Ok` is a notice and `Err` is an error, a distinction two of the three
    /// surfaces render differently. An already-running server is `Ok`: the user
    /// asked for a running server and there is one.
    ///
    /// Owned arguments rather than borrows because the returned future outlives
    /// the call on every surface that backgrounds it, and a boxed future
    /// borrowing its arguments needs a lifetime the service registry cannot
    /// express. Same trade `crate::tui::app::tee::TeeFactory` makes.
    async fn start(
        &self,
        provider: ProviderConfig,
        progress: Box<dyn Progress>,
    ) -> Result<String, String>;

    /// Take the server down, and answer with what to tell the user.
    ///
    /// Infallible from the caller's side on purpose: "there was nothing to
    /// stop", "it had already exited" and "that PID is somebody else's process
    /// now" are all things the user needs to read and none of them is a failure
    /// of this call.
    fn stop(&self) -> String;
}

/// A [`LocalServer`], boxed. A process manager reads a PID file and probes a
/// URL, so there is nothing to build.
pub struct LocalServerHandle(Box<dyn LocalServer>);

impl LocalServerHandle {
    /// Wrap an implementation.
    pub fn new(server: impl LocalServer + 'static) -> Self {
        Self(Box::new(server))
    }
}

impl std::ops::Deref for LocalServerHandle {
    type Target = dyn LocalServer;

    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

impl std::fmt::Debug for LocalServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalServerHandle").finish()
    }
}

/// The process manager for the one backend that has one.
pub fn local_server() -> std::sync::Arc<LocalServerHandle> {
    std::sync::Arc::new(LocalServerHandle::new(
        super::providers::llamacpp::server::LlamaCppServer,
    ))
}

/// What `/server` says when the active provider is not one whose process
/// anything here manages.
///
/// Core's own sentence, and it names no backend, which is what lets it be
/// core's. It is reached two ways worth keeping apart in the reader's head but
/// not in the code: the ordinary case, where the user is on a cloud provider
/// and `/server` simply does not apply, and the stripped-build case, where the
/// local backend is not compiled in and so its `kind` resolves to nothing. Both
/// leave the user in the same place, this command has no server to act on, and
/// the way to give it one is to configure a backend that brings its own, so
/// both get the same line rather than two that differ in a detail the user
/// cannot act on.
pub fn not_managed(name: &str, kind: &str) -> String {
    format!(
        "/server manages a model server running on this machine, and the active provider \
         '{name}' ({kind}) is not one. Configure a local backend to use it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentence core owns names no backend, which is the property that lets
    /// core own it. A second local backend registering here must not make it
    /// wrong.
    #[test]
    fn cores_own_sentence_names_no_backend() {
        let not_mine = not_managed("work", "anthropic");
        assert!(not_mine.contains("work"), "{not_mine}");
        assert!(not_mine.contains("anthropic"), "{not_mine}");
        assert!(
            !not_mine.contains("llama") && !not_mine.contains("ollama"),
            "core named a backend: {not_mine}"
        );
    }
}
