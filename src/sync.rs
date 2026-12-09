use crate::config::{self, Config, Paths};
use crate::db::{self, Item, Kind, PartialWatch};
use crate::download;
use crate::library;
use crate::progress::fmt_duration;
use crate::projects;
use crate::review;
use crate::sources::{mpv_events, watch_later, zathura};
use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A forward jump bigger than this in one zathura session is navigation (say, to the index),
/// not reading, so it moves the bookmark without counting pages.
const MAX_PAGES_PER_SESSION: i64 = 100;

const EVENTS_OFFSET: &str = "events_offset";

/// How long watching a lecture while it downloaded waits for its file, which may never come
/// if the download is given up.
const PARTIAL_KEEP_SECS: i64 = 60 * 86400;

#[derive(Debug, Default)]
pub struct Report {
    pub new_items: usize,
    /// Titles of lectures and books that became complete during this sync.
    pub completed: Vec<String>,
    /// One line per change, for `patrak sync -v`.
    pub changes: Vec<String>,
    pub new_cards: usize,
}

pub fn sync(conn: &mut Connection, cfg: &Config, paths: &Paths) -> Result<Report> {
    // Immediate, so a sync in another process is waited for: one that started by reading would
    // fail with "database is locked" once the other had written.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut report = Report::default();

    // Library: new files, renamed courses, probing changed files.
    let mut seen = Vec::new();
    let mut fresh = HashSet::new();
    let mut to_probe = Vec::new();
    let scanned = library::scan(cfg);
    for moved in db::relink_moved(&tx, &scanned)? {
        report.changes.push(format!("moved    {}", moved.title));
    }
    for s in scanned {
        let (id, is_new, changed) = db::upsert_scanned(&tx, &s)?;
        seen.push(id);
        if is_new {
            fresh.insert(id);
            report.new_items += 1;
            report.changes.push(format!("new      {}", s.title));
        }
        if changed {
            to_probe.push((id, s.kind, PathBuf::from(s.path)));
        }
    }
    db::mark_missing_except(&tx, &seen)?;
    for (id, probe) in library::probe_all(to_probe) {
        db::set_probe(&tx, id, probe.duration, &probe.chapters, probe.total_pages)?;
    }

    // Projects: commits in each git repository.
    report.changes.extend(projects::sync(&tx, cfg)?);

    let mut items: HashMap<i64, Item> = db::items(&tx)?.into_iter().map(|i| (i.id, i)).collect();
    let was_done: HashSet<i64> = items
        .values()
        .filter(|i| i.is_done())
        .map(|i| i.id)
        .collect();
    let index = PathIndex::new(items.values());

    // mpv script log: real watch time, positions and finished lectures.
    let log = &paths.events_log;
    let events_mode = log.exists();
    let offset = db::meta_get(&tx, EVENTS_OFFSET)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let (events, new_offset) = mpv_events::read_from(log, offset)?;
    // Lectures watched while they downloaded are logged by the path their file will have,
    // without its extension.
    let lectures: HashMap<PathBuf, i64> = items
        .values()
        .filter(|i| i.kind == Kind::Video)
        .map(|i| (download::lecture_key(&i.path), i.id))
        .collect();
    let synced_at = config::now();
    for w in db::partial_watches(&tx)? {
        match lectures.get(&w.lecture).and_then(|id| items.get_mut(id)) {
            Some(item) => {
                db::delete_partial_watch(&tx, w.id)?;
                apply_event(&tx, cfg, item, &w.into(), &mut report)?;
            }
            None if synced_at - w.ts > PARTIAL_KEEP_SECS => db::delete_partial_watch(&tx, w.id)?,
            None => {}
        }
    }
    for ev in events {
        let id = if ev.partial {
            lectures.get(Path::new(&ev.path)).copied()
        } else {
            index.find(&ev.path)
        };
        match id.and_then(|id| items.get_mut(&id)) {
            Some(item) => apply_event(&tx, cfg, item, &ev, &mut report)?,
            None if ev.partial => db::save_partial_watch(&tx, &PartialWatch::from(&ev))?,
            None => {}
        }
    }
    db::meta_set(&tx, EVENTS_OFFSET, &new_offset.to_string())?;

    // mpv resume files: positions, plus watch time when the script isn't installed.
    let wl_dir = config::expand(&cfg.mpv_watch_later_dir);
    for item in items
        .values_mut()
        .filter(|i| i.kind == Kind::Video && !i.missing)
    {
        let Some(resume) = watch_later::lookup(&wl_dir, &item.path) else {
            continue;
        };
        if resume.mtime <= item.position_ts {
            continue;
        }
        let delta = resume.start - item.position;
        if !events_mode && !fresh.contains(&item.id) && delta > 0.0 {
            db::add_daily(&tx, cfg.day_of(resume.mtime), item.id, delta, 0)?;
            report
                .changes
                .push(format!("watched  {} {}", fmt_duration(delta), item.title));
        }
        db::set_position(&tx, item.id, resume.start, resume.mtime)?;
        item.position = resume.start;
        item.position_ts = resume.mtime;
    }

    // zathura: current page of each book. A locked or unreadable database just skips this source.
    for entry in zathura::read(&config::expand(&cfg.zathura_db)).unwrap_or_default() {
        let Some(item) = index.find(&entry.file).and_then(|id| items.get_mut(&id)) else {
            continue;
        };
        if item.kind != Kind::Book || entry.ts <= item.position_ts {
            continue;
        }
        let delta = entry.page - item.position as i64;
        if !fresh.contains(&item.id) && delta > 0 && delta <= MAX_PAGES_PER_SESSION {
            db::add_daily(&tx, cfg.day_of(entry.ts), item.id, 0.0, delta)?;
            report
                .changes
                .push(format!("read     {delta} pages of {}", item.title));
        }
        db::set_position(&tx, item.id, entry.page as f64, entry.ts)?;
        item.position = entry.page as f64;
        item.position_ts = entry.ts;
    }

    // Books open in zathura right now, for day plan blocks: zathura only saves the page on close.
    let now = config::now();
    for file in zathura::open_files() {
        if let Some(id) = index.find(&file.to_string_lossy())
            && items.get(&id).is_some_and(|i| i.kind == Kind::Book)
        {
            db::log_reading(&tx, now, id)?;
        }
    }

    for item in items.values_mut().filter(|i| !i.is_done()) {
        let done = match item.kind {
            Kind::Video => item
                .duration
                .is_some_and(|d| d > 0.0 && item.position / d >= cfg.complete_threshold),
            Kind::Book => item
                .total_pages
                .is_some_and(|t| t > 0 && item.position as i64 >= t),
        };
        if done {
            let at = item.position_ts.max(1);
            db::set_completed(&tx, item.id, Some(at))?;
            item.completed_at = Some(at);
        }
    }

    for item in items.values() {
        if item.is_done() && !was_done.contains(&item.id) {
            report.changes.push(format!("done     {}", item.title));
            if !fresh.contains(&item.id) {
                report.completed.push(item.title.clone());
            }
        }
    }

    // Review cards in the notes of every course and book.
    let note_dirs: HashSet<PathBuf> = items
        .values()
        .filter(|i| !i.missing)
        .map(|i| i.course_dir.join(library::NOTES_DIR))
        .collect();
    let notes: Vec<PathBuf> = note_dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|entries| entries.flatten().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    report.new_cards = review::sync_cards(&tx, &notes, cfg.today())?;
    crate::dayplan::ensure_day(&tx, cfg, cfg.today())?;
    if report.new_cards > 0 {
        report
            .changes
            .push(format!("cards    {} new", report.new_cards));
    }

    tx.commit()?;
    Ok(report)
}

