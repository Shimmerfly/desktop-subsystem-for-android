//! The pages about Android itself: General, Memory, Display and GPU, Android version,
//! Updates and About.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;

use super::common::*;
use crate::i18n::{tr, trf};
use crate::model::{AndroidVersion, Settings, Status};
use crate::view;
use dsa_host_core::start_button::{StartAction, StartButton};

/// Start and stop, the state and its last error, freezing now, and the log folders.
pub fn general(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());

    let state = group(
        &tr("State"),
        Some(&tr("Desktop Subsystem for Android™ runs Android's kernel as a program of this computer and shows each app in its own window.")),
    );
    let (state_row, state_label) = value_row(&tr("Android"), "");
    let start = button(&tr("Start"));
    start.add_css_class("suggested-action");
    let stop = button(&tr("Stop"));
    // Turns while a start, a restart or a stop runs, and the first button is locked.
    let progress = gtk::Spinner::new();
    progress.set_visible(false);
    progress.update_property(&[gtk::accessible::Property::Label(&tr("State"))]);
    state_row.add_suffix(&progress);
    state_row.add_suffix(&start);
    state_row.add_suffix(&stop);
    state.add(&state_row);
    let (problem_row, problem_label) = value_row(&tr("Android is not ready"), "");
    let (reason_row, reason_label) = value_row(&tr("Last stopped"), "");
    let (notice_row, notice_label) = value_row(&tr("Update"), "");
    for row in [&problem_row, &reason_row, &notice_row] {
        row.set_visible(false);
        state.add(row);
    }
    page.add(&state);

    // The user's own setting, kept by the service; the panel icon changes the same one.
    let sign_in = group(&tr("Sign-in"), None);
    let start_at_sign_in = {
        let (ctx, page) = (ctx.clone(), page.clone());
        Switch::new(
            &tr("Start Android at sign-in"),
            &tr("Starts Android in the background when you sign in, so apps open without waiting. Off, Android starts when you open an app or press Start. Notifications and widgets only run after Android starts."),
            move |on| {
                let page = page.clone();
                request(
                    &ctx,
                    move |c| c.switch("start-at-sign-in", on),
                    move |r| {
                        page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    },
                );
            },
        )
    };
    sign_in.add(&start_at_sign_in.row);
    {
        let start_at_sign_in = start_at_sign_in.clone();
        request(
            ctx,
            |c| c.settings(),
            move |r| {
                if let Ok(settings) = r {
                    start_at_sign_in.set(settings.start_at_sign_in);
                }
            },
        );
    }
    page.add(&sign_in);

    let more = group(&tr("More"), None);
    let (freeze_row, freeze) = button_row(
        &tr("Freeze Android now"),
        &tr("Stops every process in Android until you open one of its windows again. Notifications, alarms and widgets stop with it."),
        &tr("Freeze"),
    );
    more.add(&freeze_row);
    let logs = link_row(
        &tr("Open my log folder"),
        &tr("The logs of the window manager and the app windows, for reporting a problem."),
    );
    more.add(&logs);
    let service_logs = link_row(
        &tr("Open the service's log folder (administrators)"),
        &tr("The logs of the DSA service and of Android itself."),
    );
    more.add(&service_logs);
    let first_setup = link_row(
        &tr("Go through the first setup again"),
        &tr("Choose Google services, stores, the ARM translator and shared folders again. It starts from what you have now."),
    );
    more.add(&first_setup);
    {
        let ctx = ctx.clone();
        first_setup.connect_activated(move |_| super::guide::show(&ctx));
    }
    let (refresh_row, refresh) = button_row(
        &tr("Refresh"),
        &tr("Ask the DSA service for the state again."),
        &tr("Refresh"),
    );
    more.add(&refresh_row);
    page.add(&more);

    let log_dir: Rc<RefCell<Option<String>>> = Rc::default();
    // Whether the page has shown the state once: what it shows when it opens is read with the
    // page, and only what appears or changes later is told to a screen reader.
    let filled = Rc::new(std::cell::Cell::new(false));
    // What the first button is doing, if anything: core keeps it locked with that label
    // while the state passes through stopping and starting.
    let action: Rc<std::cell::Cell<Option<StartAction>>> = Rc::default();
    // The button core chose for the state last shown, so a press knows whether to ask first.
    let shown_button: Rc<std::cell::Cell<Option<StartButton>>> = Rc::default();
    let show_button = {
        let (start, progress, shown_button) =
            (start.clone(), progress.clone(), shown_button.clone());
        Rc::new(move |button: Option<StartButton>| {
            shown_button.set(button);
            start.set_label(&view::start_button_text(button));
            start.set_sensitive(button.is_some_and(|b| b.enabled()));
            let turning = button.is_some_and(|b| b.in_progress());
            progress.set_visible(turning);
            progress.set_spinning(turning);
        })
    };
    let show: Rc<dyn Fn(Result<Status, crate::api::Failure>)> = {
        let page = page.clone();
        let (stop, freeze) = (stop.clone(), freeze.clone());
        let (action, show_button) = (action.clone(), show_button.clone());
        Rc::new(move |result: Result<Status, crate::api::Failure>| {
            let status = result.as_ref().ok();
            page.show_failure(&tr("Something went wrong"), result.as_ref().err());
            let controls = view::controls(status);
            show_button(view::start_button(status, action.get()));
            stop.set_sensitive(controls.can_stop);
            freeze.set_sensitive(controls.can_freeze);
            state_label.set_label(&view::state_text(
                status
                    .map(|s| s.state)
                    .unwrap_or(crate::model::State::Unknown),
            ));
            for (row, label, value) in [
                (
                    &problem_row,
                    &problem_label,
                    status.and_then(|s| s.problem.clone()),
                ),
                (
                    &reason_row,
                    &reason_label,
                    status.and_then(|s| {
                        s.last_reason
                            .as_deref()
                            .map(|reason| view::last_reason_text(reason, view::session_language()))
                    }),
                ),
                (
                    &notice_row,
                    &notice_label,
                    status.and_then(|s| s.update_notice.clone()),
                ),
            ] {
                let text = value.as_deref().unwrap_or_default();
                let appeared =
                    !text.is_empty() && (!row.is_visible() || label.label().as_str() != text);
                if appeared && filled.get() {
                    announce(row, &format!("{}: {text}", row.title_text()), false);
                }
                row.set_visible(value.is_some());
                label.set_label(text);
            }
            filled.set(true);
        })
    };
    // The state as the service's watch says it, at once and at each change; nothing is asked
    // on a timer.
    {
        let show = show.clone();
        follow_status(&page.root, move |news| match news {
            News::Status(status) => show(Ok(status.clone())),
            News::Unreachable => show(Err(crate::api::Failure::new(
                crate::api::Problem::ServiceUnreachable,
                "cannot reach the DSA service", // not translated: the detail is the client's English
            ))),
            _ => {}
        });
    }
    let busy = {
        let (start, stop, freeze) = (start.clone(), stop.clone(), freeze.clone());
        move || {
            start.set_sensitive(false);
            stop.set_sensitive(false);
            freeze.set_sensitive(false);
        }
    };
    let refresh_now = {
        let (ctx, show, log_dir) = (ctx.clone(), show.clone(), log_dir.clone());
        Rc::new(move || {
            let show = show.clone();
            request(&ctx, |c| c.status(), move |r| show(r));
            let log_dir = log_dir.clone();
            request(
                &ctx,
                |c| c.settings(),
                move |r: Result<Settings, _>| {
                    *log_dir.borrow_mut() = r.ok().and_then(|s| s.log_dir);
                },
            );
        })
    };
    {
        let (ctx, show, busy) = (ctx.clone(), show.clone(), busy.clone());
        let (action, shown_button, show_button) =
            (action.clone(), shown_button.clone(), show_button.clone());
        start.connect_clicked(move |_| {
            let restart = match shown_button.get() {
                Some(StartButton::Start) => false,
                Some(StartButton::Restart) => true,
                _ => return,
            };
            let run = {
                let (ctx, show, busy) = (ctx.clone(), show.clone(), busy.clone());
                let (action, show_button) = (action.clone(), show_button.clone());
                move || {
                    let what = if restart {
                        StartAction::Restart
                    } else {
                        StartAction::Start
                    };
                    action.set(Some(what));
                    busy();
                    show_button(view::start_button(None, Some(what)));
                    let (show, action) = (show.clone(), action.clone());
                    let done = move |r: Result<Status, crate::api::Failure>| {
                        action.set(None);
                        show(r)
                    };
                    if restart {
                        request(&ctx, |c| c.restart(), done);
                    } else {
                        request(&ctx, |c| c.start(), done);
                    }
                }
            };
            if restart {
                // A restart closes every app window, so the user agrees first.
                confirm(
                    &ctx,
                    &tr("Restart Android now?"),
                    &tr("Android stops and starts again.\n\nIts app windows close. Open the apps again once it has started."),
                    &tr("Restart"),
                    false,
                    run,
                );
            } else {
                run();
            }
        });
    }
    {
        let (ctx, show, busy) = (ctx.clone(), show.clone(), busy.clone());
        stop.connect_clicked(move |_| {
            busy();
            let show = show.clone();
            request(&ctx, |c| c.stop(), move |r| show(r));
        });
    }
    {
        let (ctx, show) = (ctx.clone(), show.clone());
        freeze.connect_clicked(move |_| {
            busy();
            let show = show.clone();
            request(&ctx, |c| c.freeze(), move |r| show(r));
        });
    }
    {
        let ctx = ctx.clone();
        logs.connect_activated(move |_| open_folder(&ctx, &view::user_log_folder()));
    }
    {
        let ctx = ctx.clone();
        service_logs.connect_activated(move |_| {
            open_folder(&ctx, &view::service_log_folder(log_dir.borrow().as_deref()))
        });
    }
    {
        let refresh_now = refresh_now.clone();
        refresh.connect_clicked(move |_| refresh_now());
    }
    refresh_now();
    page.root.clone().upcast()
}

