# Contributing to SnapDB

Thank you for contributing to SnapDB.

## Development Setup

- **Rust Toolchain:** Rust 1.98+ (Edition 2024)
- **Git:** 2.30+ (for `git worktree` integration tests)

### Running Tests

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Optional Live PostgreSQL Tests

```bash
SNAPDB_TEST_PG_URL="postgres://postgres:postgres@127.0.0.1:5432/postgres" \
  cargo test -p snapdb-engine-postgres -- --nocapture
```

## Engineering Standards

1. **Engine Consistency First:** Never copy live database files without engine-native consistency guarantees.
2. **Localhost-Only Safety:** Every network engine adapter must enforce `snapdb_engine::validate_local_dsn`.
3. **Clean, Focused Code:** Keep functions small, single-responsibility, and free of redundant comments.
4. **Test Real Behavior:** Prefer real temporary Git repositories, real SQLite/Postgres databases, and property tests (`proptest`) over mocked SQL drivers.
5. **Iterative Commits:** Keep commits scoped to a single logical change with clear imperative messages.
