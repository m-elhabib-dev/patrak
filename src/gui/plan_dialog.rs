//! Editing a plan: a template, or today's blocks. Each block is a row of its kind, what it's
//! spent on, an optional name and its length in hours. Blocks start on the half hour.

use super::App;
use super::widgets::{dialog_with_header, isolate, label};
use adw::prelude::*;
use chrono::{Datelike, NaiveTime, Timelike};
use patrak::dayplan::{self, Block, Kind, Target, Template, WEEK, Weekdays};
use patrak::db;
use patrak::progress::Snapshot;
use std::cell::RefCell;
use std::rc::Rc;

pub enum Editing {
    /// A template; `None` for a new one.
    Template(Option<Template>),
    /// Today's blocks.
    Today,
}

/// The choices for what a block is spent on.
fn target_options(snap: &Snapshot, used: &[Block]) -> Vec<(String, Target)> {
    let mut options = vec![
        ("Nothing: log it by hand".to_owned(), Target::None),
        ("Most needed course or book".to_owned(), Target::Auto),
    ];
    for c in snap.courses.iter().filter(|c| !c.missing) {
        if !c.is_finished()
            || used
                .iter()
                .any(|b| b.target == Target::Course(c.key.clone()))
        {
            options.push((
                format!("Course · {}", c.name),
                Target::Course(c.key.clone()),
            ));
        }
    }
    for b in snap.books.iter().filter(|b| !b.missing) {
        if !b.is_done() || used.iter().any(|u| u.target == Target::Book(b.id)) {
            options.push((format!("Book · {}", b.title), Target::Book(b.id)));
        }
    }
    for h in &snap.habits {
        options.push((
            format!("Habit · {}", h.habit.name),
            Target::Habit(h.habit.id),
        ));
    }
    for p in snap.projects.iter().filter(|p| !p.project.missing) {
        options.push((
            format!("Project · {}", p.project.name),
            Target::Project(p.project.id),
        ));
    }
    // Targets the plan uses that are gone or hidden above.
    for b in used {
        if !options.iter().any(|o| o.1 == b.target) {
            let name = snap
                .target_name(&b.target)
                .unwrap_or_else(|| "(gone)".to_owned());
            options.push((name, b.target.clone()));
        }
    }
    options
}

struct Editor {
    blocks: RefCell<Vec<Block>>,
    options: Vec<(String, Target)>,
    list: gtk::ListBox,
    /// The first block's hour; blocks start on the half hour.
    start: adw::ComboRow,
    /// Each row's start time, updated as blocks change.
    times: RefCell<Vec<gtk::Label>>,
    total: gtk::Label,
}

impl Editor {
    fn render(self: &Rc<Self>) {
        self.list.remove_all();
        self.times.borrow_mut().clear();
        let count = self.blocks.borrow().len();
        for i in 0..count {
            let row = self.block_row(i, count);
            self.list.append(&row);
        }
        if count == 0 {
            let r = adw::ActionRow::builder().title("No blocks yet").build();
            r.add_css_class("dim-label");
            self.list.append(&r);
        }
        self.update_times();
    }

    /// Shows when each block starts and how long the plan runs.
    fn update_times(&self) {
        let blocks = self.blocks.borrow();
        let times = self.times.borrow();
        let mut t = hour_start(self.start.selected());
        let mut hours = 0;
        for (i, b) in blocks.iter().enumerate() {
            if let Some(label) = times.get(i) {
                label.set_label(&t.format("%H:%M").to_string());
            }
            t += chrono::Duration::hours(b.hours());
            hours += b.hours();
        }
        self.total.set_label(&format!(
            "{} blocks  ·  {hours}h  ·  ends at {}",
            blocks.len(),
            t.format("%H:%M")
        ));
    }

