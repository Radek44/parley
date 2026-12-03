use crate::brief::BriefTelemetryMeta;
use crate::config::{Config, TelemetryConfig};
use crate::error::AppError;
use crate::registry::discover_projects;
use crate::util::{fmt_ts, now_utc, parse_ts};
use chrono::Duration;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Single invocation telemetry row stored in `state.db`'s `telemetry` table.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetryRecord {
    pub ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// `"mcp"` | `"cli"` | `"hook"`
    pub surface: String,
    pub op: String,
    pub request_tokens: usize,
    pub response_tokens: usize,
    pub unbounded_tokens: usize,
    pub saved_tokens_exact: usize,
    pub outcome: String,
    #[serde(default)]
    pub signals: BTreeMap<String, usize>,
}

impl TelemetryRecord {
    pub fn simple(
        surface: &str,
        op: &str,
        agent_id: Option<&str>,
        harness: Option<&str>,
        request_tokens: usize,
        response_tokens: usize,
        outcome: &str,
    ) -> Self {
        Self {
            ts: fmt_ts(now_utc()),
            agent_id: agent_id.map(str::to_string),
            harness: harness.map(str::to_string),
            surface: surface.to_string(),
            op: op.to_string(),
            request_tokens,
            response_tokens,
            unbounded_tokens: 0,
            saved_tokens_exact: 0,
            outcome: outcome.to_string(),
            signals: BTreeMap::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_brief(
        surface: &str,
        op: &str,
        agent_id: &str,
        harness: &str,
        mode: &str,
        request_tokens: usize,
        response_tokens: usize,
        meta: &BriefTelemetryMeta,
    ) -> Self {
        let mut rec = Self::simple(
            surface,
            op,
            Some(agent_id),
            Some(harness),
            request_tokens,
            response_tokens,
            "ok",
        );
        rec.unbounded_tokens = meta.unbounded_tokens;
        rec.saved_tokens_exact = meta.saved_tokens_exact;
        let mode_key = if mode.eq_ignore_ascii_case("delta") {
            "delta_brief"
        } else {
            "full_brief"
        };
        rec = rec
            .with_signal(mode_key, 1)
            .with_signal("docs_filtered", meta.docs_filtered)
            .with_signal("cross_peer_pinned_facts", meta.cross_peer_pinned_facts)
            .with_signal("cross_peer_messages", meta.cross_peer_messages)
            .with_signal("cross_peer_handoffs", meta.cross_peer_handoffs)
            .with_signal("cross_peer_requests", meta.cross_peer_requests)
            .with_signal("reality_warnings", meta.reality_warnings)
            .with_signal("conflicts_detected", meta.conflicts_surfaced)
            .with_signal("truncated", usize::from(meta.truncated))
            .with_signal("empty_brief", usize::from(meta.empty_brief));
        rec
    }

    pub fn with_signal(mut self, key: &str, val: usize) -> Self {
        if val > 0 {
            self.signals.insert(key.to_string(), val);
        }
        self
    }
}

/// Per-operation spend and measured savings breakdown.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpStats {
    pub calls: usize,
    pub request_tokens: usize,
    pub response_tokens: usize,
    pub saved_tokens_exact: usize,
}

/// Per-agent spend and positive/negative coordination signal breakdown.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentStats {
    pub agent_id: String,
    pub harness: String,
    pub calls: usize,
    pub spend_tokens: usize,
    pub saved_tokens_exact: usize,
    pub positive_signals: usize,
    pub negative_signals: usize,
}

/// Exact token overhead and inefficiency signals spent on coordination.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpendBreakdown {
    pub total_tokens: usize,
    pub request_tokens: usize,
    pub response_tokens: usize,
    pub mcp_schema_tokens: usize,
    pub mcp_init_tokens: usize,
    pub brief_tokens: usize,
    pub hook_tokens: usize,
    pub coordination_ops_tokens: usize,
    pub empty_briefs: usize,
    pub empty_brief_tokens: usize,
    pub wait_timeouts: usize,
    pub truncated_briefs: usize,
    pub full_brief_calls: usize,
    pub delta_brief_calls: usize,
    pub avg_full_brief_tokens: usize,
    pub avg_delta_brief_tokens: usize,
}

