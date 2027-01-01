//! Durable Claude tool-use attribution across transcript rewinds and appends.

use libsql::{params, Connection};
use sha2::{Digest, Sha256};

use super::GlobalDb;
use crate::errors::{Result, TokenSaveError};
use crate::types::CostTurn;

/// Last complete record in a Claude transcript.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ClaudeCursor {
    /// Byte offset immediately after the last complete line.
    pub offset: u64,
    /// Observed modification time in seconds.
    pub mtime: u64,
    /// A legacy cursor needs its prefix read once when the file next changes.
    pub calls_tracked: bool,
}

// A result and its contribution must commit in one SQLite statement, including
// when two readers encounter the same record. Pre-upgrade turns have only an
// aggregate. Keep it as a floor while rebuilding the total from distinct calls.
pub(super) async fn install(conn: &Connection) -> Result<()> {
    let check = "SELECT claude_calls_tracked FROM parse_offsets LIMIT 0";
    if conn.prepare(check).await.is_err() {
        // A concurrent opener can win the ALTER. Verify the resulting schema.
        if let Err(error) = conn.execute(
            "ALTER TABLE parse_offsets ADD COLUMN claude_calls_tracked INTEGER NOT NULL DEFAULT 0",
            (),
        ).await {
            if conn.prepare(check).await.is_err() {
                return Err(error.into());
            }
        }
    }
    conn.execute_batch(
        // Legacy binaries update just the offset and mtime on conflict.
        // Invalidate their new prefix even when the previous scan tracked calls.
        "CREATE TRIGGER IF NOT EXISTS invalidate_claude_cursor
         AFTER UPDATE OF byte_offset, mtime ON parse_offsets
         WHEN NEW.claude_calls_tracked != 0
              AND (NEW.byte_offset != OLD.byte_offset OR NEW.mtime != OLD.mtime)
         BEGIN
            UPDATE parse_offsets SET claude_calls_tracked = 0 WHERE file_path = NEW.file_path;
         END;
         CREATE TABLE IF NOT EXISTS claude_tool_calls (
            call_key BLOB PRIMARY KEY,
            message_id TEXT NOT NULL,
            credited INTEGER NOT NULL DEFAULT 0
         ) WITHOUT ROWID;
         CREATE TRIGGER IF NOT EXISTS credit_claude_tool_result
         AFTER UPDATE OF credited ON claude_tool_calls
         WHEN OLD.credited = 0 AND NEW.credited > 0
         BEGIN
            UPDATE turns
            SET tool_result_tokens = MAX(tool_result_tokens, tracked_tool_result_tokens + NEW.credited),
                tracked_tool_result_tokens = CASE
                    WHEN typeof(tracked_tool_result_tokens + NEW.credited) = 'integer'
                    THEN tracked_tool_result_tokens + NEW.credited
                    ELSE RAISE(ABORT, 'tool result total exceeded integer range')
                END
            WHERE message_id = NEW.message_id;
         END;",
    )
    .await?;
    Ok(())
}

fn db_integer(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| TokenSaveError::Config {
        message: "Claude accounting value exceeds the database integer range".to_owned(),
    })
}

