//! Settings, read from a JSON file. Every field is optional.

use std::{collections::HashSet, fs, path::PathBuf};

use azalea::BlockPos;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: String,
    /// Offline-mode account name.
    pub account: String,
    /// Where the bot waits. Defaults to where it first spawns.
    pub home: Option<BlockPos>,
    /// How close the bot gets to a trapdoor before clicking it.
    pub reach: f64,
    /// Players allowed to use the bot. Empty lets everyone pull their own
    /// chambers.
    pub whitelist: HashSet<Uuid>,
    /// Server ticks to wait for the pearl to go once the trapdoor flipped.
    pub verify_ticks: u64,
    /// Clicks per pull, 1 to 4. A retry only happens once the server has
    /// answered the last click and the trapdoor still hasn't moved.
    pub max_clicks: u32,
    pub cooldown_s: u64,
    pub queue_cap: usize,
    pub chambers_file: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: "localhost".to_owned(),
            account: "pearl_puller".to_owned(),
            home: None,
            reach: 4.0,
            whitelist: HashSet::new(),
            verify_ticks: 40,
            max_clicks: 4,
            cooldown_s: 30,
            queue_cap: 8,
            chambers_file: "chambers.json".into(),
        }
    }
}

impl Config {
    pub fn load(path: Option<&str>) -> eyre::Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        Self::parse(&fs::read_to_string(path)?)
    }

    pub fn parse(json: &str) -> eyre::Result<Self> {
        let config: Self = serde_json::from_str(json)?;
        if !(1..=4).contains(&config.max_clicks) {
            eyre::bail!("max_clicks must be 1 to 4, not {}", config.max_clicks);
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_config_uses_defaults() {
        let c = Config::parse(
            r#"{"home": [10, 64, -3],
                "whitelist": ["00000000-0000-0000-0000-000000000001"]}"#,
        )
        .unwrap();
        assert_eq!(c.home, Some(BlockPos::new(10, 64, -3)));
        assert!(c.whitelist.contains(&Uuid::from_u128(1)));
        assert_eq!(c.verify_ticks, 40);
        assert_eq!(c.max_clicks, 4);
        assert!(Config::parse(r#"{"typo": 1}"#).is_err());
        // public chat is gone: whispers only
        assert!(Config::parse(r#"{"public_chat": true}"#).is_err());
    }

    #[test]
    fn max_clicks_range() {
        assert!(Config::parse(r#"{"max_clicks": 0}"#).is_err());
        assert_eq!(Config::parse(r#"{"max_clicks": 4}"#).unwrap().max_clicks, 4);
        assert!(Config::parse(r#"{"max_clicks": 5}"#).is_err());
    }
}