/// Positive token compression and avoided-rework coordination signals.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImpactBreakdown {
    pub brief_compression_saved_tokens: usize,
    pub silent_hook_checks: usize,
    pub docs_filtered_out: usize,
    pub conflicts_prevented: usize,
    pub handoffs_accepted: usize,
    pub cross_peer_facts_delivered: usize,
    pub cross_peer_messages_delivered: usize,
    pub stop_inbox_catches: usize,
    pub reality_warnings_delivered: usize,
    pub proposals_ratified: usize,
    pub modeled_avoided_rework_tokens: usize,
    pub estimated_total_saved_tokens: usize,
}

/// Repository-level token spend and impact summary (`parley stats`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetrySummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    /// `"live_telemetry"` | `"event_backfill"` | `"mixed"` | `"empty"`
    pub source: String,
    pub live_records: usize,
    pub backfilled_events: usize,
    pub spend: SpendBreakdown,
    pub impact: ImpactBreakdown,
    pub measured_net_tokens: i64,
    pub estimated_net_tokens: i64,
    pub roi_ratio: f64,
    pub by_op: BTreeMap<String, OpStats>,
    pub by_agent: Vec<AgentStats>,
    pub weights: TelemetryConfig,
}

/// Machine-wide summary across all discovered Parley repositories (`parley stats --all`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MultiRepoStatsReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    pub repos: Vec<TelemetrySummary>,
    pub totals: TelemetrySummary,
}

/// Parses `--since <window>` such as `24h`, `7d`, `30m`, `all`, or an RFC3339 timestamp.
pub fn parse_since_window(since: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(raw) = since.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    if let Some((num_str, unit)) = raw.len().checked_sub(1).map(|i| raw.split_at(i)) {
        if let Ok(val) = num_str.parse::<i64>() {
            if val <= 0 {
                return Err(AppError::InvalidInput(format!(
                    "invalid --since duration `{raw}`: expected positive integer"
                )));
            }
            let delta = match unit {
                "m" | "M" => Duration::minutes(val),
                "h" | "H" => Duration::hours(val),
                "d" | "D" => Duration::days(val),
                "w" | "W" => Duration::weeks(val),
                _ => {
                    return Err(AppError::InvalidInput(format!(
                        "invalid --since unit `{raw}`; expected m|h|d|w, `all`, or RFC3339 timestamp"
                    )));
                }
            };
            return Ok(Some(fmt_ts(now_utc() - delta)));
        }
    }
    let dt = parse_ts(raw).map_err(|_| {
        AppError::InvalidInput(format!(
            "invalid --since `{raw}`; expected e.g. 24h, 7d, 30m, all, or RFC3339 timestamp"
        ))
    })?;
    Ok(Some(fmt_ts(dt)))
}

struct LiveAggAccumulator {
    summary: TelemetrySummary,
    agent_map: BTreeMap<String, AgentStats>,
    full_brief_tokens_sum: usize,
    delta_brief_tokens_sum: usize,
    earliest_live_ts: Option<String>,
}

impl LiveAggAccumulator {
    fn new(project_id: Option<&str>, repo_root: Option<&str>, weights: &TelemetryConfig) -> Self {
        Self {
            summary: TelemetrySummary {
                project_id: project_id.map(str::to_string),
                repo_root: repo_root.map(str::to_string),
                source: "empty".to_string(),
                weights: weights.clone(),
                ..TelemetrySummary::default()
            },
            agent_map: BTreeMap::new(),
            full_brief_tokens_sum: 0,
            delta_brief_tokens_sum: 0,
            earliest_live_ts: None,
        }
    }

