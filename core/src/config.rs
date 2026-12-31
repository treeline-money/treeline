//! Configuration management
//!
//! Compatible with the Python CLI / Desktop App settings.json format:
//! ```json
//! {
//!   "app": { "demoMode": false, ... },
//!   "plugins": { ... },
//!   "importProfiles": { "profiles": { ... }, "accountMappings": { ... } }
//! }
//! ```

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::files::{change_settings, object, read};

/// Hub configuration for remote sync.
///
/// Stored in `hub.json` (device-specific, never synced). Holds the OAuth
/// `pull`/`push` device tokens minted by `tl hub link` — never the master
/// token, which lives only on the hub itself (and Pro's vault). On 401 the
/// CLI uses `refresh_token` to get a fresh access token transparently.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubConfig {
    pub url: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Friendly name this device registered as ("zacks-laptop"). Shown in
    /// the hub's clients listing; useful for revoking from the other side.
    #[serde(default)]
    pub device_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_push: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pull: Option<chrono::DateTime<chrono::Utc>>,
    /// SHA-256 hash of the database at last sync point.
    /// Used for conflict detection — "what version am I based on?"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_hash: Option<String>,
    /// A backup was restored here since the last sync. Then what the bank sent after
    /// that backup is only missing here. Nobody deleted it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restored: bool,
    /// The URL the user originally pointed at when linking — typically
    /// `pro.treeline.money` for Pro-orchestrated links, or the same as `url`
    /// for self-hosted hubs. After Pro's link flow completes, `url` gets
    /// overwritten with the hub's direct URL (via the `hub_url` extension on
    /// `/token`), so this field is the only signal that says "this was
    /// a Pro link."
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_origin: Option<String>,
    /// Forward-compat: any unknown fields read from `hub.json` are preserved
    /// here and re-serialized on save. This means a stale build round-tripping
    /// the file (e.g., on a 401-driven token refresh) won't silently strip
    /// fields a newer build added.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl HubConfig {
    /// Load hub config from treeline directory
    pub fn load(treeline_dir: &Path) -> Result<Option<Self>> {
        let path = treeline_dir.join("hub.json");
        if !path.exists() {
            return Ok(None);
        }
        let content = std::fs::read_to_string(&path)?;
        let config: Self = serde_json::from_str(&content)?;
        Ok(Some(config))
    }

    /// Save hub config to treeline directory
    pub fn save(&self, treeline_dir: &Path) -> Result<()> {
        let path = treeline_dir.join("hub.json");
        crate::files::save(&path, serde_json::to_string_pretty(self)?)
    }

    /// This device and the hub have the same now.
    pub fn synced(&mut self, hash: Option<String>) {
        self.base_hash = hash;
        self.restored = false;
    }

    /// Remove hub config from treeline directory
    pub fn remove(treeline_dir: &Path) -> Result<()> {
        let path = treeline_dir.join("hub.json");
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }
}

/// Treeline configuration (simplified view of settings)
const DEFAULT_CURRENCY: &str = "USD";

#[derive(Debug, Clone)]
pub struct Config {
    pub demo_mode: bool,
    /// The one from Settings, for accounts that don't have one yet
    pub currency: String,
    pub import_profiles: HashMap<String, ImportProfile>,
    /// As they were loaded, to save only what changed since
    loaded_profiles: HashMap<String, ImportProfile>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            demo_mode: false,
            currency: DEFAULT_CURRENCY.to_string(),
            import_profiles: HashMap::new(),
            loaded_profiles: HashMap::new(),
        }
    }
}

impl Config {
    /// Load config from treeline directory
    ///
    /// Demo mode can be enabled via:
    /// 1. Settings file (tl demo on)
    /// 2. Environment variable TREELINE_DEMO_MODE (for CI/testing)
    pub fn load(treeline_dir: &Path) -> Result<Self> {
        let settings: Value = read(&treeline_dir.join("settings.json"))
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        // One by one, so that a profile that can't be read doesn't take the
        // others with it, or switch demo mode off.
        let import_profiles: HashMap<String, ImportProfile> = settings["importProfiles"]
            ["profiles"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, p)| Some((name.clone(), serde_json::from_value(p.clone()).ok()?)))
            .collect();

