//! `patrak plan`: today's plan in the terminal, and `patrak bar`: the running block for waybar,
//! with a notification and a sound when a block's time comes.

use crate::cli::{bar, bold, dim, green, session};
use anyhow::{Context, Result, bail};
use patrak::Session;
use patrak::config::{self, Config};
use patrak::dayplan::{self, BlockStatus, Kind, PlanDay, State, Target, clock};
use patrak::db;
use patrak::progress::Snapshot;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

/// The sound played when a block starts.
const SOUND: &str = "/usr/share/sounds/freedesktop/stereo/complete.oga";
/// The day and block a notification was last sent for.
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
    /// Use a plan template for today, replacing today's plan
    Use { name: String },
    /// List the plan templates
    Templates,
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
        Some(PlanCmd::Use { name }) => {
            let found: Vec<_> = snap
                .templates
                .iter()
                .filter(|t| t.name.to_lowercase().contains(&name.to_lowercase()))
                .collect();
            let t = match found.as_slice() {
                [one] => one,
                [] => bail!("no plan template matches “{name}”"),
                many => match many
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(name.trim()))
                {
                    Some(t) => t,
                    None => bail!(
                        "“{name}” matches {}",
                        many.iter()
                            .map(|t| t.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                },
            };
            dayplan::use_template(conn, cfg, today, t.id)?;
        }
        Some(PlanCmd::Templates) => {
            if snap.templates.is_empty() {
                println!(
                    "No plan templates yet. Make one on the Plan page: patrak gui --page plan"
                );
            }
            for t in &snap.templates {
                let hours: i64 = t.blocks.iter().map(|b| b.hours()).sum();
                println!(
                    "  {}  {}",
                    bold(&t.name),
                    dim(&format!(
                        "from {}, {} blocks, {hours}h{}",
                        t.start.format("%H:%M"),
                        t.blocks.len(),
                        if t.days.is_empty() {
                            String::new()
                        } else {
                            format!(", {}", t.days.text())
                        }
                    ))
                );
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
            "No plan for today. Make a template on the Plan page (patrak gui --page plan), or use one: patrak plan use <name>"
        );
        return;
    };
    let name = day
        .template
        .and_then(|id| snap.templates.iter().find(|t| t.id == id))
        .map_or("Today’s plan".to_owned(), |t| t.name.clone());
    let goal = if day.has_goal() {
        format!("{}  {}", bar(day.share(), 10), day.progress_text())
    } else {
        String::new()
    };
    println!(
        "{}  {}  {goal}",
        bold(&snap.today.format("%a %d %b").to_string()),
        bold(&name)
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

/// "started 13:44 · 16 min · 30m left · 10 of 35 min on tokio", "12:42–13:30 · 48 min", "skipped",
/// "start now · 14m late". The last part is what the block's bar shows: the minutes that count,
/// out of those needed to follow it until it's followed.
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
            }
            if b.counts() {
                parts.extend(counted_text(snap, b));
            }
        }
    }
    parts.join(" · ")
}

/// "10 of 35 min on tokio", or "48 min on tokio" once followed. Nothing for a followed block
/// logged by hand whose minutes are just those it ran.
fn counted_text(snap: &Snapshot, b: &BlockStatus) -> Option<String> {
    let target = b.day.target();
    let on = match target {
        _ if target.is_logged() => "logged".to_owned(),
        Target::Auto => "on it".to_owned(),
        _ => snap
            .target_name(target)
            .map_or("on it".to_owned(), |name| format!("on {name}")),
    };
    if !b.followed() {
        // Rounded down, so it never reads as enough before it is.
        return Some(format!(
            "{:.0} of {} min {on}",
            b.done.floor(),
            b.needed_minutes()
        ));
    }
    let done = b.done.round() as i64;
    (!target.is_logged() || done != b.ran_minutes()).then(|| format!("{done} min {on}"))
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
/// sound when a block starts.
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
                    if let Err(e) = notify_block_change(&session, &snap) {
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

const SEP: &str = "<span color='#6c7086'>|</span>";

/// The waybar module's JSON: the running block and its minutes left, the block to start, or
/// the first block and when it's due; nothing once the plan is over.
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
        (Some(r), due) => {
            let kind = r.day.block.kind;
            let left = r.left(now);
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

/// When a block's time comes, sends a notification with a sound and a Start button; once more
/// when the plan is over. Never twice for the same block, even across restarts.
fn notify_block_change(session: &Session, snap: &Snapshot) -> Result<()> {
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