    fn ingest_live_row(&mut self, rec: TelemetryRecord) {
        if self
            .earliest_live_ts
            .as_ref()
            .is_none_or(|cur| rec.ts < *cur)
        {
            self.earliest_live_ts = Some(rec.ts.clone());
        }
        self.summary.live_records += 1;
        let total = rec.request_tokens + rec.response_tokens;
        self.summary.spend.total_tokens += total;
        self.summary.spend.request_tokens += rec.request_tokens;
        self.summary.spend.response_tokens += rec.response_tokens;

        if rec.op == "mcp.tools_list" {
            self.summary.spend.mcp_schema_tokens += total;
        } else if rec.op == "mcp.initialize" {
            self.summary.spend.mcp_init_tokens += total;
        } else if rec.op == "mcp.parley_brief"
            || rec.op == "cli.brief"
            || rec.op == "hook.session_start"
        {
            self.summary.spend.brief_tokens += total;
        } else if rec.surface == "hook" {
            self.summary.spend.hook_tokens += total;
        } else {
            self.summary.spend.coordination_ops_tokens += total;
        }

        let sig = |k: &str| rec.signals.get(k).copied().unwrap_or(0);
        if sig("full_brief") > 0 {
            self.summary.spend.full_brief_calls += 1;
            self.full_brief_tokens_sum += rec.response_tokens;
        }
        if sig("delta_brief") > 0 {
            self.summary.spend.delta_brief_calls += 1;
            self.delta_brief_tokens_sum += rec.response_tokens;
        }
        if sig("empty_brief") > 0 {
            self.summary.spend.empty_briefs += 1;
            self.summary.spend.empty_brief_tokens += total;
        }
        if sig("wait_timeout") > 0 || rec.outcome == "timeout" {
            self.summary.spend.wait_timeouts += 1;
        }
        if sig("truncated") > 0 {
            self.summary.spend.truncated_briefs += 1;
        }

        self.summary.impact.brief_compression_saved_tokens += rec.saved_tokens_exact;
        self.summary.impact.silent_hook_checks += sig("silent_hook_checks");
        self.summary.impact.docs_filtered_out += sig("docs_filtered");
        let conflicts =
            sig("conflicts_detected") + sig("protected_warnings") + sig("lane_warnings");
        let handoffs = sig("handoffs_accepted");
        let facts = sig("cross_peer_pinned_facts");
        let msgs = sig("cross_peer_messages") + sig("cross_peer_requests");
        let stop_catches = sig("stop_inbox_catches");
        let reality = sig("reality_warnings");
        let ratified = sig("proposals_ratified");

        self.summary.impact.conflicts_prevented += conflicts;
        self.summary.impact.handoffs_accepted += handoffs;
        self.summary.impact.cross_peer_facts_delivered += facts;
        self.summary.impact.cross_peer_messages_delivered += msgs;
        self.summary.impact.stop_inbox_catches += stop_catches;
        self.summary.impact.reality_warnings_delivered += reality;
        self.summary.impact.proposals_ratified += ratified;

        let op_entry = self.summary.by_op.entry(rec.op.clone()).or_default();
        op_entry.calls += 1;
        op_entry.request_tokens += rec.request_tokens;
        op_entry.response_tokens += rec.response_tokens;
        op_entry.saved_tokens_exact += rec.saved_tokens_exact;

        let agent_key = rec
            .agent_id
            .clone()
            .unwrap_or_else(|| "anonymous".to_string());
        let harness = rec.harness.clone().unwrap_or_else(|| "-".to_string());
        let pos_sig = conflicts
            + handoffs
            + facts
            + msgs
            + stop_catches
            + reality
            + ratified
            + sig("silent_hook_checks");
        let neg_sig = sig("empty_brief") + sig("wait_timeout") + sig("truncated");

        let agent = self
            .agent_map
            .entry(agent_key.clone())
            .or_insert_with(|| AgentStats {
                agent_id: agent_key,
                harness: harness.clone(),
                ..AgentStats::default()
            });
        if agent.harness == "-" && harness != "-" {
            agent.harness = harness;
        }
        agent.calls += 1;
        agent.spend_tokens += total;
        agent.saved_tokens_exact += rec.saved_tokens_exact;
        agent.positive_signals += pos_sig;
        agent.negative_signals += neg_sig;
    }

