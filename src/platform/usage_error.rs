//! The one error that sets the exit status apart from the rest.

/// A command line that asks for something that cannot be done as written. Exits 2, as a
/// flag clap cannot parse does; every other hard error exits 1.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UsageError(pub String);

impl UsageError {
    pub fn of(why: impl std::fmt::Display) -> anyhow::Error {
        anyhow::Error::new(Self(format!("{why:#}")))
    }
}
