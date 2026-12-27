use std::env;
use std::path::Path;
use std::process::Command as StdCommand;

use tokio::process::Command;
use url::Url;

use crate::rewrite_dsn_host_port;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PgToolInvocation {
    Host { tool: String },
    Docker { container: String, tool: String },
}

pub fn resolve_pg_tool(tool: &str, dsn: &str) -> PgToolInvocation {
    if binary_exists_on_path(tool) {
        return PgToolInvocation::Host {
            tool: tool.to_string(),
        };
    }

    let port = extract_dsn_port(dsn).unwrap_or(5432);
    if let Some(container) = discover_docker_postgres_container(port) {
        return PgToolInvocation::Docker {
            container,
            tool: tool.to_string(),
        };
    }

    PgToolInvocation::Host {
        tool: tool.to_string(),
    }
}

pub fn build_pg_command(tool: &str, dsn: &str, extra_args: &[&str]) -> Command {
    match resolve_pg_tool(tool, dsn) {
        PgToolInvocation::Host { tool } => {
            let mut cmd = Command::new(tool);
            cmd.args(extra_args).args(["--dbname", dsn]);
            cmd
        }
        PgToolInvocation::Docker { container, tool } => {
            let container_dsn =
                rewrite_dsn_host_port(dsn, "127.0.0.1", 5432).unwrap_or_else(|_| dsn.to_string());
            let mut cmd = Command::new("docker");
            cmd.args(["exec", "-i", &container, &tool])
                .args(extra_args)
                .args(["--dbname", &container_dsn]);
            cmd
        }
    }
}

fn binary_exists_on_path(binary: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    let candidate_names: Vec<String> = if cfg!(windows) {
        vec![binary.to_string(), format!("{binary}.exe")]
    } else {
        vec![binary.to_string()]
    };

    for dir in env::split_paths(&path_var) {
        for name in &candidate_names {
            let full = dir.join(name);
            if full.is_file() {
                return true;
            }
        }
    }
    Path::new(binary).is_file()
}

fn extract_dsn_port(dsn: &str) -> Option<u16> {
    Url::parse(dsn).ok()?.port()
}

fn discover_docker_postgres_container(target_port: u16) -> Option<String> {
    let out = StdCommand::new("docker")
        .args([
            "ps",
            "--filter",
            "status=running",
            "--format",
            "{{.ID}}\t{{.Image}}\t{{.Ports}}",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    select_postgres_container(&stdout, target_port)
}

pub(crate) fn select_postgres_container(
    docker_ps_output: &str,
    target_port: u16,
) -> Option<String> {
    let port_needle = format!(":{target_port}->");
    let mut fallback: Option<String> = None;

    for line in docker_ps_output.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(id) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let image = parts.next().unwrap_or("").to_ascii_lowercase();
        let ports = parts.next().unwrap_or("");
        if !image.contains("postgres") && !image.contains("pgvector") && !image.contains("postgis")
        {
            continue;
        }
        if ports.contains(&port_needle) {
            return Some(id.to_string());
        }
        if fallback.is_none() {
            fallback = Some(id.to_string());
        }
    }

    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_matching_postgres_container_by_published_port() {
        let sample = "\
aaa111\tredis:7\t0.0.0.0:6379->6379/tcp
bbb222\tpostgres:17\t127.0.0.1:5432->5432/tcp
ccc333\tpgvector/pgvector:pg18\t127.0.0.1:5439->5432/tcp
";
        assert_eq!(
            select_postgres_container(sample, 5439).as_deref(),
            Some("ccc333")
        );
        assert_eq!(
            select_postgres_container(sample, 5432).as_deref(),
            Some("bbb222")
        );
        assert_eq!(
            select_postgres_container(sample, 5444).as_deref(),
            Some("bbb222")
        );
    }
}
