//! The first setup's window: the steps on the left, the open one beside them, and the buttons
//! below, over the settings window. What it shows and where it goes next is [`crate::guide`]'s.

use std::cell::{Cell, RefCell};
use std::process::ChildStdin;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::common::{
    accessible_name, action_row, announce, button, group, item_button, line_sink, open_uri,
    request, set_label_words, tell, RowWords, Shared,
};
use crate::guide::{Guide, Next, Phase, Step, TaskState};
use crate::i18n::tr;
use crate::view;

/// The window, and what it stands at.
struct Shown {
    ctx: Shared,
    window: adw::Window,
    guide: RefCell<Guide>,
    steps: gtk::ListBox,
    body: gtk::ScrolledWindow,
    /// Why it cannot go on, or how it ended.
    note: gtk::Label,
    leave: gtk::Button,
    back: gtk::Button,
    next: gtk::Button,
    /// The rows of what is being done, while it is.
    tasks: RefCell<Vec<(String, adw::ActionRow, gtk::Spinner)>>,
    /// The end of dsa's input. Letting it go stops the work.
    work: RefCell<Option<ChildStdin>>,
    begun: Cell<bool>,
}

/// Opens the first setup if the service says it is due: once, after a new installation.
pub fn offer(ctx: &Shared) {
    let ctx2 = ctx.clone();
    request(
        ctx,
        |client| client.settings(),
        move |settings| {
            // A service that is away is said by the page behind. It is offered the next time.
            if settings.is_ok_and(|settings| settings.first_setup_due) {
                show(&ctx2);
            }
        },
    );
}

/// Opens it, from what the user has now.
pub fn show(ctx: &Shared) {
    let ctx2 = ctx.clone();
    request(
        ctx,
        |client| client.first_setup(),
        move |guide| match guide {
            Ok(guide) => open(&ctx2, guide),
            Err(failure) => tell(&ctx2, &tr("First setup"), &view::problem_text(&failure)),
        },
    );
}

fn open(ctx: &Shared, guide: Guide) {
    if guide.steps.is_empty() {
        return;
    }
    let window = adw::Window::builder()
        .title(tr("First setup"))
        .transient_for(&ctx.window)
        .modal(true)
        .default_width(800)
        .default_height(600)
        .width_request(560)
        .height_request(440)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());

    let steps = gtk::ListBox::new();
    steps.add_css_class("navigation-sidebar");
    steps.set_width_request(200);
    accessible_name(&steps, &tr("Steps"));
    for step in &guide.steps {
        let label = gtk::Label::builder()
            .label(&step.title)
            .xalign(0.0)
            .wrap(true)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        steps.append(&label);
    }
    let side = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&steps)
        .build();
    let body = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .vexpand(true)
        .build();
    let middle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    middle.append(&side);
    middle.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    middle.append(&body);
    view.set_content(Some(&middle));

    let note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .build();
    let (leave, back, next) = (button(""), button(&tr("Back")), button(""));
    next.add_css_class("suggested-action");
    leave.set_hexpand(true);
    leave.set_halign(gtk::Align::Start);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.append(&leave);
    buttons.append(&back);
    buttons.append(&next);
    let foot = super::common::dialog_content();
    foot.append(&note);
    foot.append(&buttons);
    view.add_bottom_bar(&foot);
    window.set_content(Some(&view));
    window.set_default_widget(Some(&next));

    let shown = Rc::new(Shown {
        ctx: ctx.clone(),
        window,
        guide: RefCell::new(guide),
        steps,
        body,
        note,
        leave,
        back,
        next,
        tasks: RefCell::default(),
        work: RefCell::default(),
        begun: Cell::new(false),
    });
    connect(&shown);
    shown.draw();
    shown.window.present();
}

/// The buttons, the list and the window's own closing. Each holds the window weakly, so nothing
/// of it stays once it is closed.
fn connect(shown: &Rc<Shown>) {
    let weak = Rc::downgrade(shown);
    shown.next.connect_clicked(move |_| {
        if let Some(shown) = weak.upgrade() {
            go_on(&shown);
        }
    });
    let weak = Rc::downgrade(shown);
    shown.back.connect_clicked(move |_| {
        if let Some(shown) = weak.upgrade() {
            shown.guide.borrow_mut().back();
            shown.draw();
        }
    });
    let weak = Rc::downgrade(shown);
    shown.leave.connect_clicked(move |_| {
        let Some(shown) = weak.upgrade() else { return };
        if shown.guide.borrow().phase == Phase::Working {
            // The window stays, to show how it ended.
            shown.guide.borrow_mut().stop();
            shown.work.take();
            shown.buttons();
        } else {
            shown.window.close();
        }
    });
    let weak = Rc::downgrade(shown);
    shown.steps.connect_row_activated(move |_, row| {
        let Some(shown) = weak.upgrade() else { return };
        let index = usize::try_from(row.index()).unwrap_or(0);
        if index == shown.guide.borrow().at() {
            return;
        }
        let ask = shown.guide.borrow_mut().open(index);
        shown.draw();
        if ask {
            ask_downloads(&shown);
        }
    });
    // The window owns what it shows until it closes; then what is being done stops, and nothing
    // else changes but that it does not open by itself again.
    let owned = RefCell::new(Some(shown.clone()));
    shown.window.connect_close_request(move |_| {
        if let Some(shown) = owned.take() {
            shown.work.take();
            if !shown.begun.get() {
                request(&shown.ctx, |client| client.close_first_setup(), |_| {});
            }
        }
        glib::Propagation::Proceed
    });
}

