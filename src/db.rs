use anyhow::{Context, Result};
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Book,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Video => "video",
            Kind::Book => "book",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub start: f64,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: i64,
    pub kind: Kind,
    pub path: PathBuf,
    /// Groups lectures into a course: the course folder, or the file itself for a loose video or a book.
    pub course_key: String,
    pub course: String,
    /// Folder that holds the course; notes live in `<course_dir>/notes/`.
    pub course_dir: PathBuf,
    pub title: String,
    pub ord: i64,
    pub duration: Option<f64>,
    pub chapters: Vec<Chapter>,
    pub total_pages: Option<i64>,
    /// Seconds into a video, or the 1-based page of a book.
    pub position: f64,
    pub position_ts: i64,
    pub completed_at: Option<i64>,
    pub size: i64,
    pub mtime: i64,
    pub missing: bool,
}

impl Item {
    pub fn is_done(&self) -> bool {
        self.completed_at.is_some()
    }

    /// Progress from 0 to 1, or `None` when the length is unknown.
    pub fn fraction(&self) -> Option<f64> {
        if self.is_done() {
            return Some(1.0);
        }
        let total = match self.kind {
            Kind::Video => self.duration?,
            Kind::Book => self.total_pages? as f64,
        };
        (total > 0.0).then(|| (self.position / total).clamp(0.0, 1.0))
    }

    /// The chapter the saved position falls in, as (index, chapter).
    pub fn current_chapter(&self) -> Option<(usize, &Chapter)> {
        self.chapters
            .iter()
            .enumerate()
            .rev()
            .find(|(_, c)| c.start <= self.position)
    }
}

