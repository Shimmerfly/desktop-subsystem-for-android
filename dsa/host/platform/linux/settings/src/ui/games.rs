//! The Games page: game convenience, with "Keep game focus" for the installed games and the
//! apps the user added. An app with it on keeps running while another Android window has the
//! focus, so a game that pauses when it loses the focus plays on. "Add app" opens a picker of
//! the other installed apps; an added app has a Remove button and a game has none. "Select all"
//! turns every app of the list on, and pressed again every one off. What the list holds is the
//! service's (`dsa games`); the page only shows it, and follows it while it is shown as apps are
//! installed and uninstalled.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::common::*;
use crate::api::Failure;
use crate::i18n::tr;
use crate::model::GameApp;
use crate::view;

/// What the page keeps between its parts: its banner, the rows of the list, and whether a
/// request is under way.
struct GamesPage {
    ctx: Shared,
    page: Page,
    rows: Rc<Rows>,
    busy: Cell<bool>,
}

type Shown = Rc<GamesPage>;

pub fn games(ctx: &Shared) -> gtk::Widget {
    let page = Page::new();
    let list = group(&tr("Game convenience"), None);
    let refresh = icon_button("view-refresh-symbolic", &tr("Refresh"));
    list.set_header_suffix(Some(&refresh));
    let keep_focus = action_row(
        &tr("Keep game focus"),
        &tr("The list shows your games and the apps you add with Add app.\nApps turned on below keep running when you click another window, so a game that pauses without focus plays on.\nKeys and typing still go only to the window you are using."),
    );
    let add = button(&tr("Add app"));
    let select_all = button(&tr("Select all"));
    keep_focus.add_suffix(&add);
    keep_focus.add_suffix(&select_all);
    list.add(&keep_focus);
    page.add(&list);

    let shown: Shown = Rc::new(GamesPage {
        ctx: ctx.clone(),
        rows: Rows::new(list),
        page,
        busy: Cell::new(false),
    });
    {
        let shown = shown.clone();
        refresh.connect_clicked(move |_| run(&shown, |c| c.games()));
    }
    {
        let shown = shown.clone();
        select_all.connect_clicked(move |_| run(&shown, |c| c.games_select_all()));
    }
    {
        let shown = shown.clone();
        add.connect_clicked(move |_| open_picker(&shown));
    }
    run(&shown, |c| c.games());
    watch(&shown);
    shown.page.root.clone().upcast()
}

/// Runs one request that gives the list, then shows the list it gave.
fn run(
    shown: &Shown,
    work: impl FnOnce(crate::model::Client) -> Result<Vec<GameApp>, Failure> + Send + 'static,
) {
    if shown.busy.replace(true) {
        return;
    }
    // The list takes no other change until this one is answered, as the switches would
    // otherwise move without a request behind them.
    shown.rows.group.set_sensitive(false);
    let shown2 = shown.clone();
    request(&shown.ctx, work, move |r| {
        shown2.busy.set(false);
        shown2.rows.group.set_sensitive(true);
        show(&shown2, r);
    });
}

/// Shows `result`: the list, or what went wrong.
fn show(shown: &Shown, result: Result<Vec<GameApp>, Failure>) {
    shown.page.show_failure(
        &tr("The game settings could not be read or changed"),
        result.as_ref().err(),
    );
    let Ok(apps) = result else { return };
    shown.rows.clear();
    if apps.is_empty() {
        shown.rows.note(&tr(
            "No game is installed in Android. Use Add app to put other apps on the list.",
        ));
    }
    for app in &apps {
        let label = view::game_label(app);
        let switch = {
            let (shown, package) = (shown.clone(), app.package.clone());
            Switch::new(&label, &view::game_detail(app), move |on| {
                let package = package.clone();
                run(&shown, move |c| c.games_keep_focus(&package, on));
            })
        };
        switch.set(app.keep_focus);
        switch
            .row
            .add_prefix(&png_image(&app.icon_png, "application-x-executable", 32));
        if app.removable {
            let remove = item_button(&tr("Remove"), &label);
            remove.set_valign(gtk::Align::Center);
            let (shown, package) = (shown.clone(), app.package.clone());
            remove.connect_clicked(move |_| {
                let package = package.clone();
                run(&shown, move |c| c.games_remove(&package));
            });
            switch.row.add_suffix(&remove);
        }
        shown.rows.add(&switch.row);
    }
}

