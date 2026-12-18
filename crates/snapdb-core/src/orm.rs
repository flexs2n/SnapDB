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
        (
            "prisma",
            "prisma/schema.prisma",
            "npx prisma migrate dev",
        ),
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