const SCHEMA: &str = "
CREATE TABLE items (
    id           INTEGER PRIMARY KEY,
    kind         TEXT    NOT NULL,
    path         TEXT    NOT NULL UNIQUE,
    course_key   TEXT    NOT NULL,
    course       TEXT    NOT NULL,
    course_dir   TEXT    NOT NULL,
    title        TEXT    NOT NULL,
    ord          INTEGER NOT NULL,
    duration     REAL,
    chapters     TEXT,
    total_pages  INTEGER,
    position     REAL    NOT NULL DEFAULT 0,
    position_ts  INTEGER NOT NULL DEFAULT 0,
    completed_at INTEGER,
    size         INTEGER NOT NULL DEFAULT 0,
    mtime        INTEGER NOT NULL DEFAULT 0,
    missing      INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE daily (
    date    TEXT    NOT NULL,
    item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    seconds REAL    NOT NULL DEFAULT 0,
    pages   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (date, item_id)
);
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// Version 2: course deadlines and review cards.
const SCHEMA_V2: &str = "
CREATE TABLE course_plans (
    course_key TEXT PRIMARY KEY,
    deadline   TEXT NOT NULL
);
CREATE TABLE cards (
    id          INTEGER PRIMARY KEY,
    note        TEXT    NOT NULL,
    question    TEXT    NOT NULL,
    answer      TEXT    NOT NULL,
    due         TEXT    NOT NULL,
    interval    REAL    NOT NULL DEFAULT 0,
    ease        REAL    NOT NULL DEFAULT 2.5,
    reps        INTEGER NOT NULL DEFAULT 0,
    lapses      INTEGER NOT NULL DEFAULT 0,
    last_review INTEGER,
    missing     INTEGER NOT NULL DEFAULT 0,
    UNIQUE (note, question)
);
CREATE TABLE review_daily (
    date    TEXT PRIMARY KEY,
    seconds REAL    NOT NULL DEFAULT 0,
    cards   INTEGER NOT NULL DEFAULT 0
);
";

/// Version 3: custom habits. `created` is the first study day a habit counts on.
const SCHEMA_V3: &str = "
CREATE TABLE habits (
    id      INTEGER PRIMARY KEY,
    name    TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    unit    TEXT    NOT NULL,
    goal    INTEGER NOT NULL,
    created TEXT    NOT NULL
);
CREATE TABLE habit_daily (
    date     TEXT    NOT NULL,
    habit_id INTEGER NOT NULL REFERENCES habits(id) ON DELETE CASCADE,
    amount   INTEGER NOT NULL,
    PRIMARY KEY (date, habit_id)
);
";

/// Version 4: git projects. `added` is the first study day a project's goal counts on; `refs`
/// fingerprints the branch and tag tips its commits were last counted at. `project_commits` has
/// one row per commit of the user's, by author time.
const SCHEMA_V4: &str = "
CREATE TABLE projects (
    id      INTEGER PRIMARY KEY,
    path    TEXT    NOT NULL UNIQUE,
    name    TEXT    NOT NULL,
    goal    INTEGER NOT NULL,
    added   TEXT    NOT NULL,
    refs    TEXT,
    missing INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE project_commits (
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    ts         INTEGER NOT NULL,
    PRIMARY KEY (project_id, ts)
);
";

/// Version 5: holidays, days whose goals are off and that neither break nor extend a streak.
const SCHEMA_V5: &str = "
CREATE TABLE holidays (
    date TEXT PRIMARY KEY
);
";

/// Version 6: a project's first-commit hash, which survives moving the repository, and the study
/// day it was found missing, so its goal stops counting from then on. Projects that were already
/// gone count up to their last commit.
const SCHEMA_V6: &str = "
ALTER TABLE projects ADD COLUMN root TEXT;
ALTER TABLE projects ADD COLUMN gone TEXT;
UPDATE projects SET gone = COALESCE(
    (SELECT date(MAX(ts), 'unixepoch', 'localtime', '+1 day') FROM project_commits
     WHERE project_id = projects.id), added)
WHERE missing = 1;
";

/// Version 7: what was downloaded and how it went. `dir` is empty when the URL's lookup failed.
const SCHEMA_V7: &str = "
CREATE TABLE downloads (
    id         INTEGER PRIMARY KEY,
    url        TEXT    NOT NULL,
    dir        TEXT,
    title      TEXT    NOT NULL,
    course     INTEGER NOT NULL DEFAULT 0,
    status     TEXT    NOT NULL,
    error      TEXT,
    started_at INTEGER NOT NULL,
    ended_at   INTEGER
);
";

/// Version 8: day plans. Templates are reusable plans; `day_plans` holds each day's copy with
/// what happened to its blocks. `watch_log` keeps mpv watch time by the minute and `reading_log`
/// the minutes a book was open in zathura, so a block can tell what was done during it.
const SCHEMA_V8: &str = "
CREATE TABLE plan_templates (
    id         INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    start      TEXT    NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE plan_template_blocks (
    template_id INTEGER NOT NULL REFERENCES plan_templates(id) ON DELETE CASCADE,
    ord         INTEGER NOT NULL,
    kind        TEXT    NOT NULL,
    target_kind TEXT    NOT NULL,
    target_ref  TEXT    NOT NULL DEFAULT '',
    label       TEXT    NOT NULL DEFAULT '',
    minutes     INTEGER NOT NULL,
    pinned      TEXT,
    PRIMARY KEY (template_id, ord)
);
CREATE TABLE day_plans (
    date        TEXT    PRIMARY KEY,
    template_id INTEGER REFERENCES plan_templates(id) ON DELETE SET NULL,
    start       INTEGER NOT NULL
);
CREATE TABLE day_plan_blocks (
    date        TEXT    NOT NULL REFERENCES day_plans(date) ON DELETE CASCADE,
    ord         INTEGER NOT NULL,
    kind        TEXT    NOT NULL,
    target_kind TEXT    NOT NULL,
    target_ref  TEXT    NOT NULL DEFAULT '',
    label       TEXT    NOT NULL DEFAULT '',
    minutes     INTEGER NOT NULL,
    pinned      TEXT,
    extra       INTEGER NOT NULL DEFAULT 0,
    ended_at    INTEGER,
    skipped     INTEGER NOT NULL DEFAULT 0,
    picked_kind TEXT,
    picked_ref  TEXT,
    logged      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (date, ord)
);
CREATE TABLE watch_log (
    ts      INTEGER NOT NULL,
    item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    seconds REAL    NOT NULL
);
CREATE INDEX watch_log_ts ON watch_log (ts);
CREATE TABLE reading_log (
    minute  INTEGER NOT NULL,
    item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    PRIMARY KEY (minute, item_id)
);
";

/// Version 9: day plan blocks are started by hand; the timetable itself never moves.
const SCHEMA_V9: &str = "
ALTER TABLE day_plan_blocks ADD COLUMN started_at INTEGER;
";

/// Version 10: each plan template is used on the weekdays in `days`, bits from Monday (1) to
/// Sunday (64); the template that was used every day keeps all of them. A day plan block
/// remembers when it was resumed, so its time is saved from then when it ends.
const SCHEMA_V10: &str = "
ALTER TABLE plan_templates ADD COLUMN days INTEGER NOT NULL DEFAULT 0;
UPDATE plan_templates SET days = 127 WHERE is_default;
ALTER TABLE day_plan_blocks ADD COLUMN resumed_at INTEGER;
";

/// Version 11: watching a lecture while it downloads, kept until its file is in the library.
/// `lecture` is the file's path without its extension (see `download::lecture_key`).
const SCHEMA_V11: &str = "
CREATE TABLE partial_watch (
    id       INTEGER PRIMARY KEY,
    ts       INTEGER NOT NULL,
    lecture  TEXT    NOT NULL,
    pos      REAL,
    duration REAL,
    watched  REAL    NOT NULL
);
";

/// Version 12: each weekday has its own plan, repeated every week, copied from the template each
/// weekday used. The templates stay as they were, unused.
const SCHEMA_V12: &str = "
CREATE TABLE week_plans (
    weekday INTEGER PRIMARY KEY,
    start   TEXT    NOT NULL
);
CREATE TABLE week_plan_blocks (
    weekday     INTEGER NOT NULL REFERENCES week_plans(weekday) ON DELETE CASCADE,
    ord         INTEGER NOT NULL,
    kind        TEXT    NOT NULL,
    target_kind TEXT    NOT NULL,
    target_ref  TEXT    NOT NULL DEFAULT '',
    label       TEXT    NOT NULL DEFAULT '',
    minutes     INTEGER NOT NULL,
    PRIMARY KEY (weekday, ord)
);
CREATE TEMP TABLE weekday_template AS
    WITH RECURSIVE w(d) AS (SELECT 0 UNION ALL SELECT d + 1 FROM w WHERE d < 6)
    SELECT d, (SELECT MIN(id) FROM plan_templates WHERE days & (1 << d)) AS template_id FROM w;
INSERT INTO week_plans (weekday, start)
    SELECT w.d, t.start FROM weekday_template w JOIN plan_templates t ON t.id = w.template_id;
INSERT INTO week_plan_blocks (weekday, ord, kind, target_kind, target_ref, label, minutes)
    SELECT w.d, b.ord, b.kind, b.target_kind, b.target_ref, b.label, b.minutes
    FROM weekday_template w JOIN plan_template_blocks b ON b.template_id = w.template_id;
DROP TABLE weekday_template;
";

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    init(&conn)?;
    Ok(conn)
}

pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    init(&conn)?;
    Ok(conn)
}

/// Runs `f`, which reads and then writes, as one change no other process can come between: all
/// of it is saved, or nothing if it fails. Inside a transaction it just becomes part of it.
pub fn atomically<T>(conn: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    if !conn.is_autocommit() {
        return f();
    }
    // Immediate, to wait for other writers before reading rather than fail when writing.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let out = f()?;
    tx.commit()?;
    Ok(out)
}

fn init(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 1 {
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", 1)?;
    }
    if version < 2 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V2} PRAGMA user_version = 2; COMMIT;"
        ))?;
    }
    if version < 3 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V3} PRAGMA user_version = 3; COMMIT;"
        ))?;
    }
    if version < 4 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V4} PRAGMA user_version = 4; COMMIT;"
        ))?;
    }
    if version < 5 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V5} PRAGMA user_version = 5; COMMIT;"
        ))?;
    }
    if version < 6 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V6} PRAGMA user_version = 6; COMMIT;"
        ))?;
    }
    if version < 7 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V7} PRAGMA user_version = 7; COMMIT;"
        ))?;
    }
    if version < 8 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V8} PRAGMA user_version = 8; COMMIT;"
        ))?;
    }
    if version < 9 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V9} PRAGMA user_version = 9; COMMIT;"
        ))?;
    }
    if version < 10 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V10} PRAGMA user_version = 10; COMMIT;"
        ))?;
    }
    if version < 11 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V11} PRAGMA user_version = 11; COMMIT;"
        ))?;
    }
    if version < 12 {
        conn.execute_batch(&format!(
            "BEGIN; {SCHEMA_V12} PRAGMA user_version = 12; COMMIT;"
        ))?;
    }
    Ok(())
}

