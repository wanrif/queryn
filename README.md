<p align="center">
  <img src="assets/icons/256x256.png" alt="Queryn Logo" width="128" height="128" />
</p>

<h1 align="center">Queryn</h1>

<p align="center">
  A fast, lightweight, native desktop SQL editor and database manager for <strong>PostgreSQL</strong>, <strong>SQLite</strong>, and <strong>MySQL / MariaDB</strong> built with <strong>Rust</strong> and <strong>GPUI</strong> (<code>gpui-kit</code>).
</p>

Queryn is designed as a native alternative to heavy Electron/JVM database tools—delivering instant startup, GPU-accelerated rendering, non-blocking async I/O, capability-gated multi-engine UX, and safe-by-default data and schema management across **Windows, macOS, and Linux**.

---

## Supported Databases

- **PostgreSQL** (`tokio-postgres` + `rustls`)
- **SQLite** (bundled `rusqlite` — zero system SQLite dependency)
- **MySQL 8.x & MariaDB 11.x** (`mysql_async` + `rustls`, with `caching_sha2_password` & `client_ed25519`)

---

## Features

### Connections & Security

- **Multi-Engine Connection Manager**: Create and edit **PostgreSQL**, **SQLite**, and **MySQL / MariaDB** connections via form fields, native SQLite file pickers (**Open…** / **New…**), or `postgres://` / `postgresql://` / `mysql://` / `mariadb://` URLs, with **Test Connection** feedback.
- **OS Keychain Secrets**: Network database passwords are stored exclusively in the OS keychain (Windows Credential Manager, macOS Keychain, Linux Secret Service)—never in SQLite, logs, or plaintext config files. File-based SQLite connections never touch the keychain.
- **TLS / SSL & Custom Certificates**: Supports `disable`, `prefer`, and `require` across PostgreSQL and MySQL/MariaDB, plus custom PEM Root CA and mTLS client certificate/key paths.
- **Shared SSH Tunneling**: Managed OpenSSH local port forwarding (`ssh -N -L`) for PostgreSQL and MySQL/MariaDB that inherits `~/.ssh/config`, `ssh-agent`, hardware keys, and `ProxyJump`, reusing a single tunnel across databases on the same server.
- **Safety Guardrails**:
  - **Read-Only Mode** per connection (app-level `sqlparser` & UI guards on all engines, plus engine-level `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` for SQLite and `SET SESSION TRANSACTION READ ONLY` for MySQL/MariaDB).
  - **Environment Badges** (`LOCAL`, `DEV`, `STAGING`, `PROD`) shown in the sidebar, tab bar, and status bar.
  - **Unsafe Mutation Prompt** requiring confirmation before executing `UPDATE` or `DELETE` without a `WHERE` clause.

### Schema Browser & DDL Management

- **Virtualized, Capability-Aware Tree**: Lazy-loaded browsing tailored to each engine (`pg_catalog` for PostgreSQL, `sqlite_master`/`PRAGMA` with `STRICT`/`WITHOUT ROWID` badges for SQLite, `information_schema` with flattened `connection → database → objects` hierarchy for MySQL/MariaDB) with live sidebar search filtering.
- **DDL Viewer & ER Diagram**: View generated DDL (`get_object_ddl` / `sqlite_master` / `SHOW CREATE`) and inspect interactive foreign-key ER diagrams.
- **Safe DDL Modals** (live SQL preview, Copy SQL, non-transactional DDL warnings, and automatic tree refresh):
  - Create Database, Create Schema, Create Table, Alter Table (add/drop/rename columns), Rename Table, Duplicate Table, Create Index, and Refresh Materialized View (capability-gated per driver).
  - Shared destructive confirmation dialog with `pg_depend` dependency lookup (PostgreSQL), explicit `CASCADE` / `RESTART IDENTITY` / `WITH (FORCE)` options where supported, and type-the-name confirmation.

### SQL Editor & Query Tooling

- **Multi-Tab Workspace**: Rounded pill tabs with drag-and-drop reordering, inline tab renaming (**double-click** or **right-click → Rename Tab**), SQL Tree-sitter syntax highlighting, and non-blocking, schema-aware SQL autocomplete.
- **Smart Execution & True Cancel**: Run selection, statement at cursor, or the entire script (**Run All** with selectable **Multiple Result Sets**), plus real server/engine cancellation (`CancelToken` on PostgreSQL, `InterruptHandle` on SQLite, `KILL QUERY` on MySQL/MariaDB).
- **Visual Execution Plans (`EXPLAIN`)**: Indented execution plan tree with timing bars, cost, row estimates, buffer hits/reads, `SEQ SCAN` badges, and ≥10× row-estimate mismatch warnings (PostgreSQL `EXPLAIN`/`ANALYZE`, SQLite `EXPLAIN QUERY PLAN`, MySQL `EXPLAIN FORMAT=JSON`, MariaDB `EXPLAIN`/`ANALYZE FORMAT=JSON`).
- **Transaction Controls**: Toggle between **Auto-commit** and **Manual TX** with explicit `BEGIN` / `COMMIT` / `ROLLBACK` buttons and live `IN TX` / `TX ABORTED` state indicators.
- **SQL Formatter**: Format queries into clean multi-line SQL (`Ctrl+Shift+F` / `Cmd+Shift+F`).
- **Saved Queries & Query History**: Organize reusable SQL into folders with search in the **Saved** side panel, and search past executions in the **History** panel.

