//! Day plans: the day split into hour blocks of study, work and free time, such as an hour of a
//! course, an hour off, then two hours of video editing.
//!
//! Each weekday has its own plan, repeated every week: this Sunday's plan is next Sunday's too.
//! Each day gets its own copy, made from its weekday's plan the first time the day is looked at;
//! that copy also records what happened to each block, and changing it changes that day only.
//!
//! The timetable is fixed: the first block starts when the study day does (`day_starts_at`), the
//! others follow it hour by hour, and their times never move once a block of the day was started. Nothing starts by itself, and only the block whose time it is can be started, once.
//! Starting it ends the one that was running. A block runs until its time is over at the latest,
//! then stops by itself without starting the next, so starting tokio at 13:44 when the next block
//! is at 14:30 gives it 46 minutes. A block whose time passed without being started is skipped.
//!
//! The last [`BREAK_MINUTES`] of each hour of a study or work block are a break, at a fixed time
//! too: 55 minutes of work, then 5 off until the hour is over, however late the block started.
//! Breaks aren't part of the time a block is measured against.
//!
//! A study or work block is followed when most of its time was spent on its target: watching the
//! course, having the book open, committing to the project, or logging it (habits and blocks
//! without a target), whose time is saved by itself when they end. Following most blocks is one
//! of the day's goals.

use crate::config::Config;
use crate::db;
use anyhow::{Result, bail};
use chrono::{Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Weekday};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::BTreeMap;

/// The share of a block's time that must be spent on it for it to count as followed.
pub const FOLLOWED_SHARE: f64 = 0.75;
/// The share of a day's study and work blocks that must be followed to meet the plan goal.
pub const GOAL_SHARE: f64 = 0.8;
/// Each hour of a study or work block ends with a break this long.
pub const BREAK_MINUTES: i64 = 5;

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
    /// A whole number of hours, in minutes.
    pub minutes: i64,
}

impl Block {
    pub fn new(kind: Kind, target: Target, label: &str, minutes: i64) -> Self {
        Self {
            kind,
            target,
            label: label.to_owned(),
            minutes,
        }
    }

    pub fn hours(&self) -> i64 {
        self.minutes / 60
    }
}

/// A block's length rounded to whole hours, at least one.
fn whole_hours(minutes: i64) -> i64 {
    ((minutes + 30) / 60).max(1) * 60
}

/// The week, from Saturday, in the order days are listed in.
pub const WEEK: [Weekday; 7] = [
    Weekday::Sat,
    Weekday::Sun,
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
];

/// "Mon".
pub fn day_name(day: Weekday) -> &'static str {
    ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][day.num_days_from_monday() as usize]
}

/// "Monday".
pub fn full_day_name(day: Weekday) -> &'static str {
    [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ][day.num_days_from_monday() as usize]
}

/// One weekday's plan, used every week: each new day on that weekday starts with a copy of it.
#[derive(Debug, Clone, PartialEq)]
pub struct WeekPlan {
    pub day: Weekday,
    pub blocks: Vec<Block>,
}

impl WeekPlan {
    pub fn hours(&self) -> i64 {
        self.blocks.iter().map(Block::hours).sum()
    }

    /// "04:00–16:00  ·  12 blocks  ·  12h", for a day starting at 04:00.
    pub fn summary(&self, day_start: NaiveTime) -> String {
        summary(day_start, &self.blocks)
    }
}

/// A plan kept by name, such as "Default day", to put on any weekday or on today.
#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    pub id: i64,
    pub name: String,
    pub blocks: Vec<Block>,
}

impl Template {
    /// "04:00–22:00  ·  11 blocks  ·  18h", for a day starting at 04:00.
    pub fn summary(&self, day_start: NaiveTime) -> String {
        summary(day_start, &self.blocks)
    }
}

/// "04:00–16:00  ·  12 blocks  ·  12h"
fn summary(start: NaiveTime, blocks: &[Block]) -> String {
    let hours: i64 = blocks.iter().map(Block::hours).sum();
    format!(
        "{}–{}  ·  {} {}  ·  {}h",
        start.format("%H:%M"),
        (start + Duration::hours(hours)).format("%H:%M"),
        blocks.len(),
        if blocks.len() == 1 { "block" } else { "blocks" },
        hours
    )
}

/// The plan of `date`'s weekday.
pub fn plan_for(week: &[WeekPlan], date: NaiveDate) -> Option<&WeekPlan> {
    week.iter().find(|p| p.day == date.weekday())
}

/// Blocks as they're stored: names trimmed and lengths in whole hours.
pub fn stored(blocks: &[Block]) -> Vec<Block> {
    blocks
        .iter()
        .map(|b| Block {
            label: b.label.trim().to_owned(),
            minutes: whole_hours(b.minutes),
            ..b.clone()
        })
        .collect()
}

/// A block of one day, with what happened to it.
#[derive(Debug, Clone, PartialEq)]
pub struct DayBlock {
    pub block: Block,
    /// When you started it.
    pub started_at: Option<i64>,
    /// When it ended: you started another block, or stopped it.
    pub ended_at: Option<i64>,
    /// What an Auto block picked when it started.
    pub picked: Option<Target>,
    /// Minutes logged by hand, for habits and blocks without a target.
    pub logged: i64,
    /// When it was last resumed after it ended.
    pub resumed_at: Option<i64>,
}

impl DayBlock {
    fn new(block: Block) -> Self {
        Self {
            block,
            started_at: None,
            ended_at: None,
            picked: None,
            logged: 0,
            resumed_at: None,
        }
    }

    /// The target, with an Auto block's pick.
    pub fn target(&self) -> &Target {
        self.picked.as_ref().unwrap_or(&self.block.target)
    }

    pub fn is_running(&self) -> bool {
        self.started_at.is_some() && self.ended_at.is_none()
    }

    /// The minutes logged once it has run until `end`, for a block logged by hand: those it ran,
    /// or those already logged if more. Breaks aren't logged. A block resumed (in older versions)
    /// adds the minutes since it was resumed. Measured blocks and free time without a target stay
    /// as they are. `slot` is its place in the timetable.
    fn logged_until(&self, slot: Slot, end: i64) -> i64 {
        let target = self.target();
        let Some(start) = self.started_at else {
            return self.logged;
        };
        if !target.is_logged() || (*target == Target::None && !self.block.kind.counts()) {
            return self.logged;
        }
        let minutes = |from: i64| {
            let ran = Slot { start: from, end };
            (work_seconds(self.block.kind, slot, ran) + 30) / 60
        };
        match self.resumed_at {
            Some(resumed) => self.logged + minutes(resumed),
            None => self.logged.max(minutes(start)),
        }
    }

