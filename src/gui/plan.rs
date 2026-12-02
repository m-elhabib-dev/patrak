//! The Plan page: today's timetable of blocks, what was done in each, and buttons to start and
//! stop blocks, log them and pick a template. Nothing starts by itself.

use super::widgets::{done_mark, icon_button, label, page, pill_button, progress, row, section};
use super::{Act, Action};
use crate::plan_cli::block_detail;
use adw::prelude::*;
use patrak::config;
use patrak::dayplan::{BlockStatus, Kind, State, Target, clock};
use patrak::progress::Snapshot;

pub struct PlanPage {
    pub root: gtk::ScrolledWindow,
    title: gtk::Label,
    summary: gtk::Label,
    overall: gtk::LevelBar,
    templates: gtk::ListBox,
    /// Holds the templates list; closed when one is picked.
    popover: gtk::Popover,
    /// Starts the block whose time it is.
    start: gtk::Button,
    edit: gtk::Button,
    list: gtk::ListBox,
    blocks_box: gtk::Box,
    empty: adw::StatusPage,
    act: Act,
}

impl PlanPage {
    pub fn new(act: Act) -> Self {
        let (root, content) = page(760);

        let title = label("", &["title-2"]);
        title.set_hexpand(true);
        let summary = label("", &["dim-label"]);
        let overall = gtk::LevelBar::for_interval(0.0, 1.0);
        overall.add_css_class("goal");

        let start = gtk::Button::builder()
            .label("Start")
            .valign(gtk::Align::Center)
            .build();
        start.add_css_class("pill");
        start.add_css_class("suggested-action");
        let a = act.clone();
        start.connect_clicked(move |_| a(Action::PlanStartNext));
        let edit = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Change today’s blocks")
            .valign(gtk::Align::Center)
            .build();
        edit.add_css_class("flat");
        let a = act.clone();
        edit.connect_clicked(move |_| a(Action::EditTodayPlan));

        let templates = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        templates.add_css_class("boxed-list");
        let new_template = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label("New Plan")
                    .build(),
            )
            .build();
        new_template.add_css_class("flat");
        let popover_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        popover_box.set_width_request(320);
        popover_box.append(&label("Plans", &["heading"]));
        popover_box.append(&templates);
        popover_box.append(&new_template);
        let popover = gtk::Popover::builder().child(&popover_box).build();
        let (a, p) = (act.clone(), popover.clone());
        new_template.connect_clicked(move |_| {
            p.popdown();
            a(Action::EditTemplate(None));
        });
        let menu = gtk::MenuButton::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Plans: use one for today, or change them")
            .valign(gtk::Align::Center)
            .popover(&popover)
            .build();
        menu.add_css_class("flat");

        let title_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        title_line.append(&title);
        title_line.append(&start);
        title_line.append(&edit);
        title_line.append(&menu);
        let header = gtk::Box::new(gtk::Orientation::Vertical, 8);
        header.append(&title_line);
        header.append(&summary);
        header.append(&overall);
        content.append(&header);

        let hint = label(
            "Blocks keep their times and never start by themselves. Starting a block ends the one running; started late, it has until the next block’s time. A study or work block counts as followed when ¾ of its time went to its course, book or project, or you logged it.",
            &["dim-label", "caption"],
        );
        let (blocks_box, list) = section("Blocks");
        blocks_box.append(&hint);
        content.append(&blocks_box);

        let create = pill_button("Create a Plan", &act, || Action::EditTemplate(None));
        create.set_halign(gtk::Align::Center);
        let empty = adw::StatusPage::builder()
            .icon_name("x-office-calendar-symbolic")
            .title("No Plan for Today")
            .description("Split your day into hour blocks of study, work and free time. Each block can follow a course, a book, a project or a habit, and the plan becomes one of your daily goals.")
            .child(&create)
            .build();
        content.append(&empty);