### Streaming Result Grid, Staged Editing & Export

- **Lossless Type Decoding**: Streams rows in bounded 200-row batches with accurate decoding for arbitrary-precision `NUMERIC`/`DECIMAL`, `BYTEA`/`BLOB`, `JSON`/`JSONB`, `BIT`, `ENUM`, `SET`, `YEAR`, SQLite dynamic mixed-type columns, and MySQL zero dates (`0000-00-00`)—never coercing decode failures to `NULL`.
- **Table Viewer & Staged Batch Edits**: Server-side `WHERE`, `ORDER BY`, and pagination. Inline cell edits, row inserts, clones, and deletes are highlighted locally and committed atomically in a single transaction using parameterized queries (including `rowid` support on PK-less SQLite tables), with **Preview SQL** and **Discard**.
- **Streaming Export & Backup/Restore**:
  - O(1)-memory streaming export to **CSV** and **JSON** (single query or full database).
  - PostgreSQL `pg_dump`/`pg_restore` (with pure-Rust SQL dump fallback), SQLite native `VACUUM INTO` (`.db`) & SQL dump (`.sql`), and MySQL/MariaDB SQL dump & restore.

---

## Keyboard Shortcuts

| Action                                      | Windows / Linux | macOS         |
| ------------------------------------------- | --------------- | ------------- |
| Run query (selection / statement at cursor) | `Ctrl+Enter`    | `Cmd+Enter`   |
| Cancel running query                        | `Esc`           | `Esc`         |
| Format SQL                                  | `Ctrl+Shift+F`  | `Cmd+Shift+F` |
| New query tab                               | `Ctrl+T`        | `Cmd+T`       |
| Close active tab                            | `Ctrl+W`        | `Cmd+W`       |
| Open Settings                               | `Ctrl+,`        | `Cmd+,`       |
| Quit                                        | `Ctrl+Q`        | `Cmd+Q`       |

---

## Workspace Architecture

```text
crates/
├── core/            # Driver/DbConnection traits, Capabilities, Dialect/DDL builders, shared SSH tunnel, SQL tools
├── driver-postgres/ # Async tokio-postgres driver, TLS/mTLS, binary decoders, DDL, pg_dump/fallback dump
├── driver-sqlite/   # Bundled rusqlite driver (spawn_blocking), InterruptHandle cancel, PRAGMA introspection, VACUUM INTO
├── driver-mysql/    # Async mysql_async driver (rustls), MySQL/MariaDB flavor detection, KILL QUERY cancel, information_schema
├── storage/         # Bundled SQLite local persistence (connections, history, saved queries, settings) & OS keychain
└── app/             # GPUI desktop UI, DriverRegistry, Tokio async bridge, platform helpers
```

---

## Getting Started

### Prerequisites

- **Rust** (stable toolchain supporting Rust Edition 2024)
- **Linux only** — GPUI and Secret Service system libraries (Debian/Ubuntu):

  ```bash
  sudo apt-get install -y \
    libasound2-dev libfontconfig1-dev libfreetype6-dev \
    libwayland-dev libx11-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
    libvulkan-dev libdbus-1-dev pkg-config
  ```

- **Optional**: PostgreSQL client tools (`pg_dump`, `pg_restore`, `psql`) for native PostgreSQL archive backups, and OpenSSH (`ssh`) for SSH tunnel connections.

### Build & Run

```bash
# Run directly (debug build — shows "Queryn (DEV)" in title bar)
cargo run --bin queryn

# Build debug binary (target/debug/queryn or target\debug\queryn.exe)
cargo build --bin queryn

# Build optimized release binary (target/release/queryn or target\release\queryn.exe)
cargo build --release --bin queryn

# Build all crates in the workspace
cargo build --workspace --release
```

### Packaging / Installers

