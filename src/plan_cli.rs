//! `patrak plan`: today's plan in the terminal, and `patrak bar`: the current block for waybar,
//! with a notification and a sound when a block starts.

use crate::cli::{bar, bold, dim, green, session};
use anyhow::{Context, Result, bail};
use patrak::Session;
use patrak::config::{self, Config, parse_hhmm};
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
    /// Start the plan now, or at HH:MM: the first block starts then and the rest follow
    Start { at: Option<String> },
    /// End the current block now and start the next one
    Next,
    /// End the current block now, marking it skipped
    Skip,
    /// Add minutes to the current block, moving the rest (15 by default; negative shortens it)
    Extend {
        #[arg(allow_negative_numbers = true)]
        minutes: Option<i64>,
    },
    /// Log minutes done on the current block, for habits and blocks without a course, book or
    /// project (its whole length by default)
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
        Some(PlanCmd::Start { at }) => {
            let ts = match at {
                Some(text) => {
                    let time = parse_hhmm(&text).context("give the time as HH:MM")?;
                    dayplan::at(today, time, cfg.day_start())
                }
                None => now,
            };
            dayplan::start(conn, today, ts)?;
        }
        Some(PlanCmd::Next) => dayplan::next(conn, cfg, today, now, false)?,
        Some(PlanCmd::Skip) => dayplan::next(conn, cfg, today, now, true)?,
        Some(PlanCmd::Extend { minutes }) => {
            dayplan::extend(conn, cfg, today, now, minutes.unwrap_or(15))?
        }
        Some(PlanCmd::Done { minutes }) => {
            let current = snap
                .day_plan
                .as_ref()
                .and_then(PlanDay::current)
                .context("no block is running")?;
            if !current.day.target().is_logged() || current.day.block.kind == Kind::Free {
                bail!("this block is measured by itself; nothing to log");
            }
            let minutes = minutes.unwrap_or(current.slot.minutes().round() as i64);
            dayplan::log(conn, today, current.ord, minutes)?;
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
                let minutes: i64 = t.blocks.iter().map(|b| b.minutes).sum();
                println!(
                    "  {}  {}",
                    bold(&t.name),
                    dim(&format!(
                        "from {}, {} blocks, {}h{:02}{}",
                        t.start.format("%H:%M"),
                        t.blocks.len(),
                        minutes / 60,
                        minutes % 60,
                        if t.is_default { "  · default" } else { "" }
                    ))
                );
            }
            return Ok(());
        }
    }
    print_plan(&session.snapshot()?, now);
    Ok(())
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
            State::Current => bold("▶"),
            _ if b.followed() => green("✓"),
            _ if b.day.skipped => dim("–"),
            _ => " ".to_owned(),
        };
        let times = format!("{}–{}", clock(b.slot.start), clock(b.slot.end));
        let kind = format!(
            "{:<5}",
            b.day.block.kind.label().split(' ').next().unwrap_or("")
        );
        let title = snap.block_title(&b.day);
        let detail = block_detail(b, now);
        let pad = " ".repeat(22usize.saturating_sub(title.chars().count()));
        let line = format!("  {mark} {times}  {kind}  {title}{pad}  {}", dim(&detail));
        if b.day.block.kind == Kind::Free && b.state != State::Current {
            println!("{}", dim(&line));
        } else {
            println!("{line}");
        }
    }
}