    fn block_row(self: &Rc<Self>, i: usize, count: usize) -> gtk::ListBoxRow {
        let block = self.blocks.borrow()[i].clone();
        let line = gtk::Box::builder()
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(10)
            .margin_end(6)
            .build();

        let time = label("", &["numeric", "dim-label"]);
        time.set_width_chars(5);
        self.times.borrow_mut().push(time.clone());

        let kinds = gtk::DropDown::from_strings(&Kind::ALL.map(Kind::label));
        kinds.set_size_request(120, -1);
        kinds.set_selected(Kind::ALL.iter().position(|&k| k == block.kind).unwrap_or(0) as u32);
        kinds.set_tooltip_text(Some(
            "Study and work count toward the plan goal; free time doesn’t",
        ));

        let names: Vec<&str> = self.options.iter().map(|o| o.0.as_str()).collect();
        let targets = gtk::DropDown::from_strings(&names);
        targets.set_enable_search(true);
        targets.set_expression(Some(gtk::PropertyExpression::new(
            gtk::StringObject::static_type(),
            None::<gtk::Expression>,
            "string",
        )));
        targets.set_selected(
            self.options
                .iter()
                .position(|o| o.1 == block.target)
                .unwrap_or(0) as u32,
        );
        // Long names are cut short on the button, so the columns line up; the list shows them whole.
        targets.set_factory(Some(&text_factory(Some(20))));
        targets.set_list_factory(Some(&text_factory(None)));
        targets.set_size_request(220, -1);
        targets.set_tooltip_text(Some("What the block is spent on"));

        let name = gtk::Entry::builder()
            .text(&block.label)
            .placeholder_text("Name (optional)")
            .width_chars(10)
            .hexpand(true)
            .build();

        let hours = gtk::SpinButton::with_range(1.0, 12.0, 1.0);
        hours.set_value(block.hours().max(1) as f64);
        hours.set_tooltip_text(Some("Hours"));
        hours.set_valign(gtk::Align::Center);
        let hours_label = label("h", &["dim-label"]);

        let up = flat_icon("go-up-symbolic", "Move up");
        up.set_sensitive(i > 0);
        let down = flat_icon("go-down-symbolic", "Move down");
        down.set_sensitive(i + 1 < count);
        let delete = flat_icon("user-trash-symbolic", "Remove");

        line.append(&time);
        line.append(&kinds);
        line.append(&targets);
        line.append(&name);
        line.append(&hours);
        line.append(&hours_label);
        line.append(&up);
        line.append(&down);
        line.append(&delete);

        let weak = Rc::downgrade(self);
        kinds.connect_selected_notify(move |d| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut()[i].kind = Kind::ALL[(d.selected() as usize).min(2)];
            }
        });
        let weak = Rc::downgrade(self);
        targets.connect_selected_notify(move |d| {
            if let Some(ed) = weak.upgrade()
                && let Some(o) = ed.options.get(d.selected() as usize)
            {
                let target = o.1.clone();
                let mut blocks = ed.blocks.borrow_mut();
                // Courses and books are study; habits and projects are more often work.
                if matches!(target, Target::Auto | Target::Course(_) | Target::Book(_)) {
                    blocks[i].kind = Kind::Study;
                }
                blocks[i].target = target;
            }
        });
        let weak = Rc::downgrade(self);
        name.connect_changed(move |e| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut()[i].label = e.text().to_string();
            }
        });
        let weak = Rc::downgrade(self);
        hours.connect_value_changed(move |s| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut()[i].minutes = s.value().round() as i64 * 60;
                ed.update_times();
            }
        });
        let weak = Rc::downgrade(self);
        up.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut().swap(i, i - 1);
                ed.render();
            }
        });
        let weak = Rc::downgrade(self);
        down.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut().swap(i, i + 1);
                ed.render();
            }
        });
        let weak = Rc::downgrade(self);
        delete.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut().remove(i);
                ed.render();
            }
        });

        gtk::ListBoxRow::builder()
            .child(&line)
            .activatable(false)
            .selectable(false)
            .build()
    }

    /// Adds a block after the last one: free time after study or work, study after free time.
    fn add(self: &Rc<Self>) {
        {
            let mut blocks = self.blocks.borrow_mut();
            let block = match blocks.last() {
                Some(b) if b.kind != Kind::Free => {
                    Block::new(Kind::Free, Target::None, "Entertain", 60)
                }
                _ => Block::new(Kind::Study, Target::Auto, "", 60),
            };
            blocks.push(block);
        }
        self.render();
    }
}

