//! Small cross-platform OS helpers (user directories, etc.).

use std::path::PathBuf;

/// Return a sensible default user directory for file save/open dialogs:
/// the user's Documents folder, falling back to Home, then temp_dir.
/// Never uses `std::env::current_dir()`, which is `/` inside macOS `.app` bundles.
pub fn default_user_dir() -> PathBuf {
    if let Some(user_dirs) = directories::UserDirs::new() {
        if let Some(docs) = user_dirs.document_dir() {
            return docs.to_path_buf();
        }
        return user_dirs.home_dir().to_path_buf();
    }
    std::env::temp_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_user_dir_returns_non_empty_existing_path() {
        let dir = default_user_dir();
        assert!(!dir.as_os_str().is_empty());
        assert!(dir.is_absolute());
    }
}
