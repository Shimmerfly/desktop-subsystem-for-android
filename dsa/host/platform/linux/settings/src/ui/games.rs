//! The Games page, top to bottom: the game controllers, each given to Android or kept away,
//! with its battery and a live input test; the apps' keyboard to touch maps, which are made
//! on the game's window, with an import, and an export, a delete and a switch for each; and
//! last game convenience, with "Keep game focus" for the installed games and the apps the user
//! added. An app with it on keeps running while another Android window has the focus, so a
//! game that pauses when it loses the focus plays on. "Add app" opens a picker of the other
//! installed apps; an added app has a Remove button and a game has none. "Select all" turns
//! every app of the list on, and pressed again every one off. What the page holds is the
//! service's (`dsa gamepads`, `dsa keymap` and `dsa games`); the page only shows it, and
//! follows the controllers and the list of apps while it is shown.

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
use crate::model::{GameApp, Gamepad, GamepadList, KeyMapEntry};
use crate::view;

/// One controller's row. It stays while the controller stays connected, so its values change
/// in place and the row the user is looking at, opened or not, is not built again.
struct PadRow {
    key: String,
    expander: adw::ExpanderRow,
    android: gtk::Switch,
    /// Set while the page moves the switch, so the move sends no request.
    quiet: Rc<Cell<bool>>,
    test: adw::ActionRow,
    rumble: gtk::Button,
    /// What the rows say now, so a line that changes nothing changes no label.
    subtitle: RefCell<String>,
    values: RefCell<String>,
}

impl PadRow {
    fn update(&self, pad: &Gamepad) {
        let subtitle = view::gamepad_subtitle(pad);
        if *self.subtitle.borrow() != subtitle {
            self.expander.set_subtitle(&subtitle);
            *self.subtitle.borrow_mut() = subtitle;
        }
        let values = view::gamepad_values(pad);
        if *self.values.borrow() != values {
            self.test.set_subtitle(&values);
            *self.values.borrow_mut() = values;
        }
        if self.android.is_active() != pad.android {
            self.quiet.set(true);
            self.android.set_active(pad.android);
            self.quiet.set(false);
        }
        self.rumble.set_visible(pad.rumble);
    }
}

/// The game controllers' group: its note and a row for each controller.
struct Pads {
    group: adw::PreferencesGroup,
    /// Says that no controller is connected, or that they are read once the user signs in.
    note: adw::ActionRow,
    rows: RefCell<Vec<PadRow>>,
}

/// What the page keeps between its parts: its banner, the controllers, the key maps, the rows
/// of the list, and whether a request of the list is under way.
struct GamesPage {
    ctx: Shared,
    page: Page,
    pads: Pads,
    maps: Rc<Rows>,
    rows: Rc<Rows>,
    busy: Cell<bool>,
}

type Shown = Rc<GamesPage>;

