//! The Plan page: today's blocks, the week from Saturday, and the chosen one edited in place.
//! It opens on today's blocks, the ones the Today page follows, at the block running now; they
//! change today only. A weekday's plan repeats every week. Changes are saved as they're made.
//! Today follows its weekday's changes until its blocks are changed on their own; other days
//! already planned keep their own copy. Use for Today brings today's up to date.
//! Templates are plans kept by name: the shown plan can be saved as one, and one can replace it.

use super::plan_dialog::{Editor, start_row};
use super::widgets::{label, page};
use super::{Act, Action};
use adw::prelude::*;
use chrono::{Datelike, NaiveTime, Timelike, Weekday};
use gtk::glib;
use patrak::dayplan::{self, Block, Template, WEEK, WeekPlan, day_name, full_day_name};
use patrak::progress::Snapshot;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// How long after the last change it's saved.
const SAVE_AFTER: Duration = Duration::from_millis(600);

/// The templates menu: each template, to use for the shown day, and the shown plan saved as one.
struct Templates {
    popover: gtk::Popover,
    /// "Use a template for Sunday".
    title: gtk::Label,
    list: gtk::ListBox,
    none: gtk::Label,
    name: gtk::Entry,
    save: gtk::Button,
    /// Says a template of the name typed is replaced.
    replaces: gtk::Label,
}

/// What the page shows: today's own blocks, or a weekday's plan for every week.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sel {
    Today,
    Day(Weekday),
}

pub struct WeekPage {
    pub root: gtk::ScrolledWindow,
    inner: Rc<Inner>,
}

struct Inner {
    act: Act,
    root: gtk::ScrolledWindow,
    today: gtk::ToggleButton,
    days: Vec<(Weekday, gtk::ToggleButton)>,
    title: gtk::Label,
    summary: gtk::Label,
    use_today: gtk::Button,
    copy_menu: gtk::MenuButton,
    copy_title: gtk::Label,
    copy_checks: Vec<(Weekday, gtk::CheckButton)>,
    clear: gtk::Button,
    templates: Templates,
    /// Shown while the day has no blocks: buttons copying a planned day.
    empty: gtk::Box,
    copy_from: gtk::FlowBox,
    /// The start row and the blocks, made again for each day.
    body: gtk::Box,
    state: RefCell<State>,
}

struct State {
    day: Sel,
    snap: Option<Rc<Snapshot>>,
    editor: Option<Rc<Editor>>,
    /// The plan shown as last loaded or saved, as it's stored; `None` for no plan.
    known: Option<(NaiveTime, Vec<Block>)>,
    /// The save waiting for edits to settle.
    pending: Option<glib::SourceId>,
}