/// What Android and DSA hold of this computer's memory, each page once, and the memory limit.
pub fn memory(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());

    let totals = group("", None);
    let refresh = icon_button("view-refresh-symbolic", &tr("Refresh"));
    totals.set_header_suffix(Some(&refresh));
    let (total_row, total_label) = value_row(&tr("In use by Android and DSA"), "");
    // What the total is made of stands under it.
    let split_label = gtk::Label::builder().wrap(true).xalign(1.0).build();
    split_label.add_css_class("dim-label");
    split_label.add_css_class("caption");
    total_row.remove(&total_label);
    let total = gtk::Box::new(gtk::Orientation::Vertical, 0);
    total.set_valign(gtk::Align::Center);
    total.append(&total_label);
    total.append(&split_label);
    total_row.add_suffix(&total);
    totals.add(&total_row);
    let meaning = action_row(&tr("Private is what each process has alone. Shared is what several processes use together; a list of processes leaves it out or counts it for each."), "");
    meaning.add_css_class("dim-label");
    totals.add(&meaning);
    let stopped = action_row(
        &tr("Android is not running, so it takes no memory on this computer."),
        "",
    );
    stopped.add_css_class("dim-label");
    stopped.set_visible(false);
    totals.add(&stopped);
    page.add(&totals);

    let parts: Rc<Vec<Rc<MemoryPartView>>> = Rc::new(
        ["apps", "system", "kernel", "programs"]
            .into_iter()
            .map(MemoryPartView::new)
            .collect(),
    );
    for part in parts.iter() {
        page.add(&part.rows.group);
    }

    let limit_group = group("", None);
    let current_limit = Rc::new(std::cell::Cell::new(0u32));
    let limit = {
        let (ctx, page, current_limit) = (ctx.clone(), page.clone(), current_limit.clone());
        Combo::new(
            &tr("Memory limit"),
            &tr("The most memory Android may use, if you want to set one. Nothing is reserved: Android takes only what it needs and gives the rest back. Applies from the next start of Android."),
            move |index| {
                let choices = view::memory_limit_choices(current_limit.get());
                let Some((_, mb)) = choices.get(index as usize).cloned() else {
                    return;
                };
                let page = page.clone();
                let current_limit = current_limit.clone();
                request(&ctx, move |c| c.set_memory_limit(mb), move |r| {
                    page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    if let Ok(settings) = r {
                        current_limit.set(settings.memory_limit_mb);
                    }
                });
            },
        )
    };
    limit_group.add(&limit.row);
    page.add(&limit_group);

    // What the page shows of one report, or why it has none.
    let show: Rc<dyn Fn(Result<crate::model::Memory, crate::api::Failure>)> = {
        let (page, parts) = (page.clone(), parts.clone());
        Rc::new(
            move |r: Result<crate::model::Memory, crate::api::Failure>| {
                page.show_failure(&tr("The memory could not be measured"), r.as_ref().err());
                let Ok(memory) = r else {
                    total_label.set_label("");
                    split_label.set_label("");
                    stopped.set_visible(false);
                    for part in parts.iter() {
                        part.update(None);
                    }
                    return;
                };
                total_label.set_label(&view::size_kb(memory.total_kb));
                split_label.set_label(&view::memory_split(&memory));
                stopped.set_visible(!view::android_running(&memory));
                for part in parts.iter() {
                    part.update(memory.parts.iter().find(|p| p.part == part.part));
                }
            },
        )
    };
    // Refresh reads it once, asking Android for a new report; one read at a time.
    let asking = Rc::new(std::cell::Cell::new(false));
    let read_memory: Rc<dyn Fn()> = {
        let (ctx, show) = (ctx.clone(), show.clone());
        Rc::new(move || {
            if asking.replace(true) {
                return;
            }
            let (asking, show) = (asking.clone(), show.clone());
            request(
                &ctx,
                |c| c.memory(),
                move |r| {
                    asking.set(false);
                    show(r);
                },
            );
        })
    };
    let read_limit = {
        let ctx = ctx.clone();
        Rc::new(move || {
            let limit = limit.clone();
            let current_limit = current_limit.clone();
            request(
                &ctx,
                |c| c.settings(),
                move |r| {
                    if let Ok(settings) = r {
                        current_limit.set(settings.memory_limit_mb);
                        let choices = view::memory_limit_choices(settings.memory_limit_mb);
                        let index = choices
                            .iter()
                            .position(|(_, mb)| *mb == settings.memory_limit_mb)
                            .unwrap_or(0);
                        let labels: Vec<String> = choices.into_iter().map(|(l, _)| l).collect();
                        limit.set(&labels, index as u32);
                    }
                },
            );
        })
    };
    {
        let (read_memory, read_limit) = (read_memory.clone(), read_limit.clone());
        refresh.connect_clicked(move |_| {
            read_memory();
            read_limit();
        });
    }
    // The numbers are live while the page is seen: one `dsa memory --watch` says the report at
    // once and again at each change the service tells of, and reads the host processes'
    // working sets, which nothing tells, once a second. It ends the moment the page is left or
    // its window is minimised or hidden. The memory limit is read once, when the page is made,
    // and again with Refresh.
    {
        let show = show.clone();
        live(
            &page.root,
            Rc::new(move || {
                let show = show.clone();
                let sink = line_sink(
                    move |batch| {
                        // Only the last report of a batch is shown; it is the newest.
                        let last = batch
                            .into_iter()
                            .filter_map(|item| match item {
                                Ok(line) => crate::model::Memory::from_watch_line(&line),
                                Err(failure) => Some(Err(failure)),
                            })
                            .next_back();
                        if let Some(memory) = last {
                            show(memory);
                        }
                        true
                    },
                    || {},
                );
                crate::api::spawn_lines(&["memory".to_string(), "--watch".to_string()], sink).ok()
            }),
        );
    }
    read_limit();
    page.root.clone().upcast()
}