/// Add app: a window that lists the installed apps not on the list, with a search, and adds
/// the ones the user picks.
fn open_picker(shown: &Shown) {
    let shown2 = shown.clone();
    request(
        &shown.ctx,
        |c| c.games_addable(),
        move |r| match r {
            Ok(offered) => picker(&shown2, offered),
            Err(failure) => show(&shown2, Err(failure)),
        },
    );
}

fn picker(shown: &Shown, offered: Vec<GameApp>) {
    let window = adw::Window::builder()
        .transient_for(&shown.ctx.window)
        .modal(true)
        .title(tr("Add app"))
        .default_width(480)
        .default_height(560)
        .build();
    let view_box = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_show_end_title_buttons(false);
    header.set_show_start_title_buttons(false);
    let cancel = button(&tr("Cancel"));
    let add = button(&tr("Add"));
    add.add_css_class("suggested-action");
    add.set_sensitive(false);
    header.pack_start(&cancel);
    header.pack_end(&add);
    view_box.add_top_bar(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let heading = gtk::Label::builder()
        .label(tr("Choose the apps to add"))
        .xalign(0.0)
        .build();
    heading.add_css_class("heading");
    let search = gtk::SearchEntry::new();
    accessible_name(&search, &tr("Search apps"));
    let note = gtk::Label::builder().xalign(0.0).wrap(true).build();
    note.add_css_class("dim-label");
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_valign(gtk::Align::Start);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    content.append(&heading);
    content.append(&search);
    content.append(&note);
    content.append(&scroll);
    view_box.set_content(Some(&content));
    window.set_content(Some(&view_box));

    let offered = Rc::new(offered);
    let picked: Rc<RefCell<HashSet<String>>> = Rc::default();
    // Builds the rows again from what is offered, as the search says.
    let fill: Rc<dyn Fn()> = {
        let (offered, picked, list, note, search, add) = (
            offered.clone(),
            picked.clone(),
            list.clone(),
            note.clone(),
            search.clone(),
            add.clone(),
        );
        Rc::new(move || {
            while let Some(row) = list.first_child() {
                list.remove(&row);
            }
            let query = search.text().to_string();
            let shown_apps = view::filter_games(&offered, &query);
            let words = if offered.is_empty() {
                tr("Every installed app is on the list already.")
            } else if shown_apps.is_empty() {
                tr("No app matches the search.")
            } else {
                String::new()
            };
            note.set_label(&words);
            note.set_visible(!words.is_empty());
            for app in shown_apps {
                let label = view::game_label(app);
                let row = action_row(&label, &app.package);
                let check = gtk::CheckButton::new();
                check.set_active(picked.borrow().contains(&app.package));
                accessible_name(&check, &label);
                row.add_prefix(&check);
                row.add_prefix(&png_image(&app.icon_png, "application-x-executable", 32));
                row.set_activatable_widget(Some(&check));
                let (picked, add, package) = (picked.clone(), add.clone(), app.package.clone());
                check.connect_toggled(move |check| {
                    if check.is_active() {
                        picked.borrow_mut().insert(package.clone());
                    } else {
                        picked.borrow_mut().remove(&package);
                    }
                    add.set_sensitive(!picked.borrow().is_empty());
                });
                list.append(&row);
            }
        })
    };
    {
        let fill = fill.clone();
        search.connect_search_changed(move |_| fill());
    }
    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let (shown, window) = (shown.clone(), window.clone());
        add.connect_clicked(move |_| {
            // In the picker's order, as the user saw them.
            let packages: Vec<String> = offered
                .iter()
                .map(|app| app.package.clone())
                .filter(|package| picked.borrow().contains(package))
                .collect();
            window.close();
            if !packages.is_empty() {
                run(&shown, move |c| c.games_add(&packages));
            }
        });
    }
    fill();
    window.present();
}

