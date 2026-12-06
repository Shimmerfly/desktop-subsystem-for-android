//! The pages about the apps in Android: Apps, Running in the background, and Widgets.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::common::*;
use crate::i18n::{tr, trf};
use crate::model::{App, AppWindow, DpiScaling, FullScreenPlace};
use crate::view;

/// Where every app without its own choice shows its full screen: a clear request on the whole
/// screen by default, and its bars hidden alone inside its window. Each app's own choice, in
/// its row below, wins over them. `follow` hears each choice as it is read and changed, so the
/// rows' "Follow the default" says where it takes the app.
fn app_full_screen(
    ctx: &Shared,
    page: &Rc<Page>,
    follow: Rc<dyn Fn(FullScreenPlace, FullScreenPlace)>,
) -> adw::PreferencesGroup {
    let all = group(
        &tr("App full screen"),
        Some(&tr(
            "On the whole screen, the title bar appears when the pointer reaches the top edge.",
        )),
    );
    let labels: Vec<String> = view::DEFAULT_FULL_SCREEN_PLACES
        .into_iter()
        .map(view::full_screen_label)
        .collect();
    let combo = |title: &str, subtitle: &str, immersive: bool| {
        let (ctx, page, follow) = (ctx.clone(), page.clone(), follow.clone());
        Combo::new(title, subtitle, move |index| {
            let Some(place) = view::DEFAULT_FULL_SCREEN_PLACES
                .get(index as usize)
                .copied()
            else {
                return;
            };
            let (page, follow) = (page.clone(), follow.clone());
            request(
                &ctx,
                move |c| {
                    if immersive {
                        c.set_app_immersive(place)
                    } else {
                        c.set_app_fullscreen(place)
                    }
                },
                move |r| {
                    page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    if let Ok(settings) = r {
                        follow(settings.app_fullscreen, settings.app_immersive);
                    }
                },
            );
        })
    };
    let fullscreen = combo(
        &tr("Full screen request"),
        &tr("Where an app's full screen request shows, such as a video's full screen button."),
        false,
    );
    let immersive = combo(
        &tr("Bars hidden"),
        &tr("Where an app shows when it only hides its bars, as a feed of short videos does."),
        true,
    );
    all.add(&fullscreen.row);
    all.add(&immersive.row);
    let (fullscreen, immersive) = (Rc::new(fullscreen), Rc::new(immersive));
    request(
        ctx,
        |c| c.settings(),
        move |r| {
            if let Ok(settings) = r {
                fullscreen.set(
                    &labels,
                    view::default_full_screen_index(settings.app_fullscreen) as u32,
                );
                immersive.set(
                    &labels,
                    view::default_full_screen_index(settings.app_immersive) as u32,
                );
                follow(settings.app_fullscreen, settings.app_immersive);
            }
        },
    );
    all
}

/// The full screen lists of the rows on the page, a clear request's and the bars hidden
/// alone's, so a change of the choice for every app names itself in each row at once.
type FollowingRows = Rc<RefCell<Vec<(Combo, Combo)>>>;

/// The names of an app's full screen list while the choice for every app is `default`.
fn full_screen_labels(default: FullScreenPlace) -> Vec<String> {
    view::full_screen_choices(default)
        .into_iter()
        .map(|(label, _)| label)
        .collect()
}

/// Names `defaults` in every row's lists, each keeping the choice it shows.
fn relabel_following(following: &FollowingRows, defaults: (FullScreenPlace, FullScreenPlace)) {
    let (full, immersive) = (
        full_screen_labels(defaults.0),
        full_screen_labels(defaults.1),
    );
    for (full_combo, immersive_combo) in following.borrow().iter() {
        full_combo.set(&full, full_combo.row.selected());
        immersive_combo.set(&immersive, immersive_combo.row.selected());
    }
}

