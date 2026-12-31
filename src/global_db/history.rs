//! Historical usage from imported turns and the retrieval savings ledger.

use std::collections::BTreeMap;

use libsql::params;
use serde::Serialize;

use super::{GlobalDb, SavingsTool};

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const WEEK_DAYS: u64 = 7;
const MONTH_DAYS: u64 = 30;
const MAX_BUCKETS: u64 = MONTH_DAYS;

/// Time range for local accounting history. Recent ranges use UTC calendar days.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum UsageRange {
    #[default]
    #[serde(rename = "today")]
    Today,
    #[serde(rename = "7d")]
    Week,
    #[serde(rename = "30d")]
    Month,
    #[serde(rename = "lifetime")]
    Lifetime,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct UsageTotals {
    /// Input, output, cache reads and cache writes recorded by the importer.
    pub recorded_tokens: Option<u64>,
    pub estimated_cost_usd: Option<f64>,
    pub reported_cost_usd: Option<f64>,
    pub recorded_turns: u64,
}

impl UsageTotals {
    fn add(&mut self, usage: &Self) {
        if let Some(tokens) = usage.recorded_tokens {
            self.recorded_tokens = Some(
                self.recorded_tokens
                    .unwrap_or_default()
                    .saturating_add(tokens),
            );
        }
        if let Some(cost) = usage.estimated_cost_usd {
            *self.estimated_cost_usd.get_or_insert(0.0) += cost;
        }
        if let Some(cost) = usage.reported_cost_usd {
            *self.reported_cost_usd.get_or_insert(0.0) += cost;
        }
        self.recorded_turns = self.recorded_turns.saturating_add(usage.recorded_turns);
    }
}

#[derive(Debug, Serialize)]
pub struct UsageBucket {
    pub start_unix_seconds: u64,
    pub end_unix_seconds_exclusive: u64,
    #[serde(flatten)]
    pub usage: UsageTotals,
}

#[derive(Debug, Serialize)]
pub struct ProviderUsage {
    pub provider: String,
    #[serde(flatten)]
    pub usage: UsageTotals,
    /// Cached input tokens divided by recorded input plus cached reads and writes.
    /// Available for Claude and Codex. This is a token share, not a request hit rate.
    pub cache_read_input_percent: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct ModelUsage {
    pub provider: String,
    pub model: String,
    #[serde(flatten)]
    pub usage: UsageTotals,
}

#[derive(Debug, Serialize)]
pub struct UsageHistory {
    pub range: UsageRange,
    pub start_unix_seconds: u64,
    pub end_unix_seconds_exclusive: u64,
    pub bucket_seconds: u64,
    pub buckets: Vec<UsageBucket>,
    pub providers: Vec<ProviderUsage>,
    pub model_count: usize,
    pub models: Vec<ModelUsage>,
    pub tool_count: usize,
    pub tools: Vec<SavingsTool>,
}

impl GlobalDb {
    /// Aggregate the latest local history with an inclusive as-of timestamp.
    /// Missing measurements are absent. Detail tables are bounded by `limit`
    /// and charts contain at most 30 buckets even for lifetime reports.
    pub async fn usage_history(
        &self,
        range: UsageRange,
        as_of: u64,
        limit: usize,
    ) -> libsql::Result<UsageHistory> {
        self.usage_history_excluding(range, as_of, limit, &[]).await
    }