// Length framing keeps arbitrary IDs unambiguous. Store a fixed-size key,
// never tool arguments, result text or the raw tool-use ID.
fn call_key(project: &str, session: &str, call: &str) -> Vec<u8> {
    let mut hash = Sha256::new();
    for field in [project, session, call] {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize().to_vec()
}

impl GlobalDb {
    /// Read the file position and whether call attribution covers its prefix.
    pub async fn claude_cursor(&self, path: &str) -> Result<ClaudeCursor> {
        let mut rows = self.conn.query(
            "SELECT byte_offset, mtime, claude_calls_tracked FROM parse_offsets WHERE file_path = ?1",
            params![path]
        ).await?;
        let Some(row) = rows.next().await? else {
            return Ok(ClaudeCursor::default());
        };
        Ok(ClaudeCursor {
            offset: row.get::<i64>(0)?.max(0) as u64,
            mtime: row.get::<i64>(1)?.max(0) as u64,
            calls_tracked: row.get::<i64>(2)? != 0,
        })
    }

    /// Save a cursor after registering the calls in every preceding record.
    pub async fn set_claude_cursor(&self, path: &str, offset: u64, mtime: u64) -> Result<()> {
        // Replace atomically so the legacy UPDATE trigger does not clear tracking.
        self.conn.execute(
            "INSERT OR REPLACE INTO parse_offsets (file_path, byte_offset, mtime, claude_calls_tracked)
             VALUES (?1, ?2, ?3, 1)",
            params![path, db_integer(offset)?, db_integer(mtime)?],
        ).await?;
        Ok(())
    }

    /// Record a Claude assistant message and register each tool-use ID, even
    /// when a previous record already inserted this turn. Returns whether the
    /// turn was new. Retry the whole record on error before saving a cursor.
    pub async fn record_claude_turn(&self, turn: &CostTurn, calls: &[String]) -> Result<bool> {
        let inserted = self.try_insert_turn(turn).await?;
        for call in calls {
            self.conn
                .execute(
                    "INSERT INTO claude_tool_calls (call_key, message_id)
                     SELECT ?1, message_id FROM turns
                     WHERE message_id = ?2 AND project_hash = ?3 AND session_id = ?4 AND agent = 'claude'
                     ON CONFLICT(call_key) DO NOTHING",
                    params![
                        call_key(&turn.project_hash, &turn.session_id, call),
                        turn.message_id.clone(),
                        turn.project_hash.clone(),
                        turn.session_id.clone()
                    ],
                )
                .await?;
        }
        Ok(inserted)
    }

    /// Attribute a nonempty result to a registered Claude call at most once.
    /// Returns false for empty, unknown or previously credited results.
    pub async fn record_claude_tool_result(
        &self,
        project: &str,
        session: &str,
        call: &str,
        tokens: u64,
    ) -> Result<bool> {
        if tokens == 0 {
            return Ok(false);
        }
        let changed = self
            .conn
            .execute(
                "UPDATE claude_tool_calls SET credited = ?2 WHERE call_key = ?1 AND credited = 0",
                params![call_key(project, session, call), db_integer(tokens)?],
            )
            .await?;
        Ok(changed > 0)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn turn(id: &str, session: &str) -> CostTurn {
        CostTurn {
            message_id: id.to_owned(),
            timestamp: 1,
            model: String::new(),
            cost_usd: 0.0,
            agent: "claude".to_owned(),
            project_hash: "project".to_owned(),
            session_id: session.to_owned(),
            input_tokens: 1,
            output_tokens: 0,
            cache_write_tokens: 0,
            cache_read_tokens: 0,
            category: String::new(),
            tool_names: "Read".to_owned(),
            credits: None,
        }
    }

    #[tokio::test]
    async fn legacy_cursors_keep_their_offset_and_timestamp_until_backfill() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        {
            let db = GlobalDb::open_at(&path).await.unwrap();
            db.conn.execute_batch(
                "DROP TABLE parse_offsets;
                 CREATE TABLE parse_offsets (file_path TEXT PRIMARY KEY, byte_offset INTEGER, mtime INTEGER);
                 INSERT INTO parse_offsets VALUES ('session', 123, 456);"
            ).await.unwrap();
        }
        let db = GlobalDb::open_at(&path).await.unwrap();
        assert_eq!(
            db.claude_cursor("session").await.unwrap(),
            ClaudeCursor {
                offset: 123,
                mtime: 456,
                calls_tracked: false,
            }
        );
        db.set_claude_cursor("session", 234, 567).await.unwrap();
        assert_eq!(db.get_parse_offset("session").await, Some((234, 567)));
        assert!(db.claude_cursor("session").await.unwrap().calls_tracked);
    }

    #[tokio::test]
    async fn legacy_writer_invalidates_call_tracking_until_backfill() {
        let dir = tempfile::tempdir().unwrap();
        let db = GlobalDb::open_at(&dir.path().join("global.db"))
            .await
            .unwrap();
        db.set_claude_cursor("file", 10, 1).await.unwrap();
        db.set_claude_cursor("file", 20, 2).await.unwrap();
        assert!(db.claude_cursor("file").await.unwrap().calls_tracked);

        // Older binaries update only these two columns on conflict.
        db.set_parse_offset("file", 30, 2).await;
        assert_eq!(
            db.claude_cursor("file").await.unwrap(),
            ClaudeCursor {
                offset: 30,
                mtime: 2,
                calls_tracked: false,
            }
        );
        db.set_claude_cursor("file", 30, 2).await.unwrap();
        assert!(db.claude_cursor("file").await.unwrap().calls_tracked);
        db.set_parse_offset("file", 30, 3).await;
        assert!(!db.claude_cursor("file").await.unwrap().calls_tracked);
    }

    #[tokio::test]
    async fn failed_turn_insert_is_retryable_and_distinct_from_a_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let db = GlobalDb::open_at(&dir.path().join("global.db"))
            .await
            .unwrap();
        let mut message = turn("first", "session");
        let calls = ["a".to_owned()];
        // SQLite binds NaN as NULL, violating the cost column's constraint.
        message.cost_usd = f64::NAN;
        assert!(db.record_claude_turn(&message, &calls).await.is_err());
        message.cost_usd = 0.0;
        assert!(db.record_claude_turn(&message, &calls).await.unwrap());
        assert!(!db.record_claude_turn(&message, &calls).await.unwrap());
        assert!(db
            .record_claude_tool_result("project", "session", "a", 2)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn concurrent_readers_credit_each_call_once_across_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        let turn = turn("first", "session");
        let calls = ["a".to_owned(), "b".to_owned()];
        let db = GlobalDb::open_at(&path).await.unwrap();
        assert!(db.record_claude_turn(&turn, &calls).await.unwrap());
        drop(db);
        let db = GlobalDb::open_at(&path).await.unwrap();
        let other = GlobalDb::open_at(&path).await.unwrap();
        assert!(!db
            .record_claude_tool_result("other", "session", "a", 9)
            .await
            .unwrap());
        assert!(!db
            .record_claude_tool_result("project", "other", "a", 9)
            .await
            .unwrap());
        assert!(!db
            .record_claude_tool_result("project", "session", "a", 0)
            .await
            .unwrap());
        let start = std::sync::Barrier::new(2);
        let runtime = tokio::runtime::Handle::current();
        let credit = |connection: &GlobalDb| {
            start.wait();
            runtime
                .block_on(connection.record_claude_tool_result("project", "session", "a", 2))
                .unwrap()
        };
        std::thread::scope(|scope| {
            let one = scope.spawn(|| credit(&db));
            let two = scope.spawn(|| credit(&other));
            assert_ne!(one.join().unwrap(), two.join().unwrap());
        });
        assert!(!db.record_claude_turn(&turn, &calls).await.unwrap());
        assert!(!db
            .record_claude_tool_result("project", "session", "a", 5)
            .await
            .unwrap());
        for invalid in [u64::MAX, i64::MAX as u64] {
            assert!(db
                .record_claude_tool_result("project", "session", "b", invalid)
                .await
                .is_err());
        }
        assert!(db
            .record_claude_tool_result("project", "session", "b", 3)
            .await
            .unwrap());
        assert_eq!(db.nav_turns_since(0).await, [("Read".to_owned(), 5)]);
    }

    #[tokio::test]
    async fn replay_preserves_legacy_totals_and_recovers_after_a_failed_credit() {
        let dir = tempfile::tempdir().unwrap();
        let db = GlobalDb::open_at(&dir.path().join("global.db"))
            .await
            .unwrap();
        let turn = turn("old", "session");
        assert!(db.insert_turn(&turn).await);
        assert!(db.add_tool_result_tokens("old", 2).await);
        assert!(!db
            .record_claude_turn(&turn, &["old".to_owned()])
            .await
            .unwrap());
        assert!(db
            .record_claude_tool_result("project", "session", "old", 2)
            .await
            .unwrap());
        assert_eq!(db.nav_turns_since(0).await[0].1, 2);
        assert!(!db
            .record_claude_turn(&turn, &["new".to_owned()])
            .await
            .unwrap());
        db.conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_credit BEFORE UPDATE ON turns
             BEGIN SELECT RAISE(ABORT, 'test'); END;",
            )
            .await
            .unwrap();
        assert!(db
            .record_claude_tool_result("project", "session", "new", 3)
            .await
            .is_err());
        db.conn
            .execute_batch("DROP TRIGGER fail_credit")
            .await
            .unwrap();
        assert!(db
            .record_claude_tool_result("project", "session", "new", 3)
            .await
            .unwrap());
        assert_eq!(db.nav_turns_since(0).await[0].1, 5);
    }
}
