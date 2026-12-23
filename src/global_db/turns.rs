//! Read-only access to the navigation turns that the accounting importer records.

use std::collections::HashSet;
use std::path::Path;

use libsql::{Builder, Connection, OpenFlags, Value};

use super::{constants, GlobalDb};
use crate::errors::{Result, TokenSaveError};

impl GlobalDb {
    /// Reads `(tool_names, tool_result_tokens)` of the Claude Code turns since
    /// a timestamp, through a read-only connection.
    ///
    /// The values are those of [`Self::nav_turns_since`]. This reader never
    /// creates, migrates or writes the database, and it reports a failed read
    /// or an invalid value instead of returning a shorter list. An absent
    /// database or `turns` table means that nothing is recorded. Columns that
    /// a legacy database lacks take the defaults of their migration. A negative
    /// token count reads as 0, as in [`Self::nav_turns_since`].
    pub async fn read_nav_turns(db_path: &Path, since: u64) -> Result<Vec<(String, u64)>> {
        if !db_path.try_exists()? {
            return Ok(Vec::new());
        }
        crate::db::compatibility::preflight_with_busy_timeout(db_path, 0, constants::BUSY_TIMEOUT)
            .await?;
        let db = Builder::new_local(db_path)
            .flags(OpenFlags::SQLITE_OPEN_READ_ONLY)
            .build()
            .await?;
        let conn = db.connect()?;
        conn.busy_timeout(constants::BUSY_TIMEOUT)?;
        read_turns(&conn, since, async || ()).await
    }
}

/// Reads the columns and the rows in one transaction, so that another process
/// cannot migrate the table in between and leave the query without its agent
/// filter. Tests use `between` to do just that.
async fn read_turns(
    conn: &Connection,
    since: u64,
    between: impl AsyncFnOnce(),
) -> Result<Vec<(String, u64)>> {
    let snapshot = conn.transaction().await?;
    let columns = GlobalDb::turns_columns(&snapshot).await?;
    between().await;
    select_turns(&snapshot, &columns, since).await
}

