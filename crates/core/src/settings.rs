use serde::{Deserialize, Serialize};
use std::fmt;

use crate::DEFAULT_ROW_LIMIT;

/// User-selected application color theme preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::System,
        ThemePreference::Light,
        ThemePreference::Dark,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            ThemePreference::System => "System",
            ThemePreference::Light => "Light",
            ThemePreference::Dark => "Dark",
        }
    }
}

impl fmt::Display for ThemePreference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Persisted application preferences for Queryn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: ThemePreference,
    pub default_row_limit: usize,
    pub editor_line_numbers: bool,
    pub editor_soft_wrap: bool,
    /// Optional custom directory containing `pg_dump`, `pg_restore`, and `psql`.
    pub pg_bin_dir: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            default_row_limit: DEFAULT_ROW_LIMIT,
            editor_line_numbers: true,
            editor_soft_wrap: false,
            pg_bin_dir: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_json_roundtrip_and_defaults() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.theme, ThemePreference::System);
        assert_eq!(settings.default_row_limit, DEFAULT_ROW_LIMIT);
        assert!(settings.editor_line_numbers);
        assert!(!settings.editor_soft_wrap);
        assert!(settings.pg_bin_dir.is_none());

        settings.theme = ThemePreference::Dark;
        settings.default_row_limit = 5_000;
        settings.editor_soft_wrap = true;
        settings.pg_bin_dir = Some("/opt/homebrew/opt/libpq/bin".into());

        let json = serde_json::to_string(&settings).unwrap();
        let decoded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, settings);
    }
}
