//! Editing blocks: a weekday's plan on the Plan page, or today's blocks in a dialog. Each block is
//! a row of its kind, what it's spent on, an optional name and its length in hours. Blocks start
//! on the half hour.

use super::App;
use super::widgets::{dialog_with_header, label};
use adw::prelude::*;
use chrono::{NaiveTime, Timelike};
use patrak::dayplan::{self, Block, Kind, Target};
use patrak::db;
use patrak::progress::Snapshot;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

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

/// The list of blocks with their times, a total and an Add Block button.
pub struct Editor {
    blocks: RefCell<Vec<Block>>,
    options: Vec<(String, Target)>,
    list: gtk::ListBox,
    /// The first block's hour; blocks start on the half hour.
    start: adw::ComboRow,
    /// Each row's start time, updated as blocks change.
    times: RefCell<Vec<gtk::Label>>,
    /// Each block's row.
    rows: RefCell<Vec<gtk::ListBoxRow>>,
    /// The time of day to mark the block of, when the plan is today's.
    now: Cell<Option<NaiveTime>>,
    total: gtk::Label,
    /// The list, the total and the Add Block button.
    pub widget: gtk::Box,
    /// Called after every change.
    on_change: RefCell<Option<Box<dyn Fn()>>>,
}

impl Editor {
    /// An editor of `blocks`, the first starting at `start`'s hour, which it updates the times
    /// from. Targets come from `snap`.
    pub fn new(snap: &Snapshot, blocks: Vec<Block>, start: &adw::ComboRow) -> Rc<Self> {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        let total = label("", &["dim-label", "caption"]);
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
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 12);
        widget.append(&list);
        widget.append(&total);
        widget.append(&add);
        let editor = Rc::new(Editor {
            options: target_options(snap, &blocks),
            blocks: RefCell::new(blocks),
            list,
            start: start.clone(),
            times: RefCell::new(Vec::new()),
            rows: RefCell::new(Vec::new()),
            now: Cell::new(None),
            total,
            widget,
            on_change: RefCell::new(None),
        });
        editor.render();
        let weak = Rc::downgrade(&editor);
        add.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.add();
            }
        });
        let weak = Rc::downgrade(&editor);
        start.connect_selected_notify(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.update_times();
                ed.changed();
            }
        });
        editor
    }

    pub fn blocks(&self) -> Vec<Block> {
        self.blocks.borrow().clone()
    }

    /// When the first block starts.
    pub fn start(&self) -> NaiveTime {
        hour_start(self.start.selected())
    }

    /// Marks the block running at `now`, or none; it follows as blocks change. Returns its row.
    pub fn set_now(&self, now: Option<NaiveTime>) -> Option<gtk::ListBoxRow> {
        self.now.set(now);
        self.mark_now()
    }

    /// The block whose time holds `now`, counting a plan that runs past midnight.
    fn now_index(&self) -> Option<usize> {
        let now = self.now.get()?;
        let since = (now - self.start()).num_minutes().rem_euclid(24 * 60);
        let mut end = 0;
        self.blocks.borrow().iter().position(|b| {
            end += b.hours() * 60;
            since < end
        })
    }

    fn mark_now(&self) -> Option<gtk::ListBoxRow> {
        let current = self.now_index();
        let rows = self.rows.borrow();
        for (i, row) in rows.iter().enumerate() {
            if Some(i) == current {
                row.add_css_class("plan-current");
                row.set_tooltip_text(Some("Now"));
            } else {
                row.remove_css_class("plan-current");
                row.set_tooltip_text(None);
            }
        }
        current.and_then(|i| rows.get(i).cloned())
    }

    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        *self.on_change.borrow_mut() = Some(Box::new(f));
    }

    fn changed(&self) {
        if let Some(f) = &*self.on_change.borrow() {
            f();
        }
    }

    fn render(self: &Rc<Self>) {
        self.list.remove_all();
        self.times.borrow_mut().clear();
        self.rows.borrow_mut().clear();
        let count = self.blocks.borrow().len();
        for i in 0..count {
            let row = self.block_row(i, count);
            self.list.append(&row);
            self.rows.borrow_mut().push(row);
        }
        if count == 0 {
            let r = adw::ActionRow::builder().title("No blocks yet").build();
            r.add_css_class("dim-label");
            self.list.append(&r);
        }
        self.update_times();
    }

    /// Shows when each block starts, which runs now and how long the plan runs.
    fn update_times(&self) {
        self.mark_now();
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
                ed.changed();
            }
        });
        let weak = Rc::downgrade(self);
        targets.connect_selected_notify(move |d| {
            if let Some(ed) = weak.upgrade()
                && let Some(o) = ed.options.get(d.selected() as usize)
            {
                let target = o.1.clone();
                {
                    let mut blocks = ed.blocks.borrow_mut();
                    // Courses and books are study; habits and projects are more often work.
                    if matches!(target, Target::Auto | Target::Course(_) | Target::Book(_)) {
                        blocks[i].kind = Kind::Study;
                    }
                    blocks[i].target = target;
                }
                ed.changed();
            }
        });
        let weak = Rc::downgrade(self);
        name.connect_changed(move |e| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut()[i].label = e.text().to_string();
                ed.changed();
            }
        });
        let weak = Rc::downgrade(self);
        hours.connect_value_changed(move |s| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut()[i].minutes = s.value().round() as i64 * 60;
                ed.update_times();
                ed.changed();
            }
        });
        let weak = Rc::downgrade(self);
        up.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut().swap(i, i - 1);
                ed.render();
                ed.changed();
            }
        });
        let weak = Rc::downgrade(self);
        down.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut().swap(i, i + 1);
                ed.render();
                ed.changed();
            }
        });
        let weak = Rc::downgrade(self);
        delete.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.blocks.borrow_mut().remove(i);
                ed.render();
                ed.changed();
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
        self.changed();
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