fn go_on(shown: &Rc<Shown>) {
    let next = shown.guide.borrow_mut().go_on();
    match next {
        Next::Shown => shown.draw(),
        Next::Ask => {
            shown.draw();
            ask_downloads(shown);
        }
        Next::Work => work(shown),
        Next::Stay(why) => shown.say(&why, true),
    }
}

fn ask_downloads(shown: &Rc<Shown>) {
    let words = shown.guide.borrow().command("downloads");
    let weak = Rc::downgrade(shown);
    request(
        &shown.ctx,
        move |client| client.first_setup_downloads(&words),
        move |answer| {
            let Some(shown) = weak.upgrade() else { return };
            shown
                .guide
                .borrow_mut()
                .take_downloads(answer.as_ref().ok());
            shown.draw();
            if let Err(failure) = answer {
                shown.say(&view::problem_text(&failure), true);
            }
        },
    );
}

/// Has dsa do what was chosen, and shows each part as it goes.
fn work(shown: &Rc<Shown>) {
    shown.begun.set(true);
    shown.guide.borrow_mut().tasks.clear();
    let words = shown.guide.borrow().command("apply");
    shown.draw();
    let problem = Rc::new(RefCell::new(None));
    let sink = {
        let (weak, said) = (Rc::downgrade(shown), problem.clone());
        let ended = Rc::downgrade(shown);
        line_sink(
            move |lines| {
                let Some(shown) = weak.upgrade() else {
                    return false;
                };
                for line in lines {
                    match line {
                        Ok(line) => {
                            if let Ok(json) = serde_json::from_str(&line) {
                                shown.guide.borrow_mut().take_line(&json);
                            }
                        }
                        Err(failure) => *said.borrow_mut() = Some(failure),
                    }
                }
                shown.show_tasks();
                true
            },
            move || {
                let Some(shown) = ended.upgrade() else { return };
                shown.work.take();
                shown.guide.borrow_mut().ended();
                shown.show_tasks();
                shown.buttons();
                let result = shown.guide.borrow().result();
                match &*problem.borrow() {
                    Some(failure) => shown.say(&view::problem_text(failure), true),
                    None => shown.say(&result, false),
                }
            },
        )
    };
    match crate::api::spawn_task(&words, sink) {
        Ok(input) => *shown.work.borrow_mut() = Some(input),
        Err(failure) => {
            shown.guide.borrow_mut().ended();
            shown.buttons();
            shown.say(&view::problem_text(&failure), true);
        }
    }
}

impl Shown {
    /// Says `text` above the buttons and to a screen reader, or nothing when it is empty.
    fn say(&self, text: &str, important: bool) {
        self.note.set_visible(!text.is_empty());
        set_label_words(&self.note, text);
        announce(&self.window, text, important);
    }