pub fn games(ctx: &Shared) -> gtk::Widget {
    let page = Page::new();

    let intro = tr("Controllers Linux sees. Each one connected to Android reaches the app of the window you are using.");
    let pads_group = group(&tr("Game controllers"), Some(intro.as_str()));
    let refresh = icon_button("view-refresh-symbolic", &tr("Refresh"));
    pads_group.set_header_suffix(Some(&refresh));
    let note = action_row("", "");
    note.add_css_class("dim-label");
    // Nothing is said before the controllers were read.
    note.set_visible(false);
    pads_group.add(&note);
    page.add(&pads_group);

    let maps_group = group(&tr("Keyboard to touch mapping"), None);
    let maps_card = action_row(
        &tr("Key maps"),
        &tr("Play games that only take touch with the keyboard and mouse.\nOpen a game and press Ctrl+Shift+E, or choose Key mapping in its window menu.\nWhile you play, Ctrl+Shift+K turns the map on or off and Ctrl+Shift+H shows or hides the key hints.\nCtrl+Shift+M turns the mouse view on or off."),
    );
    maps_card.add_prefix(&gtk::Image::from_icon_name("input-keyboard-symbolic"));
    let import = button(&tr("Import"));
    maps_card.add_suffix(&import);
    maps_group.add(&maps_card);
    page.add(&maps_group);

    let list = group(&tr("Game convenience"), None);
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
        pads: Pads {
            group: pads_group,
            note,
            rows: RefCell::new(Vec::new()),
        },
        maps: Rows::new(maps_group),
        rows: Rows::new(list),
        page,
        busy: Cell::new(false),
    });
    {
        let shown = shown.clone();
        refresh.connect_clicked(move |_| {
            read_pads(&shown);
            run_maps(&shown, |c| c.key_maps());
            run(&shown, |c| c.games());
        });
    }
    {
        let shown = shown.clone();
        import.connect_clicked(move |_| import_map(&shown));
    }
    {
        let shown = shown.clone();
        select_all.connect_clicked(move |_| run(&shown, |c| c.games_select_all()));
    }
    {
        let shown = shown.clone();
        add.connect_clicked(move |_| open_picker(&shown));
    }
    read_pads(&shown);
    run_maps(&shown, |c| c.key_maps());
    run(&shown, |c| c.games());
    let root = shown.page.root.clone();
    {
        // The controllers' rows take each list the watch prints as it comes: a controller
        // that comes or goes, a button pressed, a stick moved.
        let shown = shown.clone();
        watch(&root, &crate::model::GAMEPADS_WATCH, move |line| {
            if let Some(list) = GamepadList::read_watch_line(line) {
                show_pads(&shown, &list);
            }
        });
    }
    {
        let shown = shown.clone();
        watch(&root, &crate::model::GAMES_WATCH, move |line| {
            if let Some(apps) = GameApp::read_watch_line(line) {
                if !shown.busy.get() {
                    show(&shown, Ok(apps));
                }
            }
        });
    }
    root.upcast()
}

/// The words of the page's banner when a request fails.
fn failed_title() -> String {
    tr("The game settings could not be read or changed")
}

/// Reads the controllers and shows them.
fn read_pads(shown: &Shown) {
    let shown2 = shown.clone();
    request(
        &shown.ctx,
        |c| c.gamepads(),
        move |r| {
            shown2.page.show_failure(&failed_title(), r.as_ref().err());
            if let Ok(list) = r {
                show_pads(&shown2, &list);
            }
        },
    );
}

/// Shows the controllers of `list`. A controller already shown keeps its row; rows are only
/// added and taken away when a controller comes or goes.
fn show_pads(shown: &Shown, list: &GamepadList) {
    let pads = &shown.pads;
    match view::gamepads_note(list) {
        Some(text) => {
            pads.note.set_title(&text);
            pads.note.set_visible(true);
        }
        None => pads.note.set_visible(false),
    }
    let mut rows = pads.rows.borrow_mut();
    let same = rows.len() == list.controllers.len()
        && rows
            .iter()
            .zip(&list.controllers)
            .all(|(row, pad)| row.key == pad.key);
    if !same {
        let mut kept: Vec<PadRow> = rows.drain(..).collect();
        for row in &kept {
            pads.group.remove(&row.expander);
        }
        for pad in &list.controllers {
            let row = match kept.iter().position(|row| row.key == pad.key) {
                Some(at) => kept.swap_remove(at),
                None => pad_row(shown, pad),
            };
            pads.group.add(&row.expander);
            rows.push(row);
        }
    }
    for (row, pad) in rows.iter().zip(&list.controllers) {
        row.update(pad);
    }
}