Queryn uses [`cargo-packager`](https://github.com/crabnebula-dev/cargo-packager) (`Packager.toml`) to build native installers (Windows `.exe` NSIS & `.msi`, macOS `.dmg`, Linux `.deb` & `.AppImage`):

```bash
cargo install cargo-packager --locked

# Windows (NSIS .exe and WiX .msi)
cargo packager --release --formats nsis,wix

# macOS (.dmg)
cargo packager --release --formats dmg

# Linux (.deb and .AppImage)
cargo packager --release --formats deb,appimage
```

- Release builds on Windows use `windows_subsystem = "windows"` (no console window), embed the app icon and `"Queryn"` Task Manager metadata via `crates/app/build.rs`, and the NSIS uninstaller includes an optional **"Delete the application data"** checkbox (unchecked by default).
- Generated installers are written to `target/packager/`. Pushing a `v*` git tag also triggers `.github/workflows/release.yml` to build and attach installers for Windows, macOS, and Linux automatically.

---

## Development

### Running Without `bacon`

```bash
# Debug build (fast incremental rebuilds + dev UI state restore + isolated Queryn-Dev data)
cargo run --bin queryn

# Release build (optimized, uses production Queryn data directory)
cargo run --release --bin queryn
```

### Auto-Restart Dev Loop (`bacon`)

Queryn includes a [bacon.toml](bacon.toml) configuration for fast edit-compile-restart iteration:

```bash
cargo install bacon
bacon
```

- On file save, `bacon` kills the running instance and restarts `cargo run`.
- **Debug UI State Restore**: In debug builds (`cfg(debug_assertions)`), `crates/app/src/dev_state.rs` automatically saves open tabs, SQL buffers, panel toggles, and the selected connection to a temporary file so restarts resume right where you left off. Compiled out of `--release` builds.
- **Isolated Dev vs. Release Data**: Debug builds show **`Queryn (DEV)`** in the title bar and store SQLite data in `Queryn-Dev` (e.g. `%LOCALAPPDATA%\queryn\Queryn-Dev`) with keychain service `dev.queryn.postgres.dev`, keeping development data completely separate from installed release builds (`Queryn` / `dev.queryn.postgres`).

### Fast Incremental Builds

- Dependencies are compiled once at `opt-level = 2` with `debug = "line-tables-only"` (`Cargo.toml`), keeping workspace crate rebuilds fast while GPUI stays smooth.
- On Windows (`x86_64-pc-windows-msvc`), `.cargo/config.toml` configures `rust-lld.exe` for faster linking.

### Logging

Tracing logs default to `info` and can be adjusted with `RUST_LOG`:

```bash
RUST_LOG=debug cargo run --bin queryn
```

### Lint & Unit Tests

Run the full workspace verification before opening a PR (SQLite driver tests run automatically on all OSes without Docker):

```bash
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

> **Note:** In `crates/app` modules that import `use gpui_kit::*;`, annotate unit tests with `#[::core::prelude::v1::test]` so `gpui_kit::test` does not shadow the standard `#[test]` attribute.

### Real Database Integration Tests (Docker)

Integration tests for PostgreSQL 16, MySQL 8.4, and MariaDB 11.4 are gated by `DATABASE_URL`, `MYSQL_URL`, and `MARIADB_URL` and automatically skipped when unset. Start all three servers with `docker-compose.yml`:

```bash
docker compose up -d

# PostgreSQL 16
DATABASE_URL="postgres://postgres:queryn_test_pw@127.0.0.1:5432/queryn_test" \
  cargo test -p queryn-driver-postgres --test integration

# MySQL 8.4 & MariaDB 11.4
MYSQL_URL="mysql://root:queryn_test_pw@127.0.0.1:3306/queryn_test?sslmode=disable" \
MARIADB_URL="mariadb://root:queryn_test_pw@127.0.0.1:3307/queryn_test?sslmode=disable" \
  cargo test -p queryn-driver-mysql --test integration
```

On Windows PowerShell:

```powershell
docker compose up -d
$env:DATABASE_URL = "postgres://postgres:queryn_test_pw@127.0.0.1:5432/queryn_test"
cargo test -p queryn-driver-postgres --test integration

$env:MYSQL_URL = "mysql://root:queryn_test_pw@127.0.0.1:3306/queryn_test?sslmode=disable"
$env:MARIADB_URL = "mariadb://root:queryn_test_pw@127.0.0.1:3307/queryn_test?sslmode=disable"
cargo test -p queryn-driver-mysql --test integration
```

### CI & Cross-Platform Notes

- `.github/workflows/ci.yml` runs `cargo check`, `cargo clippy -- -D warnings`, and `cargo test` (including SQLite tests) on `windows-latest`, `macos-latest`, and `ubuntu-latest`, plus dedicated `postgres:16` and `mysql:8.4` + `mariadb:11.4` integration jobs on Ubuntu.
- Keep concrete driver imports isolated to `crates/app/src/drivers.rs`, and keep OS-specific paths and CLI tool discovery in `crates/app/src/platform.rs` and `crates/driver-postgres/src/pg_tools.rs`.

---

## License

Licensed under the **Apache-2.0** license.
