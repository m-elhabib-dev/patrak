//! The History page: streaks, the heatmap, each goal day by day and the totals per week.

use super::widgets::{label, page, placeholder_row, progress, row, section, value_label};
use adw::prelude::*;
use chrono::{Datelike, Duration};
use patrak::progress::{Day, GoalHistory, Snapshot, fmt_duration, streak_text, week_start};
use patrak::projects;

const WEEKS: i64 = 26;
/// Days shown for each goal.
const GOAL_DAYS: i64 = 14;

pub struct StatsPage {
    pub root: gtk::ScrolledWindow,
    streak: gtk::Label,
    best: gtk::Label,
    this_week: gtk::Label,
    total: gtk::Label,
    heat: gtk::Grid,
    goals: gtk::ListBox,
    weeks: gtk::Grid,
}

impl StatsPage {
    pub fn new() -> Self {
        let (root, content) = page(860);

        let cards = gtk::FlowBox::builder()
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(4)
            .column_spacing(12)
            .row_spacing(12)
            .selection_mode(gtk::SelectionMode::None)
            .build();
        let card = |caption: &str| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
            b.add_css_class("card");
            b.add_css_class("stat-card");
            let value = label("0", &["title-1", "numeric"]);
            b.append(&value);
            b.append(&label(caption, &["dim-label", "caption"]));
            cards.append(&b);
            value
        };
        let streak = card("day streak");
        let best = card("best streak");
        let this_week = card("this week");
        let total = card("all time");
        content.append(&cards);