        // Check env var for demo mode override (for CI/testing)
        let demo_mode = match std::env::var("TREELINE_DEMO_MODE").ok().as_deref() {
            Some("true" | "1" | "yes" | "TRUE" | "YES") => true,
            Some("false" | "0" | "no" | "FALSE" | "NO") => false,
            _ => settings["app"]["demoMode"].as_bool().unwrap_or(false),
        };

        let currency = settings["app"]["currency"].as_str();
        Ok(Self {
            demo_mode,
            currency: currency.unwrap_or(DEFAULT_CURRENCY).to_string(),
            loaded_profiles: import_profiles.clone(),
            import_profiles,
        })
    }

    /// Save config to treeline directory
    /// Preserves other settings that the CLI doesn't manage
    pub fn save(&self, treeline_dir: &Path) -> Result<()> {
        // Only what changed since it was loaded
        let loaded = &self.loaded_profiles;
        let same = |a: &ImportProfile, b: &ImportProfile| {
            serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
        };
        change_settings(treeline_dir, |settings| {
            object(settings, "app").insert("demoMode".into(), self.demo_mode.into());
            let profiles = object(object(settings, "importProfiles"), "profiles");
            for name in loaded.keys() {
                if !self.import_profiles.contains_key(name) {
                    profiles.remove(name);
                }
            }
            for (name, profile) in &self.import_profiles {
                if !loaded.get(name).is_some_and(|l| same(l, profile)) {
                    profiles.insert(name.clone(), serde_json::json!(profile));
                }
            }
        })
    }

    /// Which DuckDB file this configuration points at.
    ///
    /// Demo mode swaps the whole database, so anything that opens one — or
    /// merely checks whether one exists — has to ask here rather than assume
    /// `treeline.duckdb`. `tl serve` assumed, and a demo hub therefore
    /// answered every data tool with "no database on hub yet".
    pub fn db_filename(&self) -> &'static str {
        if self.demo_mode {
            "demo.duckdb"
        } else {
            "treeline.duckdb"
        }
    }

    /// Enable demo mode
    pub fn enable_demo_mode(&mut self) {
        self.demo_mode = true;
    }

    /// Disable demo mode
    pub fn disable_demo_mode(&mut self) {
        self.demo_mode = false;
    }
}

/// Import profile for CSV imports
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProfile {
    pub column_mappings: ColumnMappings,
    #[serde(default)]
    pub date_format: Option<String>,
    #[serde(default)]
    pub skip_rows: usize,
    #[serde(default)]
    pub options: ImportOptions,
}

/// Import options for profile storage
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOptions {
    #[serde(default)]
    pub flip_signs: bool,
    #[serde(default)]
    pub debit_negative: bool,
    /// Number format string: "us", "eu", or "eu_space". None defaults to US.
    #[serde(default)]
    pub number_format: Option<String>,
    /// Where the app keeps it. `ImportProfile::skip_rows` is where `tl` does.
    #[serde(default)]
    pub skip_rows: usize,
}