/// A callback set once its page is built, called to draw or reload that page again.
type Hook = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// The installed apps: open, App info, uninstall, and each app's window settings.
pub fn apps(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());

    let manage = group(
        "",
        Some(&tr("The Android apps on this computer. Open them, change them in App info, or uninstall the ones you installed.\nAndroid starts when you open this page.")),
    );
    let manage_row = link_row(
        &tr("Manage apps"),
        &tr("Open the list of apps in Android's own settings"),
    );
    manage.add(&manage_row);
    page.add(&manage);
    {
        let (ctx, page) = (ctx.clone(), page.clone());
        manage_row.connect_activated(move |_| {
            let page = page.clone();
            request(
                &ctx,
                |c| c.open_app_settings(None),
                move |r| {
                    page.show_failure(
                        &tr("The apps could not be read or changed"),
                        r.as_ref().err(),
                    );
                },
            );
        });
    }

    // Where the choice for every app takes a clear full screen request and the bars hidden
    // alone now; DSA's own defaults until the service says.
    let defaults: Rc<Cell<(FullScreenPlace, FullScreenPlace)>> = Rc::new(Cell::new((
        FullScreenPlace::Screen,
        FullScreenPlace::Window,
    )));
    let following: FollowingRows = Rc::default();
    let follow: Rc<dyn Fn(FullScreenPlace, FullScreenPlace)> = {
        let (defaults, following) = (defaults.clone(), following.clone());
        Rc::new(
            move |fullscreen: FullScreenPlace, immersive: FullScreenPlace| {
                let now = (
                    fullscreen.or_builtin(FullScreenPlace::Screen),
                    immersive.or_builtin(FullScreenPlace::Window),
                );
                if defaults.get() == now {
                    return;
                }
                defaults.set(now);
                relabel_following(&following, now);
            },
        )
    };
    page.add(&app_full_screen(ctx, &page, follow));

    let installed = group(&tr("Installed apps"), None);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let search = gtk::SearchEntry::builder()
        .placeholder_text(tr("Search apps"))
        .valign(gtk::Align::Center)
        .build();
    // A placeholder is not a name: a screen reader says it only while the box is empty.
    accessible_name(&search, &tr("Search apps"));
    let refresh = icon_button("view-refresh-symbolic", &tr("Refresh"));
    header.append(&search);
    header.append(&refresh);
    installed.set_header_suffix(Some(&header));
    let rows = Rows::new(installed);
    page.add(&rows.group);

    let apps: Rc<RefCell<Option<Vec<App>>>> = Rc::default();
    let windows: Rc<RefCell<HashMap<String, AppWindow>>> = Rc::default();
    // Whether Android scales an app the System (forced) way yet.
    let forced: Rc<Cell<bool>> = Rc::default();
    // The apps DSA scales the System way unless the user chose otherwise.
    let scaled: Rc<RefCell<Vec<String>>> = Rc::default();
    // The apps DSA starts below the title bar unless the user chose otherwise.
    let below: Rc<RefCell<Vec<String>>> = Rc::default();
    // The apps DSA lets draw in the title bar unless the user chose otherwise.
    let contract: Rc<RefCell<Vec<String>>> = Rc::default();
    // The apps whose rows the user opened. The list is made again after every change and on
    // every search, so without this a row closed under the user each time it was read again.
    let expanded: Rc<RefCell<HashSet<String>>> = Rc::default();

    // Builds the list again from what is known, as the search says.
    let render: Hook = Rc::default();
    let reload: Hook = Rc::default();
    {
        let (ctx, page, rows, apps, windows) = (
            ctx.clone(),
            page.clone(),
            rows.clone(),
            apps.clone(),
            windows.clone(),
        );
        let search = search.clone();
        let reload = reload.clone();
        let forced = forced.clone();
        let scaled = scaled.clone();
        let below = below.clone();
        let contract = contract.clone();
        let expanded = expanded.clone();
        let (defaults, following) = (defaults.clone(), following.clone());
        *render.borrow_mut() = Some(Rc::new(move || {
            rows.clear();
            following.borrow_mut().clear();
            let all = apps.borrow();
            let Some(all) = all.as_ref() else { return };
            let query = search.text().to_string();
            let shown = view::filter_apps(all, &query);
            rows.group.set_description(Some(&view::apps_count(
                all.len(),
                shown.len(),
                !query.trim().is_empty(),
            )));
            if all.is_empty() {
                rows.note(&tr(
                    "No app is installed in Android yet. Open an APK file to install one.",
                ));
            } else if shown.is_empty() {
                rows.note(&tr("No app matches your search."));
            }
            if view::root_unavailable(all) {
                rows.note(&tr("Root access is off for this computer, so no app can use su.\nAn administrator turns it on under Advanced. Then you choose each app's level here."));
            }
            for app in shown {
                let window = windows.borrow().get(&app.package).cloned();
                let group_note = view::root_group_note(app, all);
                let row = app_row(
                    &ctx,
                    &page,
                    app,
                    group_note,
                    window,
                    forced.get(),
                    scaled.borrow().contains(&app.package),
                    below.borrow().contains(&app.package),
                    contract.borrow().contains(&app.package),
                    defaults.get(),
                    &following,
                    reload.clone(),
                );
                // A row the user opened stays open, and opening or closing it is remembered.
                if expanded.borrow().contains(&app.package) {
                    row.set_expanded(true);
                }
                {
                    let (expanded, package) = (expanded.clone(), app.package.clone());
                    row.connect_expanded_notify(move |row| {
                        if row.is_expanded() {
                            expanded.borrow_mut().insert(package.clone());
                        } else {
                            expanded.borrow_mut().remove(&package);
                        }
                    });
                }
                // The app App info was opened for: its row opens and comes into view, once.
                let focused = ctx.focus_app.borrow().as_deref() == Some(app.package.as_str());
                if focused {
                    ctx.focus_app.replace(None);
                    row.set_expanded(true);
                    let shown_row = row.clone();
                    gtk::glib::idle_add_local_once(move || {
                        shown_row.grab_focus();
                    });
                }
                rows.add(&row);
            }
        }));
    }
    {
        let (ctx, page, apps, windows) = (ctx.clone(), page.clone(), apps.clone(), windows.clone());
        let render = render.clone();
        let forced = forced.clone();
        let scaled = scaled.clone();
        let below = below.clone();
        let defaults = defaults.clone();
        *reload.borrow_mut() = Some(Rc::new(move || {
            let (page, apps, render) = (page.clone(), apps.clone(), render.clone());
            let (windows, forced, scaled) = (windows.clone(), forced.clone(), scaled.clone());
            let (below, contract, defaults) = (below.clone(), contract.clone(), defaults.clone());
            request(
                &ctx,
                |c| Ok((c.apps()?, c.app_window_list().unwrap_or_default())),
                move |r| {
                    page.show_failure(
                        &tr("The apps could not be read or changed"),
                        r.as_ref().err(),
                    );
                    if let Ok((list, settings)) = r {
                        *apps.borrow_mut() = Some(list);
                        forced.set(settings.system_forced_available);
                        *scaled.borrow_mut() = settings.system_scaled_by_default;
                        *below.borrow_mut() = settings.below_title_bar_by_default;
                        *contract.borrow_mut() = settings.title_bar_contract_by_default;
                        // The rows are made again below, with these in their lists. A list
                        // that could not be read names no defaults, and the settings' stay.
                        if settings.default_fullscreen != FullScreenPlace::Default {
                            defaults.set((
                                settings.default_fullscreen,
                                settings
                                    .default_immersive
                                    .or_builtin(FullScreenPlace::Window),
                            ));
                        }
                        *windows.borrow_mut() = settings
                            .apps
                            .into_iter()
                            .map(|w| (w.package.clone(), w))
                            .collect();
                    }
                    if let Some(render) = render.borrow().clone() {
                        render();
                    }
                },
            );
        }));
    }
    {
        let render = render.clone();
        search.connect_search_changed(move |_| {
            if let Some(render) = render.borrow().clone() {
                render();
            }
        });
    }
    let reload_now = reload.borrow().clone();
    if let Some(reload_now) = reload_now {
        let again = reload_now.clone();
        refresh.connect_clicked(move |_| again());
        reload_now();
    }
    page.root.clone().upcast()
}

