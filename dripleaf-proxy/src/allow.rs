//! The per-bot allow list: one UUID per line, read again at every
//! attempt so a removal takes effect at once.

use std::{collections::HashSet, path::Path};

use uuid::Uuid;

/// Read an allow list: one UUID per line (with or without dashes), blank
/// lines and `#` comments ignored. A line that isn't a UUID is an error
/// (a typo must not silently allow nobody, or somebody else).
pub fn read(path: &Path) -> Result<HashSet<Uuid>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("allow list {}: {e}", path.display()))?;
    parse(&text).map_err(|e| format!("allow list {}: {e}", path.display()))
}

pub fn parse(text: &str) -> Result<HashSet<Uuid>, String> {
    let mut out = HashSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let u = Uuid::parse_str(line).map_err(|e| format!("line {}: {e}", i + 1))?;
        out.insert(u);
    }
    Ok(out)
}

/// Whether `uuid` is allowed by the list at `path` (none configured, or
/// unreadable: nobody is).
pub fn allowed(path: Option<&Path>, uuid: Uuid) -> bool {
    path.and_then(|p| read(p).ok())
        .is_some_and(|set| set.contains(&uuid))
}

/// Like [`allowed`] for a client already attached: `None` when the list
/// can't be read right now (a partial write, a typo), so the caller keeps
/// its last verdict instead of kicking the pilot. No list configured: not
/// allowed.
pub fn still_allowed(path: Option<&Path>, uuid: Uuid) -> Option<bool> {
    let Some(path) = path else { return Some(false) };
    match read(path) {
        Ok(set) => Some(set.contains(&uuid)),
        Err(e) => {
            tracing::warn!("{e}; keeping the pilot attached");
            None
        }
    }
}

/// The offline-mode UUID of `name` (what an offline client logs in as).
pub fn offline_uuid(name: &str) -> Uuid {
    azalea_crypto::offline::generate_uuid(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_with_comments_and_both_forms() {
        let s = parse(
            "# players\n\n0f2d9e1c-8a4b-4c3d-9e2f-1a2b3c4d5e6f  # alice\n0f2d9e1c8a4b4c3d9e2f1a2b3c4d5e70\n",
        )
        .unwrap();
        assert_eq!(s.len(), 2);
        assert!(s.contains(&Uuid::parse_str("0f2d9e1c-8a4b-4c3d-9e2f-1a2b3c4d5e6f").unwrap()));
        assert!(parse("not-a-uuid\n").unwrap_err().contains("line 1"));
    }

    #[test]
    fn an_unreadable_list_keeps_the_last_verdict() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("allow");
        let u = Uuid::from_u128(42);
        assert_eq!(still_allowed(Some(&p), u), None, "missing file");
        std::fs::write(&p, "not-a-uuid\n").unwrap();
        assert_eq!(still_allowed(Some(&p), u), None, "typo");
        std::fs::write(&p, format!("{u}\n")).unwrap();
        assert_eq!(still_allowed(Some(&p), u), Some(true));
        std::fs::write(&p, "").unwrap();
        assert_eq!(still_allowed(Some(&p), u), Some(false));
        assert_eq!(still_allowed(None, u), Some(false));
    }

    #[test]
    fn reread_every_time() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("allow");
        let u = Uuid::from_u128(42);
        assert!(!allowed(Some(&p), u), "missing file allows nobody");
        std::fs::write(&p, format!("{u}\n")).unwrap();
        assert!(allowed(Some(&p), u));
        std::fs::write(&p, "").unwrap();
        assert!(!allowed(Some(&p), u), "revocation is immediate");
        assert!(!allowed(None, u));
    }
}
