Output docs/demo.gif
Set Shell "bash"
Set FontSize 16
Set Width 1050
Set Height 580
Set Padding 20
Set Theme "Catppuccin Mocha"
Set TypingSpeed 35ms

Hide
Type "export PS1='$ '" Enter
Type "chmod -R u+w /tmp/snapdb-demo 2>/dev/null || true; rm -rf /tmp/snapdb-demo && mkdir -p /tmp/snapdb-demo/app/migrations && cd /tmp/snapdb-demo/app" Enter
Type "git init -b main && git config user.name Dev && git config user.email dev@local" Enter
Type `sqlite3 dev.db "CREATE TABLE users(id INTEGER PRIMARY KEY, email TEXT NOT NULL); INSERT INTO users VALUES (1,'alice@acme.com'),(2,'bob@acme.com');"` Enter
Type `printf 'DROP TABLE users;\n' > migrations/001_bad.sql` Enter
Type `printf "ALTER TABLE users ADD COLUMN plan TEXT DEFAULT 'free';\nUPDATE users SET plan = 'pro' WHERE id = 1;\n" > migrations/002_add_plan.sql` Enter
Type "echo '# demo' > README.md && git add . && git commit -m 'init'" Enter
Sleep 1s
Type "clear" Enter
Sleep 500ms
Show

Type "# 1. Initialize SnapDB in an existing repo" Enter
Type "snapdb init --source dev.db --agent --env-file .env.local" Enter
Sleep 2s

Type "# 2. Create a parallel Git worktree -> gets its own isolated DB automatically" Enter
Type "git worktree add ../wt-billing -b feat/billing && cd ../wt-billing" Enter
Sleep 2s
Type "snapdb status --verify" Enter
Sleep 2s

Type "# 3. Dry-run a risky migration in a disposable branch (catches DROP TABLE!)" Enter
Type `snapdb run --ephemeral --fail-on-destructive -- sh -c 'sqlite3 "$DATABASE_PATH" < migrations/001_bad.sql'` Enter
Sleep 3s

Type "# 4. Apply a safe migration and inspect schema + row diffs" Enter
Type "snapdb snapshot pre-migrate" Enter
Sleep 1.5s
Type `snapdb run -- sh -c 'sqlite3 "$DATABASE_PATH" < migrations/002_add_plan.sql'` Enter
Sleep 1.5s
Type "snapdb diff" Enter
Sleep 3s

Type "# 5. Instant crash-safe rewind" Enter
Type "snapdb rewind pre-migrate" Enter
Sleep 2.5s
