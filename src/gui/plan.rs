//! Today's plan as part of the Today page: the header buttons (start the block whose time it is
//! or stop the running one, change today's blocks, pick or edit a plan) and the "Blocks" section,
//! today's timetable with what was done in each. Nothing starts by itself.

use super::widgets::{
    done_mark, icon_button, label, pill_button, progress, row, section_with, value_label,
};
use super::{Act, Action};
use crate::plan_cli::block_detail;
use adw::prelude::*;
use patrak::config;
use patrak::dayplan::{BlockStatus, Kind, State, Target, clock};
use patrak::progress::Snapshot;

const RULES: &str = "Blocks keep their times and never start by themselves. Start begins the block whose time it is and ends the one running. A block stops by itself when its time is over, and one whose time passed without starting is skipped. A study or work block counts as followed when ¾ of its time went to its course, book or project, or to it for habits and blocks without one, counted from when it started. Its bar shows how much of its whole time went to it.";

pub struct PlanSection {
    /// Start or Stop, edit and the plans menu, for the page header.
    pub controls: gtk::Box,
    /// The "Blocks" heading and list.
    pub section: gtk::Box,
    /// "4 of 6 blocks followed, 5 needed", next to the heading.
    tally: gtk::Label,
    templates: gtk::ListBox,
    /// Holds the templates list; closed when one is picked.
    popover: gtk::Popover,
    menu: gtk::MenuButton,
    /// Starts the block whose time it is.
    start: gtk::Button,
    start_label: gtk::Label,
    /// Stops the running block, when there's nothing to start.
    stop: gtk::Button,
    edit: gtk::Button,
    list: gtk::ListBox,
    act: Act,
}

impl PlanSection {
    pub fn new(act: Act) -> Self {
        // A long block title is cut short so the header still fits a narrow window.
        let start_label = gtk::Label::builder()
            .label("Start")
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(24)
            .build();
        let start = gtk::Button::builder()
            .child(&start_label)
            .valign(gtk::Align::Center)
            .build();
        start.add_css_class("pill");
        start.add_css_class("suggested-action");
        let a = act.clone();
        start.connect_clicked(move |_| a(Action::PlanStartNext));
        let stop = gtk::Button::builder()
            .label("Stop")
            .tooltip_text("Stop the running block now; it can’t be started again")
            .valign(gtk::Align::Center)
            .build();
        stop.add_css_class("pill");
        let a = act.clone();
        stop.connect_clicked(move |_| a(Action::PlanStop));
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

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        controls.append(&start);
        controls.append(&stop);
        controls.append(&edit);
        controls.append(&menu);

        let tally = value_label("", &["dim-label", "numeric"]);
        let rules = label(RULES, &["caption"]);
        rules.set_max_width_chars(50);
        let rules_button = gtk::MenuButton::builder()
            .icon_name("help-about-symbolic")
            .tooltip_text("How blocks work")
            .valign(gtk::Align::Center)
            .popover(&gtk::Popover::builder().child(&rules).build())
            .build();
        rules_button.add_css_class("flat");
        let extra = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        extra.append(&tally);
        extra.append(&rules_button);
        let (section, list) = section_with("Blocks", &extra);

        Self {
            controls,
            section,
            tally,
            templates,
            popover,
            menu,
            start,
            start_label,
            stop,
            edit,
            list,
            act,
        }
    }

    pub fn update(&self, snap: &Snapshot) {
        self.update_templates(snap);
        self.list.remove_all();
        let Some(day) = &snap.day_plan else {
            self.tally.set_label("");
            self.start.set_visible(false);
            self.stop.set_visible(false);
            self.edit.set_visible(false);
            self.list.append(&self.no_plan_row(snap));
            return;
        };
        self.edit.set_visible(true);
        self.tally.set_label(&if snap.holiday_today() {
            "Holiday: not a goal today".to_owned()
        } else if day.has_goal() {
            day.progress_text()
        } else {
            String::new()
        });

        // The header button starts the block whose time it is, or stops the running one.
        let to_start = day.to_start();
        match to_start {
            Some(b) => {
                let text = format!("Start {}", snap.block_title(&b.day));
                self.start_label.set_label(&text);
                self.start.set_tooltip_text(Some(&format!(
                    "{text}: {}",
                    if day.running().is_some() {
                        "ends the running block and starts this one"
                    } else {
                        "starts this block now"
                    }
                )));
                self.start.set_visible(true);
            }
            None => self.start.set_visible(false),
        }
        self.stop
            .set_visible(to_start.is_none() && day.running().is_some());

        let now = config::now();
        let to_start = to_start.map(|b| b.ord);
        for b in &day.blocks {
            self.list
                .append(&block_row(b, snap, now, to_start, &self.act));
        }
    }

    /// "No plan for today", with a button to pick one, or to make the first.
    fn no_plan_row(&self, snap: &Snapshot) -> adw::ActionRow {
        // Not a dimmed placeholder: that would grey out its button too.
        let r = row("No plan for today", "");
        if snap.templates.is_empty() {
            r.set_subtitle("Split your day into blocks of study, work and free time; the plan becomes one of your daily goals.");
            r.set_subtitle_lines(2);
            r.add_suffix(&pill_button("Create a Plan", &self.act, || {
                Action::EditTemplate(None)
            }));
        } else {
            let b = gtk::Button::builder()
                .label("Pick a Plan")
                .valign(gtk::Align::Center)
                .build();
            let menu = self.menu.clone();
            b.connect_clicked(move |_| menu.popup());
            r.add_suffix(&b);
        }
        r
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

/// One block: its time in the timetable and title, and what was done. Only the running block and
/// the one to start get buttons: Play or Read for what they're spent on.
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
    // Once a study or work block ran, the detail names the course, book or project it's spent on.
    let named = b.ran.is_some() && b.counts() && !b.day.target().is_logged();
    if let Some(target) = snap.target_name(b.day.target())
        && target != title
        && !named
    {
        sub.push(target);
    }
    let detail = block_detail(snap, b, now);
    if !detail.is_empty() {
        sub.push(detail);
    }
    let r = row(&title, &sub.join("  ·  "));
    r.set_subtitle_lines(2);

    if b.state == State::Done {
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

    // How much of its whole time went to it, for study and work; empty when skipped. Green only
    // when all of it did: a block started late can be followed with the bar part full.
    if b.counts() && (b.ran.is_some() || b.state == State::Missed) {
        let bar = progress(b.progress(), 70);
        if b.complete() {
            bar.add_css_class("followed");
        }
        let followed = if b.followed() {
            "followed"
        } else if b.state == State::Running {
            "not followed yet"
        } else {
            "not followed"
        };
        bar.set_tooltip_text(Some(&format!(
            "{:.0} of {} min went to it: {followed}",
            b.done.floor(),
            b.planned_minutes()
        )));
        r.add_suffix(&bar);
    }
    if (b.state == State::Running || to_start == Some(b.ord))
        && let Some(button) = target_button(snap, b.day.target(), act)
    {
        r.add_suffix(&button);
    }
    r
}

/// Play for a block's course, Read for its book; `None` for anything else.
pub fn target_button(snap: &Snapshot, target: &Target, act: &Act) -> Option<gtk::Button> {
    match target {
        Target::Course(key) => {
            let start = snap
                .courses
                .iter()
                .find(|c| &c.key == key)
                .and_then(|c| c.next)?;
            let key = key.clone();
            Some(small_button("Play", act, move || Action::Play {
                course_key: key.clone(),
                start,
            }))
        }
        Target::Book(id) => {
            let id = *id;
            Some(small_button("Read", act, move || Action::Read(id)))
        }
        _ => None,
    }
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
