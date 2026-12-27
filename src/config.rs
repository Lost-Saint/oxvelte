//! Svelint configuration file support.
//!
//! Config file: `svelint.config.json` (project root)
//!
//! ```json
//! {
//!   "rules": {
//!     "svelte/no-at-html-tags": "error",
//!     "svelte/button-has-type": ["warn", { "button": false }],
//!     "svelte/no-inline-styles": "off"
//!   },
//!   "settings": {
//!     "svelte": {
//!       "kit": {
//!         "files": { "routes": "src/routes" }
//!       }
//!     }
//!   }
//! }
//! ```
//!
//! Rule severity: "off" | "warn" | "error" (or 0 | 1 | 2)
//! Rule options: ["error", { ...options }]

use crate::linter::RuleConfig;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const CONFIG_FILE_NAME: &str = "svelint.config.json";

/// The config file's name from when svelint was called oxvelte.
const OLD_CONFIG_FILE_NAME: &str = "oxvelte.config.json";

/// Why a config can't be used.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config {}: {source}", path.display())]
    InFile {
        path: PathBuf,
        source: Box<ConfigError>,
    },
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(
        "invalid severity {value} for rule `{rule}`: expected \"off\", \"warn\", \"error\", 0, 1 or 2"
    )]
    Severity { rule: String, value: Value },
}

/// How a rule's findings are reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Off,
    Warn,
    Error,
}

impl Severity {
    fn from_json(value: &Value) -> Option<Self> {
        match value {
            Value::String(s) => match s.as_str() {
                "off" | "0" => Some(Self::Off),
                "warn" | "1" => Some(Self::Warn),
                "error" | "2" => Some(Self::Error),
                _ => None,
            },
            Value::Number(n) => match n.as_u64()? {
                0 => Some(Self::Off),
                1 => Some(Self::Warn),
                2 => Some(Self::Error),
                _ => None,
            },
            _ => None,
        }
    }

    /// The name used in a config.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// Parsed svelint configuration.
#[derive(Debug, Clone, Default)]
pub struct SvelintConfig {
    pub rules: HashMap<String, RuleEntry>,
    /// Global settings (e.g. svelte.kit.files.routes)
    pub settings: Option<Value>,
    /// Glob patterns for custom JS rule files (e.g. `["./rules/*.js"]`)
    pub custom_rules: Vec<String>,
    /// Top-level keys that mean nothing to svelint, most likely typos.
    pub unknown_keys: Vec<String>,
    /// A config that `load` passed over because it still has the old file name.
    pub ignored_file: Option<PathBuf>,
}

/// A single rule's configuration.
#[derive(Debug, Clone)]
pub struct RuleEntry {
    pub severity: Severity,
    /// Rule-specific options (if any)
    pub options: Option<Value>,
}

/// The config file as written.
#[derive(Deserialize)]
struct RawConfig {
    #[serde(default)]
    rules: BTreeMap<String, Value>,
    settings: Option<Value>,
    #[serde(default, rename = "customRules")]
    custom_rules: Vec<String>,
    #[serde(rename = "$schema")]
    _schema: Option<Value>,
    #[serde(flatten)]
    unknown: BTreeMap<String, Value>,
}

impl SvelintConfig {
    /// Load the nearest config walking up from `start_dir`, or the default config
    /// when there is none.
    pub fn load(start_dir: &Path) -> Result<Self, ConfigError> {
        let start_dir = start_dir
            .canonicalize()
            .unwrap_or_else(|_| start_dir.to_path_buf());
        let mut ignored_file = None;
        for dir in start_dir.ancestors() {
            let path = dir.join(CONFIG_FILE_NAME);
            if path.is_file() {
                return Ok(Self {
                    ignored_file,
                    ..Self::read(&path)?
                });
            }
            if ignored_file.is_none() {
                ignored_file = Some(dir.join(OLD_CONFIG_FILE_NAME)).filter(|path| path.is_file());
            }
        }
        Ok(Self {
            ignored_file,
            ..Self::default()
        })
    }

    /// Read the config file at `path`.
    pub fn read(path: &Path) -> Result<Self, ConfigError> {
        let content = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&content).map_err(|source| ConfigError::InFile {
            path: path.to_path_buf(),
            source: Box::new(source),
        })
    }

