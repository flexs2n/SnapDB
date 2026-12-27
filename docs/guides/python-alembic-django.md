# SnapDB with Python (Alembic, SQLAlchemy & Django)

Run Alembic or Django migrations and `pytest` suites against isolated, instant-rewind local databases without polluting your main development database.

## 1. Team Manifest (`.snapdb.toml`)

```toml
engine = "postgres"
env_file = ".env"
migration_paths = ["alembic/versions"]
seed_cmd = ["python", "scripts/seed.py"]
```

## 2. Initialize

```bash
# SQLite
snapdb init --source db.sqlite3 --agent --env-file .env

# PostgreSQL (local or Docker Compose)
snapdb init --agent --env-file .env --proxy
```

## 3. Safe Migration & Test Loops

```bash
# Dry-run Alembic upgrade in a disposable clone and block destructive DDL
snapdb run --ephemeral --fail-on-destructive -- alembic upgrade head

# Run pytest with automatic rollback on failure
snapdb run --auto-rewind -- pytest

# Run Django migrations against an isolated worktree DB
snapdb run --auto-rewind -- python manage.py migrate

# Inspect exact DDL + row deltas
snapdb diff --markdown
```

## 4. Parallel Test Workers in CI

Spin up N isolated DB clones in parallel (each worker receives `SNAPDB_CI_WORKER_ID` and its own `DATABASE_URL`/`DATABASE_PATH`):

```bash
snapdb ci run --workers 4 -- pytest -q
```

## 5. Sharing Anonymized Bug Repros

```bash
export SNAPDB_BUNDLE_PASSPHRASE="team-shared-secret"
snapdb export --output bug-482.snap --policy snapdb.anonymize.yaml --encrypt
```

A teammate reproduces the exact state locally in one command:

```bash
export SNAPDB_BUNDLE_PASSPHRASE="team-shared-secret"
snapdb import bug-482.snap --branch bug-482
```
