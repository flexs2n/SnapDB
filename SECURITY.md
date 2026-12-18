# Security Policy

## Local-First Trust Model

SnapDB is strictly a local development and CI tool:
- Network database adapters reject any non-loopback host (`localhost`, `127.0.0.1`, `::1`, or Unix socket) with exit code `4`.
- `snapdb proxy` binds exclusively to `127.0.0.1` and refuses non-loopback upstream addresses.
- `snapdb mcp` communicates strictly over process `stdin`/`stdout` with zero network listeners.
- Credentials are never persisted to `config.toml`, `meta.db`, or `.snap` archives and are zeroized in memory on drop.
- `.snap` bundle exports require an explicit anonymization policy (`--policy`) or explicit `--no-anonymize` acknowledgement and verify `BLAKE3` digests on import.

## Reporting a Vulnerability

Please do not open public issues for security vulnerabilities. Report vulnerabilities privately via GitHub Security Advisories in this repository with:
- Affected crate, command, and OS/filesystem
- Minimal reproduction steps
- Expected vs. actual security boundary behavior

We will acknowledge reports within 48 hours and coordinate a fix and disclosure timeline.