impl WeekPage {
    pub fn new(act: Act) -> Self {
        let (root, content) = page(920);

        let days_line = gtk::Box::builder()
            .homogeneous(true)
            .halign(gtk::Align::Fill)
            .build();
        days_line.add_css_class("linked");
        days_line.set_hexpand(true);
        let today = gtk::ToggleButton::builder()
            .label("Today")
            .tooltip_text("Today’s blocks: changes here are for today only")
            .build();
        let mut days: Vec<(Weekday, gtk::ToggleButton)> = Vec::new();
        for day in WEEK {
            let b = gtk::ToggleButton::builder().label(day_name(day)).build();
            b.add_css_class("week-day");
            b.set_group(Some(&today));
            days_line.append(&b);
            days.push((day, b));
        }
        let top_line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        top_line.append(&today);
        top_line.append(&days_line);
        content.append(&top_line);

        let title = label("", &["title-2"]);
        title.set_hexpand(true);
        let use_today = gtk::Button::builder()
            .label("Use for Today")
            .tooltip_text(
                "Today’s blocks become this plan; blocks that stay the same keep what was done in them",
            )
            .valign(gtk::Align::Center)
            .build();
        use_today.add_css_class("pill");

        let copy_title = label("", &["heading"]);
        let checks_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let copy_checks: Vec<(Weekday, gtk::CheckButton)> = WEEK
            .iter()
            .map(|&day| {
                let c = gtk::CheckButton::with_label(full_day_name(day));
                checks_box.append(&c);
                (day, c)
            })
            .collect();
        let copy = gtk::Button::builder().label("Copy").build();
        copy.add_css_class("suggested-action");
        let copy_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        copy_box.set_width_request(220);
        copy_box.append(&copy_title);
        copy_box.append(&checks_box);
        copy_box.append(&label(
            "Their plans are replaced.",
            &["dim-label", "caption"],
        ));
        copy_box.append(&copy);
        let copy_popover = gtk::Popover::builder().child(&copy_box).build();
        let copy_menu = gtk::MenuButton::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text("Copy this plan to other days")
            .valign(gtk::Align::Center)
            .popover(&copy_popover)
            .build();
        copy_menu.add_css_class("flat");
        let clear = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Clear this day’s plan")
            .valign(gtk::Align::Center)
            .build();
        clear.add_css_class("flat");

        let templates = Templates::new();
        let templates_menu = gtk::MenuButton::builder()
            .icon_name("folder-templates-symbolic")
            .tooltip_text("Templates: use one for this day, or save this plan as one")
            .valign(gtk::Align::Center)
            .popover(&templates.popover)
            .build();
        templates_menu.add_css_class("flat");

        let title_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        title_line.append(&title);
        title_line.append(&use_today);
        title_line.append(&templates_menu);
        title_line.append(&copy_menu);
        title_line.append(&clear);
        let summary = label("", &["dim-label"]);
        let header = gtk::Box::new(gtk::Orientation::Vertical, 6);
        header.append(&title_line);
        header.append(&summary);
        content.append(&header);

        let copy_from = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(7)
            .column_spacing(6)
            .row_spacing(6)
            .build();
        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        empty.append(&label(
            "Add blocks below, or start from another day’s plan or a template:",
            &["dim-label"],
        ));
        empty.append(&copy_from);
        content.append(&empty);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&body);

        let inner = Rc::new(Inner {
            act,
            root: root.clone(),
            today,
            days,
            title,
            summary,
            use_today,
            copy_menu,
            copy_title,
            copy_checks,
            clear,
            templates,
            empty,
            copy_from,
            body,
            state: RefCell::new(State {
                day: Sel::Today,
                snap: None,
                editor: None,
                known: None,
                pending: None,
            }),
        });