    fn ingest_backfill_event(
        &mut self,
        actor: &str,
        event_type: &str,
        payload_str: &str,
        harnesses: &HashMap<String, String>,
        distinct_agents: usize,
    ) {
        self.summary.backfilled_events += 1;
        let payload_tok = crate::util::estimate_tokens(payload_str).max(8);
        self.summary.spend.total_tokens += payload_tok;
        self.summary.spend.response_tokens += payload_tok;
        self.summary.spend.coordination_ops_tokens += payload_tok;

        let op_key = format!("event.{event_type}");
        let op_entry = self.summary.by_op.entry(op_key).or_default();
        op_entry.calls += 1;
        op_entry.response_tokens += payload_tok;

        let mut pos_sig = 0usize;
        match event_type {
            "claim.stolen" | "claim.conflict" => {
                self.summary.impact.conflicts_prevented += 1;
                pos_sig = 1;
            }
            "handoff.accepted" => {
                self.summary.impact.handoffs_accepted += 1;
                pos_sig = 1;
            }
            "proposal.ratified" => {
                self.summary.impact.proposals_ratified += 1;
                pos_sig = 1;
            }
            "session.branch_changed" => {
                self.summary.impact.reality_warnings_delivered += 1;
                pos_sig = 1;
            }
            "fact.recorded" if distinct_agents > 1 => {
                self.summary.impact.cross_peer_facts_delivered += 1;
                pos_sig = 1;
            }
            "message.sent" if distinct_agents > 1 => {
                self.summary.impact.cross_peer_messages_delivered += 1;
                pos_sig = 1;
            }
            _ => {}
        }

        let agent_key = if actor.trim().is_empty() {
            "system".to_string()
        } else {
            actor.to_string()
        };
        let harness = harnesses
            .get(&agent_key)
            .cloned()
            .unwrap_or_else(|| "-".to_string());
        let agent = self
            .agent_map
            .entry(agent_key.clone())
            .or_insert_with(|| AgentStats {
                agent_id: agent_key,
                harness: harness.clone(),
                ..AgentStats::default()
            });
        if agent.harness == "-" && harness != "-" {
            agent.harness = harness;
        }
        agent.calls += 1;
        agent.spend_tokens += payload_tok;
        agent.positive_signals += pos_sig;
    }

    fn finalize(mut self) -> TelemetrySummary {
        let mut agents: Vec<AgentStats> = self.agent_map.into_values().collect();
        agents.sort_by(|a, b| {
            b.spend_tokens
                .cmp(&a.spend_tokens)
                .then_with(|| a.agent_id.cmp(&b.agent_id))
        });
        self.summary.by_agent = agents;

        self.summary.spend.avg_full_brief_tokens = self
            .full_brief_tokens_sum
            .checked_div(self.summary.spend.full_brief_calls)
            .unwrap_or(0);
        self.summary.spend.avg_delta_brief_tokens = self
            .delta_brief_tokens_sum
            .checked_div(self.summary.spend.delta_brief_calls)
            .unwrap_or(0);

        self.summary.source = match (
            self.summary.live_records > 0,
            self.summary.backfilled_events > 0,
        ) {
            (true, true) => "mixed",
            (true, false) => "live_telemetry",
            (false, true) => "event_backfill",
            (false, false) => "empty",
        }
        .to_string();

        recompute_totals(&mut self.summary);
        self.summary
    }
}