/// Follows the list while the page is shown: `dsa games watch` prints it again each time an
/// app installed or uninstalled changes it, and each line it prints is shown as it comes. The
/// line is waited for on a worker, so nothing is checked while nothing changes. A watch that
/// ends, as when the service restarts, starts again when the service's watch of the status
/// says a status (the service listens again, or Android's state changed), not on a timer.
fn watch(shown: &Shown) {
    let child: Rc<RefCell<Option<std::process::Child>>> = Rc::default();
    // Each start of the watch has its own number; a loop whose number is not the current one
    // stops, so a page shown again does not watch twice.
    let current = Rc::new(Cell::new(0u64));
    let root = shown.page.root.clone();
    // A watch ended on its own and waits for the next status.
    let waiting = Rc::new(Cell::new(false));
    let start: Rc<dyn Fn()> = {
        let (shown, child, current, waiting) = (
            shown.clone(),
            child.clone(),
            current.clone(),
            waiting.clone(),
        );
        let root = root.downgrade();
        Rc::new(move || {
            let number = current.get().wrapping_add(1);
            current.set(number);
            waiting.set(false);
            let (shown, child, current, root, waiting) = (
                shown.clone(),
                child.clone(),
                current.clone(),
                root.clone(),
                waiting.clone(),
            );
            glib::spawn_future_local(async move {
                if current.get() == number && root.upgrade().is_some_and(|r| r.is_mapped()) {
                    let spawned = Command::new(crate::api::dsa_program())
                        .args(crate::model::GAMES_WATCH)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn();
                    if let Ok(mut process) = spawned {
                        if let Some(stdout) = process.stdout.take() {
                            *child.borrow_mut() = Some(process);
                            let mut reader = BufReader::new(stdout);
                            loop {
                                let next = gio::spawn_blocking(move || {
                                    let mut line = String::new();
                                    let read = reader.read_line(&mut line);
                                    (reader, read.map(|n| (n, line)))
                                })
                                .await;
                                let Ok((back, read)) = next else { break };
                                reader = back;
                                match read {
                                    Ok((0, _)) | Err(_) => break,
                                    Ok((_, line)) => {
                                        if current.get() != number {
                                            break;
                                        }
                                        if let Some(apps) = GameApp::read_watch_line(line.trim()) {
                                            if !shown.busy.get() {
                                                show(&shown, Ok(apps));
                                            }
                                        }
                                    }
                                }
                            }
                            // A watch stopped by the page being left was ended there, and the
                            // process held now may be the next watch's.
                            if current.get() == number {
                                if let Some(mut process) = child.borrow_mut().take() {
                                    let _ = process.kill();
                                    let _ = process.wait();
                                }
                            }
                        }
                    }
                    if current.get() == number {
                        waiting.set(true);
                    }
                }
            });
        })
    };
    {
        let start = start.clone();
        root.connect_map(move |_| start());
    }
    {
        let (shown_root, waiting) = (root.downgrade(), waiting.clone());
        follow_status(&root, move |news| {
            if matches!(news, News::Status(_))
                && waiting.get()
                && shown_root.upgrade().is_some_and(|root| root.is_mapped())
            {
                start();
            }
        });
    }
    root.connect_unmap(move |_| {
        waiting.set(false);
        current.set(current.get().wrapping_add(1));
        if let Some(mut process) = child.borrow_mut().take() {
            let _ = process.kill();
            let _ = process.wait();
        }
    });
}