/// A part of the memory on the page: its sum, its largest rows, and the others once the user asks
/// for them.
struct MemoryPartView {
    part: &'static str,
    rows: Rc<Rows>,
    size: gtk::Label,
    more: gtk::Button,
    open: std::cell::Cell<bool>,
    all: RefCell<Vec<view::MemoryRow>>,
}

impl MemoryPartView {
    fn new(part: &'static str) -> Rc<MemoryPartView> {
        let group = group(&view::memory_part_title(part), None);
        let suffix = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let more = button("");
        more.add_css_class("flat");
        let size = gtk::Label::new(None);
        suffix.append(&more);
        suffix.append(&size);
        group.set_header_suffix(Some(&suffix));
        group.set_visible(false);
        let view = Rc::new(MemoryPartView {
            part,
            rows: Rows::new(group),
            size,
            more,
            open: std::cell::Cell::new(false),
            all: RefCell::new(Vec::new()),
        });
        let weak = Rc::downgrade(&view);
        view.more.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.open.set(!view.open.get());
                view.show();
            }
        });
        view
    }

    fn update(&self, part: Option<&crate::model::MemoryPart>) {
        let rows = part.map(view::memory_rows).unwrap_or_default();
        self.size
            .set_label(&part.map_or(String::new(), |part| view::size_kb(part.size_kb)));
        if *self.all.borrow() == rows {
            return;
        }
        self.all.replace(rows);
        self.show();
    }

    fn show(&self) {
        let all = self.all.borrow();
        self.rows.group.set_visible(!all.is_empty());
        let shown = if self.open.get() {
            all.len()
        } else {
            view::LARGEST_ROWS
        };
        self.rows.clear();
        for row in all.iter().take(shown) {
            self.rows.add(&memory_row(row, self.part == "apps"));
        }
        self.more.set_visible(all.len() > view::LARGEST_ROWS);
        self.more.set_label(&if self.open.get() {
            tr("Show fewer")
        } else {
            let left = all.len().saturating_sub(view::LARGEST_ROWS);
            trf("Show {0} more", &[&left.to_string()])
        });
    }
}