fn recompute_totals(summary: &mut TelemetrySummary) {
    let w = &summary.weights;
    let imp = &mut summary.impact;
    imp.modeled_avoided_rework_tokens = imp.conflicts_prevented * w.tokens_per_conflict
        + imp.handoffs_accepted * w.tokens_per_handoff
        + imp.cross_peer_facts_delivered * w.tokens_per_fact
        + (imp.cross_peer_messages_delivered + imp.stop_inbox_catches) * w.tokens_per_message
        + imp.reality_warnings_delivered * w.tokens_per_reality_warning
        + imp.proposals_ratified * w.tokens_per_proposal;
    imp.estimated_total_saved_tokens =
        imp.brief_compression_saved_tokens + imp.modeled_avoided_rework_tokens;

    let spend = summary.spend.total_tokens as i64;
    summary.measured_net_tokens = imp.brief_compression_saved_tokens as i64 - spend;
    summary.estimated_net_tokens = imp.estimated_total_saved_tokens as i64 - spend;
    summary.roi_ratio = if summary.spend.total_tokens == 0 {
        0.0
    } else {
        imp.estimated_total_saved_tokens as f64 / summary.spend.total_tokens as f64
    };
}

/// Summarizes telemetry and event history for one `store_dir` in read-only mode.
pub fn summarize_store_read_only(
    store_dir: &Path,
    project_id: Option<&str>,
    repo_root: Option<&str>,
    since_iso: Option<&str>,
    weights: &TelemetryConfig,
) -> TelemetrySummary {
    let mut acc = LiveAggAccumulator::new(project_id, repo_root, weights);
    let db_path = store_dir.join("state.db");
    if !db_path.is_file() {
        return acc.finalize();
    }
    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return acc.finalize();
    };

    let has_table = |name: &str| -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    };

    if has_table("telemetry") {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT ts, agent_id, harness, surface, op, request_tokens, response_tokens, \
             unbounded_tokens, saved_tokens_exact, outcome, signals_json \
             FROM telemetry WHERE (?1 IS NULL OR ts >= ?1) ORDER BY ts ASC, id ASC",
        ) {
            if let Ok(rows) = stmt.query_map(params![since_iso], |row| {
                let signals_raw: String = row.get(10)?;
                let signals: BTreeMap<String, usize> =
                    serde_json::from_str(&signals_raw).unwrap_or_default();
                Ok(TelemetryRecord {
                    ts: row.get(0)?,
                    agent_id: row.get(1)?,
                    harness: row.get(2)?,
                    surface: row.get(3)?,
                    op: row.get(4)?,
                    request_tokens: row.get::<_, i64>(5)?.max(0) as usize,
                    response_tokens: row.get::<_, i64>(6)?.max(0) as usize,
                    unbounded_tokens: row.get::<_, i64>(7)?.max(0) as usize,
                    saved_tokens_exact: row.get::<_, i64>(8)?.max(0) as usize,
                    outcome: row.get(9)?,
                    signals,
                })
            }) {
                for rec in rows.flatten() {
                    acc.ingest_live_row(rec);
                }
            }
        }
    }

    if has_table("events") {
        let mut harnesses = HashMap::new();
        if has_table("sessions") {
            if let Ok(mut stmt) = conn.prepare("SELECT agent_id, harness FROM sessions") {
                if let Ok(rows) = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                }) {
                    for (a, h) in rows.flatten() {
                        harnesses.insert(a, h);
                    }
                }
            }
        }
        let distinct_agents = harnesses.len();
        let cutoff = acc.earliest_live_ts.clone();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT actor, type, payload FROM events \
             WHERE (?1 IS NULL OR ts >= ?1) AND (?2 IS NULL OR ts < ?2) ORDER BY seq ASC",
        ) {
            if let Ok(rows) = stmt.query_map(params![since_iso, cutoff], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            }) {
                for (actor, ev_type, payload) in rows.flatten() {
                    acc.ingest_backfill_event(
                        &actor,
                        &ev_type,
                        &payload,
                        &harnesses,
                        distinct_agents,
                    );
                }
            }
        }
    }

    acc.finalize()
}

