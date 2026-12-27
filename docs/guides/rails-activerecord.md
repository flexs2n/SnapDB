# SnapDB with Ruby on Rails (ActiveRecord)

Give every Rails feature branch and `git worktree` its own isolated SQLite or PostgreSQL database with one-command migration guardrails and instant rollback.

## 1. Configure `config/database.yml`

Read `DATABASE_URL` (PostgreSQL) or `DATABASE_PATH` (SQLite) in your `development` stanza:

```yaml
development:
  adapter: postgresql
  url: <%= ENV.fetch("DATABASE_URL") %>
```

## 2. Team Manifest (`.snapdb.toml`)

```toml
engine = "postgres"
env_file = ".env.development.local"
migration_paths = ["db/migrate"]
seed_cmd = ["bin/rails", "db:seed"]
```

## 3. Initialize & Run Migrations Safely

```bash
snapdb init --agent --env-file .env.development.local --proxy

# Dry-run pending ActiveRecord migrations without touching your branch
snapdb run --ephemeral --fail-on-destructive -- bin/rails db:migrate

# Checkpoint and migrate live with auto-rewind on failure
snapdb snapshot pre-migrate
snapdb run --auto-rewind -- bin/rails db:migrate

# Review schema + sample row changes
snapdb diff

# Instant crash-safe rollback
snapdb rewind pre-migrate
```

## 4. Handling Active Connections (`bin/dev` / Puma / Sidekiq)

- **Zero disconnects:** Keep `snapdb proxy` running so Puma/Sidekiq reconnect seamlessly across branch switches.
- **One-off quiesce:** Pass `--quiesce` on `snapdb snapshot --quiesce` or `snapdb branch feat/x --from main --quiesce` to terminate active connections cleanly (with automatic streaming `pg_dump | psql` fallback if a pool reconnects mid-clone).