/// A row of the memory page. An app shows its icon, which the compositor keeps in the desktop's
/// icon theme.
fn memory_row(row: &view::MemoryRow, app: bool) -> adw::ActionRow {
    let (action, _) = value_row(&row.label, &row.size);
    if !row.detail.is_empty() {
        action.set_subtitle_words(&row.detail);
    }
    if app {
        let icon = crate::model::app_icon_name(&row.package);
        let themed = gtk::gdk::Display::default()
            .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(&icon));
        let fallback = "application-x-executable";
        action.add_prefix(&png_image(&[], if themed { &icon } else { fallback }, 32));
    }
    action
}

/// The render GPU and restarting the window manager.
pub fn display(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    let gpu = group(&tr("Render GPU"), None);
    let setting = Rc::new(RefCell::new(String::new()));
    let combo = {
        let (ctx, page, setting) = (ctx.clone(), page.clone(), setting.clone());
        Combo::new(
            &tr("Render GPU"),
            &tr("The GPU that draws Android apps. The default, the primary monitor's GPU, keeps frames on one GPU and lets a laptop's discrete GPU sleep."),
            move |index| {
                let choices = view::render_gpu_choices();
                let value = match choices.get(index as usize) {
                    Some((value, _)) => value.to_string(),
                    None => setting.borrow().clone(),
                };
                let page = page.clone();
                let ctx2 = ctx.clone();
                request(&ctx, move |c| c.set("render-gpu", &value), move |r| {
                    page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    if r.is_ok() {
                        ctx2.toast(&tr("A new render GPU takes effect when the window manager starts again: at the next sign-in, or when you restart it below."));
                    }
                });
            },
        )
    };
    gpu.add(&combo.row);
    let (display_row, display_label) = value_row(&tr("GPU of the primary monitor"), "");
    display_row.set_subtitle_words(&tr("What the default choice renders on now."));
    gpu.add(&display_row);
    page.add(&gpu);

    let wm = group("", None);
    let (restart_row, restart) = button_row(
        &tr("Restart the window manager"),
        &tr("Open Android app windows close and come back."),
        &tr("Restart"),
    );
    wm.add(&restart_row);
    page.add(&wm);
    {
        let ctx = ctx.clone();
        restart.connect_clicked(move |_| {
            let ctx2 = ctx.clone();
            confirm(
                &ctx,
                &tr("Restart the window manager?"),
                &tr("The windows of Android apps close for a moment. Android and its apps keep running."),
                &tr("Restart"),
                false,
                move || {
                    if let Err(why) = start_program(&view::restart_window_manager_command()) {
                        tell(&ctx2, &tr("The window manager could not be restarted"), &why);
                    }
                },
            );
        });
    }

    {
        let page = page.clone();
        request(
            ctx,
            |c| c.settings(),
            move |r| {
                page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                if let Ok(settings) = r {
                    let mut labels: Vec<String> = view::render_gpu_choices()
                        .into_iter()
                        .map(|(_, l)| l)
                        .collect();
                    let index = view::render_gpu_index(&settings.render_gpu);
                    if index == labels.len() {
                        labels.push(settings.render_gpu.clone());
                    }
                    *setting.borrow_mut() = settings.render_gpu;
                    combo.set(&labels, index as u32);
                }
            },
        );
    }
    request(
        ctx,
        |c| c.gpus(),
        move |r| {
            let name = r
                .ok()
                .and_then(|gpus| gpus.into_iter().find(|(_, primary)| *primary))
                .map(|(name, _)| name)
                .unwrap_or_else(|| tr("Chosen by the window manager when it starts"));
            display_label.set_label(&name);
        },
    );
    page.root.clone().upcast()
}

