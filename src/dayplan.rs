//! Day plans: the day split into blocks of study, work and free time, such as an hour of a
//! course, an hour off, then two hours of video editing.
//!
//! A template is a reusable plan. Each day gets its own copy, made from the default template
//! the first time the day is looked at; that copy also records what happened: a block ended
//! early (Next), skipped, extended, or given a fixed start. Block times are worked out from the
//! day's start and the blocks' lengths, so they move only when one of those changes.
//!
//! A study or work block is followed when most of it was spent on its target: watching the
//! course, having the book open, committing to the project, or logging it (habits and blocks
//! without a target). Following most blocks is one of the day's goals.

use crate::config::Config;
use anyhow::{Result, bail};
use chrono::{Duration, Local, NaiveDate, NaiveTime, TimeZone};
use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, params};
use std::collections::BTreeMap;

/// The share of a block that must be spent on it for it to count as followed.
pub const FOLLOWED_SHARE: f64 = 0.75;
/// The share of a day's study and work blocks that must be followed to meet the plan goal.
pub const GOAL_SHARE: f64 = 0.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Study,
    Work,
    /// Time off: shown and timed, never counted.
    Free,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Study, Kind::Work, Kind::Free];

    fn as_str(self) -> &'static str {
        match self {
            Kind::Study => "study",
            Kind::Work => "work",
            Kind::Free => "free",
        }
    }

    fn parse(s: &str) -> Kind {
        match s {
            "work" => Kind::Work,
            "free" => Kind::Free,
            _ => Kind::Study,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Study => "Study",
            Kind::Work => "Work",
            Kind::Free => "Free time",
        }
    }

    /// Whether blocks of this kind count toward the plan goal.
    pub fn counts(self) -> bool {
        self != Kind::Free
    }

    pub fn icon(self) -> &'static str {
        match self {
            Kind::Study => "accessories-dictionary-symbolic",
            Kind::Work => "applications-engineering-symbolic",
            Kind::Free => "weather-clear-symbolic",
        }
    }
}

/// What a block is spent on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    /// Nothing tracked: the block is logged by hand.
    None,
    /// A study block that picks the course or book most in need when it starts.
    Auto,
    /// A course, by its key.
    Course(String),
    Book(i64),
    Habit(i64),
    Project(i64),
}

impl Target {
    fn to_db(&self) -> (&'static str, String) {
        match self {
            Target::None => ("none", String::new()),
            Target::Auto => ("auto", String::new()),
            Target::Course(key) => ("course", key.clone()),
            Target::Book(id) => ("book", id.to_string()),
            Target::Habit(id) => ("habit", id.to_string()),
            Target::Project(id) => ("project", id.to_string()),
        }
    }

    fn from_db(kind: &str, reference: &str) -> Target {
        let id = || reference.parse::<i64>().ok();
        match kind {
            "auto" => Target::Auto,
            "course" => Target::Course(reference.to_owned()),
            "book" => id().map_or(Target::None, Target::Book),
            "habit" => id().map_or(Target::None, Target::Habit),
            "project" => id().map_or(Target::None, Target::Project),
            _ => Target::None,
        }
    }

