# Running Parallel AI Coding Agents with SnapDB

Run 3–6 autonomous coding agents (Claude Code, Cursor, Codex CLI, Gemini CLI) in sibling `git worktree`s without database collisions, broken migrations, or accidental table drops.

## 1. Bootstrap Once (`snapdb init --agent`)

```bash
snapdb init --agent --env-file .env.local
```

This creates:
- Shared catalog + cross-process lock (`<git-common-dir>/snapdb/meta.db` and `snapdb.lock`).
- An immutable `base` snapshot and automatic `post-checkout` hook.
- `AGENTS.md` with SnapDB workflow rules and `.mcp.json` pointing to `snapdb mcp --repo .`.

## 2. Spawn Isolated Agent Worktrees

```bash
git worktree add ../wt-auth -b feat/auth
git worktree add ../wt-billing -b feat/billing
git worktree add ../wt-search -b feat/search
```

Every worktree automatically binds to its own isolated database branch (`feat/auth`, `feat/billing`, `feat/search`). Agents can run destructive schema experiments, seed tests, and rewind checkpoints concurrently without stepping on each other or touching `main`.

## 3. Recommended Agent Safety Loop

1. **Before running any migration or destructive script:**
   - Via MCP: call `snapdb_snapshot_create` or `snapdb_run_ephemeral` with `fail_on_destructive: true`.
   - Via CLI: `snapdb run --ephemeral --fail-on-destructive --json -- <migration-cmd>`.
2. **Inspect changes concisely without overflowing context:**
   - Call `snapdb_diff_summary` first (DDL + per-table row counts only).
   - Drill down with `snapdb_diff_table_rows` (`limit <= 50`) only on tables that changed.
3. **Preview before rewinding:**
   - Call `snapdb_rewind_preview` to check active connections and preview reverted rows.
   - Call `snapdb_rewind_execute` to roll back cleanly.

## 4. Machine-Readable Contract

Every CLI subcommand supports `--json` with deterministic exit codes:

| Exit Code | Meaning for Agent |
| :---: | :--- |
| `0` | Success |
| `3` | Active connections blocking swap — inspect `error.blockers`, stop app or retry with `--quiesce`/`--force` |
| `4` | Safety guardrail refused non-localhost DB host — never bypass |
| `5` | Incomplete crash journal — run `snapdb recover` |
| `6` | Destructive migration or delete threshold blocked — inspect `error.violations` and fix migration |
