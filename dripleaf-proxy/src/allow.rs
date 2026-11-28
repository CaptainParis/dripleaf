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
