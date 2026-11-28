//! Debug-only UI state persistence so `bacon` / auto-restarts resume on the same screen.
//!
//! This whole module is compiled only with `debug_assertions` (see `mod dev_state` in
//! `main.rs`), so release builds contain none of it.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevTabState {
    pub title: String,
    pub sql: String,
}

/// Snapshot of the navigation / UI state that is worth restoring after a dev restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevUiState {
    pub show_settings: bool,
    pub show_history: bool,
    pub selected_connection_id: Option<Uuid>,
    pub active_tab_index: usize,
    pub tabs: Vec<DevTabState>,
}

static LAST_SAVED_JSON: Mutex<Option<String>> = Mutex::new(None);

fn state_path() -> PathBuf {
    std::env::temp_dir().join("queryn-dev-ui-state.json")
}

/// Load the previously saved dev UI state, if any (ignores missing/corrupt files).
pub fn load() -> Option<DevUiState> {
    let text = std::fs::read_to_string(state_path()).ok()?;
    let state: DevUiState = serde_json::from_str(&text).ok()?;
    if let Ok(mut last) = LAST_SAVED_JSON.lock() {
        *last = Some(text);
    }
    Some(state)
}

/// Save the state only when it differs from what is already on disk.
pub fn save_if_changed(state: &DevUiState) {
    let Ok(json) = serde_json::to_string(state) else {
        return;
    };
    let Ok(mut last) = LAST_SAVED_JSON.lock() else {
        return;
    };
    if last.as_deref() == Some(json.as_str()) {
        return;
    }
    if std::fs::write(state_path(), &json).is_ok() {
        *last = Some(json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_json_roundtrip() {
        let state = DevUiState {
            show_settings: true,
            show_history: false,
            selected_connection_id: Some(Uuid::new_v4()),
            active_tab_index: 1,
            tabs: vec![
                DevTabState {
                    title: "Query 1".into(),
                    sql: "SELECT 1;".into(),
                },
                DevTabState {
                    title: "Query 2".into(),
                    sql: String::new(),
                },
            ],
        };
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<DevUiState>(&json).unwrap(), state);
    }
}
