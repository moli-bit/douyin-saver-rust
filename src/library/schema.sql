CREATE TABLE IF NOT EXISTS works (
    id TEXT PRIMARY KEY, author TEXT NOT NULL, description TEXT NOT NULL,
    url TEXT NOT NULL, path TEXT NOT NULL, sizes TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT, work_id TEXT NOT NULL, title TEXT NOT NULL,
    author TEXT NOT NULL, description TEXT NOT NULL, url TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('done','error','cancel')), message TEXT NOT NULL,
    finished_at TEXT NOT NULL, path TEXT NOT NULL, sizes TEXT
);
CREATE INDEX IF NOT EXISTS tasks_finished ON tasks(finished_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS tasks_failed ON tasks(work_id, id) WHERE state='error';
CREATE INDEX IF NOT EXISTS tasks_saved ON tasks(work_id, path) WHERE state='done';
CREATE TABLE IF NOT EXISTS task_resolution (
    task_id INTEGER PRIMARY KEY REFERENCES tasks(id), resolution TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS downloaded_urls (
    url TEXT PRIMARY KEY, work_id TEXT NOT NULL REFERENCES works(id)
);
CREATE INDEX IF NOT EXISTS urls_work ON downloaded_urls(work_id);
CREATE TABLE IF NOT EXISTS author_folders (
    uid TEXT PRIMARY KEY, nickname TEXT NOT NULL, folder TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS work_authors (
    work_id TEXT PRIMARY KEY REFERENCES works(id), uid TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS work_social (
    work_id TEXT PRIMARY KEY, likes INTEGER, comments INTEGER,
    favorites INTEGER, shares INTEGER,
    liked INTEGER NOT NULL DEFAULT 0, favorited INTEGER NOT NULL DEFAULT 0,
    avatar_url TEXT NOT NULL DEFAULT '', avatar BLOB,
    updated_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS work_comments (
    batch_id INTEGER PRIMARY KEY AUTOINCREMENT,
    work_id TEXT NOT NULL UNIQUE, comments_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS comment_avatars (
    batch_id INTEGER NOT NULL REFERENCES work_comments(batch_id) ON DELETE CASCADE,
    url TEXT NOT NULL, image BLOB NOT NULL,
    PRIMARY KEY (batch_id, url)
);
CREATE TABLE IF NOT EXISTS legacy_task_folders (
    task_id INTEGER PRIMARY KEY REFERENCES tasks(id), uid TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS covers (
    path TEXT PRIMARY KEY, stamp TEXT NOT NULL, image BLOB NOT NULL
);