/// Aggregates telemetry read-only across all discovered Parley-enabled repositories.
pub fn summarize_all_projects(
    cwd: &Path,
    home_override: Option<&Path>,
    since: Option<&str>,
    since_iso: Option<&str>,
    weights: &TelemetryConfig,
) -> MultiRepoStatsReport {
    let projects = discover_projects(cwd, home_override, true);
    let mut repos = Vec::with_capacity(projects.len());
    for p in projects {
        let root_path = Path::new(&p.repo_root);
        let store_path = Path::new(&p.store_dir);
        let cfg = Config::load(Some(root_path)).unwrap_or_default();
        let summary = summarize_store_read_only(
            store_path,
            Some(&p.project_id),
            Some(&p.repo_root),
            since_iso,
            &cfg.telemetry,
        );
        repos.push(summary);
    }

    let totals = fold_summaries(&repos, weights);
    MultiRepoStatsReport {
        since: since.map(str::to_string),
        repos,
        totals,
    }
}

fn fold_summaries(repos: &[TelemetrySummary], weights: &TelemetryConfig) -> TelemetrySummary {
    let mut totals = TelemetrySummary {
        weights: weights.clone(),
        ..TelemetrySummary::default()
    };
    let mut agent_map: BTreeMap<String, AgentStats> = BTreeMap::new();
    let mut full_tokens_weighted = 0usize;
    let mut delta_tokens_weighted = 0usize;
    let mut has_live = false;
    let mut has_backfill = false;

    for r in repos {
        totals.live_records += r.live_records;
        totals.backfilled_events += r.backfilled_events;
        if r.live_records > 0 {
            has_live = true;
        }
        if r.backfilled_events > 0 {
            has_backfill = true;
        }

        totals.spend.total_tokens += r.spend.total_tokens;
        totals.spend.request_tokens += r.spend.request_tokens;
        totals.spend.response_tokens += r.spend.response_tokens;
        totals.spend.mcp_schema_tokens += r.spend.mcp_schema_tokens;
        totals.spend.mcp_init_tokens += r.spend.mcp_init_tokens;
        totals.spend.brief_tokens += r.spend.brief_tokens;
        totals.spend.hook_tokens += r.spend.hook_tokens;
        totals.spend.coordination_ops_tokens += r.spend.coordination_ops_tokens;
        totals.spend.empty_briefs += r.spend.empty_briefs;
        totals.spend.empty_brief_tokens += r.spend.empty_brief_tokens;
        totals.spend.wait_timeouts += r.spend.wait_timeouts;
        totals.spend.truncated_briefs += r.spend.truncated_briefs;
        totals.spend.full_brief_calls += r.spend.full_brief_calls;
        totals.spend.delta_brief_calls += r.spend.delta_brief_calls;
        full_tokens_weighted += r.spend.avg_full_brief_tokens * r.spend.full_brief_calls;
        delta_tokens_weighted += r.spend.avg_delta_brief_tokens * r.spend.delta_brief_calls;

        totals.impact.brief_compression_saved_tokens += r.impact.brief_compression_saved_tokens;
        totals.impact.silent_hook_checks += r.impact.silent_hook_checks;
        totals.impact.docs_filtered_out += r.impact.docs_filtered_out;
        totals.impact.conflicts_prevented += r.impact.conflicts_prevented;
        totals.impact.handoffs_accepted += r.impact.handoffs_accepted;
        totals.impact.cross_peer_facts_delivered += r.impact.cross_peer_facts_delivered;
        totals.impact.cross_peer_messages_delivered += r.impact.cross_peer_messages_delivered;
        totals.impact.stop_inbox_catches += r.impact.stop_inbox_catches;
        totals.impact.reality_warnings_delivered += r.impact.reality_warnings_delivered;
        totals.impact.proposals_ratified += r.impact.proposals_ratified;

        for (op, stats) in &r.by_op {
            let entry = totals.by_op.entry(op.clone()).or_default();
            entry.calls += stats.calls;
            entry.request_tokens += stats.request_tokens;
            entry.response_tokens += stats.response_tokens;
            entry.saved_tokens_exact += stats.saved_tokens_exact;
        }
        for a in &r.by_agent {
            let entry = agent_map
                .entry(a.agent_id.clone())
                .or_insert_with(|| AgentStats {
                    agent_id: a.agent_id.clone(),
                    harness: a.harness.clone(),
                    ..AgentStats::default()
                });
            entry.calls += a.calls;
            entry.spend_tokens += a.spend_tokens;
            entry.saved_tokens_exact += a.saved_tokens_exact;
            entry.positive_signals += a.positive_signals;
            entry.negative_signals += a.negative_signals;
        }
    }

    totals.spend.avg_full_brief_tokens = full_tokens_weighted
        .checked_div(totals.spend.full_brief_calls)
        .unwrap_or(0);
    totals.spend.avg_delta_brief_tokens = delta_tokens_weighted
        .checked_div(totals.spend.delta_brief_calls)
        .unwrap_or(0);

    totals.source = match (has_live, has_backfill) {
        (true, true) => "mixed",
        (true, false) => "live_telemetry",
        (false, true) => "event_backfill",
        (false, false) => "empty",
    }
    .to_string();

    let mut agents: Vec<AgentStats> = agent_map.into_values().collect();
    agents.sort_by_key(|a| std::cmp::Reverse(a.spend_tokens));
    totals.by_agent = agents;
    recompute_totals(&mut totals);
    totals
}

