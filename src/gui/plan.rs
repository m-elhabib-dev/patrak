//! The Plan page: today's blocks with their times, what was done in each, and buttons to start,
//! move on, extend, skip, log and pick a template.

use super::widgets::{done_mark, icon_button, label, page, pill_button, progress, row, section};
use super::{Act, Action};
use adw::prelude::*;
use patrak::config::{self, parse_hhmm};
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
            .label("Start Now")
            .tooltip_text("Start the first block now; the rest follow it")
            .valign(gtk::Align::Center)
            .build();
        let a = act.clone();
        start.connect_clicked(move |_| a(Action::PlanStart));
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
            "Times move only when you start, move on, extend or skip. A study or work block counts as followed when ¾ of it went to its course, book or project, or you logged it.",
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
            .description("Split your day into blocks of study, work and free time. Each block can follow a course, a book, a project or a habit, and the plan becomes one of your daily goals.")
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
        self.start.set_visible(true);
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
        match (day.current(), day.next_up()) {
            (Some(b), _) => parts.push(format!(
                "now {} until {}",
                snap.block_title(&b.day),
                clock(b.slot.end)
            )),
            (None, Some(b)) => parts.push(format!(
                "next {} at {}",
                snap.block_title(&b.day),
                clock(b.slot.start)
            )),
            (None, None) => parts.push("done for today".to_owned()),
        }
        self.summary.set_label(&parts.join("  ·  "));
        self.overall
            .set_visible(day.has_goal() && !snap.holiday_today());
        self.overall.set_value(day.share());
        self.start
            .set_visible(day.blocks.iter().all(|b| b.state == State::Upcoming));

        self.list.remove_all();
        // The block to get ready for when none is running.
        let next_ord = match day.current() {
            Some(_) => None,
            None => day.next_up().map(|b| b.ord),
        };
        for b in &day.blocks {
            self.list
                .append(&block_row(b, snap, now, next_ord, &self.act));
        }
    }

    fn update_templates(&self, snap: &Snapshot) {
        let list = &self.templates;
        list.remove_all();
        let today_template = snap.day_plan.as_ref().and_then(|d| d.template);
        for t in &snap.templates {
            let minutes: i64 = t.blocks.iter().map(|b| b.minutes).sum();
            let mut subtitle = format!(
                "from {}  ·  {} blocks  ·  {}h{:02}",
                t.start.format("%H:%M"),
                t.blocks.len(),
                minutes / 60,
                minutes % 60
            );
            if t.is_default {
                subtitle.push_str("  ·  every day");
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
        if snap.templates.is_empty() {
            list.set_visible(false);
        } else {
            list.set_visible(true);
        }
    }
}

/// One block: its times and title, what was done, and the buttons that fit its state.
fn block_row(
    b: &BlockStatus,
    snap: &Snapshot,
    now: i64,
    next_ord: Option<usize>,
    act: &Act,
) -> adw::ActionRow {
    let kind = b.day.block.kind;
    let mut sub = vec![
        format!("{}–{}", clock(b.slot.start), clock(b.slot.end)),
        kind.label().to_owned(),
    ];
    let title = snap.block_title(&b.day);
    if !b.day.block.label.trim().is_empty()
        && let Some(target) = snap.target_name(b.day.target())
        && target != title
    {
        sub.push(target);
    }
    if b.day.skipped {
        sub.push("skipped".into());
    } else if b.counts() && b.state != State::Upcoming {
        sub.push(format!("{:.0} of {:.0} min", b.done, b.slot.minutes()));
    }
    if b.state == State::Current {
        sub.push(format!("{} min left", b.left(now)));
    }
    if b.day.block.pinned.is_some() {
        sub.push("fixed start".into());
    }
    let r = row(&title, &sub.join("  ·  "));
    r.set_subtitle_lines(2);

    let icon = gtk::Image::from_icon_name(kind.icon());
    if b.counts() {
        let mark = done_mark(b.followed());
        if !b.followed() {
            r.add_prefix(&icon);
        } else {
            r.add_prefix(&mark);
        }
    } else {
        r.add_prefix(&icon);
    }
    if b.state == State::Current {
        r.add_css_class("plan-current");
    } else if kind == Kind::Free || b.day.skipped {
        r.add_css_class("dim-label");
    }

    let ord = b.ord;
    if b.state != State::Upcoming && b.counts() && !b.day.skipped {
        r.add_suffix(&progress(b.share(), 70));
    }
    // Start what the block is spent on: the running block, or the next one between blocks.
    let up_next = b.state == State::Upcoming && next_ord == Some(b.ord);
    if b.state == State::Current || up_next {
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
    match b.state {
        State::Current => {
            r.add_suffix(&icon_button(
                "list-add-symbolic",
                "15 more minutes; later blocks move",
                act,
                || Action::PlanExtend(15),
            ));
            r.add_suffix(&icon_button(
                "media-skip-forward-symbolic",
                "Next block now",
                act,
                || Action::PlanNext,
            ));
        }
        State::Upcoming => {
            r.add_suffix(&time_button(b, act));
            r.add_suffix(&icon_button(
                "action-unavailable-symbolic",
                if b.day.skipped {
                    "Don’t skip"
                } else {
                    "Skip this block"
                },
                act,
                move || Action::PlanSkip(ord),
            ));
        }
        State::Past if b.day.skipped => {
            r.add_suffix(&icon_button(
                "edit-undo-symbolic",
                "Don’t skip",
                act,
                move || Action::PlanSkip(ord),
            ));
        }
        State::Past => {}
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
    let length = b.slot.minutes().round();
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

/// Sets a fixed start for a block, or clears it.
fn time_button(b: &BlockStatus, act: &Act) -> gtk::MenuButton {
    let entry = gtk::Entry::builder()
        .text(clock(b.slot.start))
        .placeholder_text("HH:MM")
        .width_chars(6)
        .build();
    let set = gtk::Button::builder().label("Set").build();
    set.add_css_class("suggested-action");
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    line.append(&entry);
    line.append(&set);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.append(&label("Start at", &["heading"]));
    content.append(&line);
    let popover = gtk::Popover::builder().child(&content).build();
    let ord = b.ord;
    if b.day.block.pinned.is_some() {
        let clear = gtk::Button::builder()
            .label("Follow the block before")
            .build();
        clear.add_css_class("flat");
        let (act, p) = (act.clone(), popover.clone());
        clear.connect_clicked(move |_| {
            p.popdown();
            act(Action::PlanPin(ord, None));
        });
        content.append(&clear);
    }
    let error = label("Give the time as HH:MM", &["error", "caption"]);
    error.set_visible(false);
    content.append(&error);
    let (act, p) = (act.clone(), popover.clone());
    let apply = move |e: &gtk::Entry| match parse_hhmm(&e.text()) {
        Some(t) => {
            p.popdown();
            act(Action::PlanPin(ord, Some(t)));
        }
        None => error.set_visible(true),
    };
    let (e, ap) = (entry.clone(), apply.clone());
    set.connect_clicked(move |_| ap(&e));
    entry.connect_activate(move |e| apply(e));
    let button = gtk::MenuButton::builder()
        .icon_name("alarm-symbolic")
        .tooltip_text("Start this block at a set time")
        .valign(gtk::Align::Center)
        .popover(&popover)
        .build();
    button.add_css_class("flat");
    button
}