/// Shows each `gtk::StringObject` as a label, cut short at `max_chars` if given.
fn text_factory(max_chars: Option<i32>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        let label = gtk::Label::builder().xalign(0.0).build();
        if let Some(n) = max_chars {
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(n);
            label.set_width_chars(n);
        }
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&label));
        }
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let text = item
            .item()
            .and_downcast::<gtk::StringObject>()
            .map(|s| s.string().to_string())
            .unwrap_or_default();
        if let Some(label) = item.child().and_downcast::<gtk::Label>() {
            label.set_label(&text);
            label.set_tooltip_text(Some(&text));
        }
    });
    factory
}

/// Half past `hour`: when a plan starting in that hour starts.
fn hour_start(hour: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(hour.min(23), dayplan::BLOCK_MINUTE, 0).unwrap_or(NaiveTime::MIN)
}

fn flat_icon(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    b.add_css_class("flat");
    b
}

pub fn show(app: &Rc<App>, editing: Editing) {
    let Some(snap) = app.snapshot.borrow().clone() else {
        return;
    };
    let (template, today) = match editing {
        Editing::Template(t) => (t, false),
        Editing::Today => (None, true),
    };
    let today_plan = snap.day_plan.as_ref();
    if today && today_plan.is_none() {
        return;
    }
    let (start_hour, blocks): (u32, Vec<Block>) = match (&template, today_plan) {
        (Some(t), _) if !today => (t.start.hour(), t.blocks.clone()),
        (_, Some(day)) if today => (
            day.blocks
                .first()
                .and_then(|b| chrono::DateTime::from_timestamp(b.slot.start, 0))
                .map_or(10, |t| t.with_timezone(&chrono::Local).hour()),
            day.blocks.iter().map(|b| b.day.block.clone()).collect(),
        ),
        _ => (10, dayplan::example_blocks()),
    };

    let name = adw::EntryRow::builder()
        .title("Name")
        .text(template.as_ref().map_or("", |t| t.name.as_str()))
        .build();
    let hour_names: Vec<String> = (0..24)
        .map(|h| hour_start(h).format("%H:%M").to_string())
        .collect();
    let hour_names: Vec<&str> = hour_names.iter().map(String::as_str).collect();
    let start_row = adw::ComboRow::builder()
        .title("First block starts at")
        .subtitle("Blocks start on the half hour")
        .model(&gtk::StringList::new(&hour_names))
        .selected(start_hour)
        .build();
    // A new plan takes the days no other plan has.
    let id = template.as_ref().map(|t| t.id);
    let days = template.as_ref().map_or_else(
        || Weekdays(!snap.templates.iter().fold(0, |all, t| all | t.days.0) & Weekdays::ALL.0),
        |t| t.days,
    );
    let (days_row, day_buttons) = days_row(&snap.templates, id, days);
    let head = adw::PreferencesGroup::new();
    if !today {
        head.add(&name);
    }
    head.add(&start_row);
    if !today {
        head.add(&days_row);
    } else {
        head.set_description(Some(
            "Changes today only. A block that stays the same keeps what was done in it.",
        ));
    }

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list.add_css_class("boxed-list");
    let total = label("", &["dim-label", "caption"]);
    let options = target_options(&snap, &blocks);
    let editor = Rc::new(Editor {
        blocks: RefCell::new(blocks),
        options,
        list: list.clone(),
        start: start_row.clone(),
        times: RefCell::new(Vec::new()),
        total: total.clone(),
    });
    editor.render();
    let ed = editor.clone();
    start_row.connect_selected_notify(move |_| ed.update_times());

    let add = gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("list-add-symbolic")
                .label("Add Block")
                .build(),
        )
        .halign(gtk::Align::Start)
        .build();
    add.add_css_class("flat");
    let ed = editor.clone();
    add.connect_clicked(move |_| ed.add());

    let blocks_heading = label("Blocks", &["heading"]);
    let error = label("", &["error"]);
    error.set_visible(false);

    let form = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();
    form.append(&head);
    form.append(&blocks_heading);
    form.append(&list);
    form.append(&total);
    form.append(&add);
    form.append(&error);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&form)
        .build();

    let title = if today {
        "Today’s Blocks"
    } else if template.is_some() {
        "Edit Plan"
    } else {
        "New Plan"
    };
    let (dialog, header) = dialog_with_header(title, &scroller);
    dialog.set_content_width(920);
    dialog.set_content_height(640);

    let save = gtk::Button::builder().label("Save").build();
    save.add_css_class("suggested-action");
    header.pack_end(&save);
    if let Some(t) = template.clone() {
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Delete this plan")
            .build();
        delete.add_css_class("flat");
        let (weak, d) = (Rc::downgrade(app), dialog.clone());
        delete.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                confirm_delete(&app, &d, &t);
            }
        });
        header.pack_start(&delete);
    }

    let (weak, d) = (Rc::downgrade(app), dialog.clone());
    save.connect_clicked(move |_| {
        let Some(app) = weak.upgrade() else { return };
        let start = hour_start(start_row.selected());
        let mut days = Weekdays::default();
        for (day, button) in WEEK.iter().zip(&day_buttons) {
            days.set(*day, button.is_active());
        }
        let blocks = editor.blocks.borrow().clone();
        let cfg = app.cfg.borrow().clone();
        let result = db::open(&app.paths.db()).and_then(|conn| {
            if today {
                dayplan::set_day_blocks(&conn, &cfg, cfg.today(), start, &blocks)
            } else {
                dayplan::save_template(&conn, id, &name.text(), start, days, &blocks)?;
                // A plan for today's weekday applies to today too when today has none.
                if days.contains(cfg.today().weekday()) {
                    dayplan::ensure_day(&conn, &cfg, cfg.today())?;
                }
                Ok(())
            }
        });
        match result {
            Ok(()) => {
                d.close();
                app.refresh();
            }
            Err(e) => {
                error.set_label(&format!("Couldn't save: {e:#}"));
                error.set_visible(true);
            }
        }
    });
    dialog.present(Some(&app.window));
}

