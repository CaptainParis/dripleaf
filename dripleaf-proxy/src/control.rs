//! Detach requests through files, so a tool outside the bot process can end
//! an attach.
//!
//! A tool writes `<control dir>/<account>.detach` ([`write_request`]). The bot
//! process calls [`poll`], which arms a detach on the account's port and
//! deletes the file. The file is one JSON object:
//! `{"account": "<name>", "at_phase": null | "Config" | "Chunks" | "Rest" |
//! "PreHandover" | "Handover" | "Human"}`. `null` detaches at once; a phase
//! detaches when the attach reaches it. An armed detach expires after
//! [`ARM_TTL`](crate::port::ARM_TTL).

use std::path::{Path, PathBuf};

use crate::port::{AttachPhase, Registry};

/// Minecraft names: 1 to 16 of `[A-Za-z0-9_]` (so the name is a safe file
/// name as is).
pub fn valid_account(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn request_path(dir: &Path, account: &str) -> PathBuf {
    dir.join(format!("{account}.detach"))
}

/// Write a request (atomic: a temporary file, then a rename).
pub fn write_request(
    dir: &Path,
    account: &str,
    at_phase: Option<AttachPhase>,
) -> std::io::Result<()> {
    if !valid_account(account) {
        return Err(std::io::Error::other(format!(
            "not an account name: {account:?}"
        )));
    }
    std::fs::create_dir_all(dir)?;
    let body = serde_json::json!({
        "account": account,
        "at_phase": at_phase.map(|p| format!("{p:?}")),
    });
    let tmp = dir.join(format!(".{account}.detach.tmp"));
    std::fs::write(&tmp, body.to_string())?;
    std::fs::rename(tmp, request_path(dir, account))
}

/// Parse a request file's text.
pub fn parse(text: &str) -> Result<(String, Option<AttachPhase>), String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let account = v["account"].as_str().ok_or("no account")?.to_owned();
    let phase = match &v["at_phase"] {
        serde_json::Value::Null => None,
        serde_json::Value::String(p) => {
            Some(AttachPhase::parse(p).ok_or(format!("unknown phase {p:?}"))?)
        }
        _ => return Err("at_phase: want a string or null".into()),
    };
    Ok((account, phase))
}

/// Apply every request in `dir` for the accounts in `registry`; each file is
/// removed once read. Returns what was armed.
pub fn poll(
    dir: &Path,
    registry: &Registry,
    accounts: &[String],
) -> Vec<(String, Option<AttachPhase>)> {
    let mut out = Vec::new();
    for a in accounts {
        let p = request_path(dir, a);
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let _ = std::fs::remove_file(&p);
        match parse(&text) {
            Ok((account, phase)) if &account == a => {
                if let Some(port) = registry.get(a) {
                    port.arm_detach(phase);
                    out.push((account, phase));
                }
            }
            Ok((other, _)) => tracing::warn!("detach request for {other:?} in {a}'s file; ignored"),
            Err(e) => tracing::warn!("detach request {}: {e}", p.display()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_the_cli_format_parses() {
        let d = tempfile::tempdir().unwrap();
        let r = Registry::new(2, || true);
        let port = r.port("Bot_1");
        write_request(d.path(), "Bot_1", Some(AttachPhase::PreHandover)).unwrap();
        assert!(write_request(d.path(), "../x", None).is_err());
        let got = poll(d.path(), &r, &["Bot_1".into()]);
        assert_eq!(got, [("Bot_1".to_owned(), Some(AttachPhase::PreHandover))]);
        assert_eq!(port.armed(), Some(AttachPhase::PreHandover));
        assert!(
            !request_path(d.path(), "Bot_1").exists(),
            "removed once read"
        );
        // the text another tool may write
        assert_eq!(
            parse(r#"{"account":"Bot_1","at_phase":null}"#).unwrap(),
            ("Bot_1".into(), None)
        );
        assert!(parse(r#"{"account":"Bot_1","at_phase":"Soon"}"#).is_err());
    }
}
