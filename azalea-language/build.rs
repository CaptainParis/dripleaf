//! Turns `src/en_us.json` into a sorted table of string literals, so the
//! crate has nothing to parse or allocate at runtime.

use std::{
    env,
    fmt::{self, Write as _},
    fs,
    path::PathBuf,
};

use serde::de::{Deserializer as _, MapAccess, Visitor};

const JSON_PATH: &str = "src/en_us.json";

/// Reads a JSON object of strings as its entries, in file order. A map type
/// would silently keep only the last of two entries with the same key.
struct Entries;

impl<'de> Visitor<'de> for Entries {
    type Value = Vec<(String, String)>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an object whose values are strings")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry()? {
            entries.push(entry);
        }
        Ok(entries)
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={JSON_PATH}");

    let json = fs::read_to_string(JSON_PATH).unwrap_or_else(|e| panic!("{JSON_PATH}: {e}"));
    let mut deserializer = serde_json::Deserializer::from_str(&json);
    let mut entries = deserializer
        .deserialize_map(Entries)
        .and_then(|entries| deserializer.end().map(|()| entries))
        .unwrap_or_else(|e| panic!("{JSON_PATH}: {e}"));

    // Byte-wise `str` order, which is the order `get` searches in. Sorting
    // also makes the output the same whatever the order in the file.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(pair) = entries.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        panic!("{JSON_PATH}: the key {:?} is there twice", pair[0].0);
    }

    let mut table = String::with_capacity(json.len() + entries.len() * 16);
    table.push_str("static STORAGE: &[(&str, &str)] = &[\n");
    for (key, value) in &entries {
        // `{:?}` of a `str` is a string literal that reads back as that `str`
        writeln!(table, "    ({key:?}, {value:?}),").expect("writing to a String");
    }
    table.push_str("];\n");

    let out_dir = env::var_os("OUT_DIR").expect("cargo sets OUT_DIR for build scripts");
    let out_path = PathBuf::from(out_dir).join("en_us.rs");
    fs::write(&out_path, table).unwrap_or_else(|e| panic!("{}: {e}", out_path.display()));
}