    /// Like [`Self::usage_history`], leaving out every turn recorded for
    /// `excluded_providers`. Buckets, providers, models and the lifetime start
    /// then describe the same set of turns. Retrieval savings are unaffected.
    pub async fn usage_history_excluding(
        &self,
        range: UsageRange,
        as_of: u64,
        limit: usize,
        excluded_providers: &[&str],
    ) -> libsql::Result<UsageHistory> {
        let excluded = serde_json::json!(excluded_providers).to_string();
        let as_of = as_of.min(i64::MAX as u64 - 1);
        let end = as_of + 1;
        let today = as_of / DAY * DAY;
        let (start, width) = match range {
            UsageRange::Today => (today, HOUR),
            UsageRange::Week => (today.saturating_sub((WEEK_DAYS - 1) * DAY), DAY),
            UsageRange::Month => (today.saturating_sub((MONTH_DAYS - 1) * DAY), DAY),
            UsageRange::Lifetime => {
                let mut rows = self.conn.query(
                    "SELECT MIN(first) FROM (
                        SELECT MIN(timestamp) AS first FROM turns WHERE timestamp >= 0 AND timestamp < ?1
                            AND agent NOT IN (SELECT value FROM json_each(?2))
                        UNION ALL
                        SELECT MIN(ts) AS first FROM savings_ledger WHERE ts >= 0 AND ts < ?1
                    )", params![end as i64, excluded.as_str()],
                ).await?;
                let first = match rows.next().await? {
                    Some(row) => row
                        .get::<Option<i64>>(0)?
                        .map_or(today, |first| first as u64),
                    None => today,
                };
                let start = first / DAY * DAY;
                let days = (end - start).div_ceil(DAY);
                (start, days.div_ceil(MAX_BUCKETS) * DAY)
            }
        };
        let mut buckets: Vec<_> = (0..(end - start).div_ceil(width))
            .map(|index| {
                let bucket_start = start + index * width;
                UsageBucket {
                    start_unix_seconds: bucket_start,
                    end_unix_seconds_exclusive: (bucket_start + width).min(end),
                    usage: UsageTotals::default(),
                }
            })
            .collect();
        let mut provider_totals = BTreeMap::<String, (UsageTotals, u64, u64)>::new();
        let mut model_totals = BTreeMap::<(String, String), UsageTotals>::new();
        let mut rows = self
            .conn
            .query(
                "SELECT (timestamp - ?1) / ?3 AS bucket, agent, model,
                    SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                    SUM(cache_write_tokens), SUM(NULLIF(cost_usd, 0.0)), COUNT(*)
             FROM turns WHERE timestamp >= ?1 AND timestamp < ?2
                AND agent NOT IN (SELECT value FROM json_each(?4))
             GROUP BY bucket, agent, model ORDER BY bucket, agent, model",
                params![start as i64, end as i64, width as i64, excluded.as_str()],
            )
            .await?;

        while let Some(row) = rows.next().await? {
            let index = row.get::<i64>(0)? as usize;
            let provider = row.get::<String>(1)?;
            let model = row.get::<String>(2)?;
            let input = row.get::<i64>(3)?.max(0) as u64;
            let output = row.get::<i64>(4)?.max(0) as u64;
            let reads = row.get::<i64>(5)?.max(0) as u64;
            let writes = row.get::<i64>(6)?.max(0) as u64;
            let cost = row.get::<Option<f64>>(7)?.filter(|value| value.is_finite());
            let total = input
                .saturating_add(output)
                .saturating_add(reads)
                .saturating_add(writes);
            let mut usage = UsageTotals {
                recorded_tokens: (total > 0).then_some(total),
                recorded_turns: row.get::<i64>(8)? as u64,
                ..UsageTotals::default()
            };
            match provider.as_str() {
                "claude" | "codex" | "antigravity" => usage.estimated_cost_usd = cost,
                "pi" | "augment" => usage.reported_cost_usd = cost,
                _ => {}
            }
            buckets[index].usage.add(&usage);
            let (totals, cached, all_input) = provider_totals.entry(provider.clone()).or_default();
            totals.add(&usage);
            if matches!(provider.as_str(), "claude" | "codex") {
                *cached = cached.saturating_add(reads);
                *all_input = all_input
                    .saturating_add(input)
                    .saturating_add(reads)
                    .saturating_add(writes);
            }
            if !model.is_empty() {
                model_totals
                    .entry((provider, model))
                    .or_default()
                    .add(&usage);
            }
        }