/// "First block starts at", with each hour's half past to pick from.
pub fn start_row(hour: u32) -> adw::ComboRow {
    let hour_names: Vec<String> = (0..24)
        .map(|h| hour_start(h).format("%H:%M").to_string())
        .collect();
    let hour_names: Vec<&str> = hour_names.iter().map(String::as_str).collect();
    adw::ComboRow::builder()
        .title("First block starts at")
        .subtitle("Blocks start on the half hour")
        .model(&gtk::StringList::new(&hour_names))
        .selected(hour.min(23))
        .build()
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

/// A dialog changing today's blocks only.
pub fn edit_today(app: &Rc<App>) {
    let Some(snap) = app.snapshot.borrow().clone() else {
        return;
    };
    let Some(day) = snap.day_plan.as_ref() else {
        return;
    };
    let start_hour = day
        .blocks
        .first()
        .and_then(|b| chrono::DateTime::from_timestamp(b.slot.start, 0))
        .map_or(10, |t| t.with_timezone(&chrono::Local).hour());
    let blocks = day.blocks.iter().map(|b| b.day.block.clone()).collect();

    let start = start_row(start_hour);
    let head = adw::PreferencesGroup::new();
    head.add(&start);
    head.set_description(Some(
        "Changes today only; the Plan page changes every week. A block that stays the same keeps what was done in it.",
    ));
    let editor = Editor::new(&snap, blocks, &start);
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
    form.append(&label("Blocks", &["heading"]));
    form.append(&editor.widget);
    form.append(&error);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&form)
        .build();

    let (dialog, header) = dialog_with_header("Today’s Blocks", &scroller);
    dialog.set_content_width(920);
    dialog.set_content_height(640);
    let save = gtk::Button::builder().label("Save").build();
    save.add_css_class("suggested-action");
    header.pack_end(&save);

    let (weak, d) = (Rc::downgrade(app), dialog.clone());
    save.connect_clicked(move |_| {
        let Some(app) = weak.upgrade() else { return };
        let cfg = app.cfg.borrow().clone();
        let result = db::open(&app.paths.db()).and_then(|conn| {
            dayplan::set_day_blocks(&conn, &cfg, cfg.today(), editor.start(), &editor.blocks())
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