const ITEM_COLS: &str = "id, kind, path, course_key, course, course_dir, title, ord, duration, chapters, \
     total_pages, position, position_ts, completed_at, size, mtime, missing";

fn item_from_row(r: &Row) -> rusqlite::Result<Item> {
    let kind: String = r.get(1)?;
    let path: String = r.get(2)?;
    let course_dir: String = r.get(5)?;
    let chapters: Option<String> = r.get(9)?;
    Ok(Item {
        id: r.get(0)?,
        kind: if kind == "book" {
            Kind::Book
        } else {
            Kind::Video
        },
        path: path.into(),
        course_key: r.get(3)?,
        course: r.get(4)?,
        course_dir: course_dir.into(),
        title: r.get(6)?,
        ord: r.get(7)?,
        duration: r.get(8)?,
        chapters: chapters
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or_default(),
        total_pages: r.get(10)?,
        position: r.get(11)?,
        position_ts: r.get(12)?,
        completed_at: r.get(13)?,
        size: r.get(14)?,
        mtime: r.get(15)?,
        missing: r.get(16)?,
    })
}

pub fn items(conn: &Connection) -> Result<Vec<Item>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ITEM_COLS} FROM items ORDER BY kind, course_key, ord"
    ))?;
    let rows = stmt.query_map([], item_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn item(conn: &Connection, id: i64) -> Result<Option<Item>> {
    Ok(conn
        .query_row(
            &format!("SELECT {ITEM_COLS} FROM items WHERE id = ?1"),
            [id],
            item_from_row,
        )
        .optional()?)
}

/// What the library scanner found on disk for one file.
#[derive(Debug, Clone)]
pub struct Scanned {
    pub kind: Kind,
    pub path: String,
    pub course_key: String,
    pub course: String,
    pub course_dir: String,
    pub title: String,
    pub ord: i64,
    pub size: i64,
    pub mtime: i64,
}

/// Inserts or updates a scanned file. Returns the item id, whether it is new,
/// and whether its size or mtime changed (meaning it needs probing again).
pub fn upsert_scanned(conn: &Connection, s: &Scanned) -> Result<(i64, bool, bool)> {
    let existing: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT id, size, mtime FROM items WHERE path = ?1",
            [&s.path],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match existing {
        Some((id, size, mtime)) => {
            conn.execute(
                "UPDATE items SET course_key = ?2, course = ?3, course_dir = ?4, title = ?5, ord = ?6,
                 size = ?7, mtime = ?8, missing = 0 WHERE id = ?1",
                params![id, s.course_key, s.course, s.course_dir, s.title, s.ord, s.size, s.mtime],
            )?;
            Ok((id, false, size != s.size || mtime != s.mtime))
        }
        None => {
            conn.execute(
                "INSERT INTO items (kind, path, course_key, course, course_dir, title, ord, size, mtime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![s.kind.as_str(), s.path, s.course_key, s.course, s.course_dir, s.title, s.ord, s.size, s.mtime],
            )?;
            Ok((conn.last_insert_rowid(), true, true))
        }
    }
}

/// An item whose file turned up at a new path.
#[derive(Debug, Clone, PartialEq)]
pub struct Moved {
    pub id: i64,
    pub title: String,
}

/// Points items whose file vanished at the files that appeared with the same kind, size and
/// modified time, which is what `mv` leaves behind. Position, completion, watch history, course
/// deadlines and review cards move with them. Call before [`upsert_scanned`].
pub fn relink_moved(conn: &Connection, scanned: &[Scanned]) -> Result<Vec<Moved>> {
    let present: HashSet<&str> = scanned.iter().map(|s| s.path.as_str()).collect();
    let mut known: HashSet<String> = HashSet::new();
    let mut orphans: Vec<(i64, Item)> = Vec::new();
    for item in items(conn)? {
        let path = item.path.to_string_lossy().into_owned();
        if present.contains(path.as_str()) {
            known.insert(path);
        } else {
            orphans.push((item.id, item));
        }
    }
    let mut moved = Vec::new();
    for s in scanned {
        if known.contains(&s.path) || s.size == 0 || s.mtime == 0 {
            continue;
        }
        let same =
            |o: &&(i64, Item)| o.1.kind == s.kind && o.1.size == s.size && o.1.mtime == s.mtime;
        let candidates: Vec<&(i64, Item)> = orphans.iter().filter(same).collect();
        let pick = match candidates.as_slice() {
            [only] => Some(*only),
            many => {
                let mut titled = many.iter().filter(|o| o.1.title == s.title);
                match (titled.next(), titled.next()) {
                    (Some(one), None) => Some(*one),
                    _ => None,
                }
            }
        };
        let Some(&(id, ref old)) = pick else { continue };
        conn.execute(
            "UPDATE items SET path = ?2 WHERE id = ?1",
            params![id, s.path],
        )?;
        if old.course_key != s.course_key {
            conn.execute(
                "UPDATE OR IGNORE course_plans SET course_key = ?2 WHERE course_key = ?1",
                params![old.course_key, s.course_key],
            )?;
            for table in ["week_plan_blocks", "day_plan_blocks"] {
                conn.execute(
                    &format!(
                        "UPDATE {table} SET target_ref = ?2
                         WHERE target_kind = 'course' AND target_ref = ?1"
                    ),
                    params![old.course_key, s.course_key],
                )?;
            }
            conn.execute(
                "UPDATE day_plan_blocks SET picked_ref = ?2
                 WHERE picked_kind = 'course' AND picked_ref = ?1",
                params![old.course_key, s.course_key],
            )?;
        }
        // The note moves along with its folder, keeping its name.
        let note = |dir: &str| format!("{dir}/notes/{}.md", old.title);
        let (old_note, new_note) = (note(&old.course_dir.to_string_lossy()), note(&s.course_dir));
        if old_note != new_note {
            conn.execute(
                "UPDATE OR IGNORE cards SET note = ?2 WHERE note = ?1",
                params![old_note, new_note],
            )?;
        }
        moved.push(Moved {
            id,
            title: old.title.clone(),
        });
        known.insert(s.path.clone());
        orphans.retain(|o| o.0 != id);
    }
    Ok(moved)
}

pub fn mark_missing_except(conn: &Connection, seen: &[i64]) -> Result<()> {
    conn.execute("UPDATE items SET missing = 1", [])?;
    let mut stmt = conn.prepare("UPDATE items SET missing = 0 WHERE id = ?1")?;
    for id in seen {
        stmt.execute([id])?;
    }
    Ok(())
}

pub fn set_probe(
    conn: &Connection,
    id: i64,
    duration: Option<f64>,
    chapters: &[Chapter],
    total_pages: Option<i64>,
) -> Result<()> {
    let chapters = (!chapters.is_empty())
        .then(|| serde_json::to_string(chapters))
        .transpose()?;
    conn.execute(
        "UPDATE items SET duration = ?2, chapters = ?3, total_pages = ?4 WHERE id = ?1",
        params![id, duration, chapters, total_pages],
    )?;
    Ok(())
}

pub fn set_duration_if_unknown(conn: &Connection, id: i64, duration: f64) -> Result<()> {
    conn.execute(
        "UPDATE items SET duration = ?2 WHERE id = ?1 AND duration IS NULL",
        params![id, duration],
    )?;
    Ok(())
}

pub fn set_position(conn: &Connection, id: i64, position: f64, ts: i64) -> Result<()> {
    conn.execute(
        "UPDATE items SET position = ?2, position_ts = ?3 WHERE id = ?1",
        params![id, position, ts],
    )?;
    Ok(())
}

pub fn set_completed(conn: &Connection, id: i64, at: Option<i64>) -> Result<()> {
    conn.execute(
        "UPDATE items SET completed_at = ?2 WHERE id = ?1",
        params![id, at],
    )?;
    Ok(())
}

pub fn add_daily(
    conn: &Connection,
    date: NaiveDate,
    item_id: i64,
    seconds: f64,
    pages: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO daily (date, item_id, seconds, pages) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (date, item_id) DO UPDATE SET seconds = seconds + ?3, pages = pages + ?4",
        params![date.to_string(), item_id, seconds, pages],
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct DailyRow {
    pub date: NaiveDate,
    pub item_id: i64,
    pub seconds: f64,
    pub pages: i64,
}

pub fn daily(conn: &Connection) -> Result<Vec<DailyRow>> {
    let mut stmt = conn.prepare("SELECT date, item_id, seconds, pages FROM daily ORDER BY date")?;
    let rows = stmt.query_map([], |r| {
        let date: String = r.get(0)?;
        Ok((date, r.get(1)?, r.get(2)?, r.get(3)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (date, item_id, seconds, pages) = row?;
        if let Ok(date) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
            out.push(DailyRow {
                date,
                item_id,
                seconds,
                pages,
            });
        }
    }
    Ok(out)
}

/// Records `seconds` of a video watched up to `ts`.
pub fn log_watch(conn: &Connection, ts: i64, item_id: i64, seconds: f64) -> Result<()> {
    conn.execute(
        "INSERT INTO watch_log (ts, item_id, seconds) VALUES (?1, ?2, ?3)",
        params![ts, item_id, seconds],
    )?;
    Ok(())
}

/// Playback of a lecture that was still downloading, waiting for its file to be in the library.
#[derive(Debug, Clone, PartialEq)]
pub struct PartialWatch {
    pub id: i64,
    pub ts: i64,
    pub lecture: PathBuf,
    pub pos: Option<f64>,
    pub duration: Option<f64>,
    pub watched: f64,
}

pub fn save_partial_watch(conn: &Connection, w: &PartialWatch) -> Result<()> {
    conn.execute(
        "INSERT INTO partial_watch (ts, lecture, pos, duration, watched) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![w.ts, w.lecture.to_string_lossy(), w.pos, w.duration, w.watched],
    )?;
    Ok(())
}

/// Oldest first.
pub fn partial_watches(conn: &Connection) -> Result<Vec<PartialWatch>> {
    let mut stmt = conn.prepare(
        "SELECT id, ts, lecture, pos, duration, watched FROM partial_watch ORDER BY ts, id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(PartialWatch {
            id: r.get(0)?,
            ts: r.get(1)?,
            lecture: PathBuf::from(r.get::<_, String>(2)?),
            pos: r.get(3)?,
            duration: r.get(4)?,
            watched: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_partial_watch(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM partial_watch WHERE id = ?1", [id])?;
    Ok(())
}

/// Where watching `lecture` while it downloaded got to last.
pub fn partial_position(conn: &Connection, lecture: &Path) -> Result<Option<f64>> {
    Ok(conn
        .query_row(
            "SELECT pos FROM partial_watch WHERE lecture = ?1 AND pos IS NOT NULL
             ORDER BY ts DESC, id DESC LIMIT 1",
            [lecture.to_string_lossy()],
            |r| r.get(0),
        )
        .optional()?)
}

/// Records that a book was open during the minute holding `ts`.
pub fn log_reading(conn: &Connection, ts: i64, item_id: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO reading_log (minute, item_id) VALUES (?1, ?2)",
        params![ts.div_euclid(60), item_id],
    )?;
    Ok(())
}

pub fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

/// Sets `key` to `value` unless it already is; returns whether it changed. Two processes doing
/// this at once can't both see a change.
pub fn meta_claim(conn: &Connection, key: &str, value: &str) -> Result<bool> {
    let changed = conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value WHERE value != excluded.value",
        params![key, value],
    )?;
    Ok(changed > 0)
}

pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
        params![key, value],
    )?;
    Ok(())
}

pub fn deadlines(conn: &Connection) -> Result<HashMap<String, NaiveDate>> {
    let mut stmt = conn.prepare("SELECT course_key, deadline FROM course_plans")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = HashMap::new();
    for row in rows {
        let (key, date) = row?;
        if let Ok(date) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
            out.insert(key, date);
        }
    }
    Ok(out)
}

pub fn set_deadline(
    conn: &Connection,
    course_key: &str,
    deadline: Option<NaiveDate>,
) -> Result<()> {
    match deadline {
        Some(d) => conn.execute(
            "INSERT INTO course_plans (course_key, deadline) VALUES (?1, ?2)
             ON CONFLICT (course_key) DO UPDATE SET deadline = ?2",
            params![course_key, d.to_string()],
        )?,
        None => conn.execute(
            "DELETE FROM course_plans WHERE course_key = ?1",
            [course_key],
        )?,
    };
    Ok(())
}

pub fn holidays(conn: &Connection) -> Result<BTreeSet<NaiveDate>> {
    let mut stmt = conn.prepare("SELECT date FROM holidays")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = BTreeSet::new();
    for row in rows {
        if let Ok(date) = NaiveDate::parse_from_str(&row?, "%Y-%m-%d") {
            out.insert(date);
        }
    }
    Ok(out)
}

/// Makes `date` a holiday, or a study day again.
pub fn set_holiday(conn: &Connection, date: NaiveDate, on: bool) -> Result<()> {
    if on {
        conn.execute(
            "INSERT OR IGNORE INTO holidays (date) VALUES (?1)",
            [date.to_string()],
        )?;
    } else {
        conn.execute("DELETE FROM holidays WHERE date = ?1", [date.to_string()])?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    /// Started and not known to have ended: yt-dlp is running, or the app died under it.
    Running,
    Stopped,
    Failed,
    Finished,
}

impl DownloadStatus {
    fn as_str(self) -> &'static str {
        match self {
            DownloadStatus::Running => "running",
            DownloadStatus::Stopped => "stopped",
            DownloadStatus::Failed => "failed",
            DownloadStatus::Finished => "finished",
        }
    }
}

/// One download in the history. Stopping and resuming it stays one record.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadRecord {
    pub id: i64,
    pub url: String,
    /// `None` when the URL's lookup failed, before there was anywhere to download to.
    pub dir: Option<PathBuf>,
    pub title: String,
    /// A playlist with its own folder, rather than a single video.
    pub course: bool,
    pub status: DownloadStatus,
    pub error: Option<String>,
    /// When it ended, or started if it hasn't.
    pub at: i64,
}