#[allow(clippy::too_many_arguments)]
fn app_row(
    ctx: &Shared,
    page: &Rc<Page>,
    app: &App,
    group_note: Option<String>,
    window: Option<AppWindow>,
    system_forced_available: bool,
    system_scaled_by_default: bool,
    below_title_bar_by_default: bool,
    title_bar_contract_by_default: bool,
    defaults: (FullScreenPlace, FullScreenPlace),
    following: &FollowingRows,
    reload: Hook,
) -> adw::ExpanderRow {
    let row = expander_row(&app.label, &view::app_detail(app));
    row.add_prefix(&png_image(&app.icon_png, "application-x-executable", 32));

    let open = item_button(&tr("Open"), &app.label);
    row.add_suffix(&open);
    {
        let (ctx, page, package) = (ctx.clone(), page.clone(), app.package.clone());
        open.connect_clicked(move |_| {
            let page = page.clone();
            let package = package.clone();
            request(
                &ctx,
                move |c| c.launch(&package),
                move |r| {
                    page.show_failure(
                        &tr("The apps could not be read or changed"),
                        r.as_ref().err(),
                    );
                },
            );
        });
    }

    let package_row = value_row(&tr("Package"), &app.package).0;
    row.add_row(&package_row);
    if app.first_install_time_ms > 0 {
        let date = gtk::glib::DateTime::from_unix_local((app.first_install_time_ms / 1000) as i64)
            .ok()
            .and_then(|d| d.format("%x").ok())
            .map(|d| d.to_string())
            .unwrap_or_default();
        row.add_row(&value_row(&tr("Installed"), &date).0);
    }

    let (info_row, info) = button_row(
        &tr("App info"),
        &tr("Permissions, storage and notifications, in Android's settings"),
        &tr("App info"),
    );
    row.add_row(&info_row);
    {
        let (ctx, page, package) = (ctx.clone(), page.clone(), app.package.clone());
        info.connect_clicked(move |_| {
            let page = page.clone();
            let package = package.clone();
            request(
                &ctx,
                move |c| c.open_app_settings(Some(&package)),
                move |r| {
                    page.show_failure(
                        &tr("The apps could not be read or changed"),
                        r.as_ref().err(),
                    );
                },
            );
        });
    }

    let (desktop_row, desktop) = button_row(
        &tr("Desktop shortcut"),
        &tr("A shortcut on the desktop that opens the app"),
        &tr("Create desktop shortcut"),
    );
    row.add_row(&desktop_row);
    {
        let (ctx, page, package) = (ctx.clone(), page.clone(), app.package.clone());
        let label = app.label.clone();
        desktop.connect_clicked(move |_| {
            let (page, package, ctx2) = (page.clone(), package.clone(), ctx.clone());
            let label = label.clone();
            request(
                &ctx,
                move |c| c.desktop_shortcut(&package),
                move |r| {
                    page.show_failure(
                        &tr("The desktop shortcut could not be made"),
                        r.as_ref().err(),
                    );
                    if r.is_ok() {
                        ctx2.toast(&trf("{0} is on the desktop.", &[&label]));
                    }
                },
            );
        });
    }

    // The window settings: whether the windows can be resized, their start size, and how they
    // follow a monitor of another scale.
    let fixed = window.as_ref().is_some_and(|w| w.fixed_size);
    let start = window.as_ref().and_then(|w| w.start_size);
    let scaling = window.as_ref().map(|w| w.dpi_scaling).unwrap_or_default();
    let state = Rc::new(RefCell::new((fixed, start, scaling)));
    let save = {
        let (ctx, page, package, state) = (
            ctx.clone(),
            page.clone(),
            app.package.clone(),
            state.clone(),
        );
        let label = app.label.clone();
        Rc::new(move || {
            let (fixed, start, scaling) = *state.borrow();
            let (page, package, ctx2) = (page.clone(), package.clone(), ctx.clone());
            let label = label.clone();
            request(
                &ctx,
                move |c| c.set_app_window(&package, fixed, start, scaling),
                move |r| {
                    page.show_failure(
                        &tr("The apps could not be read or changed"),
                        r.as_ref().err(),
                    );
                    if r.is_ok() {
                        ctx2.toast(&trf(
                            "{0}'s windows follow the new settings from the next one that opens.",
                            &[&label],
                        ));
                    }
                },
            );
        })
    };
    let resizable = {
        let (state, save) = (state.clone(), save.clone());
        Switch::new(
            &tr("Resizable"),
            &tr("Whether you can resize and maximize this app's windows. Off keeps each window at the size it opens at."),
            move |on| {
                state.borrow_mut().0 = !on;
                save();
            },
        )
    };
    resizable.set(!fixed);
    row.add_row(&resizable.row);
    // For an app whose top bar is squeezed or hidden under the title bar. It is sent on its
    // own, so an app the user chose nothing for keeps following DSA's built-in list. The row
    // shows the first line of its explanation, and the whole of it as its tool tip.
    let below_tip = tr("For apps whose top bar is squeezed or hidden under the title bar.\nThe app starts below the title bar instead of drawing behind it.\nApplies the next time the app's window opens.");
    let below_title_bar = {
        let (ctx, page, package, label) = (
            ctx.clone(),
            page.clone(),
            app.package.clone(),
            app.label.clone(),
        );
        Switch::new(
            &tr("Start below the title bar"),
            &view::first_line(&below_tip),
            move |on| {
                let (page, package, ctx2) = (page.clone(), package.clone(), ctx.clone());
                let label = label.clone();
                request(
                    &ctx,
                    move |c| c.set_app_below_title_bar(&package, on),
                    move |r| {
                        page.show_failure(
                            &tr("The apps could not be read or changed"),
                            r.as_ref().err(),
                        );
                        if r.is_ok() {
                            ctx2.toast(&trf(
                                "{0}'s windows follow the new settings from the next one that opens.",
                                &[&label],
                            ));
                        }
                    },
                );
            },
        )
    };
    below_title_bar.set(view::starts_below_title_bar(
        window.as_ref(),
        below_title_bar_by_default,
    ));
    below_title_bar.row.set_tooltip_text(Some(&below_tip));
    row.add_row(&below_title_bar.row);
    // For an app whose top bar belongs in the title bar row, such as a browser's tabs. Sent on
    // its own too, so an app the user chose nothing for keeps following DSA's built-in list.
    let contract_tip = tr("For apps with tabs or a toolbar at the top, such as a browser.\nThe app's top bar moves up into the title bar, and dragging its empty space moves the window.\nApplies the next time the app's window opens.");
    let title_bar_contract = {
        let (ctx, page, package, label) = (
            ctx.clone(),
            page.clone(),
            app.package.clone(),
            app.label.clone(),
        );
        Switch::new(
            &tr("Draw in the title bar"),
            &view::first_line(&contract_tip),
            move |on| {
                let (page, package, ctx2) = (page.clone(), package.clone(), ctx.clone());
                let label = label.clone();
                request(
                    &ctx,
                    move |c| c.set_app_title_bar_contract(&package, on),
                    move |r| {
                        page.show_failure(
                            &tr("The apps could not be read or changed"),
                            r.as_ref().err(),
                        );
                        if r.is_ok() {
                            ctx2.toast(&trf(
                                "{0}'s windows follow the new settings from the next one that opens.",
                                &[&label],
                            ));
                        }
                    },
                );
            },
        )
    };
    title_bar_contract.set(view::draws_in_title_bar(
        window.as_ref(),
        title_bar_contract_by_default,
    ));
    title_bar_contract.row.set_tooltip_text(Some(&contract_tip));
    row.add_row(&title_bar_contract.row);
    let choices = view::start_size_choices();
    let size = {
        let (state, save) = (state.clone(), save.clone());
        Combo::new(
            &tr("Window size when it opens"),
            &tr("The size this app's windows open at"),
            move |index| {
                if let Some((_, size)) = view::start_size_choices().get(index as usize) {
                    state.borrow_mut().1 = *size;
                    save();
                }
            },
        )
    };
    let mut labels: Vec<String> = choices.iter().map(|(l, _)| l.clone()).collect();
    let index = match view::start_size_index(window.as_ref()) {
        Some(index) => index,
        None => {
            let (w, h) = start.unwrap_or_default();
            labels.push(format!("{w} × {h}"));
            labels.len() - 1
        }
    };
    size.set(&labels, index as u32);
    row.add_row(&size.row);
    // Auto and System never restart the app; System (forced) is marked while Android cannot do it,
    // and Auto says what it does for the app: System on DSA's built-in list, App otherwise.
    let dpi_choices =
        view::dpi_scaling_choices_for(system_scaled_by_default, system_forced_available);
    // The first line of the explanation under the name, the whole of it as the tool tip.
    let dpi_tip = view::dpi_scaling_subtitle(window.as_ref(), system_forced_available);
    let dpi = {
        let state = state.clone();
        Combo::new(&tr("Scaling"), &view::first_line(&dpi_tip), move |index| {
            if let Some(scaling) = DpiScaling::ALL.get(index as usize) {
                if state.borrow().2 != *scaling {
                    state.borrow_mut().2 = *scaling;
                    save();
                }
            }
        })
    };
    let dpi_labels: Vec<String> = dpi_choices.into_iter().map(|(label, _)| label).collect();
    dpi.set(&dpi_labels, view::dpi_scaling_index(window.as_ref()) as u32);
    dpi.row.set_tooltip_text(Some(&dpi_tip));
    row.add_row(&dpi.row);

    // Where the app's full screen shows: a clear request, and its bars hidden alone.
    let (full_index, immersive_index) = view::full_screen_indexes(window.as_ref());
    let places = Rc::new(RefCell::new((
        FullScreenPlace::ALL[full_index],
        FullScreenPlace::ALL[immersive_index],
    )));
    let save_places = {
        let (ctx, page, package, places) = (
            ctx.clone(),
            page.clone(),
            app.package.clone(),
            places.clone(),
        );
        let label = app.label.clone();
        Rc::new(move || {
            let (fullscreen, immersive) = *places.borrow();
            let (page, package, ctx2) = (page.clone(), package.clone(), ctx.clone());
            let label = label.clone();
            request(
                &ctx,
                move |c| c.set_app_full_screen(&package, fullscreen, immersive),
                move |r| {
                    page.show_failure(
                        &tr("The apps could not be read or changed"),
                        r.as_ref().err(),
                    );
                    if r.is_ok() {
                        ctx2.toast(&trf(
                            "{0}'s windows follow the new settings now.",
                            &[&label],
                        ));
                    }
                },
            );
        })
    };
    // Each list's "Follow the default" says where the choice for every app takes the app.
    let full = {
        let (places, save) = (places.clone(), save_places.clone());
        Combo::new(
            &tr("Full screen request"),
            &tr("Where this app shows a clear full screen request, such as a video player's full screen button. F11 always switches full screen."),
            move |index| {
                if let Some(place) = FullScreenPlace::ALL.get(index as usize) {
                    if places.borrow().0 != *place {
                        places.borrow_mut().0 = *place;
                        save();
                    }
                }
            },
        )
    };
    full.set(&full_screen_labels(defaults.0), full_index as u32);
    row.add_row(&full.row);
    let immersive = {
        let (places, save) = (places.clone(), save_places.clone());
        Combo::new(
            &tr("When only the bars hide"),
            &tr("Where this app shows when it hides its bars without asking for full screen, as a feed of short videos does."),
            move |index| {
                if let Some(place) = FullScreenPlace::ALL.get(index as usize) {
                    if places.borrow().1 != *place {
                        places.borrow_mut().1 = *place;
                        save();
                    }
                }
            },
        )
    };
    immersive.set(&full_screen_labels(defaults.1), immersive_index as u32);
    row.add_row(&immersive.row);
    following.borrow_mut().push((full, immersive));

    // Whether the app runs its ARM code through the translator.
    let arm = view::run_as_arm_view(app);
    let run_as_arm = {
        let (ctx, page, package, label) = (
            ctx.clone(),
            page.clone(),
            app.package.clone(),
            app.label.clone(),
        );
        let reload = reload.clone();
        Switch::new(&tr("Run as ARM"), &arm.subtitle, move |on| {
            switch_abi(&ctx, &page, &package, &label, on, false, reload.clone());
        })
    };
    run_as_arm.set(arm.on);
    run_as_arm.row.set_sensitive(arm.sensitive);
    row.add_row(&run_as_arm.row);

    // How far the app may use root: not at all, asking an administrator each time, or without
    // asking.
    let root = view::root_view(app);
    // Apps that share a user ID are one group for root: the row says so, and with which apps.
    let root_subtitle = match &group_note {
        Some(note) => format!(
            "{}
{note}",
            root.subtitle
        ),
        None => root.subtitle.clone(),
    };
    let root_level = {
        let (ctx, page, package, label) = (
            ctx.clone(),
            page.clone(),
            app.package.clone(),
            app.label.clone(),
        );
        let reload = reload.clone();
        let current = app.root.clone();
        Combo::new(&tr("Root access"), &root_subtitle, move |index| {
            let Some(level) = view::ROOT_LEVELS.get(index as usize) else {
                return;
            };
            if *level == current {
                return;
            }
            let (ctx2, page, label) = (ctx.clone(), page.clone(), label.clone());
            let (package, level) = (package.clone(), level.to_string());
            let reload = reload.clone();
            request(
                &ctx,
                move |c| c.set_app_root(&package, &level),
                move |r| {
                    page.show_failure(
                        &tr("The apps could not be read or changed"),
                        r.as_ref().err(),
                    );
                    if let Ok(outcome) = &r {
                        match view::root_next(&label, outcome) {
                            Ok(toast) => ctx2.toast(&toast),
                            Err(why) => tell(&ctx2, &tr("Not changed"), &why),
                        }
                    }
                    // The list shows the level the service keeps, also after a refusal.
                    if let Some(reload) = reload.borrow().clone() {
                        reload();
                    }
                },
            );
        })
    };
    let mut root_labels = view::root_choices();
    let root_index = match root.index {
        Some(index) => index,
        None => {
            root_labels.push(tr("Not available"));
            root_labels.len() - 1
        }
    };
    root_level.set(&root_labels, root_index as u32);
    root_level.row.set_sensitive(root.sensitive);
    row.add_row(&root_level.row);

    let (uninstall_row, uninstall) = button_row(&tr("Uninstall"), "", &tr("Uninstall"));
    if app.system_app {
        uninstall_row.set_subtitle(&tr(
            "This app is part of Android and cannot be uninstalled.",
        ));
    }
    uninstall.add_css_class("destructive-action");
    uninstall.set_sensitive(!app.system_app);
    row.add_row(&uninstall_row);
    {
        let (ctx, page) = (ctx.clone(), page.clone());
        let (package, label) = (app.package.clone(), app.label.clone());
        uninstall.connect_clicked(move |_| {
            let (ctx2, page, package, label) =
                (ctx.clone(), page.clone(), package.clone(), label.clone());
            let reload = reload.clone();
            confirm(
                &ctx,
                &trf("Uninstall {0}?", &[&label]),
                &trf(
                    "{0} and its data will be removed from Android. This cannot be undone.",
                    &[&label],
                ),
                &tr("Uninstall"),
                true,
                move || {
                    let (ctx3, page, label) = (ctx2.clone(), page.clone(), label.clone());
                    let package = package.clone();
                    let reload = reload.clone();
                    request(
                        &ctx2,
                        move |c| c.uninstall(&package),
                        move |r| {
                            page.show_failure(
                                &tr("The apps could not be read or changed"),
                                r.as_ref().err(),
                            );
                            match r {
                                Ok(outcome) if outcome.done => {
                                    ctx3.toast(&trf("{0} is uninstalled.", &[&label]))
                                }
                                Ok(outcome) => tell(
                                    &ctx3,
                                    &tr("Not uninstalled"),
                                    &trf(
                                        "{0} was not uninstalled: {1} ({2})",
                                        &[
                                            &label,
                                            &view::uninstall_reason(&outcome.status),
                                            &outcome.detail,
                                        ],
                                    ),
                                ),
                                Err(_) => {}
                            }
                            if let Some(reload) = reload.borrow().clone() {
                                reload();
                            }
                        },
                    );
                },
            );
        });
    }
    row
}