/// Column mappings for CSV import
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnMappings {
    #[serde(default)]
    pub date: String,
    /// Empty when there are debit and credit columns instead
    #[serde(default)]
    pub amount: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub credit: Option<String>,
    #[serde(default)]
    pub debit: Option<String>,
    /// Optional running balance column for balance snapshots
    #[serde(default)]
    pub balance: Option<String>,
    /// Optional column whose text becomes a tag
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

impl Default for ColumnMappings {
    fn default() -> Self {
        Self {
            date: "Date".to_string(),
            amount: "Amount".to_string(),
            description: Some("Description".to_string()),
            credit: None,
            debit: None,
            balance: None,
            category: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_hub_config_none_by_default() {
        let temp_dir = TempDir::new().unwrap();
        let hub = HubConfig::load(temp_dir.path()).unwrap();
        assert!(hub.is_none());
    }

    #[test]
    fn test_hub_config_save_and_load() {
        let temp_dir = TempDir::new().unwrap();

        let hub = HubConfig {
            url: "http://localhost:4242".to_string(),
            access_token: "test-access-token".to_string(),
            refresh_token: "test-refresh-token".to_string(),
            device_name: "test-device".to_string(),
            last_push: None,
            last_pull: None,
            base_hash: None,
            restored: false,
            link_origin: None,
            extra: Default::default(),
        };
        hub.save(temp_dir.path()).unwrap();

        let loaded = HubConfig::load(temp_dir.path()).unwrap().unwrap();
        assert_eq!(loaded.url, "http://localhost:4242");
        assert_eq!(loaded.access_token, "test-access-token");
        assert_eq!(loaded.refresh_token, "test-refresh-token");
        assert!(loaded.last_push.is_none());
        assert!(loaded.last_pull.is_none());
    }

    #[test]
    fn test_hub_config_save_with_timestamps() {
        let temp_dir = TempDir::new().unwrap();

        let now = chrono::Utc::now();
        let hub = HubConfig {
            url: "http://localhost:4242".to_string(),
            access_token: "test-access-token".to_string(),
            refresh_token: "test-refresh-token".to_string(),
            device_name: "test-device".to_string(),
            last_push: Some(now),
            last_pull: Some(now),
            base_hash: None,
            restored: false,
            link_origin: None,
            extra: Default::default(),
        };
        hub.save(temp_dir.path()).unwrap();

        let loaded = HubConfig::load(temp_dir.path()).unwrap().unwrap();
        assert!(loaded.last_push.is_some());
        assert!(loaded.last_pull.is_some());
    }

    #[test]
    fn saving_keeps_what_it_doesnt_know() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        // As the app saves it: a bank with debit and credit columns has no
        // amount column, and one profile can't be read at all.
        let before = serde_json::json!({
            "app": {"theme": "light", "demoMode": true},
            "plugins": {"budget": {"favorite": "groceries"}},
            "disabledPlugins": ["goals"],
            "somethingNewer": 1,
            "importProfiles": {
                "profiles": {
                    "split": {
                        "columnMappings": {"date": "Date", "debit": "Out", "credit": "In"},
                        "options": {"skipRows": 2, "newer": true}
                    },
                    "odd": 5
                },
                "accountMappings": {"an account": "split"}
            }
        });
        std::fs::write(&path, before.to_string()).unwrap();

        let mut config = Config::load(dir.path()).unwrap();
        assert!(config.demo_mode);
        let split = config.import_profiles["split"].clone();
        assert_eq!(split.column_mappings.debit.as_deref(), Some("Out"));
        assert_eq!(split.options.skip_rows, 2);

        config.import_profiles.insert("another".into(), split);
        config.disable_demo_mode();
        config.save(dir.path()).unwrap();
        let mut after: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let profiles = after["importProfiles"]["profiles"].as_object_mut().unwrap();
        assert!(profiles.remove("another").is_some());
        assert_eq!(after["app"]["demoMode"], false);
        after["app"]["demoMode"] = true.into();
        assert_eq!(after, before);
    }

    #[test]
    fn test_hub_config_remove() {
        let temp_dir = TempDir::new().unwrap();

        let hub = HubConfig {
            url: "http://localhost:4242".to_string(),
            access_token: "test-access-token".to_string(),
            refresh_token: "test-refresh-token".to_string(),
            device_name: "test-device".to_string(),
            last_push: None,
            last_pull: None,
            base_hash: None,
            restored: false,
            link_origin: None,
            extra: Default::default(),
        };
        hub.save(temp_dir.path()).unwrap();
        assert!(HubConfig::load(temp_dir.path()).unwrap().is_some());

        HubConfig::remove(temp_dir.path()).unwrap();
        assert!(HubConfig::load(temp_dir.path()).unwrap().is_none());
    }

    #[test]
    fn test_hub_config_independent_of_settings() {
        let temp_dir = TempDir::new().unwrap();

        // Write settings.json
        let settings = r#"{"app":{"demoMode":true},"plugins":{"foo":"bar"}}"#;
        std::fs::write(temp_dir.path().join("settings.json"), settings).unwrap();

        // Save hub config separately
        let hub = HubConfig {
            url: "http://localhost:4242".to_string(),
            access_token: "test-access-token".to_string(),
            refresh_token: "test-refresh-token".to_string(),
            device_name: "test-device".to_string(),
            last_push: None,
            last_pull: None,
            base_hash: None,
            restored: false,
            link_origin: None,
            extra: Default::default(),
        };
        hub.save(temp_dir.path()).unwrap();

        // settings.json should be untouched
        let content = std::fs::read_to_string(temp_dir.path().join("settings.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(v["app"]["demoMode"], true);
        assert!(v.get("hub").is_none());

        // hub.json should exist separately
        assert!(temp_dir.path().join("hub.json").exists());
    }
}
