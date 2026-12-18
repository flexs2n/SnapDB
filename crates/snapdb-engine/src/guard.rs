use url::Url;

use crate::EngineError;

pub fn validate_local_dsn(dsn: &str) -> Result<(), EngineError> {
    let trimmed = dsn.trim();
    if !trimmed.contains("://") {
        return Ok(());
    }

    let parsed = Url::parse(trimmed)
        .map_err(|err| EngineError::InvalidConfig(format!("invalid database url: {err}")))?;

    match parsed.scheme() {
        "sqlite" | "file" => Ok(()),
        "postgres" | "postgresql" | "mysql" | "mariadb" => validate_network_host(&parsed),
        scheme => Err(EngineError::InvalidConfig(format!(
            "unsupported database scheme: {scheme}"
        ))),
    }
}

fn validate_network_host(parsed: &Url) -> Result<(), EngineError> {
    if let Some(host) = parsed.host_str() {
        if is_loopback_host(host) {
            return Ok(());
        }
        return Err(EngineError::RemoteHostRefused(host.to_string()));
    }

    for (key, value) in parsed.query_pairs() {
        if key == "host" && !value.is_empty() {
            if value.starts_with('/') || is_loopback_host(&value) {
                return Ok(());
            }
            return Err(EngineError::RemoteHostRefused(value.into_owned()));
        }
    }

    Ok(())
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
    }

    #[test]
    fn rejects_remote_postgres_hosts() {
        let err = validate_local_dsn("postgres://user:pass@prod.db.internal:5432/app")
            .expect_err("must reject remote host");
        assert!(matches!(err, EngineError::RemoteHostRefused(_)));

        let err_query = validate_local_dsn("postgres:///app?host=10.0.1.50")
            .expect_err("must reject remote query host");
        assert!(matches!(err_query, EngineError::RemoteHostRefused(_)));
    }
}
