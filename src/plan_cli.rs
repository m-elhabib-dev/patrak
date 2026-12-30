//! `patrak plan`: today's plan in the terminal, and `patrak bar`: the running block for waybar,
//! with a notification and a sound when a block's time comes and when a break starts or ends.

use crate::cli::{bar, bold, dim, green, session};
use anyhow::{Context, Result, bail};
use chrono::Weekday;
use patrak::Session;
use patrak::config::{self, Config};
use patrak::dayplan::{self, BlockStatus, Kind, PlanDay, State, Target, clock};
use patrak::db;
use patrak::progress::Snapshot;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

/// The sound played with each notification.
const SOUND: &str = "/usr/share/sounds/freedesktop/stereo/complete.oga";
/// The day and block, or break, a notification was last sent for.
const NOTIFIED: &str = "plan_notified";

#[derive(clap::Subcommand)]
pub enum PlanCmd {
    /// Start the block whose time it is now, ending the running one (only that block can
    /// start; naming it by number or name is optional)
    Start { block: Option<String> },
    /// Stop the running block without starting another; it can't start again
    Stop,
    /// Log minutes done on the running block, for habits and blocks without a course, book or
    /// project (its whole time by default)
    Done { minutes: Option<i64> },
    /// Use a weekday's plan or a template for today, replacing today's plan (sat, sunday, or a
    /// template's name)
    Use { day: String },
    /// List each weekday's plan and the templates
    Week,
}

pub fn plan(cmd: Option<PlanCmd>) -> Result<()> {
    let (session, snap) = session()?;
    let (conn, cfg, today, now) = (&session.conn, &session.cfg, snap.today, config::now());
    match cmd {
        None => {}
        Some(PlanCmd::Start { block: None }) => {
            dayplan::start_next(conn, cfg, today, now)?;
        }
        Some(PlanCmd::Start { block: Some(query) }) => {
            let day = snap.day_plan.as_ref().context("today has no plan")?;
            let ord = find_block(&snap, day, &query)?;
            dayplan::start(conn, today, ord, now)?;
        }
        Some(PlanCmd::Stop) => dayplan::stop(conn, today, now)?,
        Some(PlanCmd::Done { minutes }) => {
            let running = snap
                .day_plan
                .as_ref()
                .and_then(PlanDay::running)
                .context("no block is running")?;
            if !running.day.target().is_logged() || running.day.block.kind == Kind::Free {
                bail!("this block is measured by itself; nothing to log");
            }
            let minutes = minutes.unwrap_or(running.length().round() as i64);
            dayplan::log(conn, today, running.ord, minutes)?;
        }
        Some(PlanCmd::Use { day: name }) => {
            let name = name.trim();
            if let Ok(day) = name.parse::<Weekday>() {
                dayplan::use_weekday(conn, cfg, today, day)?;
            } else {
                let template = snap
                    .templates
                    .iter()
                    .find(|t| t.name.to_lowercase() == name.to_lowercase())
                    .with_context(|| {
                        format!("“{name}” isn't a weekday, such as sun or sunday, or a template")
                    })?;
                dayplan::use_template(conn, cfg, today, template.id)?;
            }
        }
        Some(PlanCmd::Week) => {
            for day in dayplan::WEEK {
                let name = format!("{:<9}", dayplan::full_day_name(day));
                match snap.week.iter().find(|p| p.day == day) {
                    Some(p) => println!("  {}  {}", bold(&name), dim(&p.summary(cfg.day_start()))),
                    None => println!("  {}  {}", bold(&name), dim("no plan")),
                }
            }
            if !snap.templates.is_empty() {
                println!("\n  {}", bold("Templates"));
                let width = snap.templates.iter().map(|t| t.name.chars().count()).max();
                for t in &snap.templates {
                    let name = format!("{:<1$}", t.name, width.unwrap_or(0));
                    println!("  {}  {}", bold(&name), dim(&t.summary(cfg.day_start())));
                }
            }
            return Ok(());
        }
    }
    print_plan(&session.snapshot()?, now);
    Ok(())
}

/// A block by its number in `patrak plan` (from 1), or by a name it contains; among several,
/// the first not started.
fn find_block(snap: &Snapshot, day: &PlanDay, query: &str) -> Result<usize> {
    if let Ok(n) = query.trim().parse::<usize>() {
        if (1..=day.blocks.len()).contains(&n) {
            return Ok(n - 1);
        }
        bail!("there are blocks 1 to {}", day.blocks.len());
    }
    let q = query.to_lowercase();
    let found: Vec<&BlockStatus> = day
        .blocks
        .iter()
        .filter(|b| snap.block_title(&b.day).to_lowercase().contains(&q))
        .collect();
    found
        .iter()
        .find(|b| matches!(b.state, State::Due | State::Upcoming))
        .or_else(|| found.iter().find(|b| b.day.started_at.is_none()))
        .or(found.first())
        .map(|b| b.ord)
        .with_context(|| format!("no block matches “{query}”"))
}