/// The Android part of the Updates page: the version that runs, the version it follows, where
/// its image update stands (with the download's progress and a check now), and the supported
/// versions to choose from. `image` is the automatic image updates group, shown between them.
fn android_groups(ctx: &Shared, page: &Rc<Page>, image: &adw::PreferencesGroup) {
    let page = page.clone();
    let running = group(&tr("Android"), None);
    let (version_row, version_label) = value_row(&tr("Android"), "");
    let (build_row, build_label) = value_row(&tr("Build"), "");
    let (patch_row, patch_label) = value_row(&tr("Security patch level"), "");
    let (follows_row, follows_label) = value_row(&tr("Version it follows"), "");
    for row in [&version_row, &build_row, &patch_row, &follows_row] {
        running.add(row);
    }
    let update_row = action_row(&tr("Android update"), "");
    update_row.set_subtitle_lines(0);
    let progress = gtk::ProgressBar::builder()
        .valign(gtk::Align::Center)
        .width_request(120)
        .visible(false)
        .build();
    accessible_name(&progress, &tr("Android update"));
    update_row.add_suffix(&progress);
    // Shown while a downloaded image waits for this user's Android to restart.
    let restart = button(&tr("Restart now"));
    restart.add_css_class("suggested-action");
    restart.set_visible(false);
    update_row.add_suffix(&restart);
    let restart_button = restart.clone();
    let check = button(&tr("Check now"));
    // The image is every user's, so checking asks for an administrator; a screen reader says
    // so with the button, as the group's description does on screen.
    needs_administrator(&check, "");
    update_row.add_suffix(&check);
    running.add(&update_row);
    // The user's own switch: restarting into a downloaded image by itself.
    let auto_restart = {
        let (ctx, page) = (ctx.clone(), page.clone());
        Switch::new(
            &tr("Restart Android into updates by itself"),
            &tr("On by default. With no app window open, Android restarts into a downloaded update at once. With windows open, DSA asks first or waits until you close them. Off, an update is used the next time you start Android."),
            move |on| {
                let page = page.clone();
                request(
                    &ctx,
                    move |c| c.switch("image-auto-restart", on),
                    move |r| {
                        page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    },
                );
            },
        )
    };
    running.add(&auto_restart.row);
    {
        let auto_restart = auto_restart.clone();
        request(
            ctx,
            |c| c.settings(),
            move |r| {
                if let Ok(settings) = r {
                    auto_restart.set(settings.image_auto_restart);
                }
            },
        );
    }
    page.add(&running);
    page.add(image);

    let choose = group(
        &tr("Android version"),
        Some(&tr("Every user of this computer runs the same Android version, so changing it needs an administrator. The chosen version keeps getting security updates. When its support ends, DSA moves to the next version and keeps your apps.")),
    );
    let info: Rc<RefCell<Option<AndroidVersion>>> = Rc::default();
    let picked = Rc::new(std::cell::Cell::new(0u32));
    let combo = {
        let picked = picked.clone();
        Combo::new(
            &tr("Version to use"),
            &tr("DSA supports the latest two Android versions. Some apps run on only one of them."),
            move |index| picked.set(index),
        )
    };
    let apply = button(&tr("Change"));
    apply.add_css_class("suggested-action");
    needs_administrator(&apply, "");
    combo.row.add_suffix(&apply);
    choose.add(&combo.row);
    page.add(&choose);

    // The row the refresh below follows; the closure that shows a version takes the row itself.
    let watched_row = update_row.downgrade();
    let show: Rc<dyn Fn(Result<AndroidVersion, crate::api::Failure>)> = {
        let (page, info, combo, picked) =
            (page.clone(), info.clone(), combo.clone(), picked.clone());
        Rc::new(move |r: Result<AndroidVersion, crate::api::Failure>| {
            page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
            let Ok(version) = r else { return };
            // Without an image there is no version, build or security patch to show.
            let has_image = view::android_has_image(&version);
            version_label.set_label(&view::android_version_title(&version));
            version_row.set_subtitle_words(if has_image { &version.version } else { "" });
            build_row.set_visible(has_image);
            patch_row.set_visible(has_image);
            build_label.set_label(&version.build_id.clone().unwrap_or_else(|| tr("Unknown")));
            patch_label.set_label(
                &version
                    .security_patch
                    .clone()
                    .unwrap_or_else(|| tr("Unknown")),
            );
            follows_label.set_label(&view::android_channel_text(&version));
            update_row.set_subtitle_words(&view::android_update_text(&version));
            restart.set_visible(version.restart_pending.is_some());
            match view::android_download_percent(version.notice.as_deref()) {
                Some(percent) => {
                    progress.set_fraction(f64::from(percent) / 100.0);
                    progress.set_visible(true);
                }
                None => progress.set_visible(false),
            }
            let choices = view::android_choices(&version);
            let labels: Vec<String> = choices.into_iter().map(|c| c.label).collect();
            let index = view::android_choice_index(&version) as u32;
            combo.set(&labels, index);
            combo.row.set_subtitle_words(&trf(
                "Supported versions: Android {0}",
                &[&version
                    .supported
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")],
            ));
            picked.set(index);
            *info.borrow_mut() = Some(version);
        })
    };
    {
        // Choosing the version already followed checks the signed image list at once and
        // changes nothing else. The image is every user's, so an administrator asks.
        let (ctx, show, info) = (ctx.clone(), show.clone(), info.clone());
        check.connect_clicked(move |_| {
            let Some(version) = info.borrow().clone() else {
                return;
            };
            let channel = view::android_check_channel(&version);
            let show = show.clone();
            request(
                &ctx,
                move |c| c.use_android(&channel, false),
                move |r| show(r),
            );
        });
    }
    {
        // The restart is the user's own Android's, so no administrator is asked; the user
        // agrees first that its app windows close.
        let (ctx, show, info) = (ctx.clone(), show.clone(), info.clone());
        restart_button.connect_clicked(move |_| {
            let Some(version) = info
                .borrow()
                .as_ref()
                .and_then(|version| version.restart_pending.clone())
            else {
                return;
            };
            let (asked, show) = (ctx.clone(), show.clone());
            confirm(
                &ctx,
                &tr("Restart Android now?"),
                &trf(
                    "Android restarts into Android {0}.\n\nIts app windows close. Open the apps again once it has started.",
                    &[version.as_str()],
                ),
                &tr("Restart now"),
                false,
                move || {
                    let show = show.clone();
                    request(&asked, |c| c.restart_android(), move |r| show(r));
                },
            );
        });
    }
    {
        let (ctx, show) = (ctx.clone(), show.clone());
        apply.connect_clicked(move |_| {
            let Some(version) = info.borrow().clone() else {
                return;
            };
            let choices = view::android_choices(&version);
            let Some(choice) = choices.get(picked.get() as usize).cloned() else {
                return;
            };
            if choice.channel == version.channel {
                return;
            }
            let run = {
                let (ctx, show) = (ctx.clone(), show.clone());
                let channel = choice.channel.clone();
                move |erase: bool| {
                    let show = show.clone();
                    let channel = channel.clone();
                    request(&ctx, move |c| c.use_android(&channel, erase), move |r| show(r));
                }
            };
            match view::android_move(&version, &choice) {
                view::AndroidMove::Same => run(false),
                view::AndroidMove::Up => confirm(
                    &ctx,
                    &tr("Move to a newer Android?"),
                    &trf(
                        "Android {0} is downloaded and used the next time Android starts.\n\nYour apps and their data move along. Moving back later erases the data.",
                        &[&choice.major.to_string()],
                    ),
                    &tr("Change"),
                    false,
                    move || run(false),
                ),
                view::AndroidMove::Down => confirm(
                    &ctx,
                    &tr("Erase Android data to move to an older version?"),
                    &trf(
                        "Android {0} is older than the Android {1} that runs now. Android cannot read data a newer version wrote.\n\nMoving erases the Android data of every user of this computer:\n• every app they installed\n• the accounts they signed in to\n• the data of every app\n\nEach user's Android then starts as it was first installed. DSA's settings stay.\n\nThis cannot be undone.",
                        &[&choice.major.to_string(), &version.major.to_string()],
                    ),
                    &tr("Erase data and change"),
                    true,
                    move || run(true),
                ),
            }
        });
    }
    {
        let show = show.clone();
        request(ctx, |c| c.android_version(), move |r| show(r));
    }
    // The version is read again when the service says the Android versions changed (an image
    // downloaded or put in place, a trial boot ended, a restart that waits), not on a timer.
    if let Some(row) = watched_row.upgrade() {
        let ctx = ctx.clone();
        let asking = Rc::new(std::cell::Cell::new(false));
        follow_status(&row, move |news| {
            if !matches!(news, News::AndroidVersions) || asking.get() {
                return;
            }
            asking.set(true);
            let (show, asking) = (show.clone(), asking.clone());
            request(
                &ctx,
                |c| c.android_version(),
                move |r| {
                    asking.set(false);
                    if r.is_ok() {
                        show(r);
                    }
                },
            );
        });
    }
}

/// The update settings: the Android image (what runs, the version it follows, its update and the
/// version choice) and DSA itself, which comes through the system's package manager on Linux.
pub fn updates(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    let program = group(
        &tr("DSA"),
        Some(&tr("New versions of DSA come through the system's package manager and software center, with the other updates. Installing DSA added its signed package repository.")),
    );
    let software = link_row(
        &tr("Open software updates"),
        &tr("Shows the updates the system has for DSA and the other installed programs."),
    );
    program.add(&software);
    // The release channel: which of DSA's package repositories the system reads.
    let channel_switch: Rc<RefCell<Option<Switch>>> = Rc::default();
    let switch = {
        let (ctx, page, cell) = (ctx.clone(), page.clone(), channel_switch.clone());
        Switch::new(
            &tr("Get pre-release versions"),
            &tr("Also install versions that are still being finished. Every release before 1.0 is a pre-release. The package manager then reads DSA's pre-release repository. Turning this off never moves DSA back: it waits for a stable release newer than the one installed."),
            move |on| {
                let page = page.clone();
                let cell = cell.clone();
                request(&ctx, move |c| c.set_machine("prerelease-updates", on), move |r| {
                    page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    if let Some(switch) = cell.borrow().as_ref() {
                        match r {
                            Ok(settings) => switch.set(settings.prerelease_updates),
                            Err(_) => switch.set(!on),
                        }
                    }
                });
            },
        )
    };
    *channel_switch.borrow_mut() = Some(switch);
    if let Some(switch) = channel_switch.borrow().as_ref() {
        needs_administrator(&switch.row, &switch.row.subtitle_text());
        program.add(&switch.row);
    }
    {
        let ctx = ctx.clone();
        software.connect_activated(move |_| {
            let started = view::software_updates_commands()
                .iter()
                .any(|command| start_program(command).is_ok());
            if !started {
                tell(
                    &ctx,
                    &tr("No software center was found"),
                    &tr("Update DSA with the system's package manager, such as apt or dnf."),
                );
            }
        });
    }

    let image = group(
        &tr("Android image"),
        Some(&tr("This setting applies to every user of this computer, so changing it asks for an administrator's permission.")),
    );
    let image_switch: Rc<RefCell<Option<Switch>>> = Rc::default();
    let switch = {
        let (ctx, page, cell) = (ctx.clone(), page.clone(), image_switch.clone());
        Switch::new(
            &tr("Update the Android image automatically"),
            &tr("Download signed security updates and new versions of Android. They apply when Android restarts, as the Android update settings above say."),
            move |on| {
                let page = page.clone();
                let cell = cell.clone();
                request(&ctx, move |c| c.set_machine("image-updates", on), move |r| {
                    page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                    if let Some(switch) = cell.borrow().as_ref() {
                        match r {
                            Ok(settings) => switch.set(settings.image_updates),
                            Err(_) => switch.set(!on),
                        }
                    }
                });
            },
        )
    };
    *image_switch.borrow_mut() = Some(switch);
    if let Some(switch) = image_switch.borrow().as_ref() {
        needs_administrator(&switch.row, &switch.row.subtitle_text());
        image.add(&switch.row);
    }
    // Android first (what runs, its update, the version choice), then DSA itself.
    android_groups(ctx, &page, &image);
    page.add(&program);
    program_progress(&program);

    {
        let page = page.clone();
        request(
            ctx,
            |c| c.settings(),
            move |r| {
                page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                if let (Ok(settings), Some(switch)) = (&r, channel_switch.borrow().as_ref()) {
                    switch.set(settings.prerelease_updates);
                    switch.row.set_sensitive(settings.update_channel_available);
                    if !settings.update_channel_available {
                        switch.row.set_subtitle_words(&tr(
                            "This installation does not follow a release channel.",
                        ));
                    }
                }
                if let (Ok(settings), Some(switch)) = (r, image_switch.borrow().as_ref()) {
                    switch.set(settings.image_updates);
                    switch.row.set_sensitive(settings.image_updates_available);
                    if !settings.image_updates_available {
                        switch.row.set_subtitle_words(&tr(
                            "This installation does not offer image updates.",
                        ));
                    }
                }
            },
        );
    }
    page.root.clone().upcast()
}

/// An update of DSA while it runs, in `program`: the phase, the version and a line asking not
/// to close DSA or start Android apps, with a moving progress bar, across the service's
/// restart; then how it ended. It follows the service's watch of the status, which never
/// starts the service, so a service being replaced is not started again.
fn program_progress(program: &adw::PreferencesGroup) {
    let progress_row = action_row("", "");
    progress_row.set_subtitle_lines(0);
    let bar = gtk::ProgressBar::builder()
        .valign(gtk::Align::Center)
        .width_request(120)
        .tooltip_text(tr("Updating DSA"))
        .build();
    accessible_name(&bar, &tr("Updating DSA"));
    progress_row.add_suffix(&bar);
    progress_row.set_visible(false);
    let (ended_row, ended_label) = value_row(&tr("Update of DSA"), "");
    ended_row.set_visible(false);
    program.add(&progress_row);
    program.add(&ended_row);

    // The bar moves on its own while an update runs: the phase says what is happening, not how
    // far it is. Its animation runs only then, and only while the bar is on screen.
    let pulsing: Rc<RefCell<Option<gtk::glib::SourceId>>> = Rc::default();
    let pulse = {
        let (bar, pulsing) = (bar.downgrade(), pulsing.clone());
        Rc::new(move |on: bool| {
            if !on {
                if let Some(source) = pulsing.borrow_mut().take() {
                    source.remove();
                }
                return;
            }
            if pulsing.borrow().is_some() {
                return;
            }
            let bar = bar.clone();
            *pulsing.borrow_mut() = Some(gtk::glib::timeout_add_local(
                std::time::Duration::from_millis(150),
                move || {
                    let Some(bar) = bar.upgrade() else {
                        return gtk::glib::ControlFlow::Break;
                    };
                    if bar.is_mapped() {
                        bar.pulse();
                    }
                    gtk::glib::ControlFlow::Continue
                },
            ));
        })
    };
    let follower: Rc<RefCell<view::ProgramUpdateFollower>> = Rc::default();
    let show = {
        let (follower, progress_row) = (follower.clone(), progress_row.clone());
        let ended_row = ended_row.clone();
        Rc::new(move || {
            let follower = follower.borrow();
            progress_row.set_visible(follower.in_progress());
            progress_row.set_title_words(&follower.phase_text());
            let mut lines: Vec<String> = follower.version_text().into_iter().collect();
            lines.push(view::ProgramUpdateFollower::keep_open_text());
            progress_row.set_subtitle_words(&lines.join("\n"));
            match follower.ended_text() {
                Some((succeeded, text)) => {
                    // How the update ended appears without moving the focus.
                    if !ended_row.is_visible() || ended_label.label().as_str() != text {
                        announce(&ended_row, &text, !succeeded);
                    }
                    ended_label.set_label(&text);
                    if succeeded {
                        ended_row.remove_css_class("error");
                        ended_row.add_css_class("success");
                    } else {
                        ended_row.remove_css_class("success");
                        ended_row.add_css_class("error");
                    }
                    ended_row.set_visible(true);
                }
                None => ended_row.set_visible(false),
            }
        })
    };
    // The status the service's watch says carries where an update stands, so nothing is asked;
    // a service that went away during the update is given one deadline, after which the page
    // says it did not come back.
    let deadline_set = Rc::new(std::cell::Cell::new(false));
    follow_status(program, move |news| {
        let away = crate::api::Failure::new(crate::api::Problem::ServiceUnreachable, "");
        let said = match news {
            News::Status(status) => Ok(status),
            News::Unreachable => Err(&away),
            _ => return,
        };
        let mut followed = follower.borrow_mut();
        followed.polled(said, std::time::Instant::now());
        let in_progress = followed.in_progress();
        drop(followed);
        show();
        pulse(in_progress);
        if said.is_err() && in_progress && !deadline_set.replace(true) {
            let (follower, show, deadline_set, pulse) = (
                follower.clone(),
                show.clone(),
                deadline_set.clone(),
                pulse.clone(),
            );
            gtk::glib::timeout_add_local_once(
                view::PROGRAM_RESTART_LIMIT + std::time::Duration::from_secs(1),
                move || {
                    deadline_set.set(false);
                    let away =
                        crate::api::Failure::new(crate::api::Problem::ServiceUnreachable, "");
                    let mut followed = follower.borrow_mut();
                    if followed.in_progress() {
                        followed.polled(Err(&away), std::time::Instant::now());
                    }
                    let in_progress = followed.in_progress();
                    drop(followed);
                    show();
                    pulse(in_progress);
                },
            );
        }
    });
}

/// Plays the boot animation in a window of its own through the compositor, which starts
/// nothing and ends when the user closes the window. Its exit is collected by GLib's child
/// watch when it comes, so no finished process is left behind and nothing here waits for it.
fn play_boot_animation(ctx: &Shared) {
    let command = view::boot_animation_command();
    let argv: Vec<&std::ffi::OsStr> = command.iter().map(std::ffi::OsStr::new).collect();
    match gtk::gio::Subprocess::newv(&argv, gtk::gio::SubprocessFlags::NONE) {
        Ok(process) => process.wait_async(None::<&gtk::gio::Cancellable>, |_| {}),
        Err(error) => tell(
            ctx,
            &tr("Show boot animation"),
            &format!("{}: {}", command[0], error.message()),
        ),
    }
}

/// The versions, the boot animation, the licences, the source code and the notices.
pub fn about(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    let product = group("", None);
    let header = action_row("Desktop Subsystem for Android™", "Thisisthepy");
    header.add_prefix(&{
        let image = gtk::Image::from_icon_name(crate::APP_ID);
        image.set_pixel_size(48);
        image
    });
    product.add(&header);
    let (app_row, _) = value_row(&tr("DSA Settings version"), env!("CARGO_PKG_VERSION"));
    product.add(&app_row);
    let (service_row, service_label) = value_row(&tr("DSA service version"), "");
    product.add(&service_row);
    let (image_row, image_label) = value_row(&tr("Android image version"), "");
    image_row.set_subtitle_words(&tr(
        "The Android image the next start boots. Image updates change it.",
    ));
    product.add(&image_row);
    page.add(&product);

    let links = group("", None);
    let boot_animation = link_row(
        &tr("Show boot animation"),
        &tr("Plays the animation shown while Android starts, until you close it. Android does not start."),
    );
    links.add(&boot_animation);
    {
        let ctx = ctx.clone();
        boot_animation.connect_activated(move |_| play_boot_animation(&ctx));
    }
    let licenses = link_row(
        &tr("Licences"),
        &tr("DSA is licensed under the Apache License 2.0. Open the licences of every component it ships."),
    );
    links.add(&licenses);
    let source = link_row(&tr("Source code"), view::SOURCE_URL);
    links.add(&source);
    page.add(&links);
    {
        let ctx = ctx.clone();
        licenses.connect_activated(move |_| {
            open_folder(&ctx, std::path::Path::new(view::LICENSE_FOLDER))
        });
    }
    {
        let ctx = ctx.clone();
        source.connect_activated(move |_| open_uri(&ctx, view::SOURCE_URL));
    }

    let notices = group(
        "",
        Some(&format!(
            "{}\n{}\n{}",
            tr("Desktop Subsystem for Android is an independent open source project. It is not affiliated with, endorsed by or sponsored by Microsoft or Google."),
            "Android is a trademark of Google LLC.",
            // The licence of the robot head the window shown while Android starts carries.
            dsa_host_core::compositor::robot_head::ATTRIBUTION
        )),
    );
    page.add(&notices);

    request(
        ctx,
        |c| c.settings(),
        move |r| {
            if let Ok(settings) = r {
                service_label.set_label(&settings.version);
                image_label.set_label(&settings.android_version.unwrap_or_else(|| tr("Unknown")));
            }
        },
    );
    page.root.clone().upcast()
}