    /// Parse config from a JSON string.
    pub fn parse(json_str: &str) -> Result<Self, ConfigError> {
        let raw: RawConfig = serde_json::from_str(json_str)?;
        let rules = raw
            .rules
            .into_iter()
            .map(|(name, value)| {
                let entry = parse_rule_entry(&name, &value)?;
                Ok((name, entry))
            })
            .collect::<Result<_, ConfigError>>()?;
        Ok(Self {
            rules,
            settings: raw.settings,
            custom_rules: raw.custom_rules,
            unknown_keys: raw.unknown.into_keys().collect(),
            ignored_file: None,
        })
    }

    /// Get the RuleConfig for a specific rule name.
    pub fn rule_config(&self, rule_name: &str) -> RuleConfig {
        RuleConfig {
            options: self
                .rules
                .get(rule_name)
                .and_then(|entry| entry.options.clone()),
            settings: self.settings.clone(),
        }
    }

    /// Check if a rule is explicitly disabled.
    pub fn is_rule_off(&self, rule_name: &str) -> bool {
        self.severity(rule_name) == Some(Severity::Off)
    }

    /// Check if a rule is explicitly enabled.
    pub fn is_rule_on(&self, rule_name: &str) -> bool {
        self.severity(rule_name)
            .is_some_and(|severity| severity != Severity::Off)
    }

    /// The severity the config sets for a rule, if any.
    pub fn severity(&self, rule_name: &str) -> Option<Severity> {
        self.rules.get(rule_name).map(|entry| entry.severity)
    }

    /// Convert from an ESLint-style config (flat or legacy).
    pub fn from_eslint(json_str: &str) -> Result<Self, ConfigError> {
        let value: Value = serde_json::from_str(json_str)?;
        let mut config = Self::default();
        // A flat config is an array of objects, a legacy `.eslintrc` a single one.
        let objects = value
            .as_array()
            .map_or(std::slice::from_ref(&value), Vec::as_slice);
        for object in objects {
            merge_eslint_object(object, &mut config)?;
        }
        Ok(config)
    }

    /// Serialize to svelint.config.json format.
    pub fn to_json(&self) -> String {
        let mut obj = Map::new();
        if !self.rules.is_empty() {
            // Sorted, so that the output is stable.
            let sorted: BTreeMap<_, _> = self.rules.iter().collect();
            let rules = sorted
                .into_iter()
                .map(|(name, entry)| (name.clone(), entry.to_json()))
                .collect();
            obj.insert("rules".to_string(), Value::Object(rules));
        }
        if let Some(settings) = &self.settings {
            obj.insert("settings".to_string(), settings.clone());
        }
        format!("{:#}", Value::Object(obj))
    }
}

impl RuleEntry {
    fn to_json(&self) -> Value {
        let severity = Value::from(self.severity.as_str());
        match &self.options {
            None => severity,
            Some(Value::Array(options)) => {
                Value::Array(std::iter::once(severity).chain(options.clone()).collect())
            }
            Some(options) => Value::Array(vec![severity, options.clone()]),
        }
    }
}

/// Parse `"error"`, `2` or `["error", option1, option2, ...]`.
fn parse_rule_entry(rule: &str, value: &Value) -> Result<RuleEntry, ConfigError> {
    let (severity, options) = match value {
        Value::Array(items) => match items.split_first() {
            Some((severity, options)) => (severity, options),
            None => (value, [].as_slice()),
        },
        _ => (value, [].as_slice()),
    };
    Ok(RuleEntry {
        severity: Severity::from_json(severity).ok_or_else(|| ConfigError::Severity {
            rule: rule.to_string(),
            value: severity.clone(),
        })?,
        options: (!options.is_empty()).then(|| Value::Array(options.to_vec())),
    })
}

