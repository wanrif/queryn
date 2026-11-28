# AGENTS.md — Queryn

Queryn is a native, cross-platform (Windows / macOS / Linux) desktop SQL editor and database manager for **PostgreSQL, SQLite, and MySQL/MariaDB**, written in Rust with **GPUI** (`gpui-kit`). See [README.md](README.md) for features.

## Build, Lint, Test

Run all three before considering any change done (Windows PowerShell 5.1: **do not use `&&`**, chain with `;` and `$LASTEXITCODE`):

```powershell
cargo check --workspace --all-targets; if ($LASTEXITCODE -eq 0) { cargo clippy --workspace --all-targets -- -D warnings }; if ($LASTEXITCODE -eq 0) { cargo test --workspace }
```

- Run app: `cargo run --bin queryn` (debug). Release: `cargo build --release --bin queryn`.
- Installers: `cargo packager --release --formats nsis,wix` (config in [Packager.toml](Packager.toml)).
- Integration tests are env-gated and skip when unset: `DATABASE_URL` (Postgres), `MYSQL_URL`, `MARIADB_URL`. Start servers with `docker compose up -d`. SQLite tests need nothing and run on every OS.
- Warnings are errors (`-D warnings`). Watch for `clippy::type_complexity` and unused imports.

## Architecture

```text
crates/core/            Traits (Driver, DbConnection, CancelHandle), Capabilities, DriverDialect (quoting/DDL builders), SQL tools, shared SshTunnelGuard — NO UI or driver deps
crates/driver-postgres/ tokio-postgres + rustls
crates/driver-sqlite/   bundled rusqlite via spawn_blocking, InterruptHandle cancel
crates/driver-mysql/    mysql_async (rustls+ring), MySQL/MariaDB flavor detection, KILL QUERY cancel
crates/storage/         App's own SQLite DB (connections, history, saved queries, settings) + OS keychain
crates/app/             GPUI UI, binary `queryn`
```

### Hard rules

- **`crates/app` must never import a concrete driver type.** Only [crates/app/src/drivers.rs](crates/app/src/drivers.rs) may reference `queryn_driver_*`. UI works on `Arc<dyn DbConnection>`.
- **No `if postgres` checks in UI.** Gate behavior via `conn.capabilities()` (see [crates/core/src/driver.rs](crates/core/src/driver.rs)); build SQL via `conn.dialect()` (`DriverDialect`) — never concatenate raw identifiers, always use `quote_ident` / `quote_qualified` / `quote_literal`.
- **UI strings must be driver-neutral** ("database", not "PostgreSQL"). Exception: genuinely driver-specific labels.
- Adding a driver: implement `Driver` + `DbConnection`, add a `Capabilities::<name>()` constructor, register in `drivers.rs`, add integration tests, and document the feature matrix in `docs/driver-support.md`.
- Passwords go **only** to the OS keychain (`Keychain`), only when `DriverKind::uses_password()`. Never log or persist them; `SecretPassword` redacts `Debug`.
- Never block the GPUI thread: bridge async work with `runtime::run_on_tokio` / `run_blocking` ([crates/app/src/runtime.rs](crates/app/src/runtime.rs)); no `.expect()` on channel receives.
- Decoding must be lossless: only a real SQL NULL becomes `CellValue::Null`; decode failures fall back to text, never silent NULL.
- Platform-specific code stays in small modules (`platform.rs`, `pg_tools.rs`). Never use `std::env::current_dir()` for user-facing paths (use `platform::default_user_dir()`); never assume `pg_dump` etc. are on `PATH`.

## Pitfalls

- In `crates/app` files with `use gpui_kit::*;`, unit tests must use `#[::core::prelude::v1::test]` (plain `#[test]` is shadowed by `gpui_kit::test`).
- `main.rs` uses `gpui_kit::assets::AllAssets` so all Lucide icons render.
- `AlertDialog::on_ok` closures must return `true`.
- `ConnectionConfig` changes require an idempotent `ALTER TABLE` migration in [crates/storage/src/db.rs](crates/storage/src/db.rs) (existing rows default to Postgres).
- Debug vs release builds use **separate data**: SQLite dir `Queryn-Dev` vs `Queryn`, keychain service `dev.queryn.postgres.dev` vs `dev.queryn.postgres`, title `Queryn (DEV)`. Debug-only UI state lives in `dev_state.rs`.
- Workspace is not a git repo locally; CI is GitHub Actions ([.github/workflows/ci.yml](.github/workflows/ci.yml)) and is the only macOS/Linux verification. State clearly what you could not verify there.
- Dependencies are pinned with `=`; check crates.io for the latest version before adding one.

## Workflow conventions

- One item at a time; add tests for each change.
- Record non-obvious design choices in `docs/decisions.md`, put out-of-scope findings in `docs/backlog.md` instead of fixing them, and keep `docs/progress.md` current. (The `docs/` folder is currently missing from the repo; recreate these files rather than assuming they exist.)