        let providers = provider_totals
            .into_iter()
            .map(|(provider, (usage, reads, input))| ProviderUsage {
                provider,
                usage,
                cache_read_input_percent: if input > 0 {
                    Some((reads as f64 / input as f64) * 100.0)
                } else {
                    None
                },
            })
            .collect();

        let model_count = model_totals.len();
        let mut models: Vec<_> = model_totals
            .into_iter()
            .map(|((provider, model), usage)| ModelUsage {
                provider,
                model,
                usage,
            })
            .collect();
        models.sort_by(|a, b| {
            b.usage
                .recorded_tokens
                .cmp(&a.usage.recorded_tokens)
                .then_with(|| a.provider.cmp(&b.provider))
                .then_with(|| a.model.cmp(&b.model))
        });
        models.truncate(limit);

        let mut rows = self.conn.query(
            "SELECT tool_name, COUNT(*),
                    SUM(CASE WHEN before_tokens > after_tokens THEN before_tokens - after_tokens ELSE 0 END),
                    COUNT(*) OVER ()
             FROM savings_ledger WHERE ts >= ?1 AND ts < ?2
             GROUP BY tool_name ORDER BY COUNT(*) DESC, tool_name ASC LIMIT ?3",
            params![start as i64, end as i64, limit.max(1).min(i64::MAX as usize) as i64],
        ).await?;
        let mut tools = Vec::new();
        let mut tool_count = 0;
        while let Some(row) = rows.next().await? {
            tool_count = row.get::<i64>(3)? as usize;
            if limit > 0 {
                tools.push(SavingsTool {
                    tool: row.get(0)?,
                    calls: row.get::<i64>(1)? as u64,
                    saved_tokens: row.get::<i64>(2)? as u64,
                });
            }
        }