    /// Shows the open step, or what is being done.
    fn draw(self: &Rc<Self>) {
        self.note.set_visible(false);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 24);
        content.set_margin_top(24);
        content.set_margin_bottom(24);
        let guide = self.guide.borrow();
        let step = guide.current();
        self.tasks.borrow_mut().clear();
        if guide.has_begun() {
            content.append(&group(&step.title, None));
        } else {
            content.append(&self.choices(&guide, step));
            if guide.is_last() {
                self.last(&guide, &content);
            }
            announce(
                &self.window,
                &format!("{}. {}", step.title, step.text),
                false,
            );
        }
        let clamp = adw::Clamp::builder()
            .maximum_size(600)
            .margin_start(24)
            .margin_end(24)
            .child(&content)
            .build();
        self.body.set_child(Some(&clamp));
        for index in 0..guide.steps.len() {
            if let Some(row) = self.steps.row_at_index(index as i32) {
                row.set_sensitive(guide.can_open(index));
            }
        }
        let at = self.steps.row_at_index(guide.at() as i32);
        self.steps.select_row(at.as_ref());
        drop(guide);
        self.buttons();
        self.show_tasks();
    }

    fn buttons(&self) {
        let guide = self.guide.borrow();
        self.leave.set_label(&guide.leave_text());
        self.leave.set_sensitive(guide.phase != Phase::Stopping);
        self.back.set_visible(guide.can_go_back());
        let next = guide.next_text();
        self.next.set_visible(next.is_some());
        self.next.set_label(&next.unwrap_or_default());
        self.next.set_sensitive(guide.phase != Phase::Asking);
    }

    /// What the step offers: a row for each choice, with a radio button or a check box.
    fn choices(self: &Rc<Self>, guide: &Guide, step: &Step) -> adw::PreferencesGroup {
        let group = group(&step.title, Some(&step.text));
        let mut first: Option<gtk::CheckButton> = None;
        for choice in &step.choices {
            let about: Vec<&str> = [choice.text.as_str(), choice.note.as_str()]
                .into_iter()
                .chain(choice.folder.as_deref())
                .filter(|part| !part.is_empty())
                .collect();
            let row = action_row(&choice.title, &about.join("\n"));
            let check = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .active(choice.chosen)
                .build();
            accessible_name(&check, &choice.title);
            if step.single {
                match &first {
                    Some(first) => check.set_group(Some(first)),
                    None => first = Some(check.clone()),
                }
            }
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            row.set_sensitive(choice.can_change);
            if guide.is_recommended(choice) {
                let mark = gtk::Label::new(Some(&tr("Recommended")));
                mark.add_css_class("dim-label");
                row.add_suffix(&mark);
                accessible_name(&check, &view::item_name(&tr("Recommended"), &choice.title));
            }
            if choice.takes_folder {
                let pick = item_button(&tr("Choose folder"), &choice.title);
                row.add_suffix(&pick);
                let (weak, id) = (Rc::downgrade(self), choice.id.clone());
                pick.connect_clicked(move |_| {
                    if let Some(shown) = weak.upgrade() {
                        pick_folder(&shown, &id);
                    }
                });
            }
            let (weak, id, single) = (Rc::downgrade(self), choice.id.clone(), step.single);
            check.connect_toggled(move |check| {
                let Some(shown) = weak.upgrade() else { return };
                // The one that a radio button takes the place of says so too, which the choice
                // made in its place does already.
                if check.is_active() || !single {
                    shown.guide.borrow_mut().choose(&id, check.is_active());
                }
                shown.note.set_visible(false);
            });
            group.add(&row);
        }
        group
    }

    /// The last step: what was chosen, and what is downloaded and under whose terms.
    fn last(&self, guide: &Guide, content: &gtk::Box) {
        let summary = group("", None);
        for (title, answer) in guide.summary() {
            let row = action_row(&title, &answer);
            row.add_css_class("property");
            summary.add(&row);
        }
        content.append(&summary);
        if guide.phase == Phase::Asking {
            let wait = gtk::Spinner::builder().spinning(true).build();
            accessible_name(&wait, &tr("What is downloaded"));
            content.append(&wait);
        }
        if guide.downloads.is_empty() {
            return;
        }
        let terms = guide.downloads.iter().any(|it| it.terms.is_some());
        let notice = tr("By going on you accept the terms of what is downloaded from Google.");
        let list = group(&tr("What is downloaded"), terms.then_some(notice.as_str()));
        for download in &guide.downloads {
            let row = action_row(&download.title, &download.detail);
            if let Some(url) = download.terms.clone() {
                let read = item_button(&tr("Read the terms"), &download.title);
                read.add_css_class("flat");
                let ctx = self.ctx.clone();
                read.connect_clicked(move |_| open_uri(&ctx, &url));
                row.add_suffix(&read);
            }
            list.add(&row);
        }
        content.append(&list);
    }

    /// The parts of what is being done: their rows are made once, and only change after that.
    fn show_tasks(&self) {
        let guide = self.guide.borrow();
        if !guide.has_begun() {
            return;
        }
        let same = {
            let rows = self.tasks.borrow();
            let ids = guide.tasks.iter().map(|task| &task.id);
            rows.len() == guide.tasks.len() && rows.iter().map(|(id, ..)| id).eq(ids)
        };
        if !same {
            let list = group(&guide.current().title, None);
            let rows = guide.tasks.iter().map(|task| {
                let row = action_row(&task.title, "");
                let spinner = gtk::Spinner::new();
                accessible_name(&spinner, &task.title);
                row.add_suffix(&spinner);
                list.add(&row);
                (task.id.clone(), row, spinner)
            });
            *self.tasks.borrow_mut() = rows.collect();
            let clamp = adw::Clamp::builder()
                .maximum_size(600)
                .margin_top(24)
                .margin_bottom(24)
                .margin_start(24)
                .margin_end(24)
                .child(&list)
                .build();
            self.body.set_child(Some(&clamp));
        }
        for (task, (_, row, spinner)) in guide.tasks.iter().zip(self.tasks.borrow().iter()) {
            row.set_subtitle_words(&task.state_text());
            let working = matches!(task.state, TaskState::Working(_));
            spinner.set_spinning(working);
            spinner.set_visible(working);
        }
    }
}

/// Asks for the folder of the user's own translator, which makes that choice too.
fn pick_folder(shown: &Rc<Shown>, id: &str) {
    let dialog = gtk::FileDialog::builder()
        .title(tr("Choose folder"))
        .build();
    let (weak, id) = (Rc::downgrade(shown), id.to_string());
    dialog.select_folder(Some(&shown.window), gio::Cancellable::NONE, move |folder| {
        let (Some(shown), Some(path)) =
            (weak.upgrade(), folder.ok().and_then(|folder| folder.path()))
        else {
            return;
        };
        {
            let mut guide = shown.guide.borrow_mut();
            guide.choose(&id, true);
            guide.take_folder(&id, path.to_string_lossy().into_owned());
        }
        shown.draw();
    });
}
