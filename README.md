<div align="center">

# SnapDB

**Git for your local database.**

Zero-daemon database branching, automatic `git worktree` isolation, and migration guardrails for developers and AI coding agents.

[![CI](https://github.com/flexs2n/SnapDB/actions/workflows/ci.yml/badge.svg)](https://github.com/flexs2n/SnapDB/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/flexs2n/SnapDB?include_prereleases&label=release)](https://github.com/flexs2n/SnapDB/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.98%2B-orange.svg)](https://www.rust-lang.org/)

[Demo](#demo) · [Why SnapDB?](#why-snapdb) · [Install](#install) · [Engines](#engine-support) · [Agents & MCP](#ai-coding-agents--mcp) · [CLI Reference](#cli-reference)

</div>

<a id="demo"></a>

![SnapDB Worktree & Guardrail Demo](docs/demo.gif)

<details>
<summary><strong>Text transcript &amp; reproducible VHS script</strong> (<code>docs/demo.tape</code>)</summary>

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
$ snapdb run --ephemeral --fail-on-destructive -- sh -c 'sqlite3 "$DATABASE_PATH" < migrations/001_bad.sql'
error [DIFF_GUARDRAIL_FAILED]: diff guardrail assertion failed
  guardrail [fail_on_destructive]: table 'users' was dropped
hint: Review the diff output and fix or override the destructive change.

# Checkpoint, apply a safe migration, and inspect DDL + sample row deltas
$ snapdb snapshot pre-migrate
Snapshot snap_01ma752k2jxgzsztctm0tw24r2 created (label=pre-migrate, bytes=8192)

$ snapdb run -- sh -c 'sqlite3 "$DATABASE_PATH" < migrations/002_add_plan.sql'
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

Regenerate the GIF anytime with [VHS](https://github.com/charmbracelet/vhs): `vhs docs/demo.tape` ([`docs/demo.tape`](docs/demo.tape)).

</details>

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

## Why SnapDB?

Git isolates source code effortlessly across branches and parallel worktrees—yet local databases remain a single, shared, mutable bottleneck:

- **Branch switches break migrations:** Checking out another branch leaves orphaned columns, broken seeds, or failed down-migrations.
- **Parallel agents collide:** Running 2–5 coding agents across `git worktree`s mutates the same local database simultaneously.
- **Stateful bugs are painful to reproduce:** Sharing a broken local DB state means hand-rolling dumps and hoping no PII leaks.

| Approach | 100% Local | Uses Your Real DB Engine | Auto `git worktree` Isolation | Zero-Daemon Binary |
| :--- | :---: | :---: | :---: | :---: |
| **SnapDB** | Yes | Yes (SQLite, Postgres, DuckDB, MySQL) | Yes | Yes |
| **Cloud Branching** *(Neon, Supabase)* | No | Hosted only | No | No |
| **Dolt** | Yes | Custom MySQL-compatible engine | No | No |
| **Docker Compose / Manual Dumps** | Yes | Yes | Manual | No |

---

## Highlights

- **Instant Branching & Worktree Isolation:** Every `git checkout` and `git worktree add` automatically binds to its own copy-on-write database.
- **Destructive Migration Guardrails:** Dry-run any migration or test command in a disposable branch (`--ephemeral --fail-on-destructive`) and block drops or narrowing changes before they touch your data.
- **Schema + Row Diffs:** Inspect exact DDL changes and primary-key row deltas in terminal, Markdown, JSON, or dialect-aware SQL patches.
- **Crash-Safe Rewinds:** Checkpoint before risky work and roll back cleanly with active-connection checks and deterministic recovery.
- **Built for AI Coding Agents:** Versioned `--json` envelopes, deterministic exit codes (`0`–`6`), `snapdb init --agent`, and a zero-network stdio MCP server (`snapdb mcp`).
- **PII-Safe & Encrypted Bug-Repro Bundles:** Export scrubbed, optionally encrypted (`Argon2id` + `ChaCha20-Poly1305`), `BLAKE3`-verified `.snap` archives for SQLite and PostgreSQL (`snapdb export` / `snapdb import`).

---

## Install

### Shell (macOS & Linux)

```bash
curl -LsSf https://github.com/flexs2n/SnapDB/releases/latest/download/install.sh | sh
```

### PowerShell (Windows)

```powershell
irm https://github.com/flexs2n/SnapDB/releases/latest/download/install.ps1 | iex
```

### Package Managers & Prebuilt Binaries

- **Prebuilt binaries + SLSA provenance:** Download directly from [GitHub Releases](https://github.com/flexs2n/SnapDB/releases) (Linux `x86_64`/`aarch64`, macOS Intel/Apple Silicon, Windows `x86_64`) with `SHA256SUMS.txt`, Homebrew formula (`snapdb.rb`), and Scoop manifest (`snapdb.json`).
- **From source (Rust 1.98+):**

```bash
cargo install --git https://github.com/flexs2n/SnapDB.git snapdb-cli
```

### 60-Second Quickstart

```bash
# 1. Initialize in an existing repo (auto-detects .env, Prisma/Rails/Drizzle, or SQLite)
snapdb init --agent --env-file .env.local

# 2. Spin up an isolated parallel worktree — gets its own DB automatically
git worktree add ../wt-billing -b feat/billing && cd ../wt-billing

# 3. Dry-run a migration safely (exits 6 on destructive changes without touching your branch)
snapdb run --ephemeral --fail-on-destructive -- npx prisma migrate dev
```

---

## Engine Support

| Engine | Tier | Cloning Mechanism | Verification |
| :--- | :--- | :--- | :--- |
| **SQLite** | **Tier 1** | Online Backup API + OS CoW (`clonefile`, `FICLONE`, ReFS) | Full unit, E2E, crash-recovery & worktree suites |
| **PostgreSQL 15–19** | **Tier 1** | `CREATE DATABASE ... STRATEGY=FILE_COPY` (PG 18 `CLONE` when supported) + Docker Compose detection | Live PostgreSQL 18 CI integration suite |
| **DuckDB** | **Beta** | Quiesced `CHECKPOINT` + OS CoW (refuses dirty WAL) | Unit tests (requires `duckdb` CLI on `PATH`) |
| **MySQL / MariaDB** | **Beta** | Streaming `mysqldump \| mysql` logical clone | Unit tests (requires `mysql` & `mysqldump` on `PATH`) |

> **PostgreSQL active connections & TLS:** SnapDB honors `sslmode` (`disable`/`prefer`/`require`/`verify-ca`/`verify-full`). Because PostgreSQL forbids `CREATE DATABASE ... TEMPLATE` while connections are open, run `snapdb init --proxy` + `snapdb proxy` for zero-disconnect branch switching, pass `--quiesce` on `init`/`snapshot`/`branch`/`refresh-base` (terminating active connections with automatic streaming `pg_dump | psql` fallback), or pass `--force` on `rewind`/`reset`.

---

## AI Coding Agents & MCP

Run `snapdb init --agent` to scaffold `AGENTS.md` and `.mcp.json` automatically, or register the stdio MCP server in Claude Code, Cursor, Codex CLI, or Gemini CLI:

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

<details>
<summary><strong>10 MCP Tools &amp; 3 Read-Only Resources</strong></summary>

| MCP Tool | Hint | Purpose |
| :--- | :--- | :--- |
| `snapdb_status` | `readOnlyHint` | Active worktree, Git/DB branch, engine, CoW mode, base freshness |
| `snapdb_branch_list` | `readOnlyHint` | Managed branches and recent checkpoints (capped at 50) |
| `snapdb_branch_create` | `idempotentHint: false` | Fork a new isolated DB branch |
| `snapdb_branch_switch` | `idempotentHint: true` | Atomically switch the active worktree to another DB branch |
| `snapdb_snapshot_create` | `idempotentHint: false` | Create a verified `auto_agent` checkpoint |
| `snapdb_diff_summary` | `readOnlyHint` | Compact DDL + per-table row counts (never dumps raw rows) |
| `snapdb_diff_table_rows` | `readOnlyHint` | Paginated single-table row deltas (`limit <= 50`) |
| `snapdb_rewind_preview` | `readOnlyHint` | Check connection blockers and preview reverted changes |
| `snapdb_rewind_execute` | `destructiveHint` | Execute crash-safe controlled rewind |
| `snapdb_run_ephemeral` | `idempotentHint: false` | Run a command in a disposable branch with optional destructive guardrails |

Exposed read-only MCP resources: `snapdb://active`, `snapdb://schema/current`, `snapdb://snapshots`.

</details>

---

## CLI Reference

<details>
<summary><strong>All Commands</strong></summary>

| Command | Purpose |
| :--- | :--- |
| `snapdb init [--source <ref>] [--env-file <path>] [--agent]` | Initialize repository, probe CoW, capture `base` snapshot, install hook |
| `snapdb run [--auto-rewind\|--ephemeral] [--fail-on-destructive] -- <cmd>` | Run any command with isolated DB env injected |
| `snapdb branch <name> [--from <ref>\|--from-worktree <path>]` / `branch delete <name>` | Fork or delete an isolated DB branch |
| `snapdb switch <name>` | Atomically bind active worktree to `<name>` |
| `snapdb status [--verify]` / `snapdb list` / `snapdb log` | Inspect active binding, branches, disk usage, and checkpoint timeline |
| `snapdb diff [base] [target]` | DDL + bounded keyset PK row diff (`--json`, `--markdown`, `--sql`, `--fail-on-destructive`) |
| `snapdb snapshot [label]` / `snapshot delete <id>` / `rewind [label] [--force]` | Capture/delete checkpoints and perform crash-safe rollback |
| `snapdb reset [--force]` / `snapdb refresh-base [--reseed]` / `snapdb promote` | Reset branch, refresh/reseed base from `.snapdb.toml`, or promote branch to `main` |
| `snapdb prune [--all]` / `snapdb gc` / `snapdb recover` | Prune stale worktrees & deleted Git branches / GC expired auto-snapshots / recover interrupted ops |
| `snapdb env [--format sh\|powershell\|dotenv\|json]` | Emit shell-ready DB connection variables for the active branch |
| `snapdb hook install` | Install or repair the idempotent `post-checkout` Git hook |
| `snapdb mcp [--repo <path>]` | Start the zero-network stdio MCP server |
| `snapdb export --output <file.snap> --policy <yaml> [--encrypt]` / `import <file.snap>` | Export/import anonymized, optionally encrypted, `BLAKE3`-verified SQLite/Postgres `.snap` bundles |
| `snapdb proxy [--port 54320] [--upstream 127.0.0.1:5432]` | Opt-in loopback TCP router with Postgres `StartupMessage` rewriting |
| `snapdb ci run --workers <n> -- <cmd>` | Mint isolated ephemeral DB branches per parallel CI worker |
| `snapdb ui` | Interactive `ratatui` branch, snapshot, and diff viewer |
| `snapdb doctor [--fix]` | Self-healing repository, CoW, hook, and active DB diagnostics |
| `snapdb completions <bash\|zsh\|fish\|powershell>` | Generate shell completion scripts |

</details>

<details>
<summary><strong>Deterministic Exit Codes (<code>0</code>–<code>6</code>)</strong></summary>

| Code | Meaning |
| :--- | :--- |
| `0` | Success |
| `1` | Runtime, I/O, or database engine error |
| `2` | Invalid usage, missing config, or non-TTY interactive refusal |
| `3` | Active database connections or open file handles blocking swap |
| `4` | Safety guardrail refused non-localhost/remote database host |
| `5` | Incomplete `op_journal` crash state detected (run `snapdb recover`) |
| `6` | Diff guardrail assertion failed (`--fail-on-destructive` / `--fail-on-schema-drift`) |

</details>

<details>
<summary><strong>Architecture &amp; Internals</strong></summary>

- **Shared Storage & Worktree Keying:** Anchors catalog state (`meta.db`), advisory cross-process locks (`snapdb.lock`), and branch storage inside `<git-common-dir>/snapdb/`, keying worktrees by canonical path (`wt_<12hex>`).
- **OS Copy-on-Write:** Uses `clonefile` (APFS), `FICLONE` (Btrfs/XFS/ZFS), `FSCTL_DUPLICATE_EXTENTS_TO_FILE` (Windows ReFS Dev Drive), and atomic copy fallback (`ext4`/NTFS).
- **Crash-Safe State Machine:** 7-state SQLite WAL `op_journal`, pre-rewind preservation, open-handle/connection preflight checks (including Windows Restart Manager), and deterministic `snapdb recover`.
- **Portable Bundles:** YAML-driven PII scrubbing + secondary regex scan, `zstd` compression, and `BLAKE3` verification.

```mermaid
flowchart TB
    CLI["snapdb-cli / snapdb-mcp / snapdb-tui"] --> CORE["snapdb-core (Git, meta.db, op_journal, rewind, run, ci)"]
    PRX["snapdb-proxy (127.0.0.1 TCP + PG StartupMessage)"] -.-> CORE
    CORE --> DIFF["snapdb-diff (DDL IR + keyset PK merge-join + guardrails)"]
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

</details>

---

## Guides & GitHub Action

- **Framework & Agent Guides:** [Prisma & Drizzle](docs/guides/prisma-drizzle.md) · [Python (Alembic / Django)](docs/guides/python-alembic-django.md) · [Ruby on Rails](docs/guides/rails-activerecord.md) · [Parallel AI Coding Agents](docs/guides/parallel-coding-agents.md) · [Benchmarks](docs/benchmarks.md)

Add automated PR migration guardrails + sticky schema/row diff comments to any repository with [`action.yml`](action.yml):

```yaml
- uses: flexs2n/SnapDB@v1
  with:
    source: dev.db
    command: npx prisma migrate deploy
    fail-on-destructive: "true"
```

---

## Security & Local-First Guarantees

- **Strict Localhost Guardrail:** Refuses any non-loopback network host (including query `host`/`hostaddr`, `PGHOST`, and libpq key=value strings) with exit code `4`.
- **Zero Credential Persistence:** Passwords are never written to `config.toml`, `meta.db`, `--json`, or `.snap` bundles; transient credentials are wrapped in `zeroize::Zeroizing<String>`.
- **Zero Telemetry & Zero Cloud:** No accounts, no outbound HTTP requests, no embedded LLM calls.

See [SECURITY.md](SECURITY.md) for vulnerability reporting, [CONTRIBUTING.md](CONTRIBUTING.md) for development guidelines, [docs/benchmarks.md](docs/benchmarks.md) for performance numbers, and [CHANGELOG.md](CHANGELOG.md) for release notes.

Licensed under the [MIT License](LICENSE).