        Self {
            root,
            title,
            summary,
            overall,
            templates,
            popover,
            start,
            edit,
            list,
            blocks_box,
            empty,
            act,
        }
    }

    pub fn update(&self, snap: &Snapshot) {
        self.update_templates(snap);
        let now = config::now();
        let Some(day) = &snap.day_plan else {
            self.title.set_label("Today’s Plan");
            self.summary.set_label(if snap.templates.is_empty() {
                "No plans yet"
            } else {
                "No plan for today. Pick one with the list button."
            });
            self.overall.set_visible(false);
            self.start.set_visible(false);
            self.edit.set_visible(false);
            self.blocks_box.set_visible(false);
            self.empty.set_visible(snap.templates.is_empty());
            return;
        };
        self.empty.set_visible(false);
        self.blocks_box.set_visible(true);
        self.edit.set_visible(true);
        let name = day
            .template
            .and_then(|id| snap.templates.iter().find(|t| t.id == id))
            .map_or("Today’s Plan".to_owned(), |t| t.name.clone());
        self.title.set_label(&name);

        let mut parts = Vec::new();
        if snap.holiday_today() {
            parts.push("Holiday: the plan isn’t a goal today".to_owned());
        } else if day.has_goal() {
            parts.push(day.progress_text());
        }
        if let Some(r) = day.running() {
            parts.push(format!("now {}", snap.block_title(&r.day)));
        }
        match (day.due(), day.next_up()) {
            (Some(d), _) => parts.push(format!("time for {}", snap.block_title(&d.day))),
            (None, Some(n)) if day.running().is_none() => parts.push(format!(
                "next {} at {}",
                snap.block_title(&n.day),
                clock(n.slot.start)
            )),
            _ => {}
        }
        if day.is_over() {
            parts.push("done for today".to_owned());
        }
        self.summary.set_label(&parts.join("  ·  "));
        self.overall
            .set_visible(day.has_goal() && !snap.holiday_today());
        self.overall.set_value(day.share());

        // The header button starts the block whose time it is, or the next one.
        let to_start = day.to_start();
        match to_start {
            Some(b) => {
                self.start
                    .set_label(&format!("Start {}", snap.block_title(&b.day)));
                self.start
                    .set_tooltip_text(Some(if day.running().is_some() {
                        "Ends the running block and starts this one"
                    } else {
                        "Start this block now"
                    }));
                self.start.set_visible(true);
            }
            None => self.start.set_visible(false),
        }

        self.list.remove_all();
        let to_start = to_start.map(|b| b.ord);
        for b in &day.blocks {
            self.list
                .append(&block_row(b, snap, now, to_start, &self.act));
        }
    }

    fn update_templates(&self, snap: &Snapshot) {
        let list = &self.templates;
        list.remove_all();
        let today_template = snap.day_plan.as_ref().and_then(|d| d.template);
        for t in &snap.templates {
            let hours: i64 = t.blocks.iter().map(|b| b.hours()).sum();
            let mut subtitle = format!(
                "from {}  ·  {} blocks  ·  {hours}h",
                t.start.format("%H:%M"),
                t.blocks.len()
            );
            if !t.days.is_empty() {
                subtitle.push_str(&format!("  ·  {}", t.days.text()));
            }
            let r = row(&t.name, &subtitle);
            let id = t.id;
            let edit = icon_button(
                "document-edit-symbolic",
                "Edit this plan",
                &self.act,
                move || Action::EditTemplate(Some(id)),
            );
            let p = self.popover.clone();
            edit.connect_clicked(move |_| p.popdown());
            r.add_suffix(&edit);
            if today_template == Some(id) {
                r.add_prefix(&done_mark(true));
            } else {
                let b = gtk::Button::builder()
                    .label("Use Today")
                    .valign(gtk::Align::Center)
                    .build();
                let (a, p) = (self.act.clone(), self.popover.clone());
                b.connect_clicked(move |_| {
                    p.popdown();
                    a(Action::PlanUse(id));
                });
                r.add_suffix(&b);
                r.add_prefix(&done_mark(false));
            }
            list.append(&r);
        }
        list.set_visible(!snap.templates.is_empty());
    }
}

