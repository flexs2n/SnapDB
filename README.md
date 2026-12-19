# SnapDB

**Git for your local database.**

[![CI](https://github.com/snapdb/snapdb/actions/workflows/ci.yml/badge.svg)](https://github.com/snapdb/snapdb/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.98%2B%20(Edition%202024)-orange.svg)](https://www.rust-lang.org/)

SnapDB is a **local-first, zero-daemon, single-binary database lifecycle layer** for Git branches, parallel `git worktree`s, and autonomous coding agents.

Modern software engineering isolates source code effortlessly across branches and parallel worktrees—yet local databases remain a single, shared, mutable bottleneck. Switching branches breaks migrations, parallel coding agents collide on the same local database, and reproducing stateful bugs requires manual dumps and guesswork.

SnapDB closes that gap without cloud lock-in, without replacing your database engine, and without privileged container hacks.

---

## See It in Action

![SnapDB Worktree & Guardrail Demo](docs/demo.gif)

> Reproducible [VHS](https://github.com/charmbracelet/vhs) script: [`docs/demo.tape`](docs/demo.tape) (`vhs docs/demo.tape`).

```console
$ snapdb init --source dev.db --agent --env-file .env.local
Initialized SnapDB (sqlite, branch 'main', cow=fallback_copy, worktree=wt_faadaaf727cf)

$ git worktree add ../wt-billing -b feat/billing && cd ../wt-billing
Preparing worktree (new branch 'feat/billing')
HEAD is now at ba554cb init
[snapdb] active DB branch: feat/billing

$ snapdb status --verify
worktree=wt_0b0c45506bf4 git=feat/billing db=feat/billing engine=sqlite cow=fallback_copy base_stale=false healthy=true

# Dry-run a destructive migration — blocked before touching the branch (exit code 6)
$ snapdb run --ephemeral --fail-on-destructive -- sh -c 'sqlite3 "$DATABASE_PATH" "DROP TABLE users;"'
error [DIFF_GUARDRAIL_FAILED]: diff guardrail assertion failed
  guardrail [fail_on_destructive]: table 'users' was dropped
hint: Review the diff output and fix or override the destructive change.

# Checkpoint, apply a safe migration, and inspect DDL + sample row deltas
$ snapdb snapshot pre-migrate
Snapshot snap_01ma752k2jxgzsztctm0tw24r2 created (label=pre-migrate, bytes=8192)

$ snapdb run -- sh -c 'sqlite3 "$DATABASE_PATH" "ALTER TABLE users ADD COLUMN plan TEXT DEFAULT '\''free'\''; UPDATE users SET plan='\''pro'\'' WHERE id=1;"'
$ snapdb diff
Diff: base -> feat/billing
Schema changes:
  + column users.plan (TEXT NULL)
Row summary:
  users: +0 ~2 -0
    ~ pk=[1] plan: NULL -> "pro"
    ~ pk=[2] plan: NULL -> "free"

# Rewind cleanly in one command (while main's DB was never touched)
$ snapdb rewind pre-migrate
Rewind complete (op_01ma752kmmsnhvm5ajz28vv681)
```

<details>
<summary><strong>Machine-readable <code>--json</code> output (for Claude Code / Cursor / CI)</strong></summary>

```json
{
  "schema_version": "1.0",
  "command": "run",
  "status": "error",
  "data": null,
  "error": {
    "code": "DIFF_GUARDRAIL_FAILED",
    "message": "diff guardrail assertion failed",
    "violations": [
      {
        "rule": "fail_on_destructive",
        "message": "table 'users' was dropped"
      }
    ],
    "remediation": "Review the diff output and fix or override the destructive change."
  }
}
```

</details>

---

## Key Capabilities

- **Engine-Consistent Branching & OS CoW:** Uses database-native consistency mechanisms (SQLite Online Backup API + `PRAGMA quick_check`, PostgreSQL 15–19 `CREATE DATABASE ... STRATEGY=FILE_COPY` with filesystem-gated `CLONE` & Docker Compose support, DuckDB `CHECKPOINT`, MySQL/MariaDB logical clones) paired with OS block-cloning (`clonefile` on APFS, `FICLONE` on Btrfs/XFS/ZFS, `FSCTL_DUPLICATE_EXTENTS_TO_FILE` on Windows ReFS Dev Drive, and atomic fallback on `ext4`/NTFS).
- **Automatic Git Worktree Isolation:** Anchors shared metadata and branch storage inside `<git-common-dir>/snapdb/` and keys worktrees by canonical path (`wt_<12hex>`). Every `git checkout` and `git worktree add` automatically binds to an isolated database.
- **Agent-Native Safety & MCP:** Built-in `snapdb run` (`--auto-rewind`, `--ephemeral`, `--fail-on-destructive`), strict non-TTY behavior, versioned `--json` envelopes, deterministic exit codes (`0`–`6`), `snapdb init --agent` (`AGENTS.md` + `.mcp.json`), and a zero-network stdio MCP server (`snapdb mcp`).
- **Deterministic Schema & Streaming PK Row Diff:** Canonical DDL comparison plus O(1)-memory two-pointer primary-key row diffing with explicit skip reporting (`no_primary_key`, `exceeds_row_limit`) and destructive-change CI/agent guardrails.
- **Crash-Safe Rewind & Recovery:** 7-state SQLite WAL `op_journal`, pre-rewind preservation, active-connection/open-handle preflight checks, and deterministic `snapdb recover`.
- **Portable Anonymized Bug-Repro Bundles:** `snapdb export --policy snapdb.anonymize.yaml` runs declarative PII scrubbing + a secondary regex PII scan and seals a `zstd`-compressed `.snap` archive verified with `BLAKE3` on `snapdb import`.
- **Opt-In Local TCP Router, Parallel CI & TUI:** Loopback-only `snapdb proxy` (rewriting PostgreSQL `StartupMessage` database names and draining stale connections on branch switch), `snapdb ci run --workers <n>`, and `snapdb ui`.

---

## Engine Support & Maturity

| Engine | Tier | Cloning Mechanism | Verification |
| :--- | :--- | :--- | :--- |
| **SQLite** | **Tier 1** | Online Backup API + OS CoW (`clonefile`, `FICLONE`, ReFS `DUPLICATE_EXTENTS`) | Full unit + E2E + crash-recovery + worktree test suite |
| **PostgreSQL 15–19** | **Tier 1** | `CREATE DATABASE ... STRATEGY=FILE_COPY` (PG 18 `file_copy_method=clone` when mount-matched) + Docker Compose detection | Live PostgreSQL 18 CI integration suite |
| **DuckDB** | **Beta** | Quiesced `CHECKPOINT` + OS CoW (refuses dirty uncheckpointed WAL) | Unit tests (requires `duckdb` CLI on `PATH`) |
| **MySQL / MariaDB** | **Beta** | Streaming `mysqldump \| mysql` logical clone + JSON row diff | Unit tests (requires `mysql` & `mysqldump` on `PATH`) |

> **PostgreSQL active connections:** PostgreSQL forbids `CREATE DATABASE ... TEMPLATE` while any connection is open to the template database. Use `snapdb proxy` for zero-disconnect branch switching, or pass `--force` to `snapdb rewind` to terminate active connections before swapping.

---

## Quickstart

### 1. Build from Source

```bash
git clone https://github.com/snapdb/snapdb.git
cd snapdb
cargo build --release
```

### 2. Initialize a Repository

```bash
# Auto-detects DATABASE_URL, .env, Prisma/Rails/Drizzle configs, or local SQLite files
snapdb init --agent --env-file .env.local
```

This creates shared repository state inside `.git/snapdb/`, captures an immutable verified `base` snapshot, installs an idempotent `post-checkout` hook, writes `.env.snapdb` (and a fenced `# >>> snapdb >>>` block in `.env.local`), and scaffolds `AGENTS.md` + `.mcp.json`.

### 3. Work Across Parallel Git Worktrees

```bash
git worktree add ../wt-billing -b feat/billing
cd ../wt-billing
snapdb status
```

`../wt-billing` automatically receives its own isolated branch database—migrations and tests in `wt-billing` never touch `main` or sibling worktrees.

### 4. Dry-Run Risky Migrations & Rewind Safely

```bash
# Dry-run in a disposable CoW branch, fail with exit code 6 on destructive changes
snapdb run --ephemeral --fail-on-destructive --json -- npx prisma migrate dev

# Or run live with automatic checkpoint + rollback on non-zero exit
snapdb run --auto-rewind -- pytest

# Inspect DDL + bounded PK row diff
snapdb diff --markdown

# Rewind to any verified checkpoint
snapdb snapshot pre-refactor
snapdb rewind pre-refactor
```

---

## MCP Integration (Claude Code, Cursor, Codex CLI, Gemini CLI)

Add SnapDB to your MCP client configuration (or let `snapdb init --agent` generate `.mcp.json`):

```json
{
  "mcpServers": {
    "snapdb": {
      "command": "snapdb",
      "args": ["mcp", "--repo", "."]
    }
  }
}
```

| MCP Tool | Hint | Purpose |
| :--- | :--- | :--- |
| `snapdb_status` | `readOnlyHint` | Active worktree, Git/DB branch, engine, CoW mode, base freshness |
| `snapdb_branch_list` | `readOnlyHint` | Managed branches and recent checkpoints (capped at 50) |
| `snapdb_snapshot_create` | `idempotentHint: false` | Create an `auto_agent` verified checkpoint |
| `snapdb_diff_summary` | `readOnlyHint` | Compact DDL + per-table row counts (never dumps raw rows) |
| `snapdb_diff_table_rows` | `readOnlyHint` | Paginated single-table row deltas (`limit <= 50`) |
| `snapdb_rewind_preview` | `readOnlyHint` | Check connection blockers and preview reverted changes |
| `snapdb_rewind_execute` | `destructiveHint` | Execute crash-safe controlled rewind |

Exposed read-only MCP resources: `snapdb://active`, `snapdb://schema/current`, `snapdb://snapshots`.

---

## CLI Reference

| Command | Purpose |
| :--- | :--- |
| `snapdb init [--source <ref>] [--env-file <path>] [--agent]` | Initialize repository, probe CoW, capture `base` snapshot, install hook |
| `snapdb run [--auto-rewind\|--ephemeral] [--fail-on-destructive] -- <cmd>` | Run any command with isolated DB env injected |
| `snapdb branch <name> [--from <ref>\|--from-worktree <path>]` / `snapdb branch delete <name>` | Fork or delete an isolated DB branch |
| `snapdb switch <name>` | Atomically bind active worktree to `<name>` |
| `snapdb status [--verify]` / `snapdb list` / `snapdb log` | Inspect active binding, branches, disk usage, and checkpoint timeline |
| `snapdb diff [base] [target]` | DDL + bounded keyset PK row diff (`--json`, `--markdown`, `--sql`, `--fail-on-destructive`) |
| `snapdb snapshot [label]` / `snapdb snapshot delete <id>` / `snapdb rewind [label] [--force]` | Capture/delete checkpoints and perform controlled crash-safe rollback |
| `snapdb reset [--force]` / `snapdb refresh-base` / `snapdb promote` | Reset branch, refresh stale base, or promote branch to `main` |
| `snapdb prune [--all]` / `snapdb gc` / `snapdb recover` | Prune stale worktrees & deleted Git branches / GC expired auto-snapshots / recover interrupted ops |
| `snapdb export --output <file.snap> --policy <yaml>` / `snapdb import <file.snap>` | Export/import anonymized, `BLAKE3`-verified `.snap` bundles |
| `snapdb proxy [--port 54320] [--upstream 127.0.0.1:5432]` | Opt-in loopback TCP router with Postgres `StartupMessage` rewriting |
| `snapdb ci run --workers <n> -- <cmd>` | Mint isolated ephemeral DB branches per parallel CI worker |
| `snapdb ui` | Interactive `ratatui` branch, snapshot, and diff viewer |
| `snapdb doctor [--fix]` | Self-healing repository, CoW, hook, and active DB diagnostics |
| `snapdb completions <bash\|zsh\|fish\|powershell>` | Generate shell completion scripts |

### Deterministic Exit Codes

| Code | Meaning |
| :--- | :--- |
| `0` | Success |
| `1` | Runtime, I/O, or database engine error |
| `2` | Invalid usage, missing config, or non-TTY interactive refusal |
| `3` | Active database connections or open file handles blocking swap |
| `4` | Safety guardrail refused non-localhost/remote database host |
| `5` | Incomplete `op_journal` crash state detected (run `snapdb recover`) |
| `6` | Diff guardrail assertion failed (`--fail-on-destructive` / `--fail-on-schema-drift`) |

---

## Architecture

```mermaid
flowchart TB
    CLI["snapdb-cli / snapdb-mcp / snapdb-tui"] --> CORE["snapdb-core (Git, meta.db, op_journal, rewind, run, ci)"]
    PRX["snapdb-proxy (127.0.0.1 TCP + PG StartupMessage)"] -.-> CORE
    CORE --> DIFF["snapdb-diff (DDL IR + streaming PK merge-join + guardrails)"]
    CORE --> ANO["snapdb-anonymize (YAML PII scrubber + zstd .snap)"]
    CORE --> ENG["snapdb-engine (DatabaseEngine trait + localhost guard)"]
    ENG --> SQL["snapdb-engine-sqlite"]
    ENG --> PG["snapdb-engine-postgres"]
    ENG --> DUCK["snapdb-engine-duckdb"]
    ENG --> MY["snapdb-engine-mysql"]
    SQL --> COW["snapdb-cow (APFS / FICLONE / ReFS / atomic fallback)"]
    PG --> COW
    DUCK --> COW
```

---

## Security & Local-First Guarantees

- **Strict Localhost Guardrail:** Refuses any non-loopback network host (`!= localhost`, `127.0.0.1`, `::1`, or Unix socket) with exit code `4`.
- **Zero Credential Persistence:** Passwords are never written to `config.toml`, `meta.db`, `--json`, or `.snap` bundles; transient credentials are wrapped in `zeroize::Zeroizing<String>`.
- **Zero Telemetry & Zero Cloud:** No accounts, no outbound HTTP requests, no embedded LLM calls.

See [SECURITY.md](SECURITY.md) for vulnerability reporting and [CONTRIBUTING.md](CONTRIBUTING.md) for development guidelines.

## License

Licensed under the [MIT License](LICENSE).
