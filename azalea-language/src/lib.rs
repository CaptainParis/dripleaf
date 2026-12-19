#![doc = include_str!("../README.md")]

// `static STORAGE: &[(&str, &str)]`, every entry of `en_us.json` as
// `(key, text)`. `build.rs` writes it, sorted by key in byte-wise `str` order
// so that the binary search in `get` works.
include!(concat!(env!("OUT_DIR"), "/en_us.rs"));

/// Get the string for the given translation ID.
///
/// This just does a lookup in Minecraft's `en_us.json` file. The file is
/// turned into a table when the crate is built, so a lookup parses and
/// allocates nothing.
pub fn get(key: &str) -> Option<&'static str> {
    let index = STORAGE.binary_search_by(|(k, _)| (*k).cmp(key)).ok()?;
    STORAGE.get(index).map(|&(_, text)| text)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// The table has every entry of the JSON file with exactly its text, and
    /// nothing else. This is what checks the string literals `build.rs`
    /// writes.
    #[test]
    fn table_matches_the_json_file() {
        let json: HashMap<String, String> =
            serde_json::from_str(include_str!("en_us.json")).unwrap();
        assert_eq!(STORAGE.len(), json.len());
        for (key, text) in &json {
            assert_eq!(get(key), Some(text.as_str()), "{key}");
        }

        // the file has each kind of text that an escaping mistake would break
        let has = |f: fn(char) -> bool| json.values().any(|text| text.contains(f));
        assert!(has(|c| c == '"'));
        assert!(has(|c| c == '\\'));
        assert!(has(|c| c == '\n'));
        assert!(has(|c| c == '%'));
        assert!(has(|c| !c.is_ascii()));
        assert_eq!(get("key.keyboard.backslash"), Some("\\"));
        assert_eq!(
            get("parsing.quote.escape"),
            Some("Invalid escape sequence '\\%s' in quoted string")
        );
        assert_eq!(get("effect.duration.infinite"), Some("\u{221e}"));
        assert_eq!(
            get("translation.test.escape"),
            Some("%%s %%%s %%%%s %%%%%s")
        );
    }

    /// `get` is a binary search with byte-wise `str` order. Strictly
    /// ascending also means no key is there twice.
    #[test]
    fn table_is_sorted_by_key_bytes() {
        assert!(
            STORAGE
                .windows(2)
                .all(|pair| pair[0].0.as_bytes() < pair[1].0.as_bytes())
        );
    }

    #[test]
    fn unknown_keys_are_none() {
        assert_eq!(get(""), None);
        assert_eq!(get("translation.test.non"), None);
        assert_eq!(get("translation.test.none "), None);
        assert_eq!(get("Translation.test.none"), None);
        // before the first key and after the last one
        assert_eq!(get("\0"), None);
        assert_eq!(get("\u{10ffff}"), None);
    }
}
