//! Verification log.
//!
//! The "自动验证日志" page used to show hard-coded numbers. A trust page that
//! invents its own history is worse than no page at all, so every number here
//! comes from a real verification run that was written to disk.
//!
//! File: `%LOCALAPPDATA%\Chronos\audit.jsonl` — one JSON object per line, so a
//! crash mid-write can only lose the last line.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const MAX_LINES: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    /// RFC3339 local time of the run
    pub at: String,
    /// what was verified: a snapshot id, or "all(n)"
    pub target: String,
    pub checked: u64,
    pub bad: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditSummary {
    /// newest first
    pub entries: Vec<AuditEntry>,
    pub total_checked: u64,
    pub total_bad: u64,
    /// RFC3339 of the most recent run, empty when never run
    pub last_run: String,
    /// consecutive days ending today with a clean run
    pub days_clean: u64,
}

fn log_path() -> PathBuf {
    crate::config::data_dir().join("audit.jsonl")
}

fn read_entries() -> Vec<AuditEntry> {
    let Ok(raw) = std::fs::read_to_string(log_path()) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<AuditEntry>(l).ok())
        .collect()
}

/// Append one verification result. Best-effort: a failed log write must not
/// turn a successful verification into an error.
pub fn record(target: &str, checked: u64, bad: u64) {
    let entry = AuditEntry {
        at: chrono::Local::now().to_rfc3339(),
        target: target.to_string(),
        checked,
        bad,
    };
    let Ok(line) = serde_json::to_string(&entry) else {
        return;
    };
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    // Compact when the file gets long: keep the newest MAX_LINES.
    let existing = read_entries();
    if existing.len() >= MAX_LINES {
        let keep = &existing[existing.len() - MAX_LINES + 1..];
        let mut body = String::new();
        for e in keep {
            if let Ok(l) = serde_json::to_string(e) {
                body.push_str(&l);
                body.push('\n');
            }
        }
        body.push_str(&line);
        body.push('\n');
        let _ = std::fs::write(&path, body);
        return;
    }

    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

pub fn summary() -> AuditSummary {
    let mut entries = read_entries();
    entries.reverse(); // newest first

    let total_checked = entries.iter().map(|e| e.checked).sum();
    let total_bad = entries.iter().map(|e| e.bad).sum();
    let last_run = entries.first().map(|e| e.at.clone()).unwrap_or_default();

    // Count back from today while each day has at least one clean run.
    let mut days_clean = 0u64;
    let mut day = chrono::Local::now().date_naive();
    loop {
        let has_clean = entries.iter().any(|e| {
            e.bad == 0
                && chrono::DateTime::parse_from_rfc3339(&e.at)
                    .map(|t| t.with_timezone(&chrono::Local).date_naive() == day)
                    .unwrap_or(false)
        });
        if has_clean {
            days_clean += 1;
            match day.pred_opt() {
                Some(d) => day = d,
                None => break,
            }
        } else {
            break;
        }
    }

    AuditSummary {
        entries: entries.into_iter().take(50).collect(),
        total_checked,
        total_bad,
        last_run,
        days_clean,
    }
}