    /// Logged by hand rather than measured.
    pub fn is_logged(&self) -> bool {
        matches!(self, Target::None | Target::Habit(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: Kind,
    pub target: Target,
    /// Shown instead of the target's name when not empty.
    pub label: String,
    pub minutes: i64,
    /// A fixed start: the block starts then whatever came before it.
    pub pinned: Option<NaiveTime>,
}

impl Block {
    pub fn new(kind: Kind, target: Target, label: &str, minutes: i64) -> Self {
        Self {
            kind,
            target,
            label: label.to_owned(),
            minutes,
            pinned: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    pub id: i64,
    pub name: String,
    pub start: NaiveTime,
    /// Copied to each new day.
    pub is_default: bool,
    pub blocks: Vec<Block>,
}

/// A block of one day, with what happened to it.
#[derive(Debug, Clone, PartialEq)]
pub struct DayBlock {
    pub block: Block,
    /// Minutes added with Extend.
    pub extra: i64,
    /// When Next or Skip ended it.
    pub ended_at: Option<i64>,
    pub skipped: bool,
    /// What an Auto block picked when it started.
    pub picked: Option<Target>,
    /// Minutes logged by hand, for habits and blocks without a target.
    pub logged: i64,
}

impl DayBlock {
    fn new(block: Block) -> Self {
        Self {
            block,
            extra: 0,
            ended_at: None,
            skipped: false,
            picked: None,
            logged: 0,
        }
    }

    /// The target, with an Auto block's pick.
    pub fn target(&self) -> &Target {
        self.picked.as_ref().unwrap_or(&self.block.target)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayPlan {
    pub date: NaiveDate,
    pub template: Option<i64>,
    /// When the first block starts (unix seconds).
    pub start: i64,
    pub blocks: Vec<DayBlock>,
}

/// A block's place in the day, in unix seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub start: i64,
    pub end: i64,
}

impl Slot {
    pub fn minutes(&self) -> f64 {
        (self.end - self.start).max(0) as f64 / 60.0
    }

    pub fn contains(&self, ts: i64) -> bool {
        self.start <= ts && ts < self.end
    }
}

/// The unix time of `time` on study day `date`: a time before the day's start belongs to the
/// night after it, so 00:30 on a day starting at 04:00 is the next calendar day.
pub fn at(date: NaiveDate, time: NaiveTime, day_start: NaiveTime) -> i64 {
    let day = if time < day_start {
        date + Duration::days(1)
    } else {
        date
    };
    let naive = day.and_time(time);
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map_or_else(|| naive.and_utc().timestamp(), |t| t.timestamp())
}

/// "14:30" for a unix time.
pub fn clock(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .earliest()
        .map_or_else(String::new, |t| t.format("%H:%M").to_string())
}

/// Each block's start and end. Blocks follow one another from the day's start; a block with a
/// fixed start starts then, and Next or Skip ends a block when it was pressed.
pub fn schedule(plan: &DayPlan, day_start: NaiveTime) -> Vec<Slot> {
    let mut t = plan.start;
    plan.blocks
        .iter()
        .map(|b| {
            if let Some(p) = b.block.pinned {
                t = at(plan.date, p, day_start);
            }
            let start = t;
            let length = if b.skipped && b.ended_at.is_none() {
                0
            } else {
                (b.block.minutes + b.extra).max(0) * 60
            };
            let end = b
                .ended_at
                .map_or(start + length, |e| e.clamp(start, start + length));
            t = end;
            Slot { start, end }
        })
        .collect()
}

/// What tracked activity there is to measure blocks against.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Logs {
    /// (unix time, course key, seconds watched up to then).
    pub watch: Vec<(i64, String, f64)>,
    /// (unix minute, book id) for each minute a book was open.
    pub reading: Vec<(i64, i64)>,
    /// (unix time, project id) of each commit.
    pub commits: Vec<(i64, i64)>,
}

impl Logs {
    pub fn load(conn: &Connection) -> Result<Self> {
        let mut stmt = conn.prepare(
            "SELECT w.ts, i.course_key, w.seconds FROM watch_log w JOIN items i ON i.id = w.item_id",
        )?;
        let watch = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = conn.prepare("SELECT minute, item_id FROM reading_log")?;
        let reading = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = conn.prepare("SELECT ts, project_id FROM project_commits")?;
        let commits = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            watch,
            reading,
            commits,
        })
    }

    /// Minutes spent on `target` during `slot`, at most the slot's length. `logged` is used for
    /// targets that are logged by hand.
    pub fn minutes(&self, target: &Target, slot: Slot, logged: i64) -> f64 {
        let done = match target {
            Target::None | Target::Habit(_) => logged as f64,
            Target::Auto => 0.0,
            // mpv writes watch time when a minute of it is over, so a write up to a minute
            // after the block still belongs to it.
            Target::Course(key) => {
                self.watch
                    .iter()
                    .filter(|(ts, k, _)| k == key && slot.start < *ts && *ts <= slot.end)
                    .map(|w| w.2)
                    .sum::<f64>()
                    / 60.0
            }
            Target::Book(id) => self
                .reading
                .iter()
                .filter(|&&(minute, book)| book == *id && slot.contains(minute * 60))
                .count() as f64,
            Target::Project(id) => {
                if self
                    .commits
                    .iter()
                    .any(|&(ts, p)| p == *id && slot.contains(ts))
                {
                    slot.minutes()
                } else {
                    0.0
                }
            }
        };
        // An empty sum is -0.0, which would print as "-0".
        done.clamp(0.0, slot.minutes().max(0.0))
    }

    /// Minutes spent on `target` from `from` to `to`, whatever the plan said.
    pub fn minutes_between(&self, target: &Target, from: i64, to: i64) -> f64 {
        self.minutes(
            target,
            Slot {
                start: from,
                end: to,
            },
            0,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Past,
    Current,
    Upcoming,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockStatus {
    pub ord: usize,
    pub day: DayBlock,
    pub slot: Slot,
    pub state: State,
    /// Minutes spent on it.
    pub done: f64,
}

impl BlockStatus {
    /// 0 to 1: how much of the block was spent on it.
    pub fn share(&self) -> f64 {
        let length = self.slot.minutes();
        if length <= 0.0 {
            return 0.0;
        }
        (self.done / length).clamp(0.0, 1.0)
    }

    pub fn followed(&self) -> bool {
        self.day.block.kind.counts() && !self.day.skipped && self.share() >= FOLLOWED_SHARE - 1e-9
    }

    pub fn counts(&self) -> bool {
        self.day.block.kind.counts()
    }

    /// Minutes left, for the current block.
    pub fn left(&self, now: i64) -> i64 {
        ((self.slot.end - now).max(0) + 59) / 60
    }
}

/// A day's plan with each block's times and what was done.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanDay {
    pub date: NaiveDate,
    pub template: Option<i64>,
    pub blocks: Vec<BlockStatus>,
}

impl PlanDay {
    pub fn new(plan: &DayPlan, logs: &Logs, day_start: NaiveTime, now: i64) -> Self {
        let blocks = plan
            .blocks
            .iter()
            .zip(schedule(plan, day_start))
            .enumerate()
            .map(|(ord, (day, slot))| {
                let state = if slot.end <= now || (day.skipped && slot.start >= slot.end) {
                    State::Past
                } else if slot.start <= now {
                    State::Current
                } else {
                    State::Upcoming
                };
                BlockStatus {
                    ord,
                    done: logs.minutes(day.target(), slot, day.logged),
                    day: day.clone(),
                    slot,
                    state,
                }
            })
            .collect();
        Self {
            date: plan.date,
            template: plan.template,
            blocks,
        }
    }

    pub fn current(&self) -> Option<&BlockStatus> {
        self.blocks.iter().find(|b| b.state == State::Current)
    }

    pub fn next_up(&self) -> Option<&BlockStatus> {
        self.blocks.iter().find(|b| b.state == State::Upcoming)
    }

    /// (blocks followed, study and work blocks).
    pub fn tally(&self) -> (u32, u32) {
        let counted = self.blocks.iter().filter(|b| b.counts());
        let followed = counted.clone().filter(|b| b.followed()).count();
        (followed as u32, counted.count() as u32)
    }

    /// Blocks to follow for the goal.
    pub fn needed(&self) -> u32 {
        let (_, total) = self.tally();
        (f64::from(total) * GOAL_SHARE - 1e-9).ceil().max(0.0) as u32
    }

    /// Whether the day has a plan goal: some block counts.
    pub fn has_goal(&self) -> bool {
        self.tally().1 > 0
    }

    /// 0 to 1: blocks followed out of those needed.
    pub fn share(&self) -> f64 {
        let needed = self.needed();
        if needed == 0 {
            return 1.0;
        }
        (f64::from(self.tally().0) / f64::from(needed)).min(1.0)
    }

    pub fn met(&self) -> bool {
        self.has_goal() && self.tally().0 >= self.needed()
    }

    /// "4 of 6 blocks followed, 5 needed"
    pub fn progress_text(&self) -> String {
        let (followed, total) = self.tally();
        let needed = self.needed();
        let mut text = format!(
            "{followed} of {total} {} followed",
            if total == 1 { "block" } else { "blocks" }
        );
        if needed < total && followed < needed {
            text.push_str(&format!(", {needed} needed"));
        }
        text
    }
}

// ---- Storage ----

fn block_from_row(r: &Row, at: usize) -> rusqlite::Result<Block> {
    let kind: String = r.get(at)?;
    let target_kind: String = r.get(at + 1)?;
    let target_ref: String = r.get(at + 2)?;
    let pinned: Option<String> = r.get(at + 5)?;
    Ok(Block {
        kind: Kind::parse(&kind),
        target: Target::from_db(&target_kind, &target_ref),
        label: r.get(at + 3)?,
        minutes: r.get(at + 4)?,
        pinned: pinned.and_then(|p| crate::config::parse_hhmm(&p)),
    })
}

const BLOCK_COLS: &str = "kind, target_kind, target_ref, label, minutes, pinned";

fn block_params(b: &Block) -> (String, &'static str, String, String, i64, Option<String>) {
    let (target_kind, target_ref) = b.target.to_db();
    (
        b.kind.as_str().to_owned(),
        target_kind,
        target_ref,
        b.label.trim().to_owned(),
        b.minutes.max(1),
        b.pinned.map(|p| p.format("%H:%M").to_string()),
    )
}

/// Every template, by name.
pub fn templates(conn: &Connection) -> Result<Vec<Template>> {
    let mut stmt =
        conn.prepare("SELECT id, name, start, is_default FROM plan_templates ORDER BY name")?;
    let heads: Vec<(i64, String, String, bool)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut blocks = conn.prepare(&format!(
        "SELECT {BLOCK_COLS} FROM plan_template_blocks WHERE template_id = ?1 ORDER BY ord"
    ))?;
    heads
        .into_iter()
        .map(|(id, name, start, is_default)| {
            Ok(Template {
                id,
                name,
                start: crate::config::parse_hhmm(&start).unwrap_or(NaiveTime::MIN),
                is_default,
                blocks: blocks
                    .query_map([id], |r| block_from_row(r, 0))?
                    .collect::<rusqlite::Result<_>>()?,
            })
        })
        .collect()
}

pub fn template(conn: &Connection, id: i64) -> Result<Option<Template>> {
    Ok(templates(conn)?.into_iter().find(|t| t.id == id))
}

/// Adds a template (`id` is `None`) or replaces one; returns its id. Making it the default
/// takes that from any other.
pub fn save_template(
    conn: &Connection,
    id: Option<i64>,
    name: &str,
    start: NaiveTime,
    is_default: bool,
    blocks: &[Block],
) -> Result<i64> {
    let name = name.trim();
    if name.is_empty() {
        bail!("a plan needs a name");
    }
    if blocks.is_empty() {
        bail!("a plan needs at least one block");
    }
    let start_text = start.format("%H:%M").to_string();
    let result = match id {
        Some(id) => conn
            .execute(
                "UPDATE plan_templates SET name = ?2, start = ?3 WHERE id = ?1",
                params![id, name, start_text],
            )
            .map(|_| id),
        None => conn
            .execute(
                "INSERT INTO plan_templates (name, start) VALUES (?1, ?2)",
                params![name, start_text],
            )
            .map(|_| conn.last_insert_rowid()),
    };
    let id = match result {
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::ConstraintViolation => {
            bail!("you already have a plan called “{name}”")
        }
        r => r?,
    };
    conn.execute(
        "DELETE FROM plan_template_blocks WHERE template_id = ?1",
        [id],
    )?;
    for (ord, b) in blocks.iter().enumerate() {
        let (kind, tk, tr, label, minutes, pinned) = block_params(b);
        conn.execute(
            &format!(
                "INSERT INTO plan_template_blocks (template_id, ord, {BLOCK_COLS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
            ),
            params![id, ord as i64, kind, tk, tr, label, minutes, pinned],
        )?;
    }
    let no_default: bool = conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM plan_templates WHERE is_default AND id != ?1)",
        [id],
        |r| r.get(0),
    )?;
    if is_default || no_default {
        conn.execute("UPDATE plan_templates SET is_default = (id = ?1)", [id])?;
    } else {
        conn.execute(
            "UPDATE plan_templates SET is_default = 0 WHERE id = ?1",
            [id],
        )?;
    }
    Ok(id)
}

/// Deletes a template. Days made from it keep their blocks.
pub fn delete_template(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM plan_templates WHERE id = ?1", [id])?;
    // Another plan becomes the default, if there is one.
    conn.execute(
        "UPDATE plan_templates SET is_default = 1
         WHERE id = (SELECT MIN(id) FROM plan_templates)
           AND NOT EXISTS (SELECT 1 FROM plan_templates WHERE is_default)",
        [],
    )?;
    Ok(())
}

/// Every day's plan, by date.
pub fn day_plans(conn: &Connection) -> Result<BTreeMap<NaiveDate, DayPlan>> {
    let mut stmt = conn.prepare("SELECT date, template_id, start FROM day_plans")?;
    let heads: Vec<(String, Option<i64>, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut blocks = conn.prepare(&format!(
        "SELECT {BLOCK_COLS}, extra, ended_at, skipped, picked_kind, picked_ref, logged
         FROM day_plan_blocks WHERE date = ?1 ORDER BY ord"
    ))?;
    let mut out = BTreeMap::new();
    for (date_text, template, start) in heads {
        let Ok(date) = NaiveDate::parse_from_str(&date_text, "%Y-%m-%d") else {
            continue;
        };
        let rows = blocks.query_map([&date_text], |r| {
            let picked_kind: Option<String> = r.get(9)?;
            let picked_ref: Option<String> = r.get(10)?;
            Ok(DayBlock {
                block: block_from_row(r, 0)?,
                extra: r.get(6)?,
                ended_at: r.get(7)?,
                skipped: r.get(8)?,
                picked: picked_kind.map(|k| Target::from_db(&k, &picked_ref.unwrap_or_default())),
                logged: r.get(11)?,
            })
        })?;
        out.insert(
            date,
            DayPlan {
                date,
                template,
                start,
                blocks: rows.collect::<rusqlite::Result<_>>()?,
            },
        );
    }
    Ok(out)
}

pub fn day_plan(conn: &Connection, date: NaiveDate) -> Result<Option<DayPlan>> {
    Ok(day_plans(conn)?.remove(&date))
}

/// Writes a day's plan, replacing what was there.
fn write_day(conn: &Connection, plan: &DayPlan) -> Result<()> {
    let date = plan.date.to_string();
    conn.execute("DELETE FROM day_plans WHERE date = ?1", [&date])?;
    conn.execute(
        "INSERT INTO day_plans (date, template_id, start) VALUES (?1, ?2, ?3)",
        params![date, plan.template, plan.start],
    )?;
    for (ord, d) in plan.blocks.iter().enumerate() {
        let (kind, tk, tr, label, minutes, pinned) = block_params(&d.block);
        let picked = d.picked.as_ref().map(Target::to_db);
        conn.execute(
            &format!(
                "INSERT INTO day_plan_blocks (date, ord, {BLOCK_COLS}, extra, ended_at, skipped,
                     picked_kind, picked_ref, logged)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
            ),
            params![
                date,
                ord as i64,
                kind,
                tk,
                tr,
                label,
                minutes,
                pinned,
                d.extra,
                d.ended_at,
                d.skipped,
                picked.as_ref().map(|p| p.0),
                picked.map(|p| p.1),
                d.logged
            ],
        )?;
    }
    Ok(())
}

fn from_template(t: &Template, date: NaiveDate, day_start: NaiveTime) -> DayPlan {
    DayPlan {
        date,
        template: Some(t.id),
        start: at(date, t.start, day_start),
        blocks: t.blocks.iter().cloned().map(DayBlock::new).collect(),
    }
}

/// Gives `date` a plan from the default template if it has none yet.
pub fn ensure_day(conn: &Connection, cfg: &Config, date: NaiveDate) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM day_plans WHERE date = ?1)",
        [date.to_string()],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    if let Some(t) = templates(conn)?.into_iter().find(|t| t.is_default) {
        write_day(conn, &from_template(&t, date, cfg.day_start()))?;
    }
    Ok(())
}

/// Replaces `date`'s plan with a fresh copy of a template.
pub fn use_template(conn: &Connection, cfg: &Config, date: NaiveDate, id: i64) -> Result<()> {
    let Some(t) = template(conn, id)? else {
        bail!("that plan no longer exists");
    };
    write_day(conn, &from_template(&t, date, cfg.day_start()))
}

/// Drops `date`'s plan, so the day has no plan goal.
pub fn clear_day(conn: &Connection, date: NaiveDate) -> Result<()> {
    conn.execute("DELETE FROM day_plans WHERE date = ?1", [date.to_string()])?;
    Ok(())
}

/// Changes `date`'s blocks. A block that stays the same at the same place keeps what happened
/// to it.
pub fn set_day_blocks(
    conn: &Connection,
    cfg: &Config,
    date: NaiveDate,
    start: NaiveTime,
    blocks: &[Block],
) -> Result<()> {
    if blocks.is_empty() {
        return clear_day(conn, date);
    }
    let old = day_plan(conn, date)?;
    let old_blocks = old.as_ref().map(|p| p.blocks.as_slice()).unwrap_or(&[]);
    let start_ts = at(date, start, cfg.day_start());
    let plan = DayPlan {
        date,
        template: old.as_ref().and_then(|p| p.template),
        // Keep a start set with Start now when the time wasn't changed.
        start: match &old {
            Some(p) if clock(p.start) == start.format("%H:%M").to_string() => p.start,
            _ => start_ts,
        },
        blocks: blocks
            .iter()
            .enumerate()
            .map(|(i, b)| match old_blocks.get(i) {
                Some(d) if same_block(&d.block, b) => DayBlock {
                    block: b.clone(),
                    ..d.clone()
                },
                _ => DayBlock::new(b.clone()),
            })
            .collect(),
    };
    write_day(conn, &plan)
}

fn same_block(a: &Block, b: &Block) -> bool {
    a.kind == b.kind && a.target == b.target
}

fn update_day(
    conn: &Connection,
    date: NaiveDate,
    f: impl FnOnce(&mut DayPlan) -> Result<()>,
) -> Result<()> {
    let Some(mut plan) = day_plan(conn, date)? else {
        bail!("today has no plan");
    };
    f(&mut plan)?;
    write_day(conn, &plan)
}

/// Starts the day's plan at `ts`: the first block starts then and the rest follow it. What
/// Next, Skip and Extend did before is undone; logged time stays.
pub fn start(conn: &Connection, date: NaiveDate, ts: i64) -> Result<()> {
    update_day(conn, date, |plan| {
        plan.start = ts;
        for (i, b) in plan.blocks.iter_mut().enumerate() {
            b.extra = 0;
            b.ended_at = None;
            b.skipped = false;
            if i == 0 {
                b.block.pinned = None;
            }
        }
        Ok(())
    })
}

/// The block running at `now`.
fn current_ord(plan: &DayPlan, cfg: &Config, now: i64) -> Option<usize> {
    schedule(plan, cfg.day_start())
        .iter()
        .position(|s| s.contains(now))
}

/// Ends the current block at `now` so the next one starts; `skip` also marks it not done.
/// Before the plan's start, starts the plan now instead.
pub fn next(conn: &Connection, cfg: &Config, date: NaiveDate, now: i64, skip: bool) -> Result<()> {
    let Some(plan) = day_plan(conn, date)? else {
        bail!("today has no plan");
    };
    let slots = schedule(&plan, cfg.day_start());
    if slots.first().is_some_and(|s| now < s.start) {
        return start(conn, date, now);
    }
    let Some(ord) = current_ord(&plan, cfg, now) else {
        bail!("no block is running");
    };
    update_day(conn, date, |plan| {
        let b = &mut plan.blocks[ord];
        b.ended_at = Some(now);
        b.skipped = skip;
        Ok(())
    })
}

/// Skips the block at `ord` without ending the current one early, or ends it now if it is
/// running.
pub fn skip(conn: &Connection, cfg: &Config, date: NaiveDate, ord: usize, now: i64) -> Result<()> {
    let Some(plan) = day_plan(conn, date)? else {
        bail!("today has no plan");
    };
    if current_ord(&plan, cfg, now) == Some(ord) {
        return next(conn, cfg, date, now, true);
    }
    update_day(conn, date, |plan| {
        let Some(b) = plan.blocks.get_mut(ord) else {
            bail!("no such block");
        };
        b.skipped = !b.skipped;
        if !b.skipped {
            b.ended_at = None;
        }
        Ok(())
    })
}

/// Adds `minutes` to the running block, moving the blocks after it.
pub fn extend(
    conn: &Connection,
    cfg: &Config,
    date: NaiveDate,
    now: i64,
    minutes: i64,
) -> Result<()> {
    let Some(plan) = day_plan(conn, date)? else {
        bail!("today has no plan");
    };
    let Some(ord) = current_ord(&plan, cfg, now) else {
        bail!("no block is running");
    };
    extend_block(conn, date, ord, minutes)
}

/// Adds `minutes` to the block at `ord` (fewer when negative), moving the blocks after it. A
/// block ended with Next runs on again.
pub fn extend_block(conn: &Connection, date: NaiveDate, ord: usize, minutes: i64) -> Result<()> {
    update_day(conn, date, |plan| {
        let Some(b) = plan.blocks.get_mut(ord) else {
            bail!("no such block");
        };
        b.extra = (b.extra + minutes).max(-b.block.minutes + 1);
        b.ended_at = None;
        b.skipped = false;
        Ok(())
    })
}

/// Gives the block at `ord` a fixed start, or clears it.
/// The first block's time is the day's start instead.
pub fn pin(
    conn: &Connection,
    cfg: &Config,
    date: NaiveDate,
    ord: usize,
    time: Option<NaiveTime>,
) -> Result<()> {
    update_day(conn, date, |plan| {
        let Some(b) = plan.blocks.get_mut(ord) else {
            bail!("no such block");
        };
        match (ord, time) {
            (0, Some(t)) => plan.start = at(plan.date, t, cfg.day_start()),
            (0, None) => {}
            _ => b.block.pinned = time,
        }
        Ok(())
    })
}

/// Logs `minutes` spent on the block at `ord` by hand. A habit block also adds the change to
/// the habit: minutes for a minutes habit, one time for a count habit.
pub fn log(conn: &Connection, date: NaiveDate, ord: usize, minutes: i64) -> Result<()> {
    let Some(plan) = day_plan(conn, date)? else {
        bail!("today has no plan");
    };
    let Some(b) = plan.blocks.get(ord) else {
        bail!("no such block");
    };
    let minutes = minutes.max(0);
    if let Target::Habit(id) = b.target()
        && let Some(habit) = crate::habits::list(conn)?.into_iter().find(|h| h.id == *id)
    {
        let current: i64 = conn
            .query_row(
                "SELECT amount FROM habit_daily WHERE date = ?1 AND habit_id = ?2",
                params![date.to_string(), id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let change = match habit.unit {
            crate::habits::Unit::Minutes => minutes - b.logged,
            crate::habits::Unit::Count => i64::from(minutes > 0) - i64::from(b.logged > 0),
        };
        crate::habits::set_amount(conn, *id, date, (current + change).max(0))?;
    }
    update_day(conn, date, |plan| {
        plan.blocks[ord].logged = minutes;
        Ok(())
    })
}

/// Saves what an Auto block picked.
pub fn set_picked(conn: &Connection, date: NaiveDate, ord: usize, target: &Target) -> Result<()> {
    let (kind, reference) = target.to_db();
    conn.execute(
        "UPDATE day_plan_blocks SET picked_kind = ?3, picked_ref = ?4 WHERE date = ?1 AND ord = ?2",
        params![date.to_string(), ord as i64, kind, reference],
    )?;
    Ok(())
}

/// Picks what an Auto study block is spent on: a course with a deadline that still needs time
/// today, the one needing most first; otherwise, of the courses and books the day's other blocks
/// study, the one with the least time today. `behind` lists the deadline courses with the
/// seconds each still needs today.
pub fn pick_auto(
    plan: &DayPlan,
    behind: &[(String, f64)],
    logs: &Logs,
    day: Slot,
) -> Option<Target> {
    if let Some((key, _)) = behind
        .iter()
        .filter(|(_, left)| *left > 0.0)
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        return Some(Target::Course(key.clone()));
    }
    let mut candidates: Vec<&Target> = Vec::new();
    for b in &plan.blocks {
        let t = &b.block.target;
        if b.block.kind == Kind::Study
            && matches!(t, Target::Course(_) | Target::Book(_))
            && !candidates.contains(&t)
        {
            candidates.push(t);
        }
    }
    candidates
        .into_iter()
        .min_by(|a, b| {
            logs.minutes_between(a, day.start, day.end)
                .total_cmp(&logs.minutes_between(b, day.start, day.end))
        })
        .cloned()
}

/// A template like a day of hour blocks: study and free time taking turns.
pub fn example_blocks() -> Vec<Block> {
    let mut blocks = Vec::new();
    for _ in 0..3 {
        blocks.push(Block::new(Kind::Study, Target::Auto, "", 60));
        blocks.push(Block::new(Kind::Free, Target::None, "Entertain", 60));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn t(s: &str) -> NaiveTime {
        crate::config::parse_hhmm(s).unwrap()
    }

    #[allow(non_snake_case)]
    fn FOUR() -> NaiveTime {
        NaiveTime::from_hms_opt(4, 0, 0).unwrap()
    }

    fn hour(kind: Kind, target: Target) -> DayBlock {
        DayBlock::new(Block::new(kind, target, "", 60))
    }

    fn plan() -> DayPlan {
        let date = d("2026-12-01");
        DayPlan {
            date,
            template: None,
            start: at(date, t("10:30"), FOUR()),
            blocks: vec![
                hour(Kind::Study, Target::Course("tokio".into())),
                hour(Kind::Free, Target::None),
                hour(Kind::Study, Target::Book(7)),
                hour(Kind::Work, Target::Habit(1)),
            ],
        }
    }

    fn clocks(plan: &DayPlan) -> Vec<(String, String)> {
        schedule(plan, FOUR())
            .iter()
            .map(|s| (clock(s.start), clock(s.end)))
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn blocks_follow_each_other_and_reflow() {
        let mut p = plan();
        assert_eq!(
            clocks(&p),
            pairs(&[
                ("10:30", "11:30"),
                ("11:30", "12:30"),
                ("12:30", "13:30"),
                ("13:30", "14:30")
            ])
        );
        // Extending the first block moves the rest.
        p.blocks[0].extra = 15;
        assert_eq!(clocks(&p)[1], ("11:45".into(), "12:45".into()));
        // Next on the second block at 12:00 starts the third then.
        p.blocks[1].ended_at = Some(at(p.date, t("12:00"), FOUR()));
        assert_eq!(clocks(&p)[2], ("12:00".into(), "13:00".into()));
        // A fixed start wins over what came before.
        p.blocks[3].block.pinned = Some(t("15:00"));
        assert_eq!(clocks(&p)[3], ("15:00".into(), "16:00".into()));
        // A skipped block that never started takes no time.
        p.blocks[2].skipped = true;
        let slots = schedule(&p, FOUR());
        assert_eq!(slots[2].start, slots[2].end);
    }

    #[test]
    fn times_after_midnight_belong_to_the_night() {
        let date = d("2026-12-01");
        let night = at(date, t("00:30"), FOUR());
        let evening = at(date, t("23:30"), FOUR());
        assert_eq!(night - evening, 3600);
    }

    #[test]
    fn measures_blocks_and_counts_the_goal() {
        let p = plan();
        let slots = schedule(&p, FOUR());
        let s0 = slots[0].start;
        let logs = Logs {
            // 50 minutes of tokio in the first hour, written each minute.
            watch: (1..=50)
                .map(|m| (s0 + m * 60, "tokio".to_owned(), 60.0))
                .chain([(s0 + 30 * 60, "other".to_owned(), 600.0)])
                .collect(),
            // The book open for 30 minutes of its hour.
            reading: (0..30).map(|m| (slots[2].start / 60 + m, 7)).collect(),
            commits: vec![],
        };
        let mut p = p;
        p.blocks[3].logged = 60;
        let day = PlanDay::new(&p, &logs, FOUR(), slots[3].end + 1);
        let done: Vec<f64> = day.blocks.iter().map(|b| b.done).collect();
        assert_eq!(done, [50.0, 0.0, 30.0, 60.0]);
        let followed: Vec<bool> = day.blocks.iter().map(BlockStatus::followed).collect();
        assert_eq!(followed, [true, false, false, true]);
        // 2 of 3 counted blocks, 3 needed (80% of 3, rounded up).
        assert_eq!(day.tally(), (2, 3));
        assert_eq!(day.needed(), 3);
        assert!(!day.met());
        assert!((day.share() - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(day.progress_text(), "2 of 3 blocks followed");
    }

    #[test]
    fn current_block_and_states() {
        let p = plan();
        let slots = schedule(&p, FOUR());
        let day = PlanDay::new(&p, &Logs::default(), FOUR(), slots[1].start + 600);
        assert_eq!(day.current().map(|b| b.ord), Some(1));
        assert_eq!(day.blocks[0].state, State::Past);
        assert_eq!(day.next_up().map(|b| b.ord), Some(2));
        assert_eq!(day.current().unwrap().left(slots[1].start + 600), 50);
    }

    #[test]
    fn auto_picks_deadline_courses_then_least_studied() {
        let mut p = plan();
        p.blocks.push(hour(Kind::Study, Target::Auto));
        let slots = schedule(&p, FOUR());
        let day = Slot {
            start: slots[0].start,
            end: slots[4].end,
        };
        let logs = Logs {
            watch: vec![(slots[0].start + 60, "tokio".into(), 1200.0)],
            ..Logs::default()
        };
        assert_eq!(pick_auto(&p, &[], &logs, day), Some(Target::Book(7)));
        assert_eq!(
            pick_auto(
                &p,
                &[("rust".into(), 600.0), ("go".into(), 0.0)],
                &logs,
                day
            ),
            Some(Target::Course("rust".into()))
        );
    }

    #[test]
    fn stores_templates_and_days() {
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = Config::default();
        let date = d("2026-12-01");
        let blocks = vec![
            Block::new(Kind::Study, Target::Course("tokio".into()), "", 60),
            Block::new(Kind::Free, Target::None, "Entertain", 60),
        ];
        let a = save_template(&conn, None, "Normal day", t("10:30"), false, &blocks).unwrap();
        assert!(save_template(&conn, None, "normal DAY", t("10:30"), false, &blocks).is_err());
        let b = save_template(&conn, None, "Recording", t("09:00"), true, &blocks[..1]).unwrap();
        let list = templates(&conn).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().find(|t| t.id == b).unwrap().is_default);
        assert!(!list.iter().find(|t| t.id == a).unwrap().is_default);
        assert_eq!(list.iter().find(|t| t.id == a).unwrap().blocks, blocks);

        ensure_day(&conn, &cfg, date).unwrap();
        let day = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!((day.template, day.blocks.len()), (Some(b), 1));
        assert_eq!(clock(day.start), "09:00");

        use_template(&conn, &cfg, date, a).unwrap();
        let start_ts = day_plan(&conn, date).unwrap().unwrap().start;
        let in_first = start_ts + 600;
        extend(&conn, &cfg, date, in_first, 15).unwrap();
        next(&conn, &cfg, date, in_first + 60, false).unwrap();
        let day = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(day.blocks[0].extra, 15);
        assert_eq!(day.blocks[0].ended_at, Some(in_first + 60));

        // Editing the day keeps what happened to a block that stayed.
        let mut edited = blocks.clone();
        edited[1].minutes = 30;
        set_day_blocks(&conn, &cfg, date, t("10:30"), &edited).unwrap();
        let day = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(day.blocks[0].ended_at, Some(in_first + 60));
        assert_eq!(day.blocks[1].block.minutes, 30);

        start(&conn, date, in_first).unwrap();
        let day = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!((day.start, day.blocks[0].ended_at), (in_first, None));

        delete_template(&conn, b).unwrap();
        assert!(templates(&conn).unwrap()[0].is_default);
    }

    #[test]
    fn logging_a_habit_block_updates_the_habit() {
        use crate::habits::{self, Unit};
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = Config::default();
        let date = d("2026-12-01");
        let edit = habits::add(&conn, "Video editing", Unit::Minutes, 120, date).unwrap();
        let blocks = vec![Block::new(Kind::Work, Target::Habit(edit), "", 60)];
        let id = save_template(&conn, None, "Day", t("22:30"), true, &blocks).unwrap();
        use_template(&conn, &cfg, date, id).unwrap();
        habits::set_amount(&conn, edit, date, 20).unwrap();
        log(&conn, date, 0, 60).unwrap();
        log(&conn, date, 0, 50).unwrap();
        assert_eq!(habits::daily(&conn).unwrap(), [(date, edit, 70)]);
        assert_eq!(day_plan(&conn, date).unwrap().unwrap().blocks[0].logged, 50);
    }
}