/// The weekdays a plan is used on: a toggle for each day, Monday first. A day another plan has
/// names it in its tooltip and moves to this plan when saved.
fn days_row(
    templates: &[Template],
    id: Option<i64>,
    days: Weekdays,
) -> (adw::ActionRow, Vec<gtk::ToggleButton>) {
    let row = adw::ActionRow::builder()
        .title("Days")
        .subtitle("New days on these weekdays start with this plan")
        .build();
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    line.add_css_class("linked");
    line.set_valign(gtk::Align::Center);
    let buttons: Vec<gtk::ToggleButton> = WEEK
        .iter()
        .map(|&day| {
            let other = templates
                .iter()
                .find(|t| Some(t.id) != id && t.days.contains(day));
            let b = gtk::ToggleButton::builder()
                .label(dayplan::day_name(day))
                .active(days.contains(day))
                .build();
            if let Some(t) = other {
                b.set_tooltip_text(Some(&format!("Now used by {}", t.name)));
            }
            line.append(&b);
            b
        })
        .collect();
    row.add_suffix(&line);
    (row, buttons)
}

fn confirm_delete(app: &Rc<App>, dialog: &adw::Dialog, template: &Template) {
    let alert = adw::AlertDialog::new(
        Some(&format!("Delete {}?", isolate(&template.name))),
        Some("Days already planned with it keep their blocks."),
    );
    alert.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
    alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    let (weak, d, id) = (Rc::downgrade(app), dialog.clone(), template.id);
    alert.connect_response(Some("delete"), move |_, _| {
        let Some(app) = weak.upgrade() else { return };
        match db::open(&app.paths.db()).and_then(|conn| dayplan::delete_template(&conn, id)) {
            Ok(()) => {
                d.close();
                app.refresh();
            }
            Err(e) => app.toast(&format!("Couldn't delete the plan: {e:#}")),
        }
    });
    alert.present(Some(dialog));
}
