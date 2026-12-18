use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedOrm {
    pub name: String,
    pub config_path: String,
    pub migrate_command: String,
}

pub fn detect_orms(worktree_root: &Path) -> Vec<DetectedOrm> {
    let candidates = [
        ("prisma", "prisma/schema.prisma", "npx prisma migrate dev"),
        ("drizzle", "drizzle.config.ts", "npx drizzle-kit push"),
        ("drizzle", "drizzle.config.js", "npx drizzle-kit push"),
        ("alembic", "alembic.ini", "alembic upgrade head"),
        ("rails", "config/database.yml", "bin/rails db:migrate"),
        ("django", "manage.py", "python manage.py migrate"),
        ("atlas", "atlas.hcl", "atlas migrate apply"),
        ("goose", "db/migrations", "goose up"),
    ];

    let mut found = Vec::new();
    for (name, rel_path, cmd) in candidates {
        if worktree_root.join(rel_path).exists()
            && !found.iter().any(|o: &DetectedOrm| o.name == name)
        {
            found.push(DetectedOrm {
                name: name.to_string(),
                config_path: rel_path.to_string(),
                migrate_command: cmd.to_string(),
            });
        }
    }
    found
}

pub fn discover_orm_database_source(
    worktree_root: &Path,
) -> Option<(String, String, String, Option<String>)> {
    if let Some(found) = parse_prisma_source(worktree_root) {
        return Some(found);
    }
    if let Some(found) = parse_rails_source(worktree_root) {
        return Some(found);
    }
    if let Some(found) = parse_drizzle_source(worktree_root) {
        return Some(found);
    }
    None
}

fn parse_prisma_source(root: &Path) -> Option<(String, String, String, Option<String>)> {
    let schema_path = root.join("prisma/schema.prisma");
    let content = fs::read_to_string(&schema_path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("url") && trimmed.contains('=') {
            let rhs = trimmed.split_once('=')?.1.trim().trim_matches('"');
            if let Some(rel) = rhs.strip_prefix("file:") {
                let resolved = root.join("prisma").join(rel);
                if resolved.exists() {
                    return Some((
                        "sqlite".to_string(),
                        resolved.to_string_lossy().into_owned(),
                        "DATABASE_URL".to_string(),
                        Some("file:".to_string()),
                    ));
                }
            }
        }
    }
    None
}

fn parse_rails_source(root: &Path) -> Option<(String, String, String, Option<String>)> {
    let yml_path = root.join("config/database.yml");
    let content = fs::read_to_string(&yml_path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("database:") {
            let candidate = rest.trim().trim_matches('"').trim_matches('\'');
            if candidate.ends_with(".sqlite3")
                || candidate.ends_with(".sqlite")
                || candidate.ends_with(".db")
            {
                let resolved = root.join(candidate);
                if resolved.exists() {
                    return Some((
                        "sqlite".to_string(),
                        resolved.to_string_lossy().into_owned(),
                        "DATABASE_PATH".to_string(),
                        None,
                    ));
                }
            }
        }
    }
    None
}

fn parse_drizzle_source(root: &Path) -> Option<(String, String, String, Option<String>)> {
    for rel in ["drizzle.config.ts", "drizzle.config.js"] {
        let Ok(content) = fs::read_to_string(root.join(rel)) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("url:") {
                let rhs = trimmed
                    .strip_prefix("url:")?
                    .trim()
                    .trim_end_matches(',')
                    .trim_matches('"')
                    .trim_matches('\'');
                let scheme = rhs.starts_with("file:").then(|| "file:".to_string());
                let stripped = rhs.strip_prefix("file:").unwrap_or(rhs);
                let resolved = root.join(stripped);
                if resolved.exists() {
                    return Some((
                        "sqlite".to_string(),
                        resolved.to_string_lossy().into_owned(),
                        "DATABASE_URL".to_string(),
                        scheme,
                    ));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn discovers_sqlite_path_from_prisma_and_rails_configs() {
        let dir = tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("prisma")).expect("mkdir");
        fs::write(dir.path().join("prisma/dev.db"), b"sqlite").expect("db");
        fs::write(
            dir.path().join("prisma/schema.prisma"),
            "datasource db {\n  provider = \"sqlite\"\n  url = \"file:./dev.db\"\n}\n",
        )
        .expect("schema");

        let (engine, path, env_var, scheme) =
            discover_orm_database_source(dir.path()).expect("prisma source");
        assert_eq!(engine, "sqlite");
        assert!(path.ends_with("dev.db"));
        assert_eq!(env_var, "DATABASE_URL");
        assert_eq!(scheme.as_deref(), Some("file:"));
    }
}
