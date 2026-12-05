//! Tracks an index that an automatic sync declined to complete (#1337).
//!
//! An automatic sync refuses a stale set larger than `max_auto_sync_files`
//! (#396). Before #1337 the refusal was written to stderr only, so after a
//! large branch switch every tool answered from a partial graph as if it were
//! complete, and `tokensave_status` sampled only indexed files, so it could
//! not see files missing from the index at all.
//!
//! The server now remembers the last refusal and surfaces it in
//! `tokensave_status` and on each tool response until a later staleness check
//! finds the index within the automatic-sync bound again.

use serde_json::{json, Value};
use std::sync::Mutex;

use crate::tokensave::AutoSyncScope;

/// Status field: `false` while the last automatic check found the index
/// incomplete.
pub(crate) const STATUS_INDEX_COMPLETE: &str = "index_complete";
/// Status field: changed files the index does not reflect yet.
pub(crate) const STATUS_UNINDEXED_CHANGES: &str = "unindexed_changes";
/// Status field: the warning text, which names the command that fixes it.
pub(crate) const STATUS_INDEX_WARNING: &str = "index_warning";
/// Key under the server statistics that carries the gap to the status
/// handler, which lifts it to the top level of the status output.
pub(crate) const SERVER_STATS_GAP_KEY: &str = "index_completeness";
/// `_meta` key attached to tool results while the index is incomplete.
pub(crate) const RESULT_META_KEY: &str = "completeness";

/// Files the index is missing or holds outdated, as of the last automatic
/// staleness check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IndexGap {
    /// Files that differ between the working tree and the index.
    pub stale: usize,
    /// The `max_auto_sync_files` bound the automatic sync refused at.
    pub limit: usize,
}

impl IndexGap {
    /// The gap an automatic sync decision implies: `Some` for a refusal over
    /// the stale-file bound, `None` for every other outcome.
    ///
    /// Only `TooManyStale` leaves an index that is silently partial. The other
    /// refusals are reported elsewhere: an uninitialized project has no index
    /// to present, and branch drift and borrowed indexes carry their own
    /// warnings on every response.
    pub(crate) fn from_scope(scope: &AutoSyncScope) -> Option<Self> {
        match scope {
            AutoSyncScope::TooManyStale { count, limit } => Some(Self {
                stale: *count,
                limit: *limit,
            }),
            _ => None,
        }
    }

    /// The warning shown to the agent and in `tokensave_status`.
    pub(crate) fn warning(self) -> String {
        format!(
            "WARNING: the tokensave index is incomplete. {} changed files are not indexed \
             yet (over the {}-file limit for an automatic sync), so results may miss symbols \
             and files. Run `tokensave sync` in the project to complete the index; the git \
             hooks start it automatically after a commit or branch checkout.",
            self.stale, self.limit
        )
    }

    /// The fields `tokensave_status` reports for this gap.
    pub(crate) fn status_fields(self) -> Value {
        json!({
            STATUS_INDEX_COMPLETE: false,
            STATUS_UNINDEXED_CHANGES: self.stale,
            STATUS_INDEX_WARNING: self.warning(),
        })
    }

    /// The machine-readable `_meta` entry for tool results.
    pub(crate) fn result_meta(self) -> Value {
        json!({
            "complete": false,
            "unindexed_changes": self.stale,
            "auto_sync_limit": self.limit,
        })
    }
}

/// The server's record of the last automatic sync decision.
#[derive(Debug, Default)]
pub(crate) struct CompletenessState {
    gap: Mutex<Option<IndexGap>>,
}

impl CompletenessState {
    /// Records the outcome of an automatic staleness check. A refusal over
    /// the bound sets the gap; a sync that went ahead clears it. Other
    /// refusals leave the record unchanged, because they say nothing about
    /// how much of the tree the index covers.
    pub(crate) fn record_scope(&self, scope: &AutoSyncScope) {
        let next = match scope {
            AutoSyncScope::Sync(_) => None,
            AutoSyncScope::TooManyStale { .. } => IndexGap::from_scope(scope),
            _ => return,
        };
        if let Ok(mut gap) = self.gap.lock() {
            *gap = next;
        }
    }

    /// The gap found by the last automatic check, if any.
    pub(crate) fn current(&self) -> Option<IndexGap> {
        self.gap.lock().ok().and_then(|gap| *gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_many_stale_records_a_gap_and_a_sync_clears_it() {
        let state = CompletenessState::default();
        assert_eq!(state.current(), None);

        state.record_scope(&AutoSyncScope::TooManyStale {
            count: 2500,
            limit: 2000,
        });
        assert_eq!(
            state.current(),
            Some(IndexGap {
                stale: 2500,
                limit: 2000
            })
        );

        state.record_scope(&AutoSyncScope::Sync(vec!["a.py".to_string()]));
        assert_eq!(state.current(), None);
    }

    #[test]
    fn other_refusals_leave_the_record_unchanged() {
        let state = CompletenessState::default();
        state.record_scope(&AutoSyncScope::TooManyStale { count: 3, limit: 2 });
        state.record_scope(&AutoSyncScope::Uninitialized);
        state.record_scope(&AutoSyncScope::BorrowedIndex {
            owner: "main".to_string(),
        });
        assert_eq!(state.current(), Some(IndexGap { stale: 3, limit: 2 }));
    }

    #[test]
    fn warning_names_the_count_and_the_remedy() {
        let gap = IndexGap {
            stale: 2501,
            limit: 2000,
        };
        let warning = gap.warning();
        assert!(warning.contains("2501 changed files"), "{warning}");
        assert!(warning.contains("`tokensave sync`"), "{warning}");
        let fields = gap.status_fields();
        assert_eq!(fields[STATUS_INDEX_COMPLETE], json!(false));
        assert_eq!(fields[STATUS_UNINDEXED_CHANGES], json!(2501));
    }
}