/// Installs `package` again with its ARM code (`on`) or its x86_64 code. When Android cannot
/// keep the app's data, the user is asked first, and only then is it erased.
fn switch_abi(
    ctx: &Shared,
    page: &Rc<Page>,
    package: &str,
    label: &str,
    on: bool,
    erase_data: bool,
    reload: Hook,
) {
    let (ctx2, page, package, label) = (
        ctx.clone(),
        page.clone(),
        package.to_string(),
        label.to_string(),
    );
    let asked = package.clone();
    request(
        ctx,
        move |c| c.run_as_arm(&asked, on, erase_data),
        move |r| {
            page.show_failure(
                &tr("The apps could not be read or changed"),
                r.as_ref().err(),
            );
            if let Ok(outcome) = &r {
                match view::run_as_arm_next(&label, on, outcome) {
                    view::RunAsArmNext::Done(toast) => ctx2.toast(&toast),
                    view::RunAsArmNext::ConfirmErase => {
                        // The switch shows how the app runs until the user decides.
                        if let Some(reload) = reload.borrow().clone() {
                            reload();
                        }
                        let (ctx3, page, package, label) =
                            (ctx2.clone(), page.clone(), package.clone(), label.clone());
                        let reload = reload.clone();
                        confirm(
                            &ctx2,
                            &trf("Erase {0}'s data?", &[&label]),
                            &trf(
                                "Android cannot change how {0} runs and keep its data.\n\nInstalling it again erases its data: sign-ins, settings and files it keeps for itself.",
                                &[&label],
                            ),
                            &tr("Erase and install again"),
                            true,
                            move || {
                                switch_abi(&ctx3, &page, &package, &label, on, true, reload.clone())
                            },
                        );
                        return;
                    }
                    view::RunAsArmNext::Refused(why) => {
                        tell(&ctx2, &tr("Not installed again"), &why)
                    }
                }
            }
            if let Some(reload) = reload.borrow().clone() {
                reload();
            }
        },
    );
}