/// A controller's row: its name, how it is connected and its battery, a switch that gives it
/// to Android, and when opened the input test with a Vibrate button.
fn pad_row(shown: &Shown, pad: &Gamepad) -> PadRow {
    let label = view::gamepad_label(pad);
    let expander = expander_row(&label, "");
    expander.add_prefix(&gtk::Image::from_icon_name("input-gaming-symbolic"));
    let connect = tr("Connect to Android");
    let says = gtk::Label::new(Some(connect.as_str()));
    says.add_css_class("dim-label");
    let android = gtk::Switch::builder().valign(gtk::Align::Center).build();
    accessible_name(&android, &view::item_name(&connect, &label));
    expander.add_suffix(&says);
    expander.add_suffix(&android);
    let quiet = Rc::new(Cell::new(false));
    {
        let (shown, key, quiet) = (shown.clone(), pad.key.clone(), quiet.clone());
        android.connect_active_notify(move |switch| {
            if quiet.get() {
                return;
            }
            let on = switch.is_active();
            let key = key.clone();
            switch.set_sensitive(false);
            let (shown2, switch, quiet) = (shown.clone(), switch.clone(), quiet.clone());
            request(
                &shown.ctx,
                move |c| c.gamepads_android(&key, on),
                move |r| {
                    switch.set_sensitive(true);
                    shown2.page.show_failure(&failed_title(), r.as_ref().err());
                    match r {
                        Ok(list) => show_pads(&shown2, &list),
                        Err(_) => {
                            // The controller stays as it was, and so does the switch.
                            quiet.set(true);
                            switch.set_active(!on);
                            quiet.set(false);
                        }
                    }
                },
            );
        });
    }

    let test = action_row(&tr("Input test"), "");
    // The values keep their width as they change.
    test.add_css_class("numeric");
    let rumble = item_button(&tr("Vibrate"), &label);
    {
        let (shown, key) = (shown.clone(), pad.key.clone());
        rumble.connect_clicked(move |_| {
            let key = key.clone();
            let shown2 = shown.clone();
            request(
                &shown.ctx,
                move |c| c.gamepads_rumble(&key),
                move |r| shown2.page.show_failure(&failed_title(), r.as_ref().err()),
            );
        });
    }
    test.add_suffix(&rumble);
    expander.add_row(&test);

    PadRow {
        key: pad.key.clone(),
        expander,
        android,
        quiet,
        test,
        rumble,
        subtitle: RefCell::default(),
        values: RefCell::default(),
    }
}

/// Runs one request that gives the key maps, then shows the maps it gave.
fn run_maps(
    shown: &Shown,
    work: impl FnOnce(crate::model::Client) -> Result<Vec<KeyMapEntry>, Failure> + Send + 'static,
) {
    // The maps take no other change until this one is answered.
    shown.maps.group.set_sensitive(false);
    let shown2 = shown.clone();
    request(&shown.ctx, work, move |r| {
        shown2.maps.group.set_sensitive(true);
        show_maps(&shown2, r);
    });
}

/// Shows `result`: the key maps, or what went wrong.
fn show_maps(shown: &Shown, result: Result<Vec<KeyMapEntry>, Failure>) {
    shown
        .page
        .show_failure(&failed_title(), result.as_ref().err());
    let Ok(maps) = result else { return };
    shown.maps.clear();
    if maps.is_empty() {
        shown.maps.note(&tr("No game has a key map yet."));
    }
    for map in &maps {
        let label = view::key_map_label(map);
        let switch = {
            let (shown, package) = (shown.clone(), map.package.clone());
            Switch::new(&label, &view::key_map_detail(map), move |on| {
                let package = package.clone();
                run_maps(&shown, move |c| c.key_map_on(&package, on));
            })
        };
        switch.set(map.on);
        // A map of many controls names them on one line.
        switch.row.set_subtitle_lines(1);
        switch
            .row
            .add_prefix(&png_image(&map.icon_png, "application-x-executable", 32));
        let export = item_button(&tr("Export"), &label);
        {
            let (shown, package) = (shown.clone(), map.package.clone());
            export.connect_clicked(move |_| export_map(&shown, &package));
        }
        let delete = item_button(&tr("Delete"), &label);
        {
            let (shown, package) = (shown.clone(), map.package.clone());
            delete.connect_clicked(move |_| {
                let package = package.clone();
                run_maps(&shown, move |c| c.key_map_delete(&package));
            });
        }
        switch.row.add_suffix(&export);
        switch.row.add_suffix(&delete);
        shown.maps.add(&switch.row);
    }
}