/// One block: its time in the timetable and title, what was done, and the buttons that fit its
/// state. `to_start` is the block the header's Start button starts.
fn block_row(
    b: &BlockStatus,
    snap: &Snapshot,
    now: i64,
    to_start: Option<usize>,
    act: &Act,
) -> adw::ActionRow {
    let kind = b.day.block.kind;
    let mut sub = vec![
        format!("{}–{}", clock(b.slot.start), clock(b.slot.end)),
        kind.label().to_owned(),
    ];
    let title = snap.block_title(&b.day);
    if let Some(target) = snap.target_name(b.day.target())
        && target != title
    {
        sub.push(target);
    }
    let detail = block_detail(b, now);
    if !detail.is_empty() {
        sub.push(detail);
    }
    let r = row(&title, &sub.join("  ·  "));
    r.set_subtitle_lines(2);

    if b.followed() {
        r.add_prefix(&done_mark(true));
    } else {
        r.add_prefix(&gtk::Image::from_icon_name(kind.icon()));
    }
    match b.state {
        State::Running => r.add_css_class("plan-current"),
        State::Due => r.add_css_class("plan-due"),
        State::Missed => r.add_css_class("dim-label"),
        _ if kind == Kind::Free => r.add_css_class("dim-label"),
        _ => {}
    }

    let ord = b.ord;
    if b.ran.is_some() && b.counts() {
        r.add_suffix(&progress(b.share(), 70));
    }
    // What the block is spent on, for the running block and the one to start.
    if b.state == State::Running || to_start == Some(ord) {
        match b.day.target() {
            Target::Course(key) => {
                if let Some(start) = snap
                    .courses
                    .iter()
                    .find(|c| &c.key == key)
                    .and_then(|c| c.next)
                {
                    let key = key.clone();
                    r.add_suffix(&small_button("Play", act, move || Action::Play {
                        course_key: key.clone(),
                        start,
                    }));
                }
            }
            Target::Book(id) => {
                let id = *id;
                r.add_suffix(&small_button("Read", act, move || Action::Read(id)));
            }
            _ => {}
        }
    }
    if b.counts() && b.day.target().is_logged() && b.state != State::Upcoming {
        r.add_suffix(&log_button(b, act));
    }
    if b.state == State::Running {
        r.add_suffix(&icon_button(
            "media-playback-stop-symbolic",
            "Stop this block",
            act,
            || Action::PlanStop,
        ));
    } else if b.state != State::Missed {
        let (text, tooltip) = match b.state {
            State::Done => ("Resume", "Carry on with this block, ending the one running"),
            _ => ("Start", "Start this block now, ending the one running"),
        };
        let start = gtk::Button::builder()
            .label(text)
            .tooltip_text(tooltip)
            .valign(gtk::Align::Center)
            .build();
        if to_start == Some(ord) {
            start.add_css_class("suggested-action");
        } else {
            start.add_css_class("flat");
        }
        let act = act.clone();
        start.connect_clicked(move |_| act(Action::PlanStart(ord)));
        r.add_suffix(&start);
    }
    r
}

fn small_button(text: &str, act: &Act, action: impl Fn() -> Action + 'static) -> gtk::Button {
    let b = gtk::Button::builder()
        .label(text)
        .valign(gtk::Align::Center)
        .build();
    b.add_css_class("suggested-action");
    let act = act.clone();
    b.connect_clicked(move |_| act(action()));
    b
}

/// Logs minutes on a block tracked by hand; the popover starts at the whole block.
fn log_button(b: &BlockStatus, act: &Act) -> gtk::MenuButton {
    let length = b.length().round();
    let spin = gtk::SpinButton::with_range(0.0, 600.0, 5.0);
    spin.set_value(if b.day.logged > 0 {
        b.day.logged as f64
    } else {
        length
    });
    let save = gtk::Button::builder().label("Log").build();
    save.add_css_class("suggested-action");
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    line.append(&spin);
    line.append(&label("min", &[]));
    line.append(&save);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.append(&label("Minutes spent on it", &["heading"]));
    content.append(&line);
    let popover = gtk::Popover::builder().child(&content).build();
    let (act, ord, p) = (act.clone(), b.ord, popover.clone());
    save.connect_clicked(move |_| {
        spin.update();
        p.popdown();
        act(Action::PlanLog(ord, spin.value().round() as i64));
    });
    let button = gtk::MenuButton::builder()
        .icon_name("object-select-symbolic")
        .tooltip_text(if b.day.logged > 0 {
            "Logged — change it"
        } else {
            "Log the time spent"
        })
        .valign(gtk::Align::Center)
        .popover(&popover)
        .build();
    if b.day.logged == 0 {
        button.add_css_class("flat");
    }
    button
}