/// The apps that keep running with no window, with their media, and stopping them.
pub fn background(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    let intro = group(
        &tr("Apps"),
        Some(&tr("These Android apps keep running after their windows close, to play music, download files, keep a VPN on or do other work.\nEach also has an indicator in the top bar.\nStopping an app ends what it is doing and frees the memory it used.")),
    );
    let refresh = icon_button("view-refresh-symbolic", &tr("Refresh"));
    intro.set_header_suffix(Some(&refresh));
    let rows = Rows::new(intro);
    page.add(&rows.group);

    let stopping = group(&tr("Stopping apps"), None);
    let ask = {
        let (ctx, page) = (ctx.clone(), page.clone());
        Switch::new(
            &tr("Ask before stopping an app from its indicator"),
            &tr("Turn this back on if you chose not to be asked again."),
            move |on| {
                let page = page.clone();
                request(
                    &ctx,
                    move |c| c.switch("stop-without-asking", !on),
                    move |r| {
                        page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    },
                );
            },
        )
    };
    stopping.add(&ask.row);
    page.add(&stopping);

    let reload: Hook = Rc::default();
    {
        let (ctx, page, rows, slot) = (ctx.clone(), page.clone(), rows.clone(), reload.clone());
        *reload.borrow_mut() = Some(Rc::new(move || {
            let (ctx2, page, rows, slot) = (ctx.clone(), page.clone(), rows.clone(), slot.clone());
            request(
                &ctx,
                |c| c.background(),
                move |r| {
                    page.show_failure(
                        &tr("The apps that run in the background could not be read or changed"),
                        r.as_ref().err(),
                    );
                    rows.clear();
                    let Ok(list) = r else { return };
                    if list.apps.is_empty() {
                        rows.note(&tr("No app runs in the background."));
                    }
                    for app in &list.apps {
                        let media = list.media.iter().find(|m| m.package == app.package);
                        let detail = match media {
                            Some(m) if m.playback == "playing" => {
                                trf("Playing {0}", &[&media_title(&m.title, &m.artist)])
                            }
                            Some(m) => trf("Paused: {0}", &[&media_title(&m.title, &m.artist)]),
                            None => [app.title.as_str(), app.text.as_str()]
                                .into_iter()
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join(" · "),
                        };
                        let row = action_row(&app.label, &detail);
                        row.add_prefix(&png_image(&app.icon_png, "application-x-executable", 32));
                        let open = item_button(&tr("Open"), &app.label);
                        let stop = item_button(&tr("Stop"), &app.label);
                        stop.add_css_class("destructive-action");
                        row.add_suffix(&open);
                        row.add_suffix(&stop);
                        let run = |action: &'static str| {
                            let (ctx, page, package) =
                                (ctx2.clone(), page.clone(), app.package.clone());
                            let (label, slot) = (app.label.clone(), slot.clone());
                            move |_: &gtk::Button| {
                                let (ctx3, page, label) =
                                    (ctx.clone(), page.clone(), label.clone());
                                let package = package.clone();
                                let slot = slot.clone();
                                request(
                                    &ctx,
                                    move |c| match action {
                                        "open" => c.open_background(&package),
                                        _ => c.stop_background(&package),
                                    },
                                    move |r| {
                                        page.show_failure(
                                        &tr("The apps that run in the background could not be read or changed"),
                                        r.as_ref().err(),
                                    );
                                        if r.is_ok() && action == "stop" {
                                            ctx3.toast(&trf("{0} was stopped.", &[&label]));
                                        }
                                        if let Some(reload) = slot.borrow().clone() {
                                            reload();
                                        }
                                    },
                                );
                            }
                        };
                        open.connect_clicked(run("open"));
                        stop.connect_clicked(run("stop"));
                        rows.add(&row);
                    }
                },
            );
        }));
    }
    {
        let ask = ask.clone();
        let page = page.clone();
        request(
            ctx,
            |c| c.settings(),
            move |r| {
                page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                if let Ok(settings) = r {
                    ask.set(!settings.stop_without_asking);
                }
            },
        );
    }
    let reload_now = reload.borrow().clone();
    if let Some(reload_now) = reload_now {
        let again = reload_now.clone();
        refresh.connect_clicked(move |_| again());
        reload_now();
    }
    page.root.clone().upcast()
}