    /// When it started, unless it ended before its time `slot` began (started early and left at
    /// once, in older versions), which counts as never started.
    fn started_in(&self, slot: Slot) -> Option<i64> {
        self.started_at
            .filter(|_| self.ended_at.is_none_or(|end| end > slot.start))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayPlan {
    pub date: NaiveDate,
    /// When the first block is due (unix seconds).
    pub start: i64,
    pub blocks: Vec<DayBlock>,
}

/// A stretch of time, in unix seconds.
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

/// Each block's place in the timetable: one after another from the plan's start. These never
/// move, whenever the blocks are actually started.
pub fn schedule(plan: &DayPlan) -> Vec<Slot> {
    let mut t = plan.start;
    plan.blocks
        .iter()
        .map(|b| {
            let slot = Slot {
                start: t,
                end: t + b.block.minutes.max(0) * 60,
            };
            t = slot.end;
            slot
        })
        .collect()
}

/// The breaks of a block of `kind` at `slot`: the end of each of its hours. Free time has none.
pub fn breaks(kind: Kind, slot: Slot) -> impl Iterator<Item = Slot> {
    let hours = if kind.counts() {
        (slot.end - slot.start).max(0) / 3600
    } else {
        0
    };
    (1..=hours).map(move |hour| {
        let end = slot.start + hour * 3600;
        Slot {
            start: end - BREAK_MINUTES * 60,
            end,
        }
    })
}

/// The seconds of `ran` outside the breaks of a block of `kind` at `slot`.
fn work_seconds(kind: Kind, slot: Slot, ran: Slot) -> i64 {
    let off: i64 = breaks(kind, slot)
        .map(|b| (b.end.min(ran.end) - b.start.max(ran.start)).max(0))
        .sum();
    (ran.end - ran.start).max(0) - off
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

    /// Minutes spent on `target` during `slot`, at most the slot's length; for targets logged by
    /// hand, `logged`.
    pub fn minutes(&self, target: &Target, slot: Slot, logged: i64) -> f64 {
        let measured = match target {
            Target::None | Target::Habit(_) => return logged.max(0) as f64,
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
        // An empty sum is -0.0, which would print as "-0"; adding 0.0 makes it 0.0.
        measured.clamp(0.0, slot.minutes()) + 0.0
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
    /// Not started, and its time hasn't come.
    Upcoming,
    /// Not started, and its time is now.
    Due,
    /// Not started, and its time is over: skipped.
    Missed,
    Running,
    /// Started, then ended by starting another block, stopping it, or its time being over.
    Done,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockStatus {
    pub ord: usize,
    pub day: DayBlock,
    /// Its place in the timetable.
    pub slot: Slot,
    pub state: State,
    /// From when it started until it ended, or until now while it runs.
    pub ran: Option<Slot>,
    /// Minutes spent on it.
    pub done: f64,
}

impl BlockStatus {
    /// The minutes it had, without breaks: from when it started until the next block's time when
    /// started late, its whole slot when started on time or early.
    pub fn length(&self) -> f64 {
        match self.ran {
            Some(ran) if ran.start <= self.slot.start => self.planned(),
            Some(ran) if ran.start < self.slot.end => self.work_minutes(Slot {
                start: ran.start,
                end: self.slot.end,
            }),
            Some(ran) => ran.minutes(),
            None => self.planned(),
        }
    }

    /// The minutes of `ran` outside its breaks.
    fn work_minutes(&self, ran: Slot) -> f64 {
        work_seconds(self.day.block.kind, self.slot, ran) as f64 / 60.0
    }

    /// The minutes of its time in the timetable, without breaks.
    fn planned(&self) -> f64 {
        self.work_minutes(self.slot)
    }

    /// The break it's in, while it runs.
    pub fn on_break(&self, now: i64) -> Option<Slot> {
        self.breaks().find(|b| b.contains(now))
    }

    /// Its next break, while it runs.
    pub fn next_break(&self, now: i64) -> Option<Slot> {
        self.breaks().find(|b| now < b.start)
    }

    /// The break it came back from in the last [`BREAK_MINUTES`], while it runs.
    pub fn back_from_break(&self, now: i64) -> Option<Slot> {
        let started = self.ran?.start;
        self.breaks()
            .find(|b| started < b.end && b.end <= now && now < b.end + BREAK_MINUTES * 60)
    }

    /// Its breaks while it runs; none otherwise.
    fn breaks(&self) -> impl Iterator<Item = Slot> {
        let running = self.state == State::Running;
        breaks(self.day.block.kind, self.slot).filter(move |_| running)
    }

    /// 0 to 1: how much of its time was spent on it.
    pub fn share(&self) -> f64 {
        let length = self.length();
        if length <= 0.0 {
            return 0.0;
        }
        (self.done / length).clamp(0.0, 1.0)
    }

    /// 0 to 1: how much of its whole time in the timetable, without breaks, was spent on it,
    /// however late it was started. Being followed is measured from when it started (see [`Self::length`]), so a
    /// block can be followed long before this is full.
    pub fn progress(&self) -> f64 {
        let planned = self.planned();
        if planned <= 0.0 {
            return 0.0;
        }
        (self.done / planned).clamp(0.0, 1.0)
    }

    /// Whether all of its time in the timetable but the breaks was spent on it (to the minute).
    pub fn complete(&self) -> bool {
        self.counts() && self.done >= self.planned() - 0.5
    }

    /// Whole minutes of its time in the timetable, without breaks.
    pub fn planned_minutes(&self) -> i64 {
        self.planned().round() as i64
    }

    pub fn followed(&self) -> bool {
        self.counts() && self.ran.is_some() && self.share() >= FOLLOWED_SHARE - 1e-9
    }

    pub fn counts(&self) -> bool {
        self.day.block.kind.counts()
    }

    /// Minutes until the next block's time; negative once it's past.
    pub fn left(&self, now: i64) -> i64 {
        let secs = self.slot.end - now;
        if secs >= 0 {
            (secs + 59) / 60
        } else {
            secs / 60
        }
    }

    /// Minutes it was started after its time, if any.
    pub fn late(&self) -> i64 {
        self.day
            .started_at
            .map_or(0, |s| ((s - self.slot.start) / 60).max(0))
    }

    /// Whole minutes it ran, at most its time in the timetable.
    pub fn ran_minutes(&self) -> i64 {
        self.ran.map_or(0, |r| (r.end - r.start + 30) / 60)
    }
}

/// A day's plan with each block's times and what was done.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanDay {
    pub date: NaiveDate,
    pub blocks: Vec<BlockStatus>,
}

impl PlanDay {
    pub fn new(plan: &DayPlan, logs: &Logs, day_start: NaiveTime, now: i64) -> Self {
        // A block runs until its time is over at the latest, and stops counting when the study
        // day is over.
        let day_end = at(plan.date + Duration::days(1), day_start, day_start);
        let blocks = plan
            .blocks
            .iter()
            .zip(schedule(plan))
            .enumerate()
            .map(|(ord, (day, slot))| {
                let started = day.started_in(slot);
                let ran = started.map(|start| Slot {
                    start,
                    end: day
                        .ended_at
                        .unwrap_or(now.min(day_end))
                        .min(slot.end)
                        .max(start),
                });
                let state = match (started, day.ended_at) {
                    (Some(_), Some(_)) => State::Done,
                    (Some(_), None) if slot.end <= now => State::Done,
                    (Some(_), None) => State::Running,
                    _ if slot.end <= now => State::Missed,
                    _ if slot.start <= now => State::Due,
                    _ => State::Upcoming,
                };
                // The minutes of a block logged by hand are saved when it ends; until then they
                // count as they pass.
                let logged = match ran {
                    Some(r) if day.ended_at.is_none() => day.logged_until(slot, r.end),
                    _ => day.logged,
                };
                // Study during a break makes up for minutes missed before it, but never counts
                // for more than the time outside the breaks.
                let done = ran.map_or(0.0, |r| {
                    let minutes = logs.minutes(day.target(), r, logged);
                    if day.target().is_logged() {
                        minutes
                    } else {
                        minutes.min(work_seconds(day.block.kind, slot, r) as f64 / 60.0)
                    }
                });
                BlockStatus {
                    ord,
                    done,
                    day: day.clone(),
                    slot,
                    state,
                    ran,
                }
            })
            .collect();
        Self {
            date: plan.date,
            blocks,
        }
    }

    pub fn running(&self) -> Option<&BlockStatus> {
        self.blocks.iter().find(|b| b.state == State::Running)
    }

    /// The block whose time it is, if it hasn't been started.
    pub fn due(&self) -> Option<&BlockStatus> {
        self.blocks.iter().find(|b| b.state == State::Due)
    }

    pub fn next_up(&self) -> Option<&BlockStatus> {
        self.blocks.iter().find(|b| b.state == State::Upcoming)
    }

    /// The block Start begins: the one whose time it is, if it hasn't been started. No other
    /// block can be started.
    pub fn to_start(&self) -> Option<&BlockStatus> {
        self.due()
    }

    /// Whether every block's time is over and nothing runs.
    pub fn is_over(&self) -> bool {
        self.blocks
            .iter()
            .all(|b| matches!(b.state, State::Done | State::Missed))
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
    Ok(Block {
        kind: Kind::parse(&kind),
        target: Target::from_db(&target_kind, &target_ref),
        label: r.get(at + 3)?,
        minutes: r.get(at + 4)?,
    })
}

const BLOCK_COLS: &str = "kind, target_kind, target_ref, label, minutes";

fn block_params(b: &Block) -> (String, &'static str, String, String, i64) {
    let (target_kind, target_ref) = b.target.to_db();
    (
        b.kind.as_str().to_owned(),
        target_kind,
        target_ref,
        b.label.trim().to_owned(),
        whole_hours(b.minutes),
    )
}

/// The weekdays that have a plan, from Saturday.
pub fn week(conn: &Connection) -> Result<Vec<WeekPlan>> {
    let mut stmt = conn.prepare("SELECT weekday FROM week_plans")?;
    let planned: Vec<u8> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut blocks = conn.prepare(&format!(
        "SELECT {BLOCK_COLS} FROM week_plan_blocks WHERE weekday = ?1 ORDER BY ord"
    ))?;
    let mut out = Vec::new();
    for day in WEEK {
        let n = day.num_days_from_monday() as u8;
        if !planned.contains(&n) {
            continue;
        }
        out.push(WeekPlan {
            day,
            blocks: blocks
                .query_map([n], |r| block_from_row(r, 0))?
                .collect::<rusqlite::Result<_>>()?,
        });
    }
    Ok(out)
}

pub fn week_plan(conn: &Connection, day: Weekday) -> Result<Option<WeekPlan>> {
    Ok(week(conn)?.into_iter().find(|p| p.day == day))
}

/// Sets `day`'s plan for every week; no blocks leave the day without a plan. Lengths are
/// rounded to whole hours. Days already planned keep their blocks.
pub fn save_week_day(conn: &Connection, day: Weekday, blocks: &[Block]) -> Result<()> {
    db::atomically(conn, || write_week_day(conn, day, blocks))
}

fn write_week_day(conn: &Connection, day: Weekday, blocks: &[Block]) -> Result<()> {
    let n = day.num_days_from_monday();
    conn.execute("DELETE FROM week_plans WHERE weekday = ?1", [n])?;
    if blocks.is_empty() {
        return Ok(());
    }
    // `start` is from when each plan had its own; they all start with the day now.
    conn.execute(
        "INSERT INTO week_plans (weekday, start) VALUES (?1, '')",
        [n],
    )?;
    for (ord, b) in blocks.iter().enumerate() {
        let (kind, tk, tr, label, minutes) = block_params(b);
        conn.execute(
            &format!(
                "INSERT INTO week_plan_blocks (weekday, ord, {BLOCK_COLS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
            ),
            params![n, ord as i64, kind, tk, tr, label, minutes],
        )?;
    }
    Ok(())
}

/// Gives each of `to` the same plan as `from`, or no plan when `from` has none.
pub fn copy_week_day(conn: &Connection, from: Weekday, to: &[Weekday]) -> Result<()> {
    db::atomically(conn, || {
        let blocks = week_plan(conn, from)?.map_or(Vec::new(), |p| p.blocks);
        for &day in to.iter().filter(|&&d| d != from) {
            write_week_day(conn, day, &blocks)?;
        }
        Ok(())
    })
}

/// Every template, by name.
pub fn templates(conn: &Connection) -> Result<Vec<Template>> {
    let mut stmt = conn.prepare("SELECT id, name FROM plan_templates ORDER BY name")?;
    let heads: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut blocks = conn.prepare(&format!(
        "SELECT {BLOCK_COLS} FROM plan_template_blocks WHERE template_id = ?1 ORDER BY ord"
    ))?;
    let mut out = Vec::new();
    for (id, name) in heads {
        out.push(Template {
            id,
            name,
            blocks: blocks
                .query_map([id], |r| block_from_row(r, 0))?
                .collect::<rusqlite::Result<_>>()?,
        });
    }
    Ok(out)
}

pub fn template(conn: &Connection, id: i64) -> Result<Template> {
    match templates(conn)?.into_iter().find(|t| t.id == id) {
        Some(t) => Ok(t),
        None => bail!("that template no longer exists"),
    }
}

/// Keeps a plan as the template `name`, replacing the one of that name (case ignored).
pub fn save_template(conn: &Connection, name: &str, blocks: &[Block]) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail!("a template needs a name");
    }
    if blocks.is_empty() {
        bail!("a template needs blocks");
    }
    db::atomically(conn, || {
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM plan_templates WHERE name = ?1",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        let id = match id {
            Some(id) => {
                conn.execute(
                    "UPDATE plan_templates SET name = ?2 WHERE id = ?1",
                    params![id, name],
                )?;
                conn.execute(
                    "DELETE FROM plan_template_blocks WHERE template_id = ?1",
                    [id],
                )?;
                id
            }
            None => {
                // `start` is unused, as in `write_week_day`.
                conn.execute(
                    "INSERT INTO plan_templates (name, start) VALUES (?1, '')",
                    [name],
                )?;
                conn.last_insert_rowid()
            }
        };
        for (ord, b) in blocks.iter().enumerate() {
            let (kind, tk, tr, label, minutes) = block_params(b);
            conn.execute(
                &format!(
                    "INSERT INTO plan_template_blocks (template_id, ord, {BLOCK_COLS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
                ),
                params![id, ord as i64, kind, tk, tr, label, minutes],
            )?;
        }
        Ok(())
    })
}

pub fn delete_template(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM plan_templates WHERE id = ?1", [id])?;
    Ok(())
}

/// Makes the template `id` the plan of each of `days`, every week.
pub fn use_template_on(conn: &Connection, id: i64, days: &[Weekday]) -> Result<()> {
    db::atomically(conn, || {
        let t = template(conn, id)?;
        for &day in days {
            write_week_day(conn, day, &t.blocks)?;
        }
        Ok(())
    })
}

/// Gives `date` the blocks of the template `id`. A block that stays the same at the same place
/// keeps what happened to it.
pub fn use_template(conn: &Connection, cfg: &Config, date: NaiveDate, id: i64) -> Result<()> {
    db::atomically(conn, || {
        let t = template(conn, id)?;
        set_day_blocks(conn, cfg, date, &t.blocks)
    })
}

/// Every day's plan, by date.
pub fn day_plans(conn: &Connection) -> Result<BTreeMap<NaiveDate, DayPlan>> {
    let mut stmt = conn.prepare("SELECT date, start FROM day_plans")?;
    let heads: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut blocks = conn.prepare(&format!(
        "SELECT {BLOCK_COLS}, started_at, ended_at, picked_kind, picked_ref, logged, resumed_at
         FROM day_plan_blocks WHERE date = ?1 ORDER BY ord"
    ))?;
    let mut out = BTreeMap::new();
    for (date_text, start) in heads {
        let Ok(date) = NaiveDate::parse_from_str(&date_text, "%Y-%m-%d") else {
            continue;
        };
        let rows = blocks.query_map([&date_text], |r| {
            let picked_kind: Option<String> = r.get(7)?;
            let picked_ref: Option<String> = r.get(8)?;
            Ok(DayBlock {
                block: block_from_row(r, 0)?,
                started_at: r.get(5)?,
                ended_at: r.get(6)?,
                picked: picked_kind.map(|k| Target::from_db(&k, &picked_ref.unwrap_or_default())),
                logged: r.get(9)?,
                resumed_at: r.get(10)?,
            })
        })?;
        out.insert(
            date,
            DayPlan {
                date,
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

/// Writes a day's plan, replacing what was there. Call it inside [`db::atomically`], together
/// with reading the plan: otherwise another process can read the day half written, and write
/// that back.
fn write_day(conn: &Connection, plan: &DayPlan) -> Result<()> {
    let date = plan.date.to_string();
    conn.execute("DELETE FROM day_plans WHERE date = ?1", [&date])?;
    conn.execute(
        "INSERT INTO day_plans (date, start) VALUES (?1, ?2)",
        params![date, plan.start],
    )?;
    for (ord, d) in plan.blocks.iter().enumerate() {
        let (kind, tk, tr, label, minutes) = block_params(&d.block);
        let picked = d.picked.as_ref().map(Target::to_db);
        conn.execute(
            &format!(
                "INSERT INTO day_plan_blocks (date, ord, {BLOCK_COLS}, started_at, ended_at,
                     picked_kind, picked_ref, logged, resumed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
            ),
            params![
                date,
                ord as i64,
                kind,
                tk,
                tr,
                label,
                minutes,
                d.started_at,
                d.ended_at,
                picked.as_ref().map(|p| p.0),
                picked.map(|p| p.1),
                d.logged,
                d.resumed_at
            ],
        )?;
    }
    Ok(())
}

fn from_week(p: &WeekPlan, date: NaiveDate, day_start: NaiveTime) -> DayPlan {
    DayPlan {
        date,
        start: at(date, day_start, day_start),
        blocks: p.blocks.iter().cloned().map(DayBlock::new).collect(),
    }
}

/// Gives `date` a copy of its weekday's plan if it has no plan yet. A plan it has moves to the
/// day's start when that changed, unless a block was already started.
pub fn ensure_day(conn: &Connection, cfg: &Config, date: NaiveDate) -> Result<()> {
    db::atomically(conn, || {
        if let Some(plan) = day_plan(conn, date)? {
            let start = start_of_day(Some(&plan), cfg, date);
            if start != plan.start {
                conn.execute(
                    "UPDATE day_plans SET start = ?2 WHERE date = ?1",
                    params![date.to_string(), start],
                )?;
            }
            return Ok(());
        }
        if let Some(p) = week_plan(conn, date.weekday())? {
            write_day(conn, &from_week(&p, date, cfg.day_start()))?;
        }
        Ok(())
    })
}

/// When `date`'s first block starts: with the study day. A day that had a block started keeps the
/// times it has, so what was done stays in its block's time.
fn start_of_day(plan: Option<&DayPlan>, cfg: &Config, date: NaiveDate) -> i64 {
    match plan {
        Some(p) if p.blocks.iter().any(|b| b.started_at.is_some()) => p.start,
        _ => at(date, cfg.day_start(), cfg.day_start()),
    }
}

/// Whether `plan` still has `week`'s blocks, as they were given.
fn follows(plan: &DayPlan, week: &WeekPlan) -> bool {
    plan.blocks.iter().map(|b| &b.block).eq(&week.blocks)
}

/// Runs `change`, which changes weekdays' plans, and makes `today` follow its weekday's new
/// plan: when today had none, or still had its weekday's plan as it was. A today changed on its
/// own keeps its blocks, and so does a today whose weekday's plan is cleared. A block that stays
/// the same at the same place keeps what happened to it.
pub fn change_week(
    conn: &Connection,
    cfg: &Config,
    today: NaiveDate,
    change: impl FnOnce() -> Result<()>,
) -> Result<()> {
    db::atomically(conn, || {
        let old = week_plan(conn, today.weekday())?;
        let followed = match (day_plan(conn, today)?, &old) {
            (None, _) => true,
            (Some(plan), Some(old)) => follows(&plan, old),
            (Some(_), None) => false,
        };
        change()?;
        match week_plan(conn, today.weekday())? {
            Some(new) if followed => set_day_blocks(conn, cfg, today, &new.blocks),
            _ => Ok(()),
        }
    })
}

/// Gives `date` the blocks of `day`'s plan, which can be another weekday's. A block that stays the
/// same at the same place keeps what happened to it.
pub fn use_weekday(conn: &Connection, cfg: &Config, date: NaiveDate, day: Weekday) -> Result<()> {
    db::atomically(conn, || {
        let Some(p) = week_plan(conn, day)? else {
            bail!("{} has no plan", full_day_name(day));
        };
        set_day_blocks(conn, cfg, date, &p.blocks)
    })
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
    blocks: &[Block],
) -> Result<()> {
    db::atomically(conn, || {
        if blocks.is_empty() {
            return clear_day(conn, date);
        }
        let old = day_plan(conn, date)?;
        let old_blocks = old.as_ref().map(|p| p.blocks.as_slice()).unwrap_or(&[]);
        let plan = DayPlan {
            date,
            start: start_of_day(old.as_ref(), cfg, date),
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
    })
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

/// Ends every block left running past its time, at the end of its time, and saves the time it
/// ran (see [`save_time_spent`]). Nothing else starts.
pub fn end_overdue(conn: &Connection, now: i64) -> Result<()> {
    let overdue = |plan: &DayPlan| -> Vec<(usize, i64)> {
        plan.blocks
            .iter()
            .zip(schedule(plan))
            .enumerate()
            .filter(|(_, (b, slot))| b.is_running() && slot.end <= now)
            .map(|(i, (b, slot))| (i, b.started_at.map_or(slot.end, |s| slot.end.max(s))))
            .collect()
    };
    // Every refresh comes here, so nothing is locked or written unless a block has to end.
    if day_plans(conn)?.values().all(|p| overdue(p).is_empty()) {
        return Ok(());
    }
    db::atomically(conn, || {
        // Read again: another process may have just ended them.
        for (date, mut plan) in day_plans(conn)? {
            let ended = overdue(&plan);
            if ended.is_empty() {
                continue;
            }
            for &(i, end) in &ended {
                plan.blocks[i].ended_at = Some(end);
            }
            write_day(conn, &plan)?;
            for (i, _) in ended {
                save_time_spent(conn, date, i)?;
            }
        }
        Ok(())
    })
}

/// Starts the block at `ord` now, ending the one that was running and saving its time (see
/// [`save_time_spent`]). Only the block whose time it is can start, and only once.
pub fn start(conn: &Connection, date: NaiveDate, ord: usize, now: i64) -> Result<()> {
    db::atomically(conn, || {
        end_overdue(conn, now)?;
        let mut ended = None;
        update_day(conn, date, |plan| {
            let Some(slot) = schedule(plan).get(ord).copied() else {
                bail!("no such block");
            };
            if plan.blocks[ord].started_in(slot).is_some() {
                bail!("this block already ran; it can't start again");
            }
            if now < slot.start {
                bail!(
                    "this block’s time hasn’t come yet: it starts at {}",
                    clock(slot.start)
                );
            }
            if slot.end <= now {
                bail!("this block’s time is over, so it was skipped");
            }
            for (i, b) in plan.blocks.iter_mut().enumerate() {
                if b.is_running() {
                    b.ended_at = Some(now);
                    ended = Some(i);
                }
            }
            let b = &mut plan.blocks[ord];
            b.started_at = Some(now);
            b.ended_at = None;
            b.resumed_at = None;
            Ok(())
        })?;
        match ended {
            Some(i) => save_time_spent(conn, date, i),
            None => Ok(()),
        }
    })
}

/// Starts the block whose time it is (see [`PlanDay::to_start`]); returns its place.
pub fn start_next(conn: &Connection, cfg: &Config, date: NaiveDate, now: i64) -> Result<usize> {
    db::atomically(conn, || {
        end_overdue(conn, now)?;
        let Some(plan) = day_plan(conn, date)? else {
            bail!("today has no plan");
        };
        let day = PlanDay::new(&plan, &Logs::default(), cfg.day_start(), now);
        let Some(ord) = day.to_start().map(|b| b.ord) else {
            if day.running().is_some() {
                bail!("the block whose time it is is already running");
            }
            match day.next_up() {
                Some(n) => bail!(
                    "nothing to start now; the next block starts at {}",
                    clock(n.slot.start)
                ),
                None => bail!("no block left to start today"),
            }
        };
        start(conn, date, ord, now)?;
        Ok(ord)
    })
}

/// Ends the running block now, without starting another, and saves its time (see
/// [`save_time_spent`]).
pub fn stop(conn: &Connection, date: NaiveDate, now: i64) -> Result<()> {
    db::atomically(conn, || {
        end_overdue(conn, now)?;
        let mut ended = 0;
        update_day(conn, date, |plan| {
            let Some(i) = plan.blocks.iter().position(DayBlock::is_running) else {
                bail!("no block is running");
            };
            plan.blocks[i].ended_at = Some(now);
            ended = i;
            Ok(())
        })?;
        save_time_spent(conn, date, ended)
    })
}

/// When a block logged by hand ends, logs the minutes it ran (see [`DayBlock::logged_until`]), as
/// [`log`] does, so you don't have to log it yourself.
fn save_time_spent(conn: &Connection, date: NaiveDate, ord: usize) -> Result<()> {
    let Some(plan) = day_plan(conn, date)? else {
        return Ok(());
    };
    let Some(b) = plan.blocks.get(ord) else {
        return Ok(());
    };
    let Some(end) = b.ended_at else {
        return Ok(());
    };
    let total = b.logged_until(schedule(&plan)[ord], end);
    if total > b.logged {
        log(conn, date, ord, total)?;
    }
    Ok(())
}

/// Logs `minutes` spent on the block at `ord` by hand. A habit block also adds the change to
/// the habit: minutes for a minutes habit, one time for a count habit.
pub fn log(conn: &Connection, date: NaiveDate, ord: usize, minutes: i64) -> Result<()> {
    db::atomically(conn, || {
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
            let slot = schedule(plan)[ord];
            let b = &mut plan.blocks[ord];
            b.logged = minutes;
            // Logging a block that was never started counts it as done in its own time.
            if b.started_at.is_none() {
                b.started_at = Some(slot.start);
                b.ended_at = Some(slot.end);
            }
            Ok(())
        })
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

/// A plan to start from: study and free time taking turns, an hour each.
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

    fn four() -> NaiveTime {
        t("04:00")
    }

    /// A day starting at `time`, and its first block with it.
    fn starting(time: &str) -> Config {
        Config {
            day_starts_at: time.into(),
            ..Config::default()
        }
    }

    fn hour(kind: Kind, target: Target) -> DayBlock {
        DayBlock::new(Block::new(kind, target, "", 60))
    }

    fn plan() -> DayPlan {
        let date = d("2026-12-01");
        DayPlan {
            date,
            start: at(date, t("10:30"), four()),
            blocks: vec![
                hour(Kind::Study, Target::Course("tokio".into())),
                hour(Kind::Free, Target::None),
                hour(Kind::Study, Target::Book(7)),
                hour(Kind::Work, Target::Habit(1)),
            ],
        }
    }

    fn ts(p: &DayPlan, time: &str) -> i64 {
        at(p.date, t(time), four())
    }

    #[test]
    fn the_timetable_never_moves() {
        let mut p = plan();
        let before = schedule(&p);
        p.blocks[0].started_at = Some(ts(&p, "10:50"));
        p.blocks[0].ended_at = Some(ts(&p, "12:10"));
        assert_eq!(schedule(&p), before);
        let clocks: Vec<String> = before.iter().map(|s| clock(s.start)).collect();
        assert_eq!(clocks, ["10:30", "11:30", "12:30", "13:30"]);
    }

    #[test]
    fn times_after_midnight_belong_to_the_night() {
        let date = d("2026-12-01");
        let night = at(date, t("00:30"), four());
        let evening = at(date, t("23:30"), four());
        assert_eq!(night - evening, 3600);
    }

    #[test]
    fn nothing_starts_by_itself() {
        let p = plan();
        let now = ts(&p, "12:45");
        let day = PlanDay::new(&p, &Logs::default(), four(), now);
        let states: Vec<State> = day.blocks.iter().map(|b| b.state).collect();
        assert_eq!(
            states,
            [State::Missed, State::Missed, State::Due, State::Upcoming]
        );
        assert!(day.running().is_none());
        assert_eq!(day.to_start().map(|b| b.ord), Some(2));
    }

    #[test]
    fn a_late_start_gets_the_time_left_until_the_next_block() {
        let mut p = plan();
        // tokio is due at 10:30; started at 10:44, so it has 41 minutes until the break
        // at 11:25.
        p.blocks[0].started_at = Some(ts(&p, "10:44"));
        let s = ts(&p, "10:44");
        let logs = Logs {
            watch: (1..=35)
                .map(|m| (s + m * 60, "tokio".to_owned(), 60.0))
                .collect(),
            ..Logs::default()
        };
        let now = ts(&p, "11:25");
        let day = PlanDay::new(&p, &logs, four(), now);
        let b = &day.blocks[0];
        assert_eq!(b.state, State::Running);
        assert_eq!((b.length(), b.done, b.late()), (41.0, 35.0, 14));
        assert!(b.followed(), "35 of 41 minutes is over three quarters");
        assert_eq!(b.left(now), 5);
        assert_eq!(b.left(ts(&p, "11:40")), -10);

        // Left running past its time, it ends with its time, even before that's saved.
        let day = PlanDay::new(&p, &logs, four(), ts(&p, "12:10"));
        let b = &day.blocks[0];
        assert_eq!(b.state, State::Done);
        assert_eq!(b.ran.map(|r| clock(r.end)), Some("11:30".to_owned()));
        assert_eq!(b.ran_minutes(), 46);
        assert_eq!(day.due().map(|b| b.ord), Some(1));
    }

    #[test]
    fn only_the_block_whose_time_it_is_starts() {
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = starting("10:30");
        let date = d("2026-12-01");
        let blocks = vec![
            Block::new(Kind::Study, Target::Course("tokio".into()), "", 60),
            Block::new(Kind::Free, Target::None, "Entertain", 60),
            Block::new(Kind::Study, Target::Book(7), "", 60),
            Block::new(Kind::Work, Target::None, "Script", 60),
        ];
        set_day_blocks(&conn, &cfg, date, &blocks).unwrap();
        let p = day_plan(&conn, date).unwrap().unwrap();

        // Before the plan, nothing can start.
        assert!(start_next(&conn, &cfg, date, ts(&p, "10:20")).is_err());
        // At 10:44 the block whose time it is is tokio.
        assert_eq!(start_next(&conn, &cfg, date, ts(&p, "10:44")).unwrap(), 0);
        // It's running: nothing else to start, and it can't start twice.
        assert!(start_next(&conn, &cfg, date, ts(&p, "10:50")).is_err());
        assert!(start(&conn, date, 0, ts(&p, "10:50")).is_err());
        // Not the book before its time.
        assert!(start(&conn, date, 2, ts(&p, "10:50")).is_err());
        // Still on tokio at 11:40: it ended at 11:30 by itself, and Start begins Entertain.
        assert_eq!(start_next(&conn, &cfg, date, ts(&p, "11:40")).unwrap(), 1);
        let p = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(p.blocks[0].ended_at, Some(ts(&p, "11:30")));
        assert!(p.blocks[1].is_running());
        // Stopped, Entertain is done and can't be started again in what's left of its time.
        stop(&conn, date, ts(&p, "12:10")).unwrap();
        assert!(start_next(&conn, &cfg, date, ts(&p, "12:20")).is_err());
        assert!(stop(&conn, date, ts(&p, "12:20")).is_err());

        // Back at 14:05: the book's time went by, so it's skipped, and only Script can start.
        let day = PlanDay::new(
            &day_plan(&conn, date).unwrap().unwrap(),
            &Logs::default(),
            four(),
            ts(&p, "14:05"),
        );
        let states: Vec<State> = day.blocks.iter().map(|b| b.state).collect();
        assert_eq!(
            states,
            [State::Done, State::Done, State::Missed, State::Due]
        );
        assert!(start(&conn, date, 2, ts(&p, "14:05")).is_err());
        // A block started and ended before its time (older versions) never ran.
        conn.execute(
            "UPDATE day_plan_blocks SET started_at = ?1, ended_at = ?1 WHERE ord = 3",
            [ts(&p, "12:00")],
        )
        .unwrap();
        assert_eq!(start_next(&conn, &cfg, date, ts(&p, "14:05")).unwrap(), 3);
        // Nothing runs past the plan's end.
        end_overdue(&conn, ts(&p, "15:00")).unwrap();
        let p = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(p.blocks[3].ended_at, Some(ts(&p, "14:30")));
        assert_eq!(p.blocks[3].logged, 20, "25 minutes, 5 of them the break");
        assert!(start_next(&conn, &cfg, date, ts(&p, "15:00")).is_err());
    }

    #[test]
    fn measures_blocks_and_counts_the_goal() {
        let mut p = plan();
        let slots = schedule(&p);
        for b in p.blocks.iter_mut().zip(&slots) {
            b.0.started_at = Some(b.1.start);
            b.0.ended_at = Some(b.1.end);
        }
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
        p.blocks[3].logged = 60;
        let day = PlanDay::new(&p, &logs, four(), slots[3].end + 1);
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
        assert!(day.is_over());
    }

    #[test]
    fn auto_picks_deadline_courses_then_least_studied() {
        let mut p = plan();
        p.blocks.push(hour(Kind::Study, Target::Auto));
        let slots = schedule(&p);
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
    fn each_weekday_keeps_its_own_plan() {
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = Config::default();
        // 2026-12-01 is a Tuesday.
        let date = d("2026-12-01");
        let blocks = vec![
            Block::new(Kind::Study, Target::Course("tokio".into()), " Rust ", 60),
            Block::new(Kind::Free, Target::None, "Entertain", 100),
        ];
        save_week_day(&conn, Weekday::Tue, &blocks).unwrap();
        save_week_day(&conn, Weekday::Sun, &blocks[..1]).unwrap();
        let week = week(&conn).unwrap();
        let days: Vec<Weekday> = week.iter().map(|p| p.day).collect();
        assert_eq!(days, [Weekday::Sun, Weekday::Tue], "from Saturday");
        let tuesday = &week[1];
        assert_eq!(tuesday.blocks, stored(&blocks));
        assert_eq!(tuesday.blocks[0].label, "Rust");
        assert_eq!(tuesday.blocks[1].minutes, 120, "rounded to whole hours");
        assert_eq!(
            tuesday.summary(t("05:15")),
            "05:15–08:15  ·  2 blocks  ·  3h"
        );

        ensure_day(&conn, &cfg, date).unwrap();
        let day = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(
            (day.blocks.len(), clock(day.start)),
            (2, "04:00".to_owned())
        );
        // A day with a plan keeps it when its weekday's plan changes.
        save_week_day(&conn, Weekday::Tue, &blocks[..1]).unwrap();
        ensure_day(&conn, &cfg, date).unwrap();
        assert_eq!(day_plan(&conn, date).unwrap().unwrap().blocks.len(), 2);
        // Another weekday's plan, for today only.
        use_weekday(&conn, &cfg, date, Weekday::Sun).unwrap();
        let day = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(day.blocks.len(), 1);
        assert!(use_weekday(&conn, &cfg, date, Weekday::Mon).is_err());

        // Without a plan for Wednesday, a new Wednesday has none.
        ensure_day(&conn, &cfg, d("2026-12-02")).unwrap();
        assert!(day_plan(&conn, d("2026-12-02")).unwrap().is_none());

        // Copying Tuesday to Wednesday and Thursday; then clearing Tuesday leaves them alone.
        copy_week_day(
            &conn,
            Weekday::Tue,
            &[Weekday::Wed, Weekday::Thu, Weekday::Tue],
        )
        .unwrap();
        save_week_day(&conn, Weekday::Tue, &[]).unwrap();
        let week = super::week(&conn).unwrap();
        let days: Vec<Weekday> = week.iter().map(|p| p.day).collect();
        assert_eq!(days, [Weekday::Sun, Weekday::Wed, Weekday::Thu]);
        // Copying a day without a plan clears the others.
        copy_week_day(&conn, Weekday::Mon, &[Weekday::Wed]).unwrap();
        assert!(week_plan(&conn, Weekday::Wed).unwrap().is_none());
    }

    #[test]
    fn templates_are_kept_by_name_and_put_on_days() {
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = Config::default();
        let blocks = vec![
            Block::new(Kind::Free, Target::None, "Fajr", 60),
            Block::new(Kind::Work, Target::None, " CodeCrafters ", 90),
        ];
        assert!(save_template(&conn, "  ", &blocks).is_err());
        assert!(save_template(&conn, "Empty", &[]).is_err());
        save_template(&conn, "Default day", &blocks).unwrap();
        save_template(&conn, "Away", &blocks[..1]).unwrap();
        let all = templates(&conn).unwrap();
        let names: Vec<&str> = all.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Away", "Default day"]);
        let default = &all[1];
        assert_eq!(default.blocks, stored(&blocks));
        assert_eq!(default.summary(four()), "04:00–07:00  ·  2 blocks  ·  3h");

        // The same name, in other case, replaces it and keeps its id.
        save_template(&conn, "default DAY", &blocks[..1]).unwrap();
        let again = template(&conn, default.id).unwrap();
        assert_eq!(again.name, "default DAY");
        assert_eq!(again.blocks.len(), 1);
        assert_eq!(templates(&conn).unwrap().len(), 2);

        use_template_on(&conn, default.id, &[Weekday::Sun, Weekday::Mon]).unwrap();
        let week = super::week(&conn).unwrap();
        let days: Vec<(Weekday, usize)> = week.iter().map(|p| (p.day, p.blocks.len())).collect();
        assert_eq!(days, [(Weekday::Sun, 1), (Weekday::Mon, 1)]);

        let date = d("2026-12-01");
        use_template(&conn, &cfg, date, all[0].id).unwrap();
        let day = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(
            (clock(day.start), day.blocks.len()),
            ("04:00".to_owned(), 1)
        );

        // Deleting a template leaves the days it was put on alone.
        delete_template(&conn, default.id).unwrap();
        assert!(template(&conn, default.id).is_err());
        assert!(use_template_on(&conn, default.id, &[Weekday::Tue]).is_err());
        assert_eq!(super::week(&conn).unwrap().len(), 2);
        assert!(day_plan(&conn, date).unwrap().is_some());
    }

    #[test]
    fn editing_a_day_keeps_what_happened_to_blocks_that_stayed() {
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = starting("10:30");
        let date = d("2026-12-01");
        let blocks = vec![
            Block::new(Kind::Study, Target::Course("tokio".into()), "", 60),
            Block::new(Kind::Free, Target::None, "Entertain", 120),
        ];
        set_day_blocks(&conn, &cfg, date, &blocks).unwrap();
        let p = day_plan(&conn, date).unwrap().unwrap();
        start(&conn, date, 0, ts(&p, "10:40")).unwrap();
        let mut edited = blocks.clone();
        edited[1].minutes = 60;
        set_day_blocks(&conn, &cfg, date, &edited).unwrap();
        let p = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(p.blocks[0].started_at, Some(ts(&p, "10:40")));
        assert_eq!(p.blocks[1].block.minutes, 60);
    }

    #[test]
    fn today_follows_its_weekday_until_changed_on_its_own() {
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = starting("10:30");
        // 2026-12-01 is a Tuesday.
        let today = d("2026-12-01");
        let blocks = vec![
            Block::new(Kind::Study, Target::Course("tokio".into()), "", 60),
            Block::new(Kind::Free, Target::None, "Entertain", 120),
        ];
        let save = |blocks: &[Block]| {
            change_week(&conn, &cfg, today, || {
                save_week_day(&conn, Weekday::Tue, blocks)
            })
            .unwrap();
        };
        let today_blocks = || day_plan(&conn, today).unwrap().unwrap().blocks;

        // A today without a plan gets its weekday's.
        save(&blocks);
        assert_eq!(today_blocks().len(), 2);
        // It follows the weekday's changes, and a block that stayed keeps what happened to it.
        let p = day_plan(&conn, today).unwrap().unwrap();
        start(&conn, today, 0, ts(&p, "10:40")).unwrap();
        let mut edited = blocks.clone();
        edited[1].minutes = 60;
        save(&edited);
        let b = today_blocks();
        assert_eq!(b[1].block.minutes, 60);
        assert_eq!(b[0].started_at, Some(ts(&p, "10:40")));
        // Another weekday's plan leaves it alone.
        change_week(&conn, &cfg, today, || {
            save_week_day(&conn, Weekday::Wed, &blocks[..1])
        })
        .unwrap();
        assert_eq!(today_blocks().len(), 2);

        // A today changed on its own keeps its blocks.
        set_day_blocks(&conn, &cfg, today, &blocks[..1]).unwrap();
        save(&blocks);
        assert_eq!(today_blocks().len(), 1);
        // Until it takes its weekday's plan again.
        use_weekday(&conn, &cfg, today, Weekday::Tue).unwrap();
        save(&edited);
        assert_eq!(today_blocks()[1].block.minutes, 60);

        // Clearing the weekday's plan leaves today its blocks.
        save(&[]);
        assert_eq!(today_blocks().len(), 2);
    }

    #[test]
    fn the_first_block_starts_with_the_day() {
        let conn = crate::db::open_in_memory().unwrap();
        let today = d("2026-12-01");
        let blocks = vec![Block::new(Kind::Study, Target::None, "", 60); 2];
        save_week_day(&conn, Weekday::Tue, &blocks).unwrap();
        let starts = || {
            let p = day_plan(&conn, today).unwrap().unwrap();
            schedule(&p)
                .iter()
                .map(|s| clock(s.start))
                .collect::<Vec<_>>()
        };
        ensure_day(&conn, &starting("05:00"), today).unwrap();
        assert_eq!(starts(), ["05:00", "06:00"]);
        // Changing when the day starts moves a day nothing was started on, once.
        ensure_day(&conn, &starting("06:15"), today).unwrap();
        assert_eq!(starts(), ["06:15", "07:15"]);
        let changes = conn.total_changes();
        ensure_day(&conn, &starting("06:15"), today).unwrap();
        assert_eq!(conn.total_changes(), changes);

        // Once a block was started, the day keeps its times, even when its blocks change.
        let now = at(today, t("06:20"), t("06:15"));
        start(&conn, today, 0, now).unwrap();
        ensure_day(&conn, &starting("05:00"), today).unwrap();
        set_day_blocks(&conn, &starting("05:00"), today, &blocks[..1]).unwrap();
        assert_eq!(starts(), ["06:15"]);
        // The next one starts with the day again.
        let next = d("2026-12-08");
        ensure_day(&conn, &starting("05:00"), next).unwrap();
        let p = day_plan(&conn, next).unwrap().unwrap();
        assert_eq!(p.start, at(next, t("05:00"), t("05:00")));
    }

    #[test]
    fn ending_a_block_logged_by_hand_saves_its_time() {
        use crate::habits::{self, Unit};
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = starting("10:30");
        let date = d("2026-12-01");
        let edit = habits::add(&conn, "Video editing", Unit::Minutes, 120, date).unwrap();
        let blocks = vec![
            Block::new(Kind::Work, Target::Habit(edit), "", 60),
            Block::new(Kind::Free, Target::None, "Entertain", 60),
            Block::new(Kind::Work, Target::None, "Emails", 60),
            Block::new(Kind::Study, Target::Book(7), "", 60),
        ];
        set_day_blocks(&conn, &cfg, date, &blocks).unwrap();
        let p = day_plan(&conn, date).unwrap().unwrap();

        // Editing from 10:40 to 11:25, then Entertain from 11:40 until 12:30.
        start(&conn, date, 0, ts(&p, "10:40")).unwrap();
        stop(&conn, date, ts(&p, "11:25")).unwrap();
        start(&conn, date, 1, ts(&p, "11:40")).unwrap();
        start(&conn, date, 2, ts(&p, "12:30")).unwrap();
        // Logged by hand while running, more than it ran: kept.
        log(&conn, date, 2, 70).unwrap();
        stop(&conn, date, ts(&p, "13:20")).unwrap();
        let p = day_plan(&conn, date).unwrap().unwrap();
        let logged: Vec<i64> = p.blocks.iter().map(|b| b.logged).collect();
        assert_eq!(logged, [45, 0, 70, 0]);
        assert_eq!(habits::daily(&conn).unwrap(), [(date, edit, 45)]);
        let book = DayBlock::new(blocks[3].clone());
        assert_eq!(p.blocks[3], book, "a book is measured, not logged");

        // Left running, a habit block is saved when its time is over.
        let next = d("2026-12-02");
        set_day_blocks(&conn, &cfg, next, &blocks).unwrap();
        let p = day_plan(&conn, next).unwrap().unwrap();
        start(&conn, next, 0, ts(&p, "10:40")).unwrap();
        end_overdue(&conn, ts(&p, "12:00")).unwrap();
        let p = day_plan(&conn, next).unwrap().unwrap();
        assert_eq!(p.blocks[0].logged, 45);
        assert_eq!(p.blocks[0].ended_at, Some(ts(&p, "11:30")));
        assert!(habits::daily(&conn).unwrap().contains(&(next, edit, 45)));
    }

    #[test]
    fn logging_a_habit_block_updates_the_habit() {
        use crate::habits::{self, Unit};
        let conn = crate::db::open_in_memory().unwrap();
        let cfg = starting("22:30");
        let date = d("2026-12-01");
        let edit = habits::add(&conn, "Video editing", Unit::Minutes, 120, date).unwrap();
        let blocks = vec![Block::new(Kind::Work, Target::Habit(edit), "", 60)];
        set_day_blocks(&conn, &cfg, date, &blocks).unwrap();
        habits::set_amount(&conn, edit, date, 20).unwrap();
        log(&conn, date, 0, 60).unwrap();
        log(&conn, date, 0, 50).unwrap();
        assert_eq!(habits::daily(&conn).unwrap(), [(date, edit, 70)]);
        let p = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(p.blocks[0].logged, 50);
        assert!(
            p.blocks[0].started_at.is_some(),
            "a logged block counts as done"
        );
    }

    #[test]
    fn processes_changing_a_day_at_once_never_lose_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("patrak.db");
        let cfg = starting("10:30");
        let date = d("2026-12-01");
        let conn = db::open(&path).unwrap();
        let blocks = vec![Block::new(Kind::Study, Target::None, "", 60); 15];
        set_day_blocks(&conn, &cfg, date, &blocks).unwrap();
        std::thread::scope(|s| {
            for ord in 0..3 {
                let path = &path;
                s.spawn(move || {
                    let conn = db::open(path).unwrap();
                    for minutes in 1..=30 {
                        log(&conn, date, ord, minutes).unwrap();
                    }
                });
            }
        });
        let p = day_plan(&conn, date).unwrap().unwrap();
        assert_eq!(p.blocks.len(), 15);
        let logged: Vec<i64> = p.blocks[..4].iter().map(|b| b.logged).collect();
        assert_eq!(logged, [30, 30, 30, 0]);
    }

    #[test]
    fn the_bar_fills_live_over_the_whole_block() {
        let mut p = plan();
        let at_time = |p: &DayPlan, time| {
            PlanDay::new(p, &Logs::default(), four(), ts(p, time)).blocks[3].clone()
        };
        // A habit block, 13:30–14:30, started 10 minutes late: followed after 34 of its 45
        // minutes before the break, but the bar measures all 55.
        p.blocks[3].started_at = Some(ts(&p, "13:40"));
        let b = at_time(&p, "14:00");
        assert_eq!(
            (b.done, b.planned_minutes(), b.followed()),
            (20.0, 55, false)
        );
        assert!((b.progress() - 20.0 / 55.0).abs() < 1e-9);
        let b = at_time(&p, "14:13");
        assert!(!b.followed());
        let b = at_time(&p, "14:14");
        assert!(b.followed() && !b.complete());
        assert!((b.progress() - 34.0 / 55.0).abs() < 1e-9);
        let b = at_time(&p, "14:30");
        assert!(b.followed() && !b.complete());
        assert!((b.progress() - 45.0 / 55.0).abs() < 1e-9);
        // Once ended, what was saved counts.
        p.blocks[3].ended_at = Some(ts(&p, "14:18"));
        p.blocks[3].logged = 38;
        assert_eq!(at_time(&p, "15:00").done, 38.0);
        // A measured block doesn't count the time that passes.
        p.blocks[2].started_at = Some(ts(&p, "12:30"));
        let day = PlanDay::new(&p, &Logs::default(), four(), ts(&p, "13:00"));
        assert_eq!((day.blocks[2].done, day.blocks[2].progress()), (0.0, 0.0));
    }

    #[test]
    fn each_hour_ends_with_a_break_at_a_fixed_time() {
        let mut p = plan();
        p.blocks = vec![
            DayBlock::new(Block::new(
                Kind::Study,
                Target::Course("tokio".into()),
                "",
                120,
            )),
            DayBlock::new(Block::new(Kind::Free, Target::None, "", 60)),
            DayBlock::new(Block::new(Kind::Work, Target::None, "", 120)),
        ];
        let clocks = |b: Option<Slot>| b.map(|b| (clock(b.start), clock(b.end)));
        let pair = |a: &str, b: &str| Some((a.to_owned(), b.to_owned()));
        let block = |p: &DayPlan, ord: usize, time: &str| {
            PlanDay::new(p, &Logs::default(), four(), ts(p, time)).blocks[ord].clone()
        };

        // Not started: no breaks.
        assert_eq!(block(&p, 0, "11:27").on_break(ts(&p, "11:27")), None);

        // Started late, the breaks stay at 11:25 and 12:25.
        p.blocks[0].started_at = Some(ts(&p, "10:50"));
        let b = block(&p, 0, "11:24");
        assert_eq!(b.on_break(ts(&p, "11:24")), None);
        assert_eq!(
            clocks(b.next_break(ts(&p, "11:24"))),
            pair("11:25", "11:30")
        );
        let b = block(&p, 0, "11:25");
        assert_eq!(clocks(b.on_break(ts(&p, "11:25"))), pair("11:25", "11:30"));
        let b = block(&p, 0, "11:30");
        assert_eq!(b.on_break(ts(&p, "11:30")), None);
        assert!(b.back_from_break(ts(&p, "11:30")).is_some());
        assert!(b.back_from_break(ts(&p, "11:35")).is_none());
        assert_eq!(
            clocks(b.next_break(ts(&p, "11:30"))),
            pair("12:25", "12:30")
        );
        assert_eq!((b.planned_minutes(), b.length()), (110, 90.0));
        // Started after the first break, it didn't come back from it.
        p.blocks[0].started_at = Some(ts(&p, "11:31"));
        let b = block(&p, 0, "11:32");
        assert!(b.back_from_break(ts(&p, "11:32")).is_none());

        // Watching through a break never counts for more than the whole block.
        p.blocks[0].started_at = Some(ts(&p, "10:30"));
        let s = ts(&p, "10:30");
        let logs = Logs {
            watch: (1..=120)
                .map(|m| (s + m * 60, "tokio".to_owned(), 60.0))
                .collect(),
            ..Logs::default()
        };
        let day = PlanDay::new(&p, &logs, four(), ts(&p, "12:30"));
        assert_eq!(day.blocks[0].done, 110.0);
        assert!(day.blocks[0].complete());

        // Free time has no breaks.
        p.blocks[1].started_at = Some(ts(&p, "12:30"));
        let b = block(&p, 1, "13:27");
        assert_eq!(b.on_break(ts(&p, "13:27")), None);
        assert_eq!(b.planned_minutes(), 60);

        // Time logged by itself stands still during a break.
        p.blocks[2].started_at = Some(ts(&p, "13:30"));
        assert_eq!(block(&p, 2, "14:25").done, 55.0);
        assert_eq!(block(&p, 2, "14:30").done, 55.0);
        assert_eq!(block(&p, 2, "14:40").done, 65.0);
    }

    #[test]
    fn a_block_still_in_its_time_is_not_rewritten() {
        let conn = db::open_in_memory().unwrap();
        let date = d("2026-12-01");
        let blocks = vec![Block::new(Kind::Study, Target::None, "", 60); 2];
        set_day_blocks(&conn, &starting("10:30"), date, &blocks).unwrap();
        let p = day_plan(&conn, date).unwrap().unwrap();
        start(&conn, date, 0, ts(&p, "10:40")).unwrap();
        let changes = conn.total_changes();
        end_overdue(&conn, ts(&p, "11:00")).unwrap();
        assert_eq!(conn.total_changes(), changes);
    }
}
