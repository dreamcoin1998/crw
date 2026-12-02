//! Diff subcommand — compare two saved snapshots locally.
//!
//! Runs the same deterministic change-tracking engine as
//! `POST /v1/change-tracking/diff`, with no server, no network, and no LLM:
//!   - `--mode git` (default) — markdown unified diff
//!   - `--mode json` — per-field JSON diff keyed by path
//!
//! The engine normalizes markdown (CRLF, trailing whitespace, blank-line runs)
//! before diffing, so whitespace-only churn never reports a change.

use crate::teardown::CmdError;
use clap::{Args, ValueEnum};
use crw_core::types::{
    ChangeStatus, ChangeTrackingMode, ChangeTrackingOptions, ChangeTrackingResult,
    ChangeTrackingSnapshot,
};
use crw_diff::compute_change_tracking;
use crw_diff::snapshot::{hash_json, hash_markdown};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DiffMode {
    /// Markdown unified diff (gitDiff mode)
    Git,
    /// Per-field JSON diff keyed by path (json mode)
    Json,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DiffFormat {
    /// Unified diff / per-field lines; empty when unchanged
    Text,
    /// Full ChangeTrackingResult as JSON
    Json,
}

#[derive(Args)]
#[command(after_help = "EXAMPLES:\n  \
    # Did the page's markdown change?\n  \
    crw diff yesterday.md today.md\n\n  \
    # Per-field diff of two structured extractions\n  \
    crw diff old.json new.json --mode json\n\n  \
    # Machine-readable result + GNU-diff exit code\n  \
    crw diff old.json new.json --mode json --json --exit-code\n")]
pub struct DiffArgs {
    /// Previous snapshot file (the baseline)
    pub previous: PathBuf,

    /// Current snapshot file
    pub current: PathBuf,

    /// Diff surface
    #[arg(short, long, value_enum, default_value = "git")]
    pub mode: DiffMode,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: DiffFormat,

    /// Shorthand for `--format json`
    #[arg(long, conflicts_with = "format")]
    pub json: bool,

    /// Opaque tag echoed back in the result
    #[arg(long, value_name = "TAG")]
    pub tag: Option<String>,

    /// Exit 1 when the snapshots differ (GNU diff semantics)
    #[arg(long)]
    pub exit_code: bool,
}

pub async fn run(args: DiffArgs) -> Result<(), CmdError> {
    let previous_text = read_file(&args.previous)?;
    let current_text = read_file(&args.current)?;

    let result = match args.mode {
        DiffMode::Git => compute_git(&previous_text, &current_text, args.tag),
        DiffMode::Json => {
            let previous = parse_json(&args.previous, &previous_text)?;
            let current = parse_json(&args.current, &current_text)?;
            compute_json(&previous, &current, args.tag)
        }
    };

    let changed = result.status == ChangeStatus::Changed;
    if args.json || args.format == DiffFormat::Json {
        match serde_json::to_string_pretty(&result) {
            Ok(rendered) => println!("{rendered}"),
            Err(e) => {
                eprintln!("error: failed to serialize JSON: {e}");
                return Err(CmdError::code_only(1));
            }
        }
    } else if changed {
        match args.mode {
            DiffMode::Git => {
                if let Some(text) = git_diff_text(&result, &args.previous, &args.current) {
                    print!("{text}");
                }
            }
            DiffMode::Json => {
                for line in json_diff_lines(&result) {
                    println!("{line}");
                }
            }
        }
    }

    if args.exit_code && changed {
        return Err(CmdError::code_only(1));
    }
    Ok(())
}

fn read_file(path: &Path) -> Result<String, CmdError> {
    std::fs::read_to_string(path).map_err(|e| {
        eprintln!("error: failed to read {}: {e}", path.display());
        CmdError::code_only(1)
    })
}

fn parse_json(path: &Path, text: &str) -> Result<Value, CmdError> {
    serde_json::from_str(text).map_err(|e| {
        eprintln!("error: {} is not valid JSON: {e}", path.display());
        CmdError::code_only(1)
    })
}

fn compute_git(previous: &str, current: &str, tag: Option<String>) -> ChangeTrackingResult {
    let opts = ChangeTrackingOptions {
        modes: vec![ChangeTrackingMode::GitDiff],
        previous: Some(ChangeTrackingSnapshot {
            markdown: Some(previous.to_string()),
            content_hash: hash_markdown(previous),
            ..Default::default()
        }),
        tag,
        ..Default::default()
    };
    compute_change_tracking(&opts, current, None, None)
}

fn compute_json(previous: &Value, current: &Value, tag: Option<String>) -> ChangeTrackingResult {
    let opts = ChangeTrackingOptions {
        modes: vec![ChangeTrackingMode::Json],
        previous: Some(ChangeTrackingSnapshot {
            json: Some(previous.clone()),
            content_hash: hash_json(previous),
            ..Default::default()
        }),
        tag,
        ..Default::default()
    };
    compute_change_tracking(&opts, "", Some(current), None)
}

/// The engine labels its unified diff `previous`/`current`; replace that header
/// with the caller's real file names.
fn git_diff_text(result: &ChangeTrackingResult, previous: &Path, current: &Path) -> Option<String> {
    let text = result.diff.as_ref()?.text.as_ref()?;
    let header = format!("--- {}\n+++ {}\n", previous.display(), current.display());
    let body = text
        .strip_prefix("--- previous\n+++ current\n")
        .map(|rest| format!("{header}{rest}"))
        .unwrap_or_else(|| text.clone());
    let body = if body.ends_with('\n') {
        body
    } else {
        format!("{body}\n")
    };
    Some(body)
}

fn json_diff_lines(result: &ChangeTrackingResult) -> Vec<String> {
    let Some(Value::Object(paths)) = result.diff.as_ref().and_then(|d| d.json.as_ref()) else {
        return Vec::new();
    };
    paths
        .iter()
        .map(|(path, change)| {
            let previous = change.get("previous").unwrap_or(&Value::Null);
            let current = change.get("current").unwrap_or(&Value::Null);
            format!(
                "{path}: {} -> {}",
                render_value(previous),
                render_value(current)
            )
        })
        .collect()
}

fn render_value(value: &Value) -> String {
    match value {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn git_diff_reports_changed_lines() {
        let result = compute_git("Starter $19\nPro $49\n", "Starter $24\nPro $49\n", None);
        assert_eq!(result.status, ChangeStatus::Changed);
        let text = result
            .diff
            .as_ref()
            .and_then(|d| d.text.as_deref())
            .unwrap();
        assert!(text.contains("-Starter $19"));
        assert!(text.contains("+Starter $24"));
    }

    #[test]
    fn git_diff_ignores_whitespace_only_churn() {
        let result = compute_git("Starter $19\n\n\n", "Starter $19  \r\n", None);
        assert_eq!(result.status, ChangeStatus::Same);
        assert!(result.diff.is_none());
    }

    #[test]
    fn git_diff_uses_real_file_names_in_header() {
        let result = compute_git("old\n", "new\n", None);
        let text =
            git_diff_text(&result, Path::new("yesterday.md"), Path::new("today.md")).unwrap();
        assert!(text.starts_with("--- yesterday.md\n+++ today.md\n"));
        assert!(!text.contains("--- previous"));
    }

    #[test]
    fn json_diff_keys_changes_by_path() {
        let previous = json!({"plans": [{"price": "$19"}, {"price": "$49"}]});
        let current = json!({"plans": [{"price": "$24"}, {"price": "$49"}]});
        let result = compute_json(&previous, &current, Some("pricing".into()));
        assert_eq!(result.status, ChangeStatus::Changed);
        assert_eq!(result.tag.as_deref(), Some("pricing"));
        let diff = result.diff.unwrap().json.unwrap();
        assert_eq!(
            diff["plans[0].price"],
            json!({"previous": "$19", "current": "$24"})
        );
        assert!(diff.get("plans[1].price").is_none());
    }

    #[test]
    fn json_diff_ignores_key_order() {
        let previous = json!({"a": 1, "b": 2});
        let current = json!({"b": 2, "a": 1});
        assert_eq!(
            compute_json(&previous, &current, None).status,
            ChangeStatus::Same
        );
    }

    #[test]
    fn json_diff_lines_are_human_readable() {
        let previous = json!({"plans": [{"price": "$19"}]});
        let current = json!({"plans": [{"price": "$24"}]});
        let result = compute_json(&previous, &current, None);
        assert_eq!(
            json_diff_lines(&result),
            vec![r#"plans[0].price: "$19" -> "$24""#]
        );
    }

    #[test]
    fn unchanged_result_has_no_text_lines() {
        let result = compute_json(&json!({"a": 1}), &json!({"a": 1}), None);
        assert_eq!(result.status, ChangeStatus::Same);
        assert!(json_diff_lines(&result).is_empty());
        assert!(git_diff_text(&result, Path::new("a"), Path::new("b")).is_none());
    }
}
