# SnapDB with Prisma & Drizzle (Node.js / TypeScript)

Isolate local SQLite and PostgreSQL databases across Git branches and parallel `git worktree`s while keeping `npx prisma migrate dev` and `drizzle-kit` fast and safe.

## 1. Optional Team Manifest (`.snapdb.toml`)

Commit a non-secret `.snapdb.toml` at your repo root so every teammate gets identical defaults:

```toml
engine = "postgres"
env_file = ".env.local"
proxy_port = 54320
migration_paths = ["prisma/migrations", "prisma/schema.prisma"]
seed_cmd = ["npx", "prisma", "db", "seed"]
```

For SQLite Prisma repos, SnapDB automatically preserves the `file:` URL scheme required by `schema.prisma`.

## 2. Initialize

### SQLite (Prisma / Drizzle)

```bash
snapdb init --agent --env-file .env.local
```

### PostgreSQL (with Zero-Disconnect Proxy)

```bash
# Ensure DATABASE_URL points to your local Postgres instance
snapdb init --agent --env-file .env.local --proxy

# In a terminal tab, keep the loopback router running (zero disconnects on branch switch)
snapdb proxy
```

## 3. Daily Migration Workflow

```bash
# Dry-run a migration in a throwaway branch — fails with exit code 6 if a table/column is dropped
snapdb run --ephemeral --fail-on-destructive -- npx prisma migrate deploy

# Apply live with automatic checkpoint + rollback if the command fails
snapdb snapshot pre-migrate
snapdb run --auto-rewind -- npx prisma migrate dev --name add_billing_plan

# Inspect schema + bounded row diff before pushing
snapdb diff --markdown
```

## 4. Parallel Git Worktrees

```bash
git worktree add ../wt-billing -b feat/billing
cd ../wt-billing
snapdb status --verify
```

The new worktree automatically receives its own isolated DB branch and synced `.env.local` block without touching `main`.

## 5. Refreshing Base After Pulling New Migrations

```bash
git checkout main && git pull
snapdb refresh-base --reseed
```