/// "45 of 60 min", "24m left", "skipped".
fn block_detail(b: &BlockStatus, now: i64) -> String {
    let mut parts = Vec::new();
    if b.day.skipped {
        parts.push("skipped".to_owned());
    } else if b.counts() && b.state != State::Upcoming {
        parts.push(format!("{:.0} of {:.0} min", b.done, b.slot.minutes()));
    }
    if b.state == State::Current {
        parts.push(format!("{} left", minutes_text(b.left(now))));
    }
    parts.join("  ·  ")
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

/// The waybar module's JSON: the current block and its minutes left, or the first block and
/// when it starts; nothing once the plan is over.
fn bar_json(snap: &Snapshot, now: i64) -> String {
    let empty = || serde_json::json!({ "text": "", "class": "none" }).to_string();
    let Some(day) = &snap.day_plan else {
        return empty();
    };
    if snap.holiday_today() {
        return empty();
    }
    let (text, class) = if let Some(b) = day.current() {
        let title = escape(&snap.block_title(&b.day));
        let kind = b.day.block.kind;
        let mut text = format!("{} {title} {}", icon(kind), minutes_text(b.left(now)));
        if b.counts() && b.followed() {
            text.push_str(" \u{f00c}");
        }
        (text, kind_class(kind))
    } else if let Some(b) = day.next_up() {
        // Before the plan starts, or in a gap before a block with a fixed start.
        let title = escape(&snap.block_title(&b.day));
        (
            format!(
                "{} {title} at {}",
                icon(b.day.block.kind),
                clock(b.slot.start)
            ),
            "waiting",
        )
    } else {
        return empty();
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

/// Every block with its times, the current one in bold, and the goal.
fn tooltip(snap: &Snapshot, day: &PlanDay, now: i64) -> String {
    let mut lines = Vec::new();
    if day.has_goal() {
        lines.push(format!("<b>{}</b>", escape(&day.progress_text())));
    }
    for b in &day.blocks {
        let mark = match b.state {
            State::Current => "▶",
            _ if b.followed() => "✓",
            _ if b.day.skipped => "–",
            _ => "  ",
        };
        let detail = block_detail(b, now);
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
        if b.state == State::Current {
            line = format!("<b>{line}</b>");
        }
        lines.push(line);
    }
    lines.push(String::new());
    lines.push(
        "<span color='#6c7086'>click: open · right-click: next block · scroll: ±5 min</span>"
            .to_owned(),
    );
    lines.join("\n")
}

/// Sends a notification and plays a sound when a new block starts, and once when the plan is
/// over; never twice for the same block, even across restarts.
fn notify_block_change(session: &Session, snap: &Snapshot) -> Result<()> {
    let Some(day) = &snap.day_plan else {
        return Ok(());
    };
    if snap.holiday_today() {
        return Ok(());
    }
    let started = day.blocks.iter().any(|b| b.state != State::Upcoming);
    let (key, summary, body, ord) = match day.current() {
        Some(b) => {
            let title = snap.block_title(&b.day);
            let mut body = format!("{} until {}", b.day.block.kind.label(), clock(b.slot.end));
            if let Target::Auto = b.day.block.target
                && b.day.picked.is_none()
            {
                body.push_str(" · pick something to study");
            }
            if let Some(next) = day.blocks.get(b.ord + 1) {
                body.push_str(&format!(
                    "\nNext: {} {}",
                    clock(next.slot.start),
                    snap.block_title(&next.day)
                ));
            }
            (
                // With the start, so a block that starts again after Keep going is announced again.
                format!("{}#{}#{}", snap.today, b.ord, b.slot.start),
                format!("{} · {title}", clock(b.slot.start)),
                body,
                Some(b.ord),
            )
        }
        None if started && day.next_up().is_none() => (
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

/// Shows the notification and waits for its buttons: keep going on the block before (adds 15
/// minutes to it), skip the new block, or open the Plan page.
fn show_notification(
    summary: &str,
    body: &str,
    date: chrono::NaiveDate,
    ord: Option<usize>,
) -> Result<()> {
    let mut n = notify_rust::Notification::new();
    n.appname("patrak")
        .summary(summary)
        .body(body)
        .icon("alarm-symbolic")
        .action("default", "Open plan");
    if let Some(ord) = ord {
        if ord > 0 {
            n.action("keep", "Keep going +15 min");
        }
        n.action("skip", "Skip this block");
    }
    let handle = n.show()?;
    handle.wait_for_action(|action| {
        let result = (|| -> Result<()> {
            match (action, ord) {
                ("default", _) => {
                    let exe = std::env::current_exe()?;
                    Command::new(exe).args(["gui", "--page", "plan"]).spawn()?;
                }
                ("keep", Some(ord)) => {
                    let s = Session::open()?;
                    dayplan::extend_block(&s.conn, date, ord - 1, 15)?;
                }
                ("skip", Some(ord)) => {
                    let s = Session::open()?;
                    dayplan::skip(&s.conn, &s.cfg, date, ord, config::now())?;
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
