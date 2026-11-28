//! Cross-platform discovery for PostgreSQL CLI tools (`pg_dump`, `pg_restore`, `psql`).
//!
//! Never assumes `PATH` contains PostgreSQL binaries; checks an optional user-configured
//! override directory first, then `PATH`, then standard OS installation directories.

use std::path::{Path, PathBuf};

fn binary_filename(tool: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        if tool.ends_with(".exe") {
            tool.to_string()
        } else {
            format!("{tool}.exe")
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        tool.to_string()
    }
}

fn check_in_dir(dir: &Path, filename: &str) -> Option<PathBuf> {
    let candidate = dir.join(filename);
    candidate.is_file().then_some(candidate)
}

/// Resolve the executable path for a PostgreSQL CLI tool (`pg_dump`, `pg_restore`, `psql`).
pub fn resolve_pg_tool(tool: &str, override_dir: Option<&str>) -> Option<PathBuf> {
    let filename = binary_filename(tool);

    // 1. Explicit Settings override directory (or direct executable path).
    if let Some(dir_str) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(dir_str);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
        if let Some(found) = check_in_dir(p, &filename) {
            return Some(found);
        }
    }

    // 2. Search PATH.
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) = check_in_dir(&dir, &filename) {
                return Some(found);
            }
        }
    }

    // 3. Probe standard OS installation directories (newest version first).
    for dir in standard_probe_dirs() {
        if let Some(found) = check_in_dir(&dir, &filename) {
            return Some(found);
        }
    }

    None
}

fn standard_probe_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    #[cfg(target_os = "windows")]
    {
        for base in [
            Path::new(r"C:\Program Files\PostgreSQL"),
            Path::new(r"C:\Program Files (x86)\PostgreSQL"),
        ] {
            collect_versioned_bin_dirs(base, &mut dirs);
        }
        if let Ok(home) = std::env::var("USERPROFILE") {
            dirs.push(PathBuf::from(&home).join(r"scoop\apps\postgresql\current\bin"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from(
            "/Applications/Postgres.app/Contents/Versions/latest/bin",
        ));
        dirs.push(PathBuf::from("/opt/homebrew/opt/libpq/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/opt/libpq/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        collect_versioned_bin_dirs(Path::new("/Library/PostgreSQL"), &mut dirs);
    }

    #[cfg(target_os = "linux")]
    {
        collect_versioned_bin_dirs(Path::new("/usr/lib/postgresql"), &mut dirs);
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }

    dirs
}

/// Collect `<base>/<version>/bin` subdirectories sorted by numeric version descending.
fn collect_versioned_bin_dirs(base: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let mut versioned: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let ver = name.split('.').next()?.parse::<u32>().ok()?;
            let bin = e.path().join("bin");
            bin.is_dir().then_some((ver, bin))
        })
        .collect();
    versioned.sort_by_key(|b| std::cmp::Reverse(b.0));
    out.extend(versioned.into_iter().map(|(_, p)| p));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_dir_takes_priority_and_finds_binary() {
        let dir = std::env::temp_dir().join(format!("queryn_pgtools_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_bin = dir.join(binary_filename("pg_dump"));
        std::fs::write(&fake_bin, b"").unwrap();

        let resolved = resolve_pg_tool("pg_dump", Some(dir.to_str().unwrap()));
        assert_eq!(resolved.as_deref(), Some(fake_bin.as_path()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nonexistent_tool_returns_none() {
        let resolved = resolve_pg_tool("definitely_not_a_real_pg_tool_xyz", None);
        assert!(resolved.is_none());
    }
}