fn merge_eslint_object(obj: &Value, config: &mut SvelintConfig) -> Result<(), ConfigError> {
    // Extract rules — only keep svelte/* rules
    if let Some(rules) = obj.get("rules").and_then(|v| v.as_object()) {
        for (name, val) in rules {
            if name.starts_with("svelte/") {
                config
                    .rules
                    .insert(name.clone(), parse_rule_entry(name, val)?);
            }
        }
    }

    // Extract settings
    if let Some(settings) = obj.get("settings") {
        config.settings = Some(settings.clone());
    }

    // Handle overrides array (legacy ESLint)
    if let Some(overrides) = obj.get("overrides").and_then(|v| v.as_array()) {
        for override_obj in overrides {
            // Check if this override applies to *.svelte files
            let applies_to_svelte = override_obj
                .get("files")
                .and_then(|f| f.as_array())
                .is_some_and(|files| {
                    files
                        .iter()
                        .any(|f| f.as_str().is_some_and(|s| s.contains(".svelte")))
                });
            if applies_to_svelte {
                merge_eslint_object(override_obj, config)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple() {
        let json = r#"{ "rules": { "svelte/no-at-html-tags": "error" } }"#;
        let config = SvelintConfig::parse(json).unwrap();
        assert_eq!(
            config.rules["svelte/no-at-html-tags"].severity,
            Severity::Error
        );
        assert!(!config.is_rule_off("svelte/no-at-html-tags"));
    }

    #[test]
    fn test_parse_with_options() {
        let json = r#"{ "rules": { "svelte/button-has-type": ["warn", { "button": false }] } }"#;
        let config = SvelintConfig::parse(json).unwrap();
        let entry = &config.rules["svelte/button-has-type"];
        assert_eq!(entry.severity, Severity::Warn);
        assert!(entry.options.is_some());
        assert_eq!(
            config.rule_config("svelte/button-has-type").options,
            Some(serde_json::json!([{ "button": false }]))
        );
    }

    #[test]
    fn test_parse_preserves_multiple_options() {
        let json = r#"{ "rules": { "svelte/example": ["error", "always", { "except": true }] } }"#;
        let config = SvelintConfig::parse(json).unwrap();
        assert_eq!(
            config.rule_config("svelte/example").options,
            Some(serde_json::json!(["always", { "except": true }]))
        );
    }

    #[test]
    fn test_parse_off() {
        let json = r#"{ "rules": { "svelte/no-inline-styles": "off" } }"#;
        let config = SvelintConfig::parse(json).unwrap();
        assert!(config.is_rule_off("svelte/no-inline-styles"));
    }

    #[test]
    fn rejects_what_is_not_a_severity() {
        for value in [r#""wran""#, "3", "-1", "null", "[]", r#"["eror"]"#] {
            let error =
                SvelintConfig::parse(&format!(r#"{{ "rules": {{ "svelte/x": {value} }} }}"#))
                    .unwrap_err();
            assert!(matches!(error, ConfigError::Severity { .. }), "{value}");
            assert!(error.to_string().contains("svelte/x"), "{error}");
        }
        for value in [r#""0""#, "1", r#"["2"]"#] {
            SvelintConfig::parse(&format!(r#"{{ "rules": {{ "svelte/x": {value} }} }}"#)).unwrap();
        }
    }

    #[test]
    fn rejects_keys_of_the_wrong_type() {
        for json in [r#"{ "rules": [] }"#, r#"{ "customRules": "./x.js" }"#, "3"] {
            assert!(SvelintConfig::parse(json).is_err(), "{json}");
        }
    }

    #[test]
    fn collects_unknown_keys() {
        let config = SvelintConfig::parse(r#"{ "$schema": "x", "rulez": {}, "settings": {} }"#);
        assert_eq!(config.unwrap().unknown_keys, ["rulez"]);
    }

    #[test]
    fn test_from_eslint_legacy() {
        let json = r#"{
            "plugins": ["svelte"],
            "rules": {
                "svelte/no-at-html-tags": "warn",
                "no-console": "error",
                "svelte/button-has-type": ["error", { "button": false }]
            },
            "settings": {
                "svelte": { "kit": { "files": { "routes": "src/routes" } } }
            }
        }"#;
        let config = SvelintConfig::from_eslint(json).unwrap();
        // Only svelte rules kept
        assert_eq!(config.rules.len(), 2);
        assert!(config.rules.contains_key("svelte/no-at-html-tags"));
        assert!(config.rules.contains_key("svelte/button-has-type"));
        assert!(!config.rules.contains_key("no-console"));
        // Settings preserved
        assert!(config.settings.is_some());
    }

    #[test]
    fn test_roundtrip() {
        let json = r#"{ "rules": { "svelte/no-at-html-tags": "error", "svelte/button-has-type": ["warn", { "button": false }] } }"#;
        let config = SvelintConfig::parse(json).unwrap();
        let output = config.to_json();
        let reparsed = SvelintConfig::parse(&output).unwrap();
        assert_eq!(reparsed.rules.len(), 2);
    }
}