fn media_title(title: &str, artist: &str) -> String {
    if artist.is_empty() {
        title.to_string()
    } else {
        format!("{title} · {artist}")
    }
}

/// A widget's preview, else its app's icon (which the compositor keeps in the icon theme
/// beside the app's launcher entry), else a generic one.
fn offer_image(offer: &crate::model::WidgetOffer) -> gtk::Image {
    if !offer.preview_png.is_empty() {
        return png_image(&offer.preview_png, "view-grid-symbolic", 48);
    }
    let icon = crate::model::app_icon_name(&offer.package);
    let themed = gtk::gdk::Display::default()
        .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(&icon));
    png_image(&[], if themed { &icon } else { "view-grid-symbolic" }, 48)
}

/// The widgets on the desktop and the ones the apps offer. While the page is shown it watches
/// the placed widgets, so one placed, moved, resized or removed elsewhere (its own menu on the
/// desktop, `dsa`) shows here at once.
pub fn widgets(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    let placed = group(
        &tr("On your desktop"),
        Some(&tr("Place the widgets your Android apps offer on your desktop. Each widget gets a window of its own, below your other windows.\nPress and hold a widget to edit it: drag it to move it, and drag its handles to resize it.\nRight-click a widget for its settings, its sizes and Remove. Android starts when you open this page.")),
    );
    let refresh = icon_button("view-refresh-symbolic", &tr("Refresh"));
    placed.set_header_suffix(Some(&refresh));
    let placed = Rows::new(placed);
    page.add(&placed.group);
    let offers = Rows::new(group(&tr("Widgets your apps offer"), None));
    page.add(&offers.group);
    // Opened by a widget's Create widget stack: the widget chosen joins its stack, until one
    // does or the user cancels.
    let stack_banner = adw::Banner::builder()
        .title(tr(
            "Choose a widget to add to the stack. It takes the stack's size.",
        ))
        .button_label(tr("Cancel"))
        .revealed(ctx.stack_with.get() > 0)
        .build();
    {
        let ctx = ctx.clone();
        stack_banner.connect_button_clicked(move |banner| {
            ctx.stack_with.set(0);
            banner.set_revealed(false);
        });
    }
    page.root.prepend(&stack_banner);

    let reload: Hook = Rc::default();
    {
        let (ctx, page, slot) = (ctx.clone(), page.clone(), reload.clone());
        let (placed, offers) = (placed.clone(), offers.clone());
        let stack_banner = stack_banner.clone();
        *reload.borrow_mut() = Some(Rc::new(move || {
            let (ctx2, page, slot) = (ctx.clone(), page.clone(), slot.clone());
            let (placed, offers) = (placed.clone(), offers.clone());
            let stack_banner = stack_banner.clone();
            request(
                &ctx,
                |c| c.widgets(),
                move |r| {
                    let failed = &tr("Widgets could not be read or changed");
                    page.show_failure(failed, r.as_ref().err());
                    placed.clear();
                    offers.clear();
                    let Ok(list) = r else { return };
                    if list.placed.is_empty() {
                        placed.note(&tr("No widget is on your desktop yet."));
                    }
                    if list.offers.is_empty() {
                        offers.note(&tr("No app in Android offers a widget."));
                    }
                    let after = {
                        let (ctx, page, slot) = (ctx2.clone(), page.clone(), slot.clone());
                        move |done: String| {
                            let (ctx, page, slot) = (ctx.clone(), page.clone(), slot.clone());
                            move |r: Result<(), crate::api::Failure>| {
                                page.show_failure(
                                    &tr("Widgets could not be read or changed"),
                                    r.as_ref().err(),
                                );
                                if r.is_ok() {
                                    ctx.toast(&done);
                                }
                                if let Some(reload) = slot.borrow().clone() {
                                    reload();
                                }
                            }
                        }
                    };
                    for widget in &list.placed {
                        let detail = trf(
                            "At {0}, {1}, {2} × {3}",
                            &[
                                &widget.x.to_string(),
                                &widget.y.to_string(),
                                &widget.width_dp.to_string(),
                                &widget.height_dp.to_string(),
                            ],
                        );
                        let row = action_row(&widget.label, &format!("{} · {detail}", widget.app));
                        let remove = item_button(&tr("Remove"), &widget.label);
                        row.add_suffix(&remove);
                        let (ctx, id) = (ctx2.clone(), widget.id);
                        let done = trf("{0} was removed from your desktop.", &[&widget.label]);
                        let after = after.clone();
                        remove.connect_clicked(move |_| {
                            request(&ctx, move |c| c.remove_widget(id), after(done.clone()));
                        });
                        placed.add(&row);
                    }
                    for offer in &list.offers {
                        let mut detail = vec![
                            offer.app.clone(),
                            trf(
                                "{0} × {1}",
                                &[&offer.width_dp.to_string(), &offer.height_dp.to_string()],
                            ),
                        ];
                        if offer.needs_configuration {
                            detail.push(tr("asks you to set it up"));
                        }
                        let row = action_row(&offer.label, &detail.join(" · "));
                        row.add_prefix(&offer_image(offer));
                        let label = if ctx2.stack_with.get() > 0 {
                            tr("Add to stack")
                        } else {
                            tr("Add to desktop")
                        };
                        let add = item_button(&label, &offer.label);
                        row.add_suffix(&add);
                        let (ctx, provider) = (ctx2.clone(), offer.provider.clone());
                        let done = trf("{0} is on your desktop.", &[&offer.label]);
                        let stacked = trf("{0} was added to the widget stack.", &[&offer.label]);
                        let after = after.clone();
                        let stack_banner = stack_banner.clone();
                        add.connect_clicked(move |_| {
                            let provider = provider.clone();
                            let stack_with = ctx.stack_with.get();
                            if stack_with <= 0 {
                                request(
                                    &ctx,
                                    move |c| c.add_widget(&provider).map(|_| ()),
                                    after(done.clone()),
                                );
                                return;
                            }
                            // One widget joins per Create widget stack; one the stack refuses
                            // leaves the page the picker, so another can be chosen.
                            let then = after(stacked.clone());
                            let (ctx2, banner) = (ctx.clone(), stack_banner.clone());
                            request(
                                &ctx,
                                move |c| c.add_widget_to_stack(&provider, stack_with).map(|_| ()),
                                move |r| {
                                    if r.is_ok() {
                                        ctx2.stack_with.set(0);
                                        banner.set_revealed(false);
                                    }
                                    then(r);
                                },
                            );
                        });
                        offers.add(&row);
                    }
                },
            );
        }));
    }
    let reload_now = reload.borrow().clone();
    if let Some(reload_now) = reload_now {
        let again = reload_now.clone();
        refresh.connect_clicked(move |_| again());
        reload_now();
    }
    watch_widgets(&page.root, reload);
    page.root.clone().upcast()
}