        Ok(UsageHistory {
            range,
            start_unix_seconds: start,
            end_unix_seconds_exclusive: end,
            bucket_seconds: width,
            buckets,
            providers,
            model_count,
            models,
            tool_count,
            tools,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::CostTurn;

    #[tokio::test]
    async fn history_separates_cost_sources_and_preserves_utc_gaps(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let db = GlobalDb::open_at(&temp.path().join("global.db"))
            .await
            .ok_or_else(|| std::io::Error::other("open test ledger"))?;
        let midnight = 40 * DAY;
        let now = midnight + 2 * HOUR;
        for (timestamp, agent, model, cost) in [
            (midnight - 1, "claude", "prior", 4.0),
            (midnight, "claude", "same-model", 1.0),
            (now, "pi", "same-model", 2.0),
            (now + 1, "claude", "future", 8.0),
        ] {
            assert!(
                db.insert_turn(&CostTurn {
                    message_id: format!("{timestamp}-{agent}"),
                    project_hash: "test".to_owned(),
                    session_id: "fixture".to_owned(),
                    model: model.to_owned(),
                    timestamp,
                    input_tokens: 60,
                    output_tokens: 10,
                    cache_write_tokens: 0,
                    cache_read_tokens: 40,
                    cost_usd: cost,
                    category: "test".to_owned(),
                    tool_names: String::new(),
                    agent: agent.to_owned(),
                    credits: None,
                })
                .await
            );
        }
        db.record_savings("fixture", "read", 20, 10, midnight as i64)
            .await;
        db.record_savings("fixture", "read", 5, 10, now as i64)
            .await;
        db.record_savings("fixture", "context", 70, 50, now as i64)
            .await;
        db.record_savings("fixture", "future", 99, 0, (now + 1) as i64)
            .await;

        let result = db.usage_history(UsageRange::Today, now, 1).await?;
        assert_eq!(result.buckets.len(), 3);
        assert_eq!(result.start_unix_seconds, midnight);
        assert_eq!(result.end_unix_seconds_exclusive, now + 1);
        assert_eq!(result.buckets[0].usage.estimated_cost_usd, Some(1.0));
        assert_eq!(result.buckets[0].usage.reported_cost_usd, None);
        assert_eq!(result.buckets[0].usage.recorded_tokens, Some(110));
        assert_eq!(result.buckets[1].usage.recorded_tokens, None);
        assert_eq!(result.buckets[2].usage.reported_cost_usd, Some(2.0));
        assert_eq!(result.buckets[2].usage.estimated_cost_usd, None);
        assert_eq!(result.providers[0].cache_read_input_percent, Some(40.0));
        assert_eq!(result.providers[1].cache_read_input_percent, None);
        assert_eq!(result.model_count, 2);
        assert_eq!(result.models.len(), 1);
        assert_eq!(result.tool_count, 2);
        assert_eq!(result.tools[0].tool, "read");
        assert_eq!(result.tools[0].calls, 2);
        assert_eq!(result.tools[0].saved_tokens, 10);

        let week = db.usage_history(UsageRange::Week, now, 20).await?;
        assert_eq!(week.buckets.len(), 7);
        assert_eq!(week.buckets[5].usage.estimated_cost_usd, Some(4.0));
        assert_eq!(week.buckets[6].usage.estimated_cost_usd, Some(1.0));
        Ok(())
    }

    #[tokio::test]
    async fn lifetime_is_bounded_and_includes_old_savings_without_turns(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let db = GlobalDb::open_at(&temp.path().join("global.db"))
            .await
            .ok_or_else(|| std::io::Error::other("open test ledger"))?;
        db.record_savings("fixture", "read", 100, 10, DAY as i64)
            .await;
        let history = db
            .usage_history(UsageRange::Lifetime, 400 * DAY, 10)
            .await?;
        assert_eq!(history.start_unix_seconds, DAY);
        assert!(history.buckets.len() <= MAX_BUCKETS as usize);
        assert_eq!(history.tools[0].saved_tokens, 90);
        assert!(history
            .buckets
            .iter()
            .all(|bucket| bucket.usage.recorded_tokens.is_none()));
        Ok(())
    }

    #[tokio::test]
    async fn excluded_providers_are_absent_from_every_usage_aggregate(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let db = GlobalDb::open_at(&temp.path().join("global.db"))
            .await
            .ok_or_else(|| std::io::Error::other("open test ledger"))?;
        let now = 40 * DAY + 2 * HOUR;
        for (timestamp, agent, cost) in [
            (30 * DAY, "augment", 7.0),
            (now, "augment", 3.0),
            (now, "pi", 2.0),
        ] {
            assert!(
                db.insert_turn(&CostTurn {
                    message_id: format!("{timestamp}-{agent}"),
                    project_hash: "test".to_owned(),
                    session_id: "fixture".to_owned(),
                    model: format!("{agent}-model"),
                    timestamp,
                    input_tokens: 10,
                    output_tokens: 0,
                    cache_write_tokens: 0,
                    cache_read_tokens: 0,
                    cost_usd: cost,
                    category: "test".to_owned(),
                    tool_names: String::new(),
                    agent: agent.to_owned(),
                    credits: None,
                })
                .await
            );
        }

        let all = db.usage_history(UsageRange::Lifetime, now, 10).await?;
        assert_eq!(all.start_unix_seconds, 30 * DAY);
        assert_eq!(all.providers.len(), 2);

        let pi = db
            .usage_history_excluding(UsageRange::Lifetime, now, 10, &["augment", "droid"])
            .await?;
        assert_eq!(pi.start_unix_seconds, 40 * DAY);
        assert_eq!(pi.buckets.len(), 1);
        assert_eq!(pi.buckets[0].usage.reported_cost_usd, Some(2.0));
        assert_eq!(pi.buckets[0].usage.recorded_tokens, Some(10));
        assert_eq!(pi.providers.len(), 1);
        assert_eq!(pi.models[0].model, "pi-model");
        Ok(())
    }
}
