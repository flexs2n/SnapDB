use url::Url;

use crate::EngineError;

pub fn validate_local_dsn(dsn: &str) -> Result<(), EngineError> {
    let trimmed = dsn.trim();
    if !trimmed.contains("://") {
        return validate_non_url_dsn(trimmed);
    }

    let parsed = Url::parse(trimmed)
        .map_err(|err| EngineError::InvalidConfig(format!("invalid database url: {err}")))?;

    match parsed.scheme() {
        "sqlite" | "file" => Ok(()),
        "postgres" | "postgresql" => validate_network_host(&parsed, true),
        "mysql" | "mariadb" => validate_network_host(&parsed, false),
        scheme => Err(EngineError::InvalidConfig(format!(
            "unsupported database scheme: {scheme}"
        ))),
    }
}

fn validate_non_url_dsn(dsn: &str) -> Result<(), EngineError> {
    if !dsn.contains('=') {
        return Ok(());
    }
    let pairs = parse_kv_dsn(dsn);
    let mut saw_host = false;
    for (key, value) in &pairs {
        let lower = key.to_ascii_lowercase();
        if lower == "host" {
            saw_host = true;
            validate_host_list(value, true)?;
        } else if lower == "hostaddr" {
            saw_host = true;
            validate_host_list(value, false)?;
        }
    }
    if !saw_host && pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("dbname")) {
        validate_pg_env_hosts()?;
    }
    Ok(())
}

fn validate_network_host(parsed: &Url, is_postgres: bool) -> Result<(), EngineError> {
    let mut saw_host = false;

    if let Some(host) = parsed.host_str()
        && !host.is_empty()
    {
        saw_host = true;
        if !is_loopback_host(host) {
            return Err(EngineError::RemoteHostRefused(host.to_string()));
        }
    }

    for (key, value) in parsed.query_pairs() {
        let lower = key.to_ascii_lowercase();
        if lower == "host" && !value.is_empty() {
            saw_host = true;
            validate_host_list(&value, true)?;
        } else if lower == "hostaddr" && !value.is_empty() {
            saw_host = true;
            validate_host_list(&value, false)?;
        }
    }

    if !saw_host && is_postgres {
        validate_pg_env_hosts()?;
    }

    Ok(())
}

fn validate_pg_env_hosts() -> Result<(), EngineError> {
    if let Ok(pghost) = std::env::var("PGHOST")
        && !pghost.trim().is_empty()
    {
        validate_host_list(&pghost, true)?;
    }
    if let Ok(pghostaddr) = std::env::var("PGHOSTADDR")
        && !pghostaddr.trim().is_empty()
    {
        validate_host_list(&pghostaddr, false)?;
    }
    Ok(())
}

fn validate_host_list(raw: &str, allow_unix_socket: bool) -> Result<(), EngineError> {
    for entry in raw.split(',') {
        let host = entry.trim();
        if host.is_empty() {
            continue;
        }
        if allow_unix_socket && host.starts_with('/') {
            continue;
        }
        if !is_loopback_host(host) {
            return Err(EngineError::RemoteHostRefused(host.to_string()));
        }
    }
    Ok(())
}

fn parse_kv_dsn(input: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut chars = input.chars().peekable();
    while chars.peek().is_some() {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c.is_whitespace() {
                break;
            }
            key.push(c);
            chars.next();
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek() != Some(&'=') {
            while chars.peek().is_some_and(|c| !c.is_whitespace()) {
                chars.next();
            }
            continue;
        }
        chars.next();
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut val = String::new();
        if chars.peek() == Some(&'\'') {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(escaped) = chars.next() {
                        val.push(escaped);
                    }
                } else if c == '\'' {
                    break;
                } else {
                    val.push(c);
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                val.push(c);
                chars.next();
            }
        }
        if !key.is_empty() {
            pairs.push((key, val));
        }
    }
    pairs
}

fn is_loopback_host(host: &str) -> bool {
    let normalized = host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    matches!(normalized.as_str(), "localhost" | "127.0.0.1" | "::1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_local_file_and_loopback_postgres_dsns() {
        assert!(validate_local_dsn("dev.sqlite").is_ok());
        assert!(validate_local_dsn("sqlite:///tmp/app.db").is_ok());
        assert!(validate_local_dsn("postgres://user:pass@localhost:5432/app").is_ok());
        assert!(validate_local_dsn("postgresql://127.0.0.1:5432/app").is_ok());
        assert!(validate_local_dsn("postgres://[::1]:5432/app").is_ok());
        assert!(validate_local_dsn("postgres:///app?host=/var/run/postgresql").is_ok());
        assert!(validate_local_dsn("host=127.0.0.1 dbname=app").is_ok());
    }

    #[test]
    fn rejects_remote_postgres_hosts_and_bypasses() {
        let cases = [
            "postgres://user:pass@prod.db.internal:5432/app",
            "postgres:///app?host=10.0.1.50",
            "postgres://127.0.0.1:5432/app?host=prod.rds.amazonaws.com",
            "postgres://127.0.0.1:5432/app?hostaddr=10.0.0.5",
            "postgres:///app?host=/tmp,prod.rds.amazonaws.com",
            "host=prod.db dbname=app",
            "dbname=app host='10.0.0.2'",
            "hostaddr=192.168.1.50 dbname=app",
        ];
        for dsn in cases {
            let err = validate_local_dsn(dsn).expect_err(&format!("must reject {dsn}"));
            assert!(
                matches!(err, EngineError::RemoteHostRefused(_)),
                "unexpected error for {dsn}: {err:?}"
            );
        }
    }
}