/// The watch of the placed widgets while `root` is shown: each change reported reads the page
/// again as it comes (a worker waits for the next line). A watch that ends, as it does when
/// Android stops, starts again when the service's watch of the status says a status (the
/// service listens again, or Android's state changed), not on a timer.
fn watch_widgets(root: &gtk::Box, reload: Hook) {
    let watching: Rc<RefCell<Option<std::process::Child>>> = Rc::default();
    // Each watch has its own number; a page left or a watch replaced ends the old one's lines.
    let current = Rc::new(Cell::new(0u64));
    // A watch ended on its own and waits for the next status.
    let waiting = Rc::new(Cell::new(false));
    let start: Rc<dyn Fn()> = {
        let (watching, current, waiting) = (watching.clone(), current.clone(), waiting.clone());
        Rc::new(move || {
            if watching.borrow().is_some() {
                return;
            }
            waiting.set(false);
            let args: Vec<String> = crate::model::WIDGETS_WATCH
                .iter()
                .map(|arg| arg.to_string())
                .collect();
            let number = current.get().wrapping_add(1);
            current.set(number);
            let reload = reload.clone();
            let (still, ended_current) = (current.clone(), current.clone());
            let (ended_watching, ended_waiting) = (watching.clone(), waiting.clone());
            let sink = line_sink(
                move |batch| {
                    if still.get() != number {
                        return false;
                    }
                    // The first line lists the widgets the page has just read.
                    let changed = batch.iter().any(|line| {
                        matches!(
                            line.as_ref()
                                .ok()
                                .and_then(|line| crate::model::WidgetChange::read(line)),
                            Some(
                                crate::model::WidgetChange::Placed(_)
                                    | crate::model::WidgetChange::Removed(_)
                            )
                        )
                    });
                    if changed {
                        if let Some(reload) = reload.borrow().clone() {
                            reload();
                        }
                    }
                    true
                },
                move || {
                    if ended_current.get() == number {
                        if let Some(mut child) = ended_watching.borrow_mut().take() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        // Watched again at the next status.
                        ended_waiting.set(true);
                    }
                },
            );
            // A watch that cannot start ends its sink at once, which marks it waiting.
            if let Ok(child) = crate::api::spawn_lines(&args, sink) {
                *watching.borrow_mut() = Some(child);
            }
        })
    };
    let stop = {
        let (watching, current, waiting) = (watching.clone(), current.clone(), waiting.clone());
        move || {
            current.set(current.get().wrapping_add(1));
            waiting.set(false);
            if let Some(mut child) = watching.borrow_mut().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    };
    {
        let start = start.clone();
        root.connect_map(move |_| start());
    }
    root.connect_unmap(move |_| stop());
    let shown = root.downgrade();
    follow_status(root, move |news| {
        if matches!(news, News::Status(_))
            && waiting.get()
            && shown.upgrade().is_some_and(|root| root.is_mapped())
        {
            start();
        }
    });
}
