//! The one place Wizard is allowed to know what operating system it is on.
//!
//! Every OS assumption is a separate decision to re-make on a second
//! platform: `std::os::unix` imports, POSIX mode bits (`PermissionsExt`,
//! `OpenOptionsExt`, `DirBuilderExt`, `from_mode`, `.mode(0o…)`), a
//! hand-written `Command::new("sh")`, `libc::kill`, `std::env::temp_dir()`. A
//! decision made at every call site is made a different way at each one.
//!
//! This module owns those decisions, one submodule per concern:
//!
//! - [`secrets`]: private files and directories (POSIX 0600/0700 today;
//!   an ACL or DPAPI on Windows). `credentials.toml` at 0600 *is* Wizard's
//!   entire secret-storage model, so this is the load-bearing one.
//! - [`process`]: own-process-group spawn and whole-group kill (`setpgid` +
//!   `kill(-pgid)` today; a Job Object on Windows), plus becoming another
//!   binary outright (`exec`, which Windows has no equivalent of at all).
//! - [`lockfile`]: cross-process exclusive locks (`flock` today; `LockFileEx`
//!   on Windows). Two wizards sharing one `~/.wizard` both rewrite the trust
//!   store whole, and without a lock the second rename drops the first one's
//!   decision.
//! - [`shell`]: running a command line through the platform shell (`sh -c`
//!   today; `cmd /c` or PowerShell on Windows), and naming that shell for the
//!   system prompt.
//! - [`paths`]: where state, config, cache, logs, scratch and user-local
//!   binaries live (one `~/.wizard` tree today; `%APPDATA%`/`%LOCALAPPDATA%`
//!   would split it), and symbolic links, which are a path that names another
//!   path and which Windows splits in two and gates behind a privilege.
//! - [`exe_swap`]: replacing a possibly-running executable atomically
//!   (rename-over today; Windows cannot do that and needs the running image
//!   renamed aside first).
//! - [`service`]: supervising a long-running surface in the background (a
//!   systemd **user** unit on Linux, a launchd LaunchAgent on macOS; a refusal
//!   naming `termux-services` or the host's own supervisor everywhere else).
//!   The gateway and the scheduler both want the same thing, and one shared
//!   implementation keeps their unit files identical.
//!
//! Host *detection* (Termux, NixOS) lives in [`host`], re-exported here so
//! `crate::platform::is_termux()` works.
//!
//! Beside the OS seams it holds the machine-level services: [`update`],
//! `doctor`, [`logging`], [`credentials`], the
//! [`hardware`] probe, [`git`] helpers and the [`desktop_app`] launcher.
//!
//! ## The rule
//!
//! **`#[cfg]` lives inside these functions, never at a call site.** Each
//! function has one cross-platform signature and a `#[cfg(unix)]` body, with
//! the `#[cfg(not(unix))]` arm sitting right next to it as the seam a Windows
//! port fills in. A caller that has to write `#[cfg(unix)]` to use this module
//! is an extraction that did not happen: it just moves the conditional
//! compilation somewhere with a worse view of the problem.
//!
//! Everything here is Unix-only in behaviour today, by design.

pub mod clock;
pub mod credentials;
pub mod desktop_app;
pub mod exe_swap;
pub mod git;
pub mod hardware;
pub mod host;
pub mod lockfile;
pub mod logging;
pub mod minihttp;
pub mod paths;
pub mod process;
pub mod progress;
pub mod secrets;
pub mod service;
pub mod shell;
pub mod stdio;
pub(crate) mod text;
pub mod toolchain;
pub mod update;
pub mod usage_error;

pub use host::{is_nixos, is_termux, termux_prebuilt_hint};
