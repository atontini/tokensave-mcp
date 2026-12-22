use std::time::Duration;

pub(super) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const EPHEMERAL_PROJECT: &str = "TOKENSAVE_EPHEMERAL_PROJECT";

/// Paths per registry DELETE, well clear of SQLite's 999-parameter limit.
pub(super) const DELETE_CHUNK: usize = 256;
