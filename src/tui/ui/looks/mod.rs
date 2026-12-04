//! The looks drawn in this process. Each owns the whole frame for its skin:
//! [`codex`] for `[ui] skin = "codex"`, [`grok`] for `"grok"`. The other looks
//! ship as companion binaries (`looks/`); when one of those cannot start, the
//! codex frame draws instead.

pub(super) mod codex;
pub(super) mod grok;