        let buttons = std::iter::once((Sel::Today, &inner.today))
            .chain(inner.days.iter().map(|(d, b)| (Sel::Day(*d), b)));
        for (sel, b) in buttons {
            let weak = Rc::downgrade(&inner);
            b.connect_toggled(move |b| {
                if b.is_active()
                    && let Some(inner) = weak.upgrade()
                {
                    inner.select(sel);
                }
            });
        }
        let weak = Rc::downgrade(&inner);
        inner.use_today.connect_clicked(move |_| {
            let Some(inner) = weak.upgrade() else { return };
            // Copy the day out first: a borrow in the `if let` would last through flush().
            let day = inner.state.borrow().day;
            if let Sel::Day(day) = day {
                inner.flush();
                (inner.act)(Action::PlanUseDay(day));
            }
        });
        let (weak, p) = (Rc::downgrade(&inner), copy_popover.clone());
        copy.connect_clicked(move |_| {
            let Some(inner) = weak.upgrade() else { return };
            p.popdown();
            inner.flush();
            let sel = inner.state.borrow().day;
            let to: Vec<Weekday> = inner
                .copy_checks
                .iter()
                .filter(|(day, c)| c.is_active() && sel != Sel::Day(*day))
                .map(|(day, _)| *day)
                .collect();
            for (_, c) in &inner.copy_checks {
                c.set_active(false);
            }
            if to.is_empty() {
                return;
            }
            match sel {
                Sel::Day(from) => (inner.act)(Action::CopyWeekDay { from, to }),
                // Today's blocks become those weekdays' plans.
                Sel::Today => {
                    let Some((start, blocks)) = inner
                        .state
                        .borrow()
                        .editor
                        .as_ref()
                        .map(|e| (e.start(), e.blocks()))
                    else {
                        return;
                    };
                    for day in to {
                        (inner.act)(Action::SaveWeekDay {
                            day,
                            start,
                            blocks: blocks.clone(),
                        });
                    }
                }
            }
        });
        let weak = Rc::downgrade(&inner);
        inner.templates.save.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.save_template();
            }
        });
        let weak = Rc::downgrade(&inner);
        inner.templates.name.connect_activate(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.save_template();
            }
        });
        let weak = Rc::downgrade(&inner);
        inner.templates.name.connect_changed(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.update_save();
            }
        });
        let weak = Rc::downgrade(&inner);
        inner.clear.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.confirm_clear();
            }
        });

        Self { root, inner }
    }

    /// Opens a weekday's plan.
    pub fn show_day(&self, day: Weekday) {
        if let Some((_, b)) = self.inner.days.iter().find(|(d, _)| *d == day) {
            b.set_active(true);
        }
    }

    /// Opens today's blocks at the one running now, to change it.
    pub fn show_today(&self) {
        if self.inner.state.borrow().snap.is_none() {
            return;
        }
        self.inner.today.set_active(true);
        // Already open: still made again if today's blocks changed meanwhile.
        self.inner.select(Sel::Today);
        let row = self.inner.mark_now();
        if let Some(row) = row {
            let root = self.inner.root.clone();
            // Once the blocks are laid out, when it's out of view: a third of the way down, with
            // the blocks around it in view.
            glib::idle_add_local_once(move || {
                let Some(content) = root.child().and_then(|v| v.first_child()) else {
                    return;
                };
                if let Some(bounds) = row.compute_bounds(&content) {
                    let adj = root.vadjustment();
                    let (top, bottom) = (
                        f64::from(bounds.y()),
                        f64::from(bounds.y() + bounds.height()),
                    );
                    if top < adj.value() || bottom > adj.value() + adj.page_size() {
                        adj.set_value(top - adj.page_size() / 3.0);
                    }
                }
            });
        }
    }

    pub fn update(&self, snap: &Rc<Snapshot>) {
        let inner = &self.inner;
        let first = inner.state.borrow().snap.is_none();
        inner.state.borrow_mut().snap = Some(snap.clone());
        if first {
            self.show_today();
        }
        let today = snap.today.weekday();
        for (day, b) in &inner.days {
            let plan = snap.week.iter().find(|p| p.day == *day);
            let mut tip = full_day_name(*day).to_owned();
            if *day == today {
                tip.push_str(" (today)");
            }
            tip.push_str(&format!(
                ": {}",
                plan.map_or("no plan".to_owned(), WeekPlan::summary)
            ));
            b.set_tooltip_text(Some(&tip));
            set_class(b, "today", *day == today);
            set_class(b, "dim-label", plan.is_none());
        }
        // Copy buttons for an empty day: each day with a plan.
        while let Some(child) = inner.copy_from.first_child() {
            inner.copy_from.remove(&child);
        }
        for plan in &snap.week {
            let b = gtk::Button::with_label(&format!("Copy {}", full_day_name(plan.day)));
            b.set_tooltip_text(Some(&plan.summary()));
            let (weak, from) = (Rc::downgrade(inner), plan.day);
            b.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    let sel = inner.state.borrow().day;
                    (inner.act)(match sel {
                        Sel::Today => Action::PlanUseDay(from),
                        Sel::Day(day) => Action::CopyWeekDay {
                            from,
                            to: vec![day],
                        },
                    });
                }
            });
            inner.copy_from.append(&b);
        }
        for t in &snap.templates {
            let b = gtk::Button::with_label(&format!("Use {}", t.name));
            b.set_tooltip_text(Some(&format!("Template  ·  {}", t.summary())));
            let (weak, id) = (Rc::downgrade(inner), t.id);
            b.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.use_template(id);
                }
            });
            inner.copy_from.append(&b);
        }
        inner.update_templates(snap);

        // Made again only when the day's plan was changed elsewhere, not while it's edited here.
        let (day, stale) = {
            let state = inner.state.borrow();
            let stored = stored_plan(snap, state.day);
            (
                state.day,
                state.editor.is_none() || (state.pending.is_none() && stored != state.known),
            )
        };
        if stale {
            inner.load(day);
        } else {
            inner.update_header();
            inner.mark_now();
        }
    }

    /// Saves a change still waiting.
    pub fn flush(&self) {
        self.inner.flush();
    }
}

