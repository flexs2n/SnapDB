# Changelog

All notable changes to SnapDB are documented in this file.

## [Unreleased]

## [1.1.0] - 2026-12-27

### Added
- **Installers & Package Manifests:** SHA-256-verified one-line installers (`scripts/install.sh`, `scripts/install.ps1`), generated Homebrew formula (`snapdb.rb`) and Scoop manifest (`snapdb.json`), SLSA build provenance attestations (`actions/attest-build-provenance`), and GitHub issue templates.
- **PostgreSQL Tier-1++ Ergonomics & Diff Performance:** Native TLS/SSL support (`sslmode=disable|allow|prefer|require|verify-ca|verify-full` + `PGSSLMODE`), `snapdb init --proxy [--proxy-port]` for zero-disconnect routing with Prisma shadow-DB & system-DB passthrough, `--quiesce` (with streaming `pg_dump | psql` + automatic `docker exec` fallback when host Postgres clients are absent), first-class PostgreSQL `ENUM` schema diffing & guardrails, and persistent single-connection `ReadSession` diffing for SQLite and PostgreSQL.
- **Team Manifest, Encrypted Cross-Engine `.snap` Bundles & Benchmarks:** Checked-in non-secret `.snapdb.toml` manifest with `seed_cmd` + `snapdb refresh-base --reseed`, authenticated `SNAPENC1` bundle encryption (`Argon2id` + `ChaCha20-Poly1305` via `--encrypt` / `--passphrase-env`), PostgreSQL `.snap` export/import (`pg_dump`/`pg_restore` + `ctid` scrubbing + regex PII scan), and reproducible `lifecycle_bench` suite (`docs/benchmarks.md`).
- **PR Guardrail GitHub Action, Guides & Crates.io Readiness:** Reusable composite GitHub Action (`action.yml`) posting sticky PR diff comments and enforcing exit code `6` on destructive migrations, self-tested in CI; verified setup guides for Prisma/Drizzle, Python/Alembic/Django, Rails, and parallel AI coding agents (`docs/guides/`); and explicit versioned workspace metadata/dependencies across all 13 crates for crates.io publication.

## [1.0.0] - 2026-12-19

### Added
- **Core & CLI:** Zero-daemon local database branching, worktree isolation (`<git-common-dir>/snapdb/`), `snapdb run` (`--ephemeral`, `--auto-rewind`, `--fail-on-destructive`, `--max-deletes`, `--fail-on-schema-drift`), `snapdb branch delete`, `snapdb snapshot delete`, `snapdb refresh-base`, `snapdb promote`, `snapdb recover`, `snapdb prune [--all]`, `snapdb gc`, `snapdb doctor [--fix]`, `snapdb env --format sh|powershell|dotenv|json`, `snapdb ci run --workers`, `snapdb ui`, and `snapdb completions`.
- **Cross-Process Concurrency:** Advisory OS file lock (`snapdb.lock`) coordinating catalog and storage mutations across sibling worktrees and parallel agents.
- **Engines:** Tier 1 SQLite (Online Backup API, OS CoW, Windows Restart Manager PID reporting) and PostgreSQL 15–19 (`STRATEGY=FILE_COPY`, PG 18 `file_copy_method=clone`, multi-schema introspection, composite FKs, live CI suite); Beta DuckDB and MySQL/MariaDB adapters.
- **Diff Engine:** Canonical `SchemaIr` (tables, columns, defaults, indexes, FKs, check constraints, views, triggers), O(N) binary-collation keyset PK diff, dialect-aware `--sql` patches, sample row display, and `snapshot_schema_cache`.
- **Security & Anonymization:** Strict localhost-only DSN guardrails (URLs, query `host`/`hostaddr`, comma-separated multi-hosts, `PGHOST`/`PGHOSTADDR`, libpq key=value strings), `Zeroizing<String>` credentials, `.snap` PII anonymizer (`WITHOUT ROWID` support, per-export CSPRNG salt, regular-file tarball guard, batched transactions).
- **Agent & Proxy Ecosystem:** Stdio MCP server with 10 tools (`snapdb_status`, `snapdb_branch_list`, `snapdb_branch_create`, `snapdb_branch_switch`, `snapdb_snapshot_create`, `snapdb_diff_summary`, `snapdb_diff_table_rows`, `snapdb_rewind_preview`, `snapdb_rewind_execute`, `snapdb_run_ephemeral`) and 3 resources; loopback PostgreSQL TCP proxy with `SSLRequest`/`GSSENCRequest`/`CancelRequest` handling, 10s startup timeout, and `Ctrl+C` graceful shutdown.

### Fixed
- Atomic rollback of `.git/snapdb` on failed `snapdb init` so repositories are never left half-initialized.
- Move-safe `PRESERVING` crash recovery in `snapdb recover`.
- Per-branch snapshot label scoping (`find_snapshot_for_branch` + `branch:label`) preventing cross-branch rewind corruption.
- Safe `prune` protecting live Git branches, manual branches, and imported branches unless `--all` is passed.
- Clean JSON stdout isolation in `snapdb run --json`, Windows `\\?\` prefix stripping, and Prisma `file:` URL scheme preservation.