fn print_plan(snap: &Snapshot, now: i64) {
    let Some(day) = &snap.day_plan else {
        println!(
            "No plan for today. Plan your week on the Plan page (patrak gui --page plan), or use another day's plan or a template: patrak plan use <weekday or template>"
        );
        return;
    };
    let goal = if day.has_goal() {
        format!("{}  {}", bar(day.share(), 10), day.progress_text())
    } else {
        String::new()
    };
    println!(
        "{}  {goal}",
        bold(&snap.today.format("%a %d %b").to_string())
    );
    for b in &day.blocks {
        let mark = match b.state {
            State::Running => bold("▶"),
            State::Due => bold("→"),
            _ if b.followed() => green("✓"),
            _ => " ".to_owned(),
        };
        let times = format!("{}–{}", clock(b.slot.start), clock(b.slot.end));
        let kind = format!(
            "{:<5}",
            b.day.block.kind.label().split(' ').next().unwrap_or("")
        );
        let title = snap.block_title(&b.day);
        let detail = block_detail(snap, b, now);
        let pad = " ".repeat(22usize.saturating_sub(title.chars().count()));
        let line = format!(
            "{:>3} {mark} {times}  {kind}  {title}{pad}  {}",
            b.ord + 1,
            dim(&detail)
        );
        if b.day.block.kind == Kind::Free && b.state != State::Running {
            println!("{}", dim(&line));
        } else {
            println!("{line}");
        }
    }
}

/// "started 13:44 · 16 min · 30m left · break at 14:25 · 10 of 55 min on tokio",
/// "12:42–13:30 · 48 min · 43 of 55 min logged", "skipped",
/// "start now · 14m late". The last part is what the block's bar shows: the minutes that count,
/// out of its whole time in the timetable without breaks.
pub fn block_detail(snap: &Snapshot, b: &BlockStatus, now: i64) -> String {
    let mut parts = Vec::new();
    match b.state {
        State::Upcoming => {}
        State::Missed => parts.push("skipped".to_owned()),
        State::Due => {
            let late = (now - b.slot.start) / 60;
            parts.push(if late > 0 {
                format!("start now · {late}m late")
            } else {
                "start now".to_owned()
            });
        }
        State::Running | State::Done => {
            if let Some(ran) = b.ran {
                parts.push(if b.state == State::Running {
                    format!("started {}", clock(ran.start))
                } else {
                    format!("{}–{}", clock(ran.start), clock(ran.end))
                });
            }
            parts.push(format!("{} min", b.ran_minutes()));
            if b.state == State::Running {
                parts.push(format!("{} left", minutes_text(b.left(now).max(0))));
                parts.extend(break_text(b, now));
            }
            if b.counts() {
                parts.extend(counted_text(snap, b));
            }
        }
    }
    parts.join(" · ")
}

/// "break until 14:30" during a running block's break, "break at 14:25" before it.
pub fn break_text(b: &BlockStatus, now: i64) -> Option<String> {
    match b.on_break(now) {
        Some(pause) => Some(format!("break until {}", clock(pause.end))),
        None => b
            .next_break(now)
            .map(|pause| format!("break at {}", clock(pause.start))),
    }
}

/// "10 of 110 min on tokio": the minutes that count, out of the block's whole time in the
/// timetable without breaks, as its bar shows.
fn counted_text(snap: &Snapshot, b: &BlockStatus) -> Option<String> {
    let target = b.day.target();
    let on = match target {
        _ if target.is_logged() => "logged".to_owned(),
        Target::Auto => "on it".to_owned(),
        _ => snap
            .target_name(target)
            .map_or("on it".to_owned(), |name| format!("on {name}")),
    };
    // Rounded down, so it never reads as all of it before it is.
    Some(format!(
        "{:.0} of {} min {on}",
        b.done.floor(),
        b.planned_minutes()
    ))
}