impl Templates {
    fn new() -> Self {
        let title = label("", &["heading"]);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        let none = label("No templates yet.", &["dim-label"]);
        let name = gtk::Entry::builder()
            .placeholder_text("Name, such as Default day")
            .hexpand(true)
            .build();
        let save = gtk::Button::builder().label("Save").build();
        save.add_css_class("suggested-action");
        let name_line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        name_line.append(&name);
        name_line.append(&save);
        let replaces = label(
            "A template of that name is replaced.",
            &["dim-label", "caption"],
        );
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.set_width_request(360);
        content.append(&title);
        content.append(&list);
        content.append(&none);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        content.append(&label("Save this plan as a template", &["heading"]));
        content.append(&name_line);
        content.append(&replaces);
        Self {
            popover: gtk::Popover::builder().child(&content).build(),
            title,
            list,
            none,
            name,
            save,
            replaces,
        }
    }
}

impl Inner {
    /// Each template in the menu, with Use and Delete.
    fn update_templates(self: &Rc<Self>, snap: &Snapshot) {
        let t = &self.templates;
        t.list.remove_all();
        for template in &snap.templates {
            let r = adw::ActionRow::builder()
                .title(template.name.as_str())
                .subtitle(template.summary())
                .use_markup(false)
                .build();
            let use_it = gtk::Button::builder()
                .label("Use")
                .tooltip_text("Replace the shown plan with this template")
                .valign(gtk::Align::Center)
                .build();
            let (weak, id) = (Rc::downgrade(self), template.id);
            use_it.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.templates.popover.popdown();
                    inner.use_template(id);
                }
            });
            let delete = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text("Delete this template")
                .valign(gtk::Align::Center)
                .build();
            delete.add_css_class("flat");
            let (weak, template) = (Rc::downgrade(self), template.clone());
            delete.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.templates.popover.popdown();
                    inner.confirm_delete(&template);
                }
            });
            r.add_suffix(&use_it);
            r.add_suffix(&delete);
            t.list.append(&r);
        }
        t.list.set_visible(!snap.templates.is_empty());
        t.none.set_visible(snap.templates.is_empty());
        self.update_save();
    }

    /// Save works with a name and blocks; it says when it replaces a template.
    fn update_save(&self) {
        let state = self.state.borrow();
        let t = &self.templates;
        let name = t.name.text();
        let name = name.trim();
        let has_blocks = state
            .editor
            .as_ref()
            .is_some_and(|e| !e.blocks().is_empty());
        let replaces = state.snap.as_ref().is_some_and(|s| {
            s.templates
                .iter()
                .any(|t| t.name.to_lowercase() == name.to_lowercase())
        });
        t.save.set_sensitive(has_blocks && !name.is_empty());
        t.save.set_label(if replaces { "Replace" } else { "Save" });
        t.replaces.set_visible(replaces);
    }

    fn save_template(&self) {
        let (start, blocks) = {
            let state = self.state.borrow();
            let Some(editor) = &state.editor else { return };
            (editor.start(), editor.blocks())
        };
        let name = self.templates.name.text().trim().to_owned();
        if name.is_empty() || blocks.is_empty() {
            return;
        }
        self.templates.name.set_text("");
        (self.act)(Action::SaveTemplate {
            name,
            start,
            blocks,
        });
    }

    /// The template becomes the shown weekday's plan, or today's blocks.
    fn use_template(&self, id: i64) {
        self.flush();
        let day = self.state.borrow().day;
        (self.act)(match day {
            Sel::Today => Action::UseTemplateToday(id),
            Sel::Day(day) => Action::UseTemplateOn {
                id,
                days: vec![day],
            },
        });
    }

    fn confirm_delete(&self, template: &Template) {
        let alert = adw::AlertDialog::new(
            Some(&format!("Delete the template “{}”?", template.name)),
            Some("Days that use its plan keep it."),
        );
        alert.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let (act, id) = (self.act.clone(), template.id);
        alert.connect_response(Some("delete"), move |_, _| act(Action::DeleteTemplate(id)));
        alert.present(Some(&self.root));
    }

    fn select(self: &Rc<Self>, day: Sel) {
        {
            let state = self.state.borrow();
            let fresh = state
                .snap
                .as_ref()
                .is_some_and(|s| state.pending.is_some() || stored_plan(s, day) == state.known);
            if state.day == day && state.editor.is_some() && fresh {
                return;
            }
        }
        self.flush();
        self.state.borrow_mut().day = day;
        self.load(day);
    }

    /// Shows `day`'s plan as stored.
    fn load(self: &Rc<Self>, day: Sel) {
        let Some(snap) = self.state.borrow().snap.clone() else {
            return;
        };
        let known = stored_plan(&snap, day);
        // A new plan starts when the others do.
        let start = known
            .as_ref()
            .map(|k| k.0)
            .or_else(|| snap.week.first().map(|p| p.start))
            .map_or(10, |t| t.hour());
        let start_row = start_row(start);
        let group = adw::PreferencesGroup::new();
        group.add(&start_row);
        let blocks = known.as_ref().map(|k| k.1.clone()).unwrap_or_default();
        let editor = Editor::new(&snap, blocks, &start_row);
        let weak = Rc::downgrade(self);
        editor.connect_changed(move || {
            if let Some(inner) = weak.upgrade() {
                inner.edited();
            }
        });
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        self.body.append(&group);
        self.body.append(&label("Blocks", &["heading"]));
        self.body.append(&editor.widget);
        {
            let mut state = self.state.borrow_mut();
            state.editor = Some(editor);
            state.known = known;
        }
        self.update_header();
        self.mark_now();
    }

    /// Marks the block running now when today's blocks are shown; returns its row.
    fn mark_now(&self) -> Option<gtk::ListBoxRow> {
        let state = self.state.borrow();
        let now = (state.day == Sel::Today).then(|| chrono::Local::now().time());
        state.editor.as_ref()?.set_now(now)
    }

    /// After every change: the summary follows, and it's saved once the changes settle.
    fn edited(self: &Rc<Self>) {
        self.update_header();
        if let Some(id) = self.state.borrow_mut().pending.take() {
            id.remove();
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(SAVE_AFTER, move || {
            if let Some(inner) = weak.upgrade() {
                inner.state.borrow_mut().pending = None;
                inner.save();
            }
        });
        self.state.borrow_mut().pending = Some(id);
    }

    fn flush(&self) {
        let pending = self.state.borrow_mut().pending.take();
        if let Some(id) = pending {
            id.remove();
            self.save();
        }
    }

    fn save(&self) {
        let (day, start, blocks) = {
            let state = self.state.borrow();
            let Some(editor) = &state.editor else { return };
            (state.day, editor.start(), editor.blocks())
        };
        match day {
            Sel::Day(day) => {
                self.state.borrow_mut().known =
                    (!blocks.is_empty()).then(|| (start, dayplan::stored(&blocks)));
                (self.act)(Action::SaveWeekDay { day, start, blocks });
            }
            // Without blocks today would get its weekday's plan again, so it waits for one.
            Sel::Today if blocks.is_empty() => {}
            Sel::Today => {
                self.state.borrow_mut().known = Some((start, dayplan::stored(&blocks)));
                (self.act)(Action::SaveTodayBlocks { start, blocks });
            }
        }
    }

    fn confirm_clear(self: &Rc<Self>) {
        let Sel::Day(day) = self.state.borrow().day else {
            return;
        };
        let alert = adw::AlertDialog::new(
            Some(&format!("Clear {}’s plan?", full_day_name(day))),
            Some(
                "New days on this weekday will start without blocks. Days already planned keep theirs.",
            ),
        );
        alert.add_responses(&[("cancel", "Cancel"), ("clear", "Clear")]);
        alert.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        alert.connect_response(Some("clear"), move |_, _| {
            let Some(inner) = weak.upgrade() else { return };
            if let Some(id) = inner.state.borrow_mut().pending.take() {
                id.remove();
            }
            let start = inner
                .state
                .borrow()
                .editor
                .as_ref()
                .map_or(NaiveTime::MIN, |e| e.start());
            (inner.act)(Action::SaveWeekDay {
                day,
                start,
                blocks: Vec::new(),
            });
        });
        alert.present(Some(&self.root));
    }

    /// The day's name, what its plan adds up to, and which buttons apply.
    fn update_header(&self) {
        let state = self.state.borrow();
        let day = state.day;
        let blocks = state
            .editor
            .as_ref()
            .map(|e| e.blocks())
            .unwrap_or_default();
        let has_blocks = !blocks.is_empty();
        let Some(snap) = &state.snap else { return };
        let today = snap.today;
        let summary = |weekday| {
            state.editor.as_ref().map_or_else(String::new, |editor| {
                WeekPlan {
                    day: weekday,
                    start: editor.start(),
                    blocks: blocks.clone(),
                }
                .summary()
            })
        };
        match day {
            Sel::Today => {
                self.title
                    .set_label(&format!("Today, {}", today.format("%A %-d %B")));
                self.summary.set_label(&if has_blocks {
                    format!(
                        "Changes today only; {} changes every week  ·  {}",
                        full_day_name(today.weekday()),
                        summary(today.weekday())
                    )
                } else if state.known.is_some() {
                    "Add a block: today keeps its blocks until it has one".to_owned()
                } else {
                    "No plan today".to_owned()
                });
                self.copy_title.set_label("Copy today’s blocks to");
                self.templates
                    .title
                    .set_label("Use a template for today’s blocks");
            }
            Sel::Day(day) => {
                self.title.set_label(&if today.weekday() == day {
                    format!("{} (today)", full_day_name(day))
                } else {
                    full_day_name(day).to_owned()
                });
                self.summary.set_label(&if has_blocks {
                    format!("Every {}  ·  {}", full_day_name(day), summary(day))
                } else {
                    format!("No plan: new {}s start without blocks", full_day_name(day))
                });
                self.copy_title
                    .set_label(&format!("Copy {} to", full_day_name(day)));
                self.templates
                    .title
                    .set_label(&format!("Use a template for every {}", full_day_name(day)));
            }
        }
        let weekday = match day {
            Sel::Day(d) => Some(d),
            Sel::Today => None,
        };
        self.use_today
            .set_visible(weekday == Some(today.weekday()) && has_blocks);
        self.copy_menu.set_sensitive(has_blocks);
        self.clear.set_visible(weekday.is_some());
        self.clear.set_sensitive(state.known.is_some());
        for (d, c) in &self.copy_checks {
            c.set_visible(weekday != Some(*d));
        }
        let others = snap.week.iter().any(|p| weekday != Some(p.day));
        self.empty
            .set_visible(!has_blocks && (others || !snap.templates.is_empty()));
        let mut child = self.copy_from.first_child();
        let mut i = 0;
        while let Some(c) = child {
            // Every day but this one, then every template.
            if let Some(plan) = snap.week.get(i) {
                c.set_visible(weekday != Some(plan.day));
            }
            child = c.next_sibling();
            i += 1;
        }
        drop(state);
        self.update_save();
    }
}

/// The plan of `day` as stored: its start and blocks, or `None` without one.
fn stored_plan(snap: &Snapshot, day: Sel) -> Option<(NaiveTime, Vec<Block>)> {
    match day {
        Sel::Day(day) => snap
            .week
            .iter()
            .find(|p| p.day == day)
            .map(|p| (p.start, p.blocks.clone())),
        Sel::Today => {
            let plan = snap.day_plan.as_ref()?;
            let first = plan.blocks.first()?;
            let start = chrono::DateTime::from_timestamp(first.slot.start, 0)?
                .with_timezone(&chrono::Local)
                .time();
            let blocks: Vec<Block> = plan.blocks.iter().map(|b| b.day.block.clone()).collect();
            Some((start, dayplan::stored(&blocks)))
        }
    }
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}