async fn select_turns(
    conn: &Connection,
    columns: &HashSet<String>,
    since: u64,
) -> Result<Vec<(String, u64)>> {
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    let result_tokens = if columns.contains("tool_result_tokens") {
        "tool_result_tokens"
    } else {
        "0"
    };
    // Before the `agent` column existed, only Claude Code turns were recorded.
    let agent = if columns.contains("agent") {
        " AND agent = 'claude'"
    } else {
        ""
    };
    // libsql panics on text that is not UTF-8, so the names are read as bytes.
    let query = format!(
        "SELECT CAST(tool_names AS BLOB), {result_tokens}, typeof(tool_names) = 'text', rowid \
         FROM turns WHERE timestamp >= ?1{agent}"
    );
    let since = i64::try_from(since).unwrap_or(i64::MAX);
    let mut rows = conn.query(&query, libsql::params![since]).await?;
    let mut turns = Vec::new();
    while let Some(row) = rows.next().await? {
        // `Row::get` also panics when a stored value has another type.
        let values = (row.get_value(0)?, row.get_value(1)?, row.get_value(2)?);
        let valid = match values {
            (Value::Blob(names), Value::Integer(tokens), Value::Integer(1)) => {
                String::from_utf8(names).ok().map(|names| (names, tokens))
            }
            _ => None,
        };
        let Some((tool_names, tokens)) = valid else {
            let row = match row.get_value(3)? {
                Value::Integer(row) => row.to_string(),
                _ => "unknown".to_owned(),
            };
            return Err(TokenSaveError::Config {
                message: format!("the recorded turn in row {row} has an invalid value"),
            });
        };
        turns.push((tool_names, u64::try_from(tokens).unwrap_or(0)));
    }
    Ok(turns)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    async fn open(path: &Path) -> Connection {
        let db = Builder::new_local(path).build().await.unwrap();
        db.connect().unwrap()
    }

    #[tokio::test]
    async fn absent_storage_has_no_turns_and_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        assert_eq!(GlobalDb::read_nav_turns(&path, 0).await.unwrap(), []);
        assert!(!path.exists());

        let conn = open(&path).await;
        conn.execute_batch("CREATE TABLE other (id INTEGER)")
            .await
            .unwrap();
        assert_eq!(GlobalDb::read_nav_turns(&path, 0).await.unwrap(), []);
    }

    #[tokio::test]
    async fn both_readers_agree_on_a_current_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        let db = GlobalDb::open_at(&path).await.unwrap();
        for (timestamp, agent, tool, tokens) in [
            (1, "claude", "Grep", 0),
            (5, "claude", "Read", 12),
            (6, "codex", "shell", 9),
            (7, "claude", "Glob", 0),
        ] {
            let turn = crate::types::CostTurn {
                message_id: tool.to_owned(),
                project_hash: "test".to_owned(),
                session_id: "fixture".to_owned(),
                model: "demo".to_owned(),
                timestamp,
                input_tokens: 1,
                output_tokens: 1,
                cache_write_tokens: 0,
                cache_read_tokens: 0,
                cost_usd: 0.0,
                category: "test".to_owned(),
                tool_names: tool.to_owned(),
                agent: agent.to_owned(),
                credits: None,
            };
            assert!(db.insert_turn(&turn).await);
            assert_eq!(db.add_tool_result_tokens(tool, tokens).await, tokens > 0);
        }
        let mut turns = GlobalDb::read_nav_turns(&path, 5).await.unwrap();
        turns.sort_unstable();
        assert_eq!(turns, [("Glob".to_owned(), 0), ("Read".to_owned(), 12)]);
        let mut existing = db.nav_turns_since(5).await;
        existing.sort_unstable();
        assert_eq!(turns, existing);
    }

    #[tokio::test]
    async fn legacy_tables_are_read_without_a_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        let conn = open(&path).await;
        conn.execute_batch(
            "CREATE TABLE turns (timestamp INTEGER, tool_names TEXT);
             INSERT INTO turns VALUES (1, 'Read'), (5, 'Grep');",
        )
        .await
        .unwrap();
        let turns = GlobalDb::read_nav_turns(&path, 5).await.unwrap();
        assert_eq!(turns, [("Grep".to_owned(), 0)]);
        assert_eq!(GlobalDb::turns_columns(&conn).await.unwrap().len(), 2);

        conn.execute_batch(
            "ALTER TABLE turns ADD COLUMN agent TEXT NOT NULL DEFAULT 'claude';
             ALTER TABLE turns ADD COLUMN tool_result_tokens INTEGER NOT NULL DEFAULT 0;
             INSERT INTO turns VALUES (6, 'Read', 'codex', 9), (7, 'Read', 'claude', 8),
                 (8, 'Glob', 'claude', -1);",
        )
        .await
        .unwrap();
        let turns = GlobalDb::read_nav_turns(&path, 6).await.unwrap();
        assert_eq!(turns, [("Read".to_owned(), 8), ("Glob".to_owned(), 0)]);
    }

    #[tokio::test]
    async fn invalid_values_and_unreadable_databases_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        let conn = open(&path).await;
        conn.execute_batch("CREATE TABLE turns (timestamp INTEGER, tool_names TEXT)")
            .await
            .unwrap();
        for invalid in ["x'ff'", "CAST(x'ff' AS TEXT)", "NULL"] {
            conn.execute_batch(&format!(
                "DELETE FROM turns; INSERT INTO turns VALUES (1, ''), (1, {invalid})"
            ))
            .await
            .unwrap();
            let error = GlobalDb::read_nav_turns(&path, 0).await.unwrap_err();
            assert!(error.to_string().contains("row 2"), "{invalid}: {error}");
        }
        assert!(GlobalDb::read_nav_turns(dir.path(), 0).await.is_err());
    }

    #[tokio::test]
    async fn a_concurrent_migration_cannot_change_a_running_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        let writer = open(&path).await;
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE turns (timestamp INTEGER, tool_names TEXT);
                 INSERT INTO turns VALUES (1, 'Read');",
            )
            .await
            .unwrap();
        let reader = open(&path).await;
        let turns = read_turns(&reader, 0, async || {
            writer
                .execute_batch(
                    "ALTER TABLE turns ADD COLUMN agent TEXT NOT NULL DEFAULT 'claude';
                     INSERT INTO turns VALUES (2, 'Read', 'codex');",
                )
                .await
                .unwrap();
        })
        .await
        .unwrap();
        assert_eq!(turns, [("Read".to_owned(), 0)]);
    }
}