/// "24m" or "1h05".
fn minutes_text(minutes: i64) -> String {
    if minutes >= 60 {
        format!("{}h{:02}", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

/// Runs for waybar: prints a JSON line whenever the current block changes or its minutes left
/// do, syncing every minute so blocks see watch and reading time. Sends a notification with a
/// sound when a block's time comes and when a break starts or ends.
pub fn waybar() -> Result<()> {
    let mut session = Session::open()?;
    let mut last_sync: Option<Instant> = None;
    let mut last_change = None;
    let mut last_eval: Option<Instant> = None;
    let mut last_line = String::new();
    loop {
        let mut fresh = false;
        if last_sync.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
            if let Ok(cfg) = Config::load(&session.paths.config) {
                session.cfg = cfg;
            }
            if let Err(e) = session.sync() {
                eprintln!("patrak bar: sync failed: {e:#}");
            }
            last_sync = Some(Instant::now());
            fresh = true;
        }
        let change = db_changed_at(&session.paths.db());
        if fresh
            || change != last_change
            || last_eval.is_none_or(|t| t.elapsed() >= Duration::from_secs(20))
        {
            last_change = change;
            last_eval = Some(Instant::now());
            let line = match session.snapshot() {
                Ok(snap) => {
                    let now = config::now();
                    if let Err(e) = notify_block_change(&session, &snap, now) {
                        eprintln!("patrak bar: {e:#}");
                    }
                    bar_json(&snap, now)
                }
                Err(e) => serde_json::json!({ "text": "", "tooltip": format!("patrak: {e:#}"), "class": "none" })
                    .to_string(),
            };
            if line != last_line {
                let mut out = std::io::stdout().lock();
                writeln!(out, "{line}")?;
                out.flush()?;
                last_line = line;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// When the database or its write-ahead log last changed.
fn db_changed_at(db: &Path) -> Option<SystemTime> {
    let wal = db.with_extension("db-wal");
    [db, wal.as_path()]
        .iter()
        .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Study => "\u{f02d}",
        Kind::Work => "\u{f03d}",
        Kind::Free => "\u{f11b}",
    }
}

/// A cup, for breaks.
const BREAK_ICON: &str = "\u{f0f4}";

const SEP: &str = "<span color='#6c7086'>|</span>";

/// The waybar module's JSON: the running block and its minutes left until its next break (or its
/// end, without one), the break and its minutes left, the block to start, or the first block and
/// when it's due; nothing once the plan is over.
fn bar_json(snap: &Snapshot, now: i64) -> String {
    let empty = || serde_json::json!({ "text": "", "class": "none" }).to_string();
    let Some(day) = &snap.day_plan else {
        return empty();
    };
    if snap.holiday_today() {
        return empty();
    }
    let title = |b: &BlockStatus| escape(&snap.block_title(&b.day));
    let (text, class) = match (day.running(), day.due()) {
        (Some(r), _) if r.on_break(now).is_some() => {
            let left = r.on_break(now).map_or(0, |b| (b.end - now + 59) / 60);
            (
                format!("{BREAK_ICON} break {}", minutes_text(left)),
                "break",
            )
        }
        (Some(r), due) => {
            let kind = r.day.block.kind;
            let left = r
                .next_break(now)
                .map_or(r.left(now), |b| (b.start - now + 59) / 60);
            let mut text = if left >= 0 {
                format!("{} {} {}", icon(kind), title(r), minutes_text(left))
            } else {
                format!("{} {} +{}", icon(kind), title(r), minutes_text(-left))
            };
            if r.counts() && r.followed() {
                text.push_str(" \u{f00c}");
            }
            match due.filter(|_| left < 0) {
                Some(d) => {
                    text.push_str(&format!(" → {}", title(d)));
                    (text, "late")
                }
                None => (text, kind_class(kind)),
            }
        }
        (None, Some(d)) => {
            let late = (now - d.slot.start) / 60;
            let mut text = format!("{} start {}", icon(d.day.block.kind), title(d));
            if late > 0 {
                text.push_str(&format!(" · {late}m late"));
            }
            (text, "due")
        }
        (None, None) => match day.next_up() {
            Some(n) => (
                format!(
                    "{} {} at {}",
                    icon(n.day.block.kind),
                    title(n),
                    clock(n.slot.start)
                ),
                "waiting",
            ),
            None => return empty(),
        },
    };
    serde_json::json!({
        "text": format!("{SEP} {text}"),
        "class": class,
        "tooltip": tooltip(snap, day, now),
    })
    .to_string()
}

fn kind_class(kind: Kind) -> &'static str {
    match kind {
        Kind::Study => "study",
        Kind::Work => "work",
        Kind::Free => "free",
    }
}

/// Every block with its times, the running one in bold, and the goal.
fn tooltip(snap: &Snapshot, day: &PlanDay, now: i64) -> String {
    let mut lines = Vec::new();
    if day.has_goal() {
        lines.push(format!("<b>{}</b>", escape(&day.progress_text())));
    }
    for b in &day.blocks {
        let mark = match b.state {
            State::Running => "▶",
            State::Due => "→",
            _ if b.followed() => "✓",
            State::Missed => "✗",
            _ => "  ",
        };
        let detail = block_detail(snap, b, now);
        let mut line = format!(
            "{mark} {}–{}  {}",
            clock(b.slot.start),
            clock(b.slot.end),
            escape(&snap.block_title(&b.day))
        );
        if !detail.is_empty() {
            line.push_str(&format!(
                "  <span color='#6c7086'>{}</span>",
                escape(&detail)
            ));
        }
        if matches!(b.state, State::Running | State::Due) {
            line = format!("<b>{line}</b>");
        }
        lines.push(line);
    }
    lines.push(String::new());
    lines.push(
        "<span color='#6c7086'>click: open · right-click: start the next block · middle-click: stop</span>"
            .to_owned(),
    );
    lines.join("\n")
}

/// When a block's time comes, sends a notification with a sound and a Start button; also when the
/// running block's break starts, when the block goes on after it, and when the plan is over.
/// Never twice for the same one, even across restarts.
fn notify_block_change(session: &Session, snap: &Snapshot, now: i64) -> Result<()> {
    let Some(day) = &snap.day_plan else {
        return Ok(());
    };
    if snap.holiday_today() {
        return Ok(());
    }
    let (key, summary, body, ord) = match day.due() {
        Some(d) => {
            let title = snap.block_title(&d.day);
            let mut body = format!(
                "{} {}–{}",
                d.day.block.kind.label(),
                clock(d.slot.start),
                clock(d.slot.end)
            );
            if let Some(r) = day.running() {
                body.push_str(&format!(
                    "\n{} is still running; starting {title} ends it.",
                    snap.block_title(&r.day)
                ));
            }
            (
                format!("{}#{}", snap.today, d.ord),
                format!("Time for {title}"),
                body,
                Some((d.ord, title)),
            )
        }
        None if let Some((r, pause)) = day.running().and_then(|r| Some((r, r.on_break(now)?))) => {
            // The day's next block comes right after a break at the end of this one.
            let then = match day.blocks.get(r.ord + 1) {
                _ if pause.end < r.slot.end => format!("Then back to {}", snap.block_title(&r.day)),
                Some(next) => format!("Then {}", snap.block_title(&next.day)),
                None => "Then today’s plan is done".to_owned(),
            };
            (
                format!("{}#{}@{}", snap.today, r.ord, pause.start),
                format!("Break until {}", clock(pause.end)),
                then,
                None,
            )
        }
        None if let Some((r, pause)) = day
            .running()
            .and_then(|r| Some((r, r.back_from_break(now)?))) =>
        {
            (
                format!("{}#{}@{}", snap.today, r.ord, pause.end),
                format!("Back to {}", snap.block_title(&r.day)),
                format!("The break is over; {} left", minutes_text(r.left(now))),
                None,
            )
        }
        None if day.is_over() && day.blocks.iter().any(|b| b.ran.is_some()) => (
            format!("{}#end", snap.today),
            "Today’s plan is done".to_owned(),
            day.progress_text(),
            None,
        ),
        None => return Ok(()),
    };
    // Waybar runs one bar per monitor; only the one that records the block first notifies.
    if !db::meta_claim(&session.conn, NOTIFIED, &key)? {
        return Ok(());
    }
    play_sound();
    let date = snap.today;
    std::thread::spawn(move || {
        if let Err(e) = show_notification(&summary, &body, date, ord) {
            eprintln!("patrak bar: notification failed: {e:#}");
        }
    });
    Ok(())
}

fn play_sound() {
    if !Path::new(SOUND).exists() {
        return;
    }
    for player in ["pw-play", "paplay"] {
        if Command::new(player)
            .arg(SOUND)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
        {
            return;
        }
    }
}

/// Shows the notification and waits for its buttons: start the block whose time it is, or open
/// the Plan page.
fn show_notification(
    summary: &str,
    body: &str,
    date: chrono::NaiveDate,
    block: Option<(usize, String)>,
) -> Result<()> {
    let mut n = notify_rust::Notification::new();
    n.appname("patrak")
        .summary(summary)
        .body(body)
        .icon("alarm-symbolic")
        .action("default", "Open plan");
    if let Some((_, title)) = &block {
        n.action("start", &format!("Start {title}"));
    }
    let handle = n.show()?;
    handle.wait_for_action(|action| {
        let result = (|| -> Result<()> {
            match (action, &block) {
                ("default", _) => {
                    let exe = std::env::current_exe()?;
                    Command::new(exe).args(["gui", "--page", "plan"]).spawn()?;
                }
                ("start", Some((ord, _))) => {
                    let s = Session::open()?;
                    dayplan::start(&s.conn, date, *ord, config::now())?;
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("patrak bar: {e:#}");
        }
    });
    Ok(())
}