/// Records a download starting, continuing its record if it never finished.
pub fn download_started(
    conn: &Connection,
    url: &str,
    dir: &Path,
    title: &str,
    course: bool,
    now: i64,
) -> Result<()> {
    let dir = dir.to_string_lossy();
    let continued = conn.execute(
        "UPDATE downloads SET title = ?3, course = ?4, status = 'running', error = NULL,
             ended_at = NULL
         WHERE id = (SELECT MAX(id) FROM downloads
                     WHERE url = ?1 AND dir = ?2 AND status != 'finished')",
        params![url, dir, title, course],
    )?;
    if continued == 0 {
        conn.execute(
            "INSERT INTO downloads (url, dir, title, course, status, started_at)
             VALUES (?1, ?2, ?3, ?4, 'running', ?5)",
            params![url, dir, title, course, now],
        )?;
    }
    Ok(())
}

/// Records how a download ended.
pub fn download_ended(
    conn: &Connection,
    url: &str,
    dir: &Path,
    status: DownloadStatus,
    error: Option<&str>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE downloads SET status = ?3, error = ?4, ended_at = ?5
         WHERE id = (SELECT MAX(id) FROM downloads
                     WHERE url = ?1 AND dir = ?2 AND status != 'finished')",
        params![url, dir.to_string_lossy(), status.as_str(), error, now],
    )?;
    Ok(())
}