/// What the file dialogs of key maps show: JSON files.
fn key_map_files() -> gtk::FileFilter {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(tr("DSA key maps (*.json)").as_str()));
    filter.add_pattern("*.json");
    filter
}

/// Export: asks where to save `package`'s key map, then has the service write it there.
fn export_map(shown: &Shown, package: &str) {
    let dialog = gtk::FileDialog::builder()
        .title(tr("Export the key map"))
        .initial_name(view::key_map_file_name(package))
        .build();
    dialog.set_default_filter(Some(&key_map_files()));
    let (shown, package) = (shown.clone(), package.to_string());
    dialog.save(
        Some(&shown.ctx.window.clone()),
        gio::Cancellable::NONE,
        move |file| {
            let Some(path) = file.ok().and_then(|f| f.path()) else {
                return;
            };
            let path = path.to_string_lossy().into_owned();
            let shown2 = shown.clone();
            request(
                &shown.ctx,
                move |c| c.key_map_export(&package, &path),
                move |r| shown2.page.show_failure(&failed_title(), r.as_ref().err()),
            );
        },
    );
}

/// Import: asks for a key map file, then has the service read it for the app it names.
fn import_map(shown: &Shown) {
    let dialog = gtk::FileDialog::builder()
        .title(tr("Import a key map"))
        .build();
    dialog.set_default_filter(Some(&key_map_files()));
    let shown = shown.clone();
    dialog.open(
        Some(&shown.ctx.window.clone()),
        gio::Cancellable::NONE,
        move |file| {
            let Some(path) = file.ok().and_then(|f| f.path()) else {
                return;
            };
            let path = path.to_string_lossy().into_owned();
            // The maps take no other change until this one is answered.
            shown.maps.group.set_sensitive(false);
            let shown2 = shown.clone();
            request(
                &shown.ctx,
                move |c| c.key_map_import(&path),
                move |result| {
                    shown2.maps.group.set_sensitive(true);
                    let left_out = result.as_ref().map_or(0, |imported| imported.left_out);
                    show_maps(&shown2, result.map(|imported| imported.maps));
                    // Controls the file held with no key or mouse button were left out: the
                    // page says how many, under the maps.
                    if let Some(note) = view::key_map_left_out(left_out) {
                        shown2.maps.note(&note);
                    }
                },
            );
        },
    );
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
    shown
        .page
        .show_failure(&failed_title(), result.as_ref().err());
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

    let content = dialog_content();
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

/// Follows what `dsa <args>` prints while the page is shown: the watch prints one line each
/// time what it watches changes, and `on_line` takes each line as it comes. The line is waited
/// for on a worker, so nothing is checked while nothing changes. A watch that ends, as when
/// the service restarts, starts again when the service's watch of the status says a status
/// (the service listens again, or Android's state changed), not on a timer, and leaving the
/// page ends it.
fn watch(root: &gtk::Box, args: &'static [&'static str], on_line: impl Fn(&str) + 'static) {
    let on_line: Rc<dyn Fn(&str)> = Rc::new(on_line);
    let child: Rc<RefCell<Option<std::process::Child>>> = Rc::default();
    // Each start of the watch has its own number; a loop whose number is not the current one
    // stops, so a page shown again does not watch twice.
    let current = Rc::new(Cell::new(0u64));
    // A watch ended on its own and waits for the next status.
    let waiting = Rc::new(Cell::new(false));
    let start: Rc<dyn Fn()> = {
        let (child, current, waiting) = (child.clone(), current.clone(), waiting.clone());
        let root = root.downgrade();
        Rc::new(move || {
            let number = current.get().wrapping_add(1);
            current.set(number);
            waiting.set(false);
            let (on_line, child, current, root, waiting) = (
                on_line.clone(),
                child.clone(),
                current.clone(),
                root.clone(),
                waiting.clone(),
            );
            glib::spawn_future_local(async move {
                if current.get() == number && root.upgrade().is_some_and(|r| r.is_mapped()) {
                    let spawned = Command::new(crate::api::dsa_program())
                        .args(args)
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
                                        on_line(line.trim());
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
        follow_status(root, move |news| {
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