        let heat = gtk::Grid::builder()
            .row_spacing(3)
            .column_spacing(3)
            .halign(gtk::Align::Center)
            .build();
        let heat_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        heat_box.append(&label("Last 26 weeks", &["heading"]));
        let heat_scroller = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&heat)
            .build();
        heat_box.append(&heat_scroller);
        heat_box.append(&label(
            "Brighter is closer to the daily goals; green means they were all met, and purple marks a holiday.",
            &["dim-label", "caption"],
        ));
        content.append(&heat_box);

        let (goals_box, goals) = section("Goals");
        goals_box.append(&label(
            &format!("The last {GOAL_DAYS} days of each goal, today last."),
            &["dim-label", "caption"],
        ));
        content.append(&goals_box);

        let weeks = gtk::Grid::builder()
            .row_spacing(8)
            .column_spacing(12)
            .build();
        let weeks_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        weeks_box.append(&label("Per week", &["heading"]));
        weeks_box.append(&weeks);
        weeks_box.append(&label(
            "The bar is the share of the week’s goals met; blocks are the plan’s study and work blocks followed.",
            &["dim-label", "caption"],
        ));
        content.append(&weeks_box);

        Self {
            root,
            streak,
            best,
            this_week,
            total,
            heat,
            goals,
            weeks,
        }
    }

    pub fn update(&self, snap: &Snapshot) {
        self.streak.set_label(&snap.streak.to_string());
        self.best.set_label(&snap.best_streak.to_string());
        let weekly = snap.weekly(12);
        let this_week = weekly.last().map_or(0.0, |w| w.1.minutes);
        self.this_week.set_label(&fmt_duration(this_week * 60.0));
        let total: Day = snap.days.values().copied().sum();
        self.total.set_label(&fmt_duration(total.minutes * 60.0));

        clear_grid(&self.heat);
        let start = week_start(snap.today) - Duration::weeks(WEEKS - 1);
        for (row, name) in ["Sat", "", "Mon", "", "Wed", "", "Fri"]
            .into_iter()
            .enumerate()
        {
            self.heat.attach(
                &value_label(name, &["caption", "dim-label"]),
                0,
                row as i32 + 1,
                1,
                1,
            );
        }
        for week in 0..WEEKS {
            let first = start + Duration::weeks(week);
            let new_month = week == 0 || first.month() != (first - Duration::weeks(1)).month();
            let room = (week + 3 < WEEKS) && (first + Duration::weeks(3)).month() == first.month();
            if new_month && (week > 0 || room) {
                let month = value_label(&first.format("%b").to_string(), &["caption", "dim-label"]);
                self.heat.attach(&month, week as i32 + 1, 0, 3, 1);
            }
            for day in 0..7 {
                let date = first + Duration::days(day);
                let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                cell.add_css_class("heat");
                if date <= snap.today {
                    let holiday = snap.is_holiday(date);
                    cell.add_css_class(&if holiday {
                        "heat-holiday".to_owned()
                    } else {
                        format!("heat-{}", snap.heat_level(date))
                    });
                    let studied = snap.studied_on(date);
                    let mut parts = vec![
                        date.format("%a %-d %b").to_string(),
                        format!("{:.0} min", studied.minutes),
                        format!("{} pages", studied.pages),
                    ];
                    if holiday {
                        parts.insert(1, "Holiday".to_owned());
                    }
                    if studied.commits > 0 {
                        parts.push(projects::count(studied.commits));
                    }
                    if studied.habits_due > 0 {
                        parts.push(format!(
                            "{}/{} habits",
                            studied.habits_met, studied.habits_due
                        ));
                    }
                    if studied.projects_due > 0 {
                        parts.push(format!(
                            "{}/{} projects",
                            studied.projects_met, studied.projects_due
                        ));
                    }
                    cell.set_tooltip_text(Some(&parts.join("  ·  ")));
                }
                self.heat
                    .attach(&cell, week as i32 + 1, day as i32 + 1, 1, 1);
            }
        }

        self.update_goals(snap);
        self.update_weeks(snap, &weekly);
    }

    /// One row per goal: its streak and its last days as heat cells.
    fn update_goals(&self, snap: &Snapshot) {
        let list = &self.goals;
        list.remove_all();
        for goal in &snap.goal_history {
            let streak =
                streak_text(goal.streak, goal.best).unwrap_or_else(|| "no streak yet".into());
            let r = row(&goal.name, &streak);
            r.add_prefix(&gtk::Image::from_icon_name(goal.icon));
            r.add_suffix(&goal_cells(goal, snap));
            list.append(&r);
        }
        if list.first_child().is_none() {
            list.append(&placeholder_row("No daily goals yet."));
        }
    }

    /// Each week: the share of its goals met, then minutes, pages, commits, goals and blocks.
    fn update_weeks(&self, snap: &Snapshot, weekly: &[(chrono::NaiveDate, Day)]) {
        clear_grid(&self.weeks);
        let goals = snap.weekly_goals(weekly.len());
        for (i, ((first, week), (_, met, total))) in weekly.iter().zip(goals).enumerate() {
            let row = i as i32;
            let cell = |text: &str, classes: &[&str], chars: i32, col: i32| {
                let l = value_label(text, classes);
                l.set_xalign(1.0);
                l.set_width_chars(chars);
                self.weeks.attach(&l, col, row, 1, 1);
            };
            self.weeks.attach(
                &label(
                    &first.format("%b %-d").to_string(),
                    &["numeric", "dim-label"],
                ),
                0,
                row,
                1,
                1,
            );
            let share = if total > 0 {
                f64::from(met) / f64::from(total)
            } else {
                0.0
            };
            let bar = progress(share, -1);
            bar.set_hexpand(true);
            bar.set_tooltip_text(Some(&format!("{met} of {total} goals met")));
            self.weeks.attach(&bar, 1, row, 1, 1);
            if total > 0 {
                cell(&format!("{met}/{total} goals"), &["numeric"], 10, 2);
            }
            cell(
                &format!("{:.0} min", week.minutes),
                &["numeric", "dim-label"],
                8,
                3,
            );
            if week.pages > 0 {
                cell(
                    &format!("{} pages", week.pages),
                    &["numeric", "dim-label"],
                    10,
                    4,
                );
            }
            if week.commits > 0 {
                cell(
                    &projects::count(week.commits),
                    &["numeric", "dim-label"],
                    11,
                    5,
                );
            }
            if week.blocks_planned > 0 {
                cell(
                    &format!("{}/{} blocks", week.blocks_followed, week.blocks_planned),
                    &["numeric", "dim-label"],
                    11,
                    6,
                );
            }
        }
    }
}

/// The goal's last days as small heat cells, oldest first, each with its date and what was done.
fn goal_cells(goal: &GoalHistory, snap: &Snapshot) -> gtk::Box {
    let cells = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    cells.set_valign(gtk::Align::Center);
    for back in (0..GOAL_DAYS).rev() {
        let date = snap.today - Duration::days(back);
        let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cell.add_css_class("heat");
        let mut tip = date.format("%a %-d %b").to_string();
        if snap.is_holiday(date) {
            cell.add_css_class("heat-holiday");
            tip.push_str("  ·  Holiday");
        } else {
            cell.add_css_class(&format!("heat-{}", goal.level(date)));
            let done = goal
                .days
                .get(&date)
                .map_or("nothing", |(_, text)| text.as_str());
            tip.push_str(&format!("  ·  {done}"));
        }
        cell.set_tooltip_text(Some(&tip));
        cells.append(&cell);
    }
    cells
}

fn clear_grid(grid: &gtk::Grid) {
    while let Some(child) = grid.first_child() {
        grid.remove(&child);
    }
}