/// Records a URL that couldn't be looked up.
pub fn download_lookup_failed(conn: &Connection, url: &str, error: &str, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO downloads (url, title, status, error, started_at, ended_at)
         VALUES (?1, ?1, 'failed', ?2, ?3, ?3)",
        params![url, error, now],
    )?;
    Ok(())
}

/// The latest downloads, newest first.
pub fn download_history(conn: &Connection, limit: i64) -> Result<Vec<DownloadRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, url, dir, title, course, status, error, COALESCE(ended_at, started_at) AS at
         FROM downloads ORDER BY at DESC, id DESC LIMIT ?1",
    )?;
    let records = stmt.query_map([limit], |r| {
        let dir: Option<String> = r.get(2)?;
        let status: String = r.get(5)?;
        Ok(DownloadRecord {
            id: r.get(0)?,
            url: r.get(1)?,
            dir: dir.map(PathBuf::from),
            title: r.get(3)?,
            course: r.get(4)?,
            status: match status.as_str() {
                "finished" => DownloadStatus::Finished,
                "failed" => DownloadStatus::Failed,
                "stopped" => DownloadStatus::Stopped,
                _ => DownloadStatus::Running,
            },
            error: r.get(6)?,
            at: r.get(7)?,
        })
    })?;
    Ok(records.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_downloads(conn: &Connection, ids: &[i64]) -> Result<()> {
    for id in ids {
        conn.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_claim_changes_once() {
        let conn = open_in_memory().unwrap();
        assert!(meta_claim(&conn, "k", "a").unwrap());
        assert!(!meta_claim(&conn, "k", "a").unwrap());
        assert!(meta_claim(&conn, "k", "b").unwrap());
        assert_eq!(meta_get(&conn, "k").unwrap().as_deref(), Some("b"));
    }

    #[test]
    fn download_history_keeps_one_record_until_finished() {
        let conn = open_in_memory().unwrap();
        let dir = Path::new("/v/Rust");
        let list = |conn: &Connection| download_history(conn, 10).unwrap();

        download_started(&conn, "u", dir, "Rust", true, 100).unwrap();
        download_ended(&conn, "u", dir, DownloadStatus::Stopped, None, 110).unwrap();
        assert_eq!(list(&conn)[0].status, DownloadStatus::Stopped);
        assert_eq!(list(&conn)[0].at, 110);

        // Resuming continues the record, whether it was stopped or failed.
        download_started(&conn, "u", dir, "Rust", true, 120).unwrap();
        assert_eq!(list(&conn).len(), 1);
        assert_eq!(list(&conn)[0].status, DownloadStatus::Running);
        download_ended(&conn, "u", dir, DownloadStatus::Failed, Some("403"), 130).unwrap();
        assert_eq!(list(&conn)[0].error.as_deref(), Some("403"));
        download_started(&conn, "u", dir, "Rust", true, 140).unwrap();
        assert_eq!(list(&conn)[0].error, None);
        download_ended(&conn, "u", dir, DownloadStatus::Finished, None, 150).unwrap();

        // Downloading it again later is a new record, and the finished one stays as it was.
        download_started(&conn, "u", dir, "Rust", true, 200).unwrap();
        let records = list(&conn);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].status, DownloadStatus::Running);
        assert_eq!(
            (records[1].status, records[1].at),
            (DownloadStatus::Finished, 150)
        );
        assert!(records[1].course);

        // The same link in another folder is a separate download.
        download_started(&conn, "u", Path::new("/v/Other"), "Other", true, 210).unwrap();
        assert_eq!(list(&conn).len(), 3);

        download_lookup_failed(&conn, "bad", "no such video", 300).unwrap();
        let failed = list(&conn).remove(0);
        assert_eq!((failed.title.as_str(), failed.dir), ("bad", None));

        delete_downloads(&conn, &[failed.id]).unwrap();
        assert_eq!(list(&conn).len(), 3);
    }

    #[test]
    fn upgrading_to_v6_dates_when_missing_projects_went() {
        let conn = Connection::open_in_memory().unwrap();
        for (schema, v) in [
            (SCHEMA, 1),
            (SCHEMA_V2, 2),
            (SCHEMA_V3, 3),
            (SCHEMA_V4, 4),
            (SCHEMA_V5, 5),
        ] {
            conn.execute_batch(schema).unwrap();
            conn.pragma_update(None, "user_version", v).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO projects (id, path, name, goal, added, missing) VALUES
                 (1, '/a', 'a', 1, '2026-01-01', 1), (2, '/b', 'b', 1, '2026-02-03', 1),
                 (3, '/c', 'c', 1, '2026-01-01', 0);
             INSERT INTO project_commits VALUES (1, 1767225600 + 86400 * 4);",
        )
        .unwrap();
        init(&conn).unwrap();
        let gone = |id: i64| -> Option<String> {
            conn.query_row("SELECT gone FROM projects WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
        };
        // The day after the last commit; without commits, the day it was added.
        assert!(gone(1).is_some_and(|g| g.starts_with("2026-01-0")));
        assert_eq!(gone(2).as_deref(), Some("2026-02-03"));
        assert_eq!(gone(3), None);
    }

    #[test]
    fn upgrading_to_v12_gives_each_weekday_its_templates_plan() {
        let conn = Connection::open_in_memory().unwrap();
        for (schema, v) in [
            (SCHEMA, 1),
            (SCHEMA_V2, 2),
            (SCHEMA_V3, 3),
            (SCHEMA_V4, 4),
            (SCHEMA_V5, 5),
            (SCHEMA_V6, 6),
            (SCHEMA_V7, 7),
            (SCHEMA_V8, 8),
            (SCHEMA_V9, 9),
            (SCHEMA_V10, 10),
        ] {
            conn.execute_batch(schema).unwrap();
            conn.pragma_update(None, "user_version", v).unwrap();
        }
        // Normal on Mon, Tue, Thu, Fri and Sat; Recording on Wed and Sun; nothing unused.
        conn.execute_batch(
            "INSERT INTO plan_templates (id, name, start, days) VALUES
                 (1, 'Normal', '10:30', 59), (2, 'Recording', '09:30', 68), (3, 'Spare', '08:30', 0);
             INSERT INTO plan_template_blocks (template_id, ord, kind, target_kind, label, minutes)
             VALUES (1, 0, 'study', 'auto', '', 60), (1, 1, 'free', 'none', 'Rest', 60),
                    (2, 0, 'work', 'none', 'Record', 120), (3, 0, 'free', 'none', '', 60);",
        )
        .unwrap();
        init(&conn).unwrap();
        let week = crate::dayplan::week(&conn).unwrap();
        let days: Vec<(String, usize, String)> = week
            .iter()
            .map(|p| {
                (
                    crate::dayplan::day_name(p.day).to_owned(),
                    p.blocks.len(),
                    p.start.format("%H:%M").to_string(),
                )
            })
            .collect();
        let day = |name: &str, blocks, start: &str| (name.to_owned(), blocks, start.to_owned());
        assert_eq!(
            days,
            [
                day("Sat", 2, "10:30"),
                day("Sun", 1, "09:30"),
                day("Mon", 2, "10:30"),
                day("Tue", 2, "10:30"),
                day("Wed", 1, "09:30"),
                day("Thu", 2, "10:30"),
                day("Fri", 2, "10:30"),
            ]
        );
        assert_eq!(week[0].blocks[1].label, "Rest");
    }
}