/// Marks an item done, or not done. Clearing also rewinds it, so the completion
/// rules don't immediately mark it done again.
pub fn set_done(conn: &Connection, id: i64, done: bool) -> Result<()> {
    let now = config::now();
    if done {
        db::set_completed(conn, id, Some(now))
    } else {
        db::set_completed(conn, id, None)?;
        db::set_position(conn, id, 0.0, now)
    }
}

/// Matches paths from mpv or zathura to items, by stored path or canonical path.
/// Watch time, position and the end of a lecture, from one mpv event.
fn apply_event(
    tx: &Connection,
    cfg: &Config,
    item: &mut Item,
    ev: &mpv_events::Event,
    report: &mut Report,
) -> Result<()> {
    if ev.watched > 0.0 {
        db::add_daily(tx, cfg.day_of(ev.ts), item.id, ev.watched, 0)?;
        db::log_watch(tx, ev.ts, item.id, ev.watched)?;
        report.changes.push(format!(
            "watched  {} {}",
            fmt_duration(ev.watched),
            item.title
        ));
    }
    if let (None, Some(d)) = (item.duration, ev.duration) {
        db::set_duration_if_unknown(tx, item.id, d)?;
        item.duration = Some(d);
    }
    if let Some(pos) = ev.pos
        && ev.ts >= item.position_ts
    {
        db::set_position(tx, item.id, pos, ev.ts)?;
        item.position = pos;
        item.position_ts = ev.ts;
    }
    // A file still downloading also ends where the download has got to.
    if ev.eof && !ev.partial && !item.is_done() {
        db::set_completed(tx, item.id, Some(ev.ts))?;
        item.completed_at = Some(ev.ts);
    }
    Ok(())
}

impl From<&mpv_events::Event> for PartialWatch {
    fn from(ev: &mpv_events::Event) -> Self {
        PartialWatch {
            id: 0,
            ts: ev.ts,
            lecture: PathBuf::from(&ev.path),
            pos: ev.pos,
            duration: ev.duration,
            watched: ev.watched,
        }
    }
}

impl From<PartialWatch> for mpv_events::Event {
    fn from(w: PartialWatch) -> Self {
        mpv_events::Event {
            ts: w.ts,
            path: w.lecture.to_string_lossy().into_owned(),
            pos: w.pos,
            duration: w.duration,
            watched: w.watched,
            eof: false,
            partial: true,
        }
    }
}

struct PathIndex(HashMap<PathBuf, i64>);

impl PathIndex {
    fn new<'a>(items: impl Iterator<Item = &'a Item>) -> Self {
        let mut map = HashMap::new();
        for item in items {
            if let Ok(canon) = item.path.canonicalize() {
                map.insert(canon, item.id);
            }
            map.insert(item.path.clone(), item.id);
        }
        Self(map)
    }

    fn find(&self, path: &str) -> Option<i64> {
        let path = Path::new(path);
        self.0
            .get(path)
            .or_else(|| self.0.get(&path.canonicalize().ok()?))
            .copied()
    }
}