/// Formats signed or unsigned token counts compactly (e.g. `"+4.6k"`, `"-1.2k"`, `"840"`).
pub fn format_compact_tokens(n: i64) -> String {
    let abs = n.unsigned_abs();
    if abs >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if abs >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_signed_compact(n: i64) -> String {
    if n > 0 {
        format!("+{}", format_compact_tokens(n))
    } else {
        format_compact_tokens(n)
    }
}

/// Formats a single repository's token spend & impact report as readable Markdown.
pub fn format_stats_md(s: &TelemetrySummary) -> String {
    let mut out = format!(
        "## parley stats (`{}` | source: `{}` | live: {} | backfill: {})\n",
        s.project_id.as_deref().unwrap_or("workspace"),
        s.source,
        s.live_records,
        s.backfilled_events
    );
    if let Some(ref root) = s.repo_root {
        out.push_str(&format!("- Repo: `{root}`\n"));
    }

    out.push_str("\n### Token Spend (Negative Overhead)\n");
    out.push_str(&format!(
        "- Total spend: **{}** (`req: {}`, `resp: {}`)\n\
         - Breakdown: briefs `{}` (full {} avg `{}`, delta {} avg `{}`), mcp_schema `{}`, mcp_init `{}`, hooks `{}`, ops `{}`\n\
         - Inefficiency flags: empty_briefs `{}` (`{}` tok), wait_timeouts `{}`, truncated_briefs `{}`\n",
        s.spend.total_tokens,
        s.spend.request_tokens,
        s.spend.response_tokens,
        s.spend.brief_tokens,
        s.spend.full_brief_calls,
        s.spend.avg_full_brief_tokens,
        s.spend.delta_brief_calls,
        s.spend.avg_delta_brief_tokens,
        s.spend.mcp_schema_tokens,
        s.spend.mcp_init_tokens,
        s.spend.hook_tokens,
        s.spend.coordination_ops_tokens,
        s.spend.empty_briefs,
        s.spend.empty_brief_tokens,
        s.spend.wait_timeouts,
        s.spend.truncated_briefs
    ));

    out.push_str("\n### Positive Impact (Measured Compression + Modeled Avoided Rework)\n");
    out.push_str(&format!(
        "- Measured brief compression saved: **+{}**\n\
         - Silent no-op checks saved: `{}` hooks | Scoped docs filtered out: `{}`\n\
         - Prevented-waste signals: conflicts `{}`, handoffs accepted `{}`, cross-peer facts `{}`, cross-peer msgs `{}`, stop catches `{}`, reality warnings `{}`, proposals ratified `{}`\n\
         - Modeled avoided rework: **+{}** (`{}` conflict / `{}` handoff / `{}` fact / `{}` msg / `{}` warning / `{}` proposal weights)\n\
         - Net impact: measured **{}** | estimated **{}** (ROI: `{:.1}x`)\n",
        s.impact.brief_compression_saved_tokens,
        s.impact.silent_hook_checks,
        s.impact.docs_filtered_out,
        s.impact.conflicts_prevented,
        s.impact.handoffs_accepted,
        s.impact.cross_peer_facts_delivered,
        s.impact.cross_peer_messages_delivered,
        s.impact.stop_inbox_catches,
        s.impact.reality_warnings_delivered,
        s.impact.proposals_ratified,
        s.impact.modeled_avoided_rework_tokens,
        s.weights.tokens_per_conflict,
        s.weights.tokens_per_handoff,
        s.weights.tokens_per_fact,
        s.weights.tokens_per_message,
        s.weights.tokens_per_reality_warning,
        s.weights.tokens_per_proposal,
        format_signed_compact(s.measured_net_tokens),
        format_signed_compact(s.estimated_net_tokens),
        s.roi_ratio,
    ));

    if !s.by_agent.is_empty() {
        out.push_str("\n### By Agent\n");
        for a in &s.by_agent {
            out.push_str(&format!(
                "- `{}` ({}): {} calls | spend `{}` | brief_saved `+{}` | signals `+{}` / `-{}`\n",
                a.agent_id,
                a.harness,
                a.calls,
                a.spend_tokens,
                a.saved_tokens_exact,
                a.positive_signals,
                a.negative_signals
            ));
        }
    }

    if !s.by_op.is_empty() {
        out.push_str("\n### By Operation\n");
        for (op, stats) in &s.by_op {
            out.push_str(&format!(
                "- `{op}`: {} calls | req `{}` | resp `{}` | saved `+{}`\n",
                stats.calls, stats.request_tokens, stats.response_tokens, stats.saved_tokens_exact
            ));
        }
    }

    out
}

/// Formats multi-repository token spend & impact report (`parley stats --all`).
pub fn format_multi_stats_md(report: &MultiRepoStatsReport) -> String {
    let mut out = format!(
        "## parley stats --all ({} repositories{})\n",
        report.repos.len(),
        report
            .since
            .as_deref()
            .map(|w| format!(", since: `{w}`"))
            .unwrap_or_default()
    );

    if report.repos.is_empty() {
        out.push_str("- No Parley-coordinated repositories discovered.\n");
        return out;
    }

    out.push_str("\n| Repo | Source | Spend | Brief Saved | Modeled Saved | Est. Net | ROI |\n|---|---|---|---|---|---|---|\n");
    for r in &report.repos {
        let name = r
            .repo_root
            .as_deref()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|s| s.to_str())
            .or(r.project_id.as_deref())
            .unwrap_or("-");
        out.push_str(&format!(
            "| `{name}` | `{}` | -{} | +{} | +{} | {} | {:.1}x |\n",
            r.source,
            format_compact_tokens(r.spend.total_tokens as i64),
            format_compact_tokens(r.impact.brief_compression_saved_tokens as i64),
            format_compact_tokens(r.impact.modeled_avoided_rework_tokens as i64),
            format_signed_compact(r.estimated_net_tokens),
            r.roi_ratio
        ));
    }

    out.push('\n');
    out.push_str(&format_stats_md(&report.totals));
    out
}
