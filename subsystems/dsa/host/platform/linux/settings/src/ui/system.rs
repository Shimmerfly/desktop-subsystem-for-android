//! The pages about how Android meets this computer: Device identity, Network and Advanced.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;

use super::common::*;
use crate::i18n::tr;
use crate::model::{AdbAutoConnectState, Identity, Network, Port, Settings};
use crate::view;

/// This computer, as its firmware and system report it (its name, maker and model, then its
/// specifications, which cannot be changed), and then the names and the build fingerprint
/// Android reports to apps, which can.
pub fn identity(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    // This computer: its name large, its maker and model under it, as GNOME's About shows the
    // device.
    let banner = heading_block();
    let computer_name = gtk::Label::builder()
        .xalign(0.0)
        .selectable(true)
        .wrap(true)
        .build();
    computer_name.add_css_class("title-1");
    let make_model = gtk::Label::builder()
        .xalign(0.0)
        .selectable(true)
        .wrap(true)
        .build();
    make_model.add_css_class("dim-label");
    banner.append(&computer_name);
    banner.append(&make_model);
    let banner_group = group("", None);
    banner_group.add(&banner);
    page.add(&banner_group);
    let specs = group(
        &tr("Device specifications"),
        Some(&tr("These follow this computer and are read again each time Android starts. Android's Settings shows the device name and the chip. The model name shows only here, as Android's Settings has no place for it.")),
    );
    let copy = item_button(&tr("Copy"), &tr("Device specifications"));
    copy.add_css_class("flat");
    specs.set_header_suffix(Some(&copy));
    let spec_rows: Rc<Vec<(&'static str, adw::ActionRow)>> = Rc::new(
        crate::model::ABOUT_KEYS
            .iter()
            .map(|key| {
                let row = property_row(&view::identity_label(key));
                specs.add(&row);
                (*key, row)
            })
            .collect(),
    );
    page.add(&specs);

    let intro = group(
        &tr("What Android reports"),
        Some(&tr("The names and build fingerprint Android reports to apps. Leave a box empty to keep the value shown. Changes apply from the next start of Android.")),
    );
    let warning = action_row(
        &tr("Apps may notice"),
        &tr("Changing the model or the fingerprint can change how apps behave. Some check the device before they run, and payment and integrity checks may fail."),
    );
    warning.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
    intro.add(&warning);
    page.add(&intro);

    let names = group(&tr("Device"), None);
    let print = group(&tr("Build fingerprint"), None);
    // Every value but the PC choice is typed in a box; that one is a switch.
    let keys: Vec<&'static str> = dsa_host_core::device_identity::Field::ALL
        .iter()
        .map(|f| f.key())
        .filter(|key| *key != view::PC_KEY)
        .collect();
    // Where each default came from, beside its box.
    let origins: Rc<Vec<(&'static str, gtk::Label)>> = Rc::new(
        keys.iter()
            .map(|key| {
                let label = gtk::Label::new(None);
                label.add_css_class("dim-label");
                label.add_css_class("caption");
                (*key, label)
            })
            .collect(),
    );
    let entries: Rc<Vec<(&'static str, adw::EntryRow)>> = Rc::new(
        keys.iter()
            .zip(origins.iter())
            .map(|(key, (_, origin))| {
                let row = entry_row(&view::identity_label(key));
                row.add_suffix(origin);
                if key.starts_with("fingerprint") {
                    print.add(&row);
                } else {
                    names.add(&row);
                }
                (*key, row)
            })
            .collect(),
    );
    let pc = Switch::new(&view::identity_label(view::PC_KEY), "", |_| {});
    names.add(&pc.row);
    page.add(&names);
    page.add(&print);
    let (preview_row, preview) = value_row(&tr("Fingerprint from the next start"), "");
    print.add(&preview_row);

    let actions = group("", None);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::End);
    let restart = button(&tr("Restart Android now"));
    let reset = button(&tr("Reset to defaults"));
    let save = button(&tr("Save"));
    save.add_css_class("suggested-action");
    buttons.append(&restart);
    buttons.append(&reset);
    buttons.append(&save);
    actions.add(&buttons);
    page.add(&actions);

    let known: Rc<RefCell<Option<Identity>>> = Rc::default();
    let update_preview = {
        let (entries, known, preview, save) = (
            entries.clone(),
            known.clone(),
            preview.clone(),
            save.clone(),
        );
        Rc::new(move || {
            let known = known.borrow();
            let value = |key: &str| {
                let typed = entries
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, e)| e.text().to_string())
                    .unwrap_or_default();
                if typed.is_empty() {
                    known
                        .as_ref()
                        .map(|i| i.effective(key).to_string())
                        .unwrap_or_default()
                } else {
                    typed
                }
            };
            preview.set_label(&view::fingerprint_preview(value));
            let mut valid = true;
            for (key, entry) in entries.iter() {
                match view::identity_problem(key, &entry.text()) {
                    Some(_) => {
                        entry.add_css_class("error");
                        valid = false;
                    }
                    None => entry.remove_css_class("error"),
                }
            }
            save.set_sensitive(valid);
        })
    };
    for (_, entry) in entries.iter() {
        let update_preview = update_preview.clone();
        entry.connect_changed(move |_| update_preview());
    }
    let show: Rc<dyn Fn(Result<Identity, crate::api::Failure>)> = {
        let (page, entries, known, update_preview, origins, spec_rows, pc) = (
            page.clone(),
            entries.clone(),
            known.clone(),
            update_preview.clone(),
            origins.clone(),
            spec_rows.clone(),
            pc.clone(),
        );
        let (computer_name, make_model) = (computer_name.clone(), make_model.clone());
        Rc::new(move |r: Result<Identity, crate::api::Failure>| {
            page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
            let Ok(identity) = r else { return };
            for (key, origin) in origins.iter() {
                origin.set_label(&view::origin_label(identity.origin(key)));
            }
            for (key, row) in spec_rows.iter() {
                row.set_subtitle_words(&match identity.of_computer(key) {
                    "" => tr("Not reported"),
                    value => value.to_string(),
                });
            }
            pc.set(identity.effective(view::PC_KEY) == "true");
            pc.row.set_subtitle_words(&view::pc_subtitle(
                identity.chosen(view::PC_KEY),
                identity.origin(view::PC_KEY),
            ));
            computer_name.set_label(identity.of_computer("device_name"));
            make_model.set_label(&identity.computer_make_model());
            for (key, entry) in entries.iter() {
                entry.set_text(identity.chosen(key));
                // The value Android reports shows where nothing is chosen.
                entry.set_tooltip_text(Some(identity.effective(key)));
                if identity.chosen(key).is_empty() {
                    entry.set_title_words(&format!(
                        "{} ({})",
                        view::identity_label(key),
                        identity.effective(key)
                    ));
                } else {
                    entry.set_title_words(&view::identity_label(key));
                }
            }
            *known.borrow_mut() = Some(identity);
            update_preview();
        })
    };
    // Copy puts every specification on the clipboard, a row per line.
    {
        let known = known.clone();
        copy.connect_clicked(move |button| {
            if let Some(identity) = known.borrow().as_ref() {
                let text = identity.about_text(view::identity_label, &tr("Not reported"));
                button.clipboard().set_text(&text);
                announce(button, &tr("Copied"), false);
            }
        });
    }
    let restart_hint = {
        let (ctx, restart) = (ctx.clone(), restart.clone());
        Rc::new(move |saved: &str, saved_restart: &str| {
            let ctx2 = ctx.clone();
            let restart = restart.clone();
            let (saved, saved_restart) = (saved.to_string(), saved_restart.to_string());
            request(
                &ctx,
                |c| c.status(),
                move |r| {
                    let running = r.is_ok_and(|s| view::controls(Some(&s)).can_stop);
                    restart.set_visible(running);
                    ctx2.toast(if running { &saved_restart } else { &saved });
                },
            );
        })
    };
    {
        let (ctx, entries, known, show, hint, pc) = (
            ctx.clone(),
            entries.clone(),
            known.clone(),
            show.clone(),
            restart_hint.clone(),
            pc.clone(),
        );
        save.connect_clicked(move |_| {
            let Some(identity) = known.borrow().clone() else {
                return;
            };
            let mut changes: Vec<(String, String)> = entries
                .iter()
                .map(|(key, entry)| (key.to_string(), entry.text().to_string()))
                .filter(|(key, value)| identity.chosen(key) != value.as_str())
                .collect();
            // The switch is a choice only once the user moves it away from what Android
            // reports; left alone, the PC choice keeps following this computer.
            let on = pc.row.is_active().to_string();
            if identity.effective(view::PC_KEY) != on {
                changes.push((view::PC_KEY.to_string(), on));
            }
            let (show, hint) = (show.clone(), hint.clone());
            request(
                &ctx,
                move |c| {
                    let mut last = c.identity()?;
                    for (key, value) in &changes {
                        last = c.set_identity(key, value)?;
                    }
                    Ok(last)
                },
                move |r| {
                    let ok = r.is_ok();
                    show(r);
                    if ok {
                        hint(
                            &tr("Saved. Android uses it from its next start."),
                            &tr("Saved. Restart Android to use it now."),
                        );
                    }
                },
            );
        });
    }
    {
        let (ctx, show, hint) = (ctx.clone(), show.clone(), restart_hint.clone());
        reset.connect_clicked(move |_| {
            let (ctx2, show, hint) = (ctx.clone(), show.clone(), hint.clone());
            confirm(
                &ctx,
                &tr("Reset the device identity?"),
                &tr("Every value goes back to its default: this computer's, or DSA's own where the computer does not say.\n\nIt applies from the next start of Android."),
                &tr("Reset to defaults"),
                true,
                move || {
                    let (show, hint) = (show.clone(), hint.clone());
                    request(&ctx2, |c| c.reset_identity(), move |r| {
                        let ok = r.is_ok();
                        show(r);
                        if ok {
                            hint(
                                &tr("Back to the defaults. Android uses them from its next start."),
                                &tr("Back to the defaults. Restart Android to use them now."),
                            );
                        }
                    });
                },
            );
        });
    }
    restart.set_visible(false);
    {
        let (ctx, page) = (ctx.clone(), page.clone());
        restart.connect_clicked(move |button| {
            button.set_sensitive(false);
            let (ctx2, page, button) = (ctx.clone(), page.clone(), button.clone());
            request(
                &ctx,
                |c| c.stop().and_then(|_| c.start()),
                move |r| {
                    button.set_sensitive(true);
                    page.show_failure(&tr("Something went wrong"), r.as_ref().err());
                    if r.is_ok() {
                        button.set_visible(false);
                        ctx2.toast(&tr("Android started again with this identity."));
                    }
                },
            );
        });
    }
    request(ctx, |c| c.identity(), move |r| show(r));
    page.root.clone().upcast()
}

/// The network Android's apps are on, and the root certificates added to this computer that
/// Android trusts.
pub fn network(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    let status = group(&tr("Status"), None);
    let connection = action_row(&tr("Connection"), "");
    status.add(&connection);
    let (dns_row, dns) = value_row(&tr("DNS"), "");
    status.add(&dns_row);
    page.add(&status);
    let ports = PortRows::new(ctx);
    page.add(&ports.rows.group);

    // The added root certificates: the switch first, then one row for each certificate, which
    // `certificates` replaces each time the service answers.
    let certificates = Rows::new(group(
        &tr("Trusted certificates"),
        Some(&tr("Root certificates you or an administrator added to this computer, such as a company's or a security program's. The system's own certificates are not listed: Android has its own.")),
    ));
    let certificate_switch: Rc<RefCell<Option<Switch>>> = Rc::default();
    let show: Rc<dyn Fn(Result<Settings, crate::api::Failure>)> = Rc::new({
        let (page, connection) = (page.clone(), connection.clone());
        let (certificates, certificate_switch) = (certificates.clone(), certificate_switch.clone());
        let ports = ports.clone();
        move |r: Result<Settings, crate::api::Failure>| {
            page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
            let Ok(settings) = r else { return };
            if let Some(s) = certificate_switch.borrow().as_ref() {
                s.set(settings.host_certificates);
            }
            certificates.clear();
            if settings.imported_certificates.is_empty() {
                certificates.note(&view::certificates_empty_text());
            }
            for certificate in &settings.imported_certificates {
                let row = action_row(
                    &view::certificate_title(certificate),
                    &view::certificate_detail(certificate),
                );
                row.set_subtitle_selectable(true);
                certificates.add(&row);
            }
            let network = settings.network.as_ref();
            connection.set_subtitle_words(&view::network_connection_text(network));
            let told = view::has_network_details(network);
            dns_row.set_visible(told);
            if let Some(network) = network {
                dns.set_label(&view::list_or_none(&network.dns_servers));
            }
            ports.show(network);
        }
    });
    *ports.changed.borrow_mut() = Some(Rc::downgrade(&show));

    let trust = {
        let (ctx, show, slot) = (ctx.clone(), show.clone(), certificate_switch.clone());
        Switch::new(
            &tr("Trust certificates added to this computer"),
            &tr("On by default. Android apps trust the certificates listed below as they trust Android's own. Sites and servers this computer trusts then open in Android too. The change applies at once."),
            move |on| {
                let (show, slot) = (show.clone(), slot.clone());
                request(&ctx, move |c| c.set_host_certificates(on), move |r| {
                    // Not changed: the switch goes back to what the service keeps.
                    if let (Err(_), Some(s)) = (r.as_ref(), slot.borrow().as_ref()) {
                        s.set(!on);
                    }
                    show(r);
                });
            },
        )
    };
    trust.set(true);
    certificates.group.add(&trust.row);
    *certificate_switch.borrow_mut() = Some(trust);
    page.add(&certificates.group);
    page.add(&developer(ctx, &page));

    {
        let show = show.clone();
        request(ctx, |c| c.settings(), move |r| show(r));
    }
    // Each change of the connection, the DNS servers or the ports comes on the service's watch.
    follow_settings(&connection, ctx, move |now| show(Ok(now)));
    page.root.clone().upcast()
}

/// What shows the settings after a change of a port, or why it was not made.
type SettingsShown = dyn Fn(Result<Settings, crate::api::Failure>);

/// The ports of Android's apps on the network page: a switch for each, which opens it at this
/// computer's localhost, and while it is open the port of this computer it is reached at.
struct PortRows {
    ctx: Shared,
    rows: Rc<Rows>,
    /// The rows shown now. They stay while the same ports are listed, so a change of one leaves
    /// the others alone, with what is typed in them and the keyboard's place.
    shown: RefCell<Vec<PortRow>>,
    /// Held weakly: it is what keeps this.
    changed: RefCell<Option<Weak<SettingsShown>>>,
}

struct PortRow {
    port: Rc<RefCell<Port>>,
    switch: Switch,
    host_port: adw::EntryRow,
}

impl PortRow {
    fn show(&self, port: &Port) {
        self.switch.set(port.open);
        self.switch.row.set_title_words(&view::port_title(port));
        self.switch.row.set_subtitle_words(&view::port_state(port));
        self.switch.row.set_sensitive(port.changeable);
        self.host_port.set_visible(port.open);
        let before = self.port.replace(port.clone());
        if before.host_port != port.host_port || before.open != port.open {
            self.host_port.set_text(&port.host_port.to_string());
        }
    }
}

impl PortRows {
    fn new(ctx: &Shared) -> Rc<PortRows> {
        Rc::new(PortRows {
            ctx: ctx.clone(),
            rows: Rows::new(group(
                &tr("Ports apps are listening on"),
                Some(&tr("Programs outside Android reach an open port at localhost. Each port is closed until you open it, and your choice is kept until the app is uninstalled. Closing a port refuses new connections; connections that are already open go on.")),
            )),
            shown: RefCell::default(),
            changed: RefCell::default(),
        })
    }

    fn show(self: &Rc<Self>, network: Option<&Network>) {
        self.rows.group.set_visible(view::shows_ports(network));
        let ports = network.map(|n| n.ports.as_slice()).unwrap_or_default();
        let same = {
            let shown = self.shown.borrow();
            !shown.is_empty()
                && shown.len() == ports.len()
                && shown.iter().zip(ports).all(|(row, now)| {
                    let was = row.port.borrow();
                    was.owner == now.owner && (was.port, was.udp) == (now.port, now.udp)
                })
        };
        if !same {
            self.rows.clear();
            let made: Vec<PortRow> = ports.iter().map(|port| self.row(port)).collect();
            for row in &made {
                self.rows.add(&row.switch.row);
                self.rows.add(&row.host_port);
            }
            if made.is_empty() {
                self.rows.note(&tr("No app listens on a port now."));
            }
            self.shown.replace(made);
        }
        for (row, port) in self.shown.borrow().iter().zip(ports) {
            row.show(port);
        }
    }

    fn row(self: &Rc<Self>, port: &Port) -> PortRow {
        let kept = Rc::new(RefCell::new(port.clone()));
        let switch = {
            let (all, kept) = (Rc::downgrade(self), kept.clone());
            Switch::new(&view::port_title(port), "", move |on| {
                if let Some(all) = all.upgrade() {
                    let port = kept.borrow().clone();
                    let host_port = port.host_port;
                    all.set(port, on, host_port);
                }
            })
        };
        let host_port = entry_row(&tr("Port at localhost"));
        host_port.set_show_apply_button(true);
        host_port.set_input_purpose(gtk::InputPurpose::Digits);
        host_port.set_text(&port.host_port.to_string());
        let (all, now) = (Rc::downgrade(self), kept.clone());
        host_port.connect_apply(move |entry| {
            let port = now.borrow().clone();
            match (all.upgrade(), view::typed_port(&entry.text())) {
                (Some(all), Some(typed)) if typed != port.host_port => all.set(port, true, typed),
                (_, Some(_)) => {}
                _ => entry.set_text(&port.host_port.to_string()),
            }
        });
        PortRow {
            port: kept,
            switch,
            host_port,
        }
    }

    fn set(self: &Rc<Self>, port: Port, open: bool, host_port: u64) {
        let all = Rc::downgrade(self);
        request(
            &self.ctx,
            move |c| c.set_localhost_port(&port, open, host_port),
            move |r| {
                let Some(all) = all.upgrade() else { return };
                if r.is_err() {
                    // Not changed: the rows go back to what the service keeps.
                    for row in all.shown.borrow().iter() {
                        let port = row.port.borrow().clone();
                        row.show(&port);
                        row.host_port.set_text(&port.host_port.to_string());
                    }
                }
                let show = all.changed.borrow().as_ref().and_then(Weak::upgrade);
                if let Some(show) = show {
                    show(r);
                }
            },
        );
    }
}

/// The user's switches, applied through the service, and what each switch says it does.
struct Switches {
    file_sharing: Switch,
    folders: Vec<(&'static str, Switch)>,
    links: Switch,
    clipboard: Switch,
    arm: Switch,
    freeze: Switch,
    input_trace: Switch,
    resize_trace: Switch,
    root_elevation: Switch,
    root_elevation_lock: Lock,
    root_approval: Combo,
    root_approval_lock: Lock,
    root_restart: adw::ActionRow,
    /// Says this computer's polkit keeps no record of the approving administrator, and how
    /// to turn the record on; shown only when the service says so.
    root_record: adw::ActionRow,
    root_log: adw::ActionRow,
    /// Root elevation as the page first read it, to tell when a change waits for the next
    /// start of Android.
    root_at_start: Cell<Option<bool>>,
}

/// Files, links, ARM apps, the clipboard, freezing, the diagnostics, the logs, the command line,
/// the backup of the apps' data and resetting Android's data.
pub fn advanced(ctx: &Shared) -> gtk::Widget {
    let page = Rc::new(Page::new());
    let settings: Rc<RefCell<Option<Settings>>> = Rc::default();
    let switches: Rc<RefCell<Option<Switches>>> = Rc::default();
    // What the items below the switches (Google Play, the alternative stores, the install
    // policy) do with the settings: the organization's locks and the install policy.
    let followers: Followers = Rc::default();

    // Puts every switch, lock and item where the service has them.
    let follow: Rc<dyn Fn(&Settings)> = {
        let (switches, followers) = (switches.clone(), followers.clone());
        Rc::new(move |now: &Settings| {
            if let Some(s) = switches.borrow().as_ref() {
                apply(s, now);
            }
            let followers: Vec<Follower> = followers.borrow().clone();
            for follower in followers {
                follower(now);
            }
        })
    };
    // Shows what the service now keeps after a change, or says why the change was refused and
    // puts everything back where the service has it.
    let show_with: ShowWith = {
        let (page, settings, follow) = (page.clone(), settings.clone(), follow.clone());
        Rc::new(
            move |failed: &str, r: Result<Settings, crate::api::Failure>| {
                page.show_failure(failed, r.as_ref().err());
                let Ok(now) = r else {
                    let kept = settings.borrow().clone();
                    if let Some(now) = kept {
                        follow(&now);
                    }
                    return;
                };
                follow(&now);
                *settings.borrow_mut() = Some(now);
            },
        )
    };
    let show: Rc<dyn Fn(Result<Settings, crate::api::Failure>)> = {
        let show_with = show_with.clone();
        Rc::new(move |r: Result<Settings, crate::api::Failure>| {
            show_with(&tr("The setting was not changed"), r)
        })
    };
    let user_switch = |name: &'static str, title: String, subtitle: String| {
        let (ctx, show) = (ctx.clone(), show.clone());
        Switch::new(&title, &subtitle, move |on| {
            let show = show.clone();
            request(&ctx, move |c| c.switch(name, on), move |r| show(r));
        })
    };
    let machine_switch = |name: &'static str, title: String, subtitle: String| {
        let (ctx, show) = (ctx.clone(), show.clone());
        let switch = Switch::new(&title, &subtitle, move |on| {
            let show = show.clone();
            request(&ctx, move |c| c.set_machine(name, on), move |r| show(r));
        });
        needs_administrator(&switch.row, &subtitle);
        switch
    };

    // Files.
    let files = group(&tr("Files"), None);
    let file_sharing = user_switch(
        "file-sharing",
        tr("Share folders with Android"),
        tr("On by default. The folders chosen below show in Android's shared storage, for Android apps to open and save files. Apps need Android's storage permission, and can do only what your own account may do."),
    );
    files.add(&file_sharing.row);
    let folders_row = expander_row(
        &tr("Shared folders"),
        &tr("A folder you clear is taken away from Android at once."),
    );
    let folders: Vec<(&'static str, Switch)> = crate::model::ALL_FOLDERS
        .iter()
        .map(|folder| {
            let folder: &'static str = folder;
            let (ctx, show, settings) = (ctx.clone(), show.clone(), settings.clone());
            let switch = Switch::new(&view::folder_label(folder), "", move |on| {
                let current = settings
                    .borrow()
                    .as_ref()
                    .map(|s| s.shared_folders.clone())
                    .unwrap_or_default();
                let wanted = view::toggle_folder(&current, folder, on);
                let show = show.clone();
                request(
                    &ctx,
                    move |c| c.set_shared_folders(&wanted),
                    move |r| show(r),
                );
            });
            folders_row.add_row(&switch.row);
            (folder, switch)
        })
        .collect();
    files.add(&folders_row);
    let android_files = link_row(
        &tr("Android files"),
        &tr("Opens Android's shared storage in the file manager: the files Android apps saved, such as photos. Android starts if it is not running. DSA Files in the app grid does the same."),
    );
    files.add(&android_files);
    // A row of its own, so the text wraps inside the group like the other rows.
    files.add(&action_row(
        &tr("Send files to Android apps"),
        &tr("To send a file to an Android app, drag it from the file manager onto the app's window. An APK you drop is installed."),
    ));
    {
        let (ctx, page) = (ctx.clone(), page.clone());
        android_files.connect_activated(move |_| {
            let page = page.clone();
            request(
                &ctx,
                |c| c.open_android_files(),
                move |r| {
                    page.show_failure(&tr("The folder could not be opened"), r.as_ref().err());
                },
            );
        });
    }
    let links = user_switch(
        "links-in-android",
        tr("Open web links in Android apps"),
        tr("Off by default: a web link you tap in an Android app opens in your default browser on this computer. On, it opens in an Android app, as on a phone. A link an installed app has verified as its own opens in that app either way."),
    );
    files.add(&links.row);
    page.add(&files);

    // ARM apps.
    let arm_group = group(&tr("ARM apps"), None);
    let arm = user_switch(
        "arm-translation",
        tr("Run apps built only for ARM"),
        tr("Many Android apps have code only for ARM processors. They run here only through an ARM translator. Android uses its own open source translator, unless you install another (dsa arm-translation install) or Google's. Off, Android uses no translator at all. Changes apply from the next start of Android. Only 64-bit ARM apps (arm64-v8a) can run."),
    );
    arm_group.add(&arm.row);
    let (arm_status_row, arm_status) = value_row(&tr("Status"), "");
    arm_group.add(&arm_status_row);
    let arm_restart = action_row(
        &tr("Restart Android to apply"),
        &tr(
            "Android started before this change. Stop and start Android for ARM apps to follow it.",
        ),
    );
    arm_restart.set_visible(false);
    arm_group.add(&arm_restart);
    let (arm_remove_row, arm_remove) = button_row(
        &tr("Remove the ARM translation package"),
        &tr("Deletes the package from your add-on disk. ARM apps you installed stay, but do not run after Android restarts."),
        &tr("Remove"),
    );
    arm_remove.add_css_class("destructive-action");
    arm_group.add(&arm_remove_row);
    // Where the image has a default translator, removing the package goes back to it, so this
    // row takes the remove row's place.
    let (arm_default_row, arm_default) =
        button_row(&tr("Use the default translator"), "", &tr("Use"));
    arm_default_row.set_visible(false);
    arm_group.add(&arm_default_row);
    let google = google_arm_rows(&arm_group);
    page.add(&arm_group);
    let show_arm: Rc<dyn Fn(Result<crate::model::ArmTranslation, crate::api::Failure>)> = {
        let (page, arm_restart, arm_remove_row, arm_default_row) = (
            page.clone(),
            arm_restart.clone(),
            arm_remove_row.clone(),
            arm_default_row.clone(),
        );
        let google = google.clone();
        Rc::new(
            move |r: Result<crate::model::ArmTranslation, crate::api::Failure>| {
                page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
                let Ok(status) = r else { return };
                arm_status.set_label(&view::arm_status(&status));
                arm_status_row.set_subtitle_words(&view::arm_abis(&status));
                arm_restart.set_visible(status.restart_needed);
                let default = view::arm_default_text(&status);
                arm_remove_row.set_visible(default.is_none());
                arm_remove_row.set_sensitive(status.package.is_some());
                arm_default_row.set_visible(default.is_some());
                arm_default_row.set_subtitle_words(default.as_deref().unwrap_or_default());
                arm_default_row.set_sensitive(view::arm_can_use_default(&status));
                google.offer(status.google_fetch_available);
            },
        )
    };
    google.connect(ctx, show_arm.clone());
    {
        let (ctx, show_arm) = (ctx.clone(), show_arm.clone());
        arm_remove.connect_clicked(move |_| {
            let show_arm = show_arm.clone();
            request(&ctx, |c| c.remove_arm_translation(), move |r| show_arm(r));
        });
    }
    {
        let (ctx, show_arm) = (ctx.clone(), show_arm.clone());
        arm_default.connect_clicked(move |_| {
            let show_arm = show_arm.clone();
            request(
                &ctx,
                |c| c.use_default_arm_translator(),
                move |r| show_arm(r),
            );
        });
    }
    {
        let show_arm = show_arm.clone();
        request(ctx, |c| c.arm_translation(), move |r| show_arm(r));
    }

    // Google Play and the alternative stores. microG and Google Play take the same package
    // names, so each item reads where it stands again after the other changes. Both follow
    // the organization's policy, which is checked before the other's rivalry.
    let reload_stores: ReloadStores = Rc::default();
    let reload_gapps = google_play(ctx, &page, reload_stores.clone(), &followers);
    *reload_stores.borrow_mut() = Some(alt_stores(ctx, &page, reload_gapps, &followers));

    // Protected content.
    widevine(ctx, &page);

    // The clipboard and freezing.
    let developer_group = group("", None);
    let clipboard = user_switch(
        "clipboard",
        tr("Share the clipboard with Android"),
        tr("On by default: text copied on this computer can be pasted in Android apps, and the other way round. Images stay where they were copied."),
    );
    developer_group.add(&clipboard.row);
    let freeze = user_switch(
        "freeze",
        tr("Freeze Android when idle"),
        tr("Off by default: an idle Android dozes and still receives notifications. Frozen, it uses no CPU but receives nothing until you open an app."),
    );
    developer_group.add(&freeze.row);
    page.add(&developer_group);

    // Root access: it applies to every user of the computer, from the next start of Android.
    let root_group = group(
        &tr("Root access"),
        Some(&tr("This applies to every user of this computer, so changing it asks for an administrator's permission. Choose each app's level under Apps.")),
    );
    let root_elevation = machine_switch(
        "root-elevation",
        tr("Let Android apps ask for root"),
        tr("Off by default. An app you allow under Apps can run commands as root once an administrator approves, as with sudo. The Android image, its build properties and SELinux stay as they are."),
    );
    root_group.add(&root_elevation.row);
    let root_elevation_lock = Lock::new(&root_elevation.row);
    // Who approves this account's root requests: the account's own choice. Switching to only
    // you asks the service, which asks an administrator once through polkit.
    let root_approval = {
        let (ctx, show) = (ctx.clone(), show.clone());
        Combo::new(
            &tr("Who approves root requests"),
            &tr("Your own setting. An administrator approves each request, and your own password follows when another account approved. With Only you, your own password alone checks that it is you. Switching to Only you needs an administrator's approval once; switching back needs none."),
            move |index| {
                let Some(mode) = view::ROOT_APPROVALS.get(index as usize).copied() else {
                    return;
                };
                let show = show.clone();
                request(&ctx, move |c| c.set("root-approval", mode), move |r| show(r));
            },
        )
    };
    root_approval.set(&view::root_approval_choices(), 0);
    root_approval.row.set_sensitive(false);
    root_group.add(&root_approval.row);
    let root_approval_lock = Lock::new(&root_approval.row);
    let root_restart = action_row(
        &tr("Restart Android to apply"),
        &tr("Root access changes from the next start of Android. Stop Android on the General page, then open an app."),
    );
    root_restart.set_visible(false);
    root_group.add(&root_restart);
    // Shown when the service read from polkit that it keeps no record of the approving
    // administrator; the subtitle has the command that turns the record on, to copy.
    let root_record = action_row("", "");
    root_record.set_subtitle_selectable(true);
    root_record.set_visible(false);
    root_group.add(&root_record);
    let root_log = link_row(
        &tr("Where requests are recorded"),
        &view::root_log_text(None),
    );
    root_group.add(&root_log);
    {
        let (ctx, settings) = (ctx.clone(), settings.clone());
        root_log.connect_activated(move |_| {
            let reported = settings.borrow().as_ref().and_then(|s| s.log_dir.clone());
            open_folder(&ctx, &view::service_log_folder(reported.as_deref()));
        });
    }
    page.add(&root_group);

    // Management: which installs Android lets through, and the allowlist.
    management(ctx, &page, &show_with, &followers);

    // Diagnostics: they apply to every user of the computer.
    let diagnostics = group(
        &tr("Diagnostics"),
        Some(&tr("The traces make the DSA logs below grow, so turn them on only to report a problem. They apply to every user of this computer, so changing them asks for an administrator's permission.")),
    );
    let input_trace = machine_switch(
        "input-trace",
        tr("Input trace"),
        tr("Every DSA process records when each touch, click and key reaches it, to measure the delay to the picture. Off by default."),
    );
    diagnostics.add(&input_trace.row);
    let resize_trace = machine_switch(
        "resize-trace",
        tr("Resize trace"),
        tr("Every DSA process records each stage of each window resize, to find where it is slow or flickers. Off by default."),
    );
    diagnostics.add(&resize_trace.row);
    page.add(&diagnostics);

    // Logs and the command line.
    let logs = group(&tr("Logs"), None);
    let user_logs = link_row(
        &tr("Open my log folder"),
        &tr("The logs of your window manager and app windows."),
    );
    logs.add(&user_logs);
    let service_logs = link_row(
        &tr("Open the service's log folder (administrators)"),
        &tr("The logs of the DSA service and of Android itself."),
    );
    logs.add(&service_logs);
    {
        let ctx = ctx.clone();
        user_logs.connect_activated(move |_| open_folder(&ctx, &view::user_log_folder()));
    }
    {
        let (ctx, settings) = (ctx.clone(), settings.clone());
        service_logs.connect_activated(move |_| {
            let reported = settings.borrow().as_ref().and_then(|s| s.log_dir.clone());
            open_folder(&ctx, &view::service_log_folder(reported.as_deref()));
        });
    }
    let command = group(&tr("Command line"), None);
    let cli_row = action_row(
        &tr("The dsa command"),
        &tr("Everything on these pages is also available from a terminal."),
    );
    command.add(&cli_row);
    // Each command is its own row with its own copy button: they are separate commands, and
    // one line with all of them would read as a shell pipeline.
    for cli_command in view::COMMAND_LINE_COMMANDS {
        let (row, _) = command_row(cli_command);
        command.add(&row);
    }
    page.add(&logs);
    page.add(&command);

    // The backup of the apps' data, which brings them back after a reset.
    super::backup::backup(ctx, &page);

    // Reset.
    let reset_group = group(&tr("Reset"), None);
    let (reset_row, reset) = button_row(
        &tr("Reset Android's data"),
        &tr("Erases every app you installed, your accounts and every app's data. Android starts as it was first installed. The Android image and these settings stay."),
        &tr("Reset"),
    );
    reset.add_css_class("destructive-action");
    reset_group.add(&reset_row);
    page.add(&reset_group);
    {
        let (ctx, page) = (ctx.clone(), page.clone());
        reset.connect_clicked(move |button| {
            let (ctx2, page, button) = (ctx.clone(), page.clone(), button.clone());
            confirm(
                &ctx,
                &tr("Reset Android's data?"),
                &tr("This erases from Android:\n• every app you installed\n• the accounts you signed in to\n• the data of every app\n\nAndroid stops now. Its next start is as it was first installed.\n\nThe Android image and DSA's settings stay.\n\nThis cannot be undone."),
                &tr("Reset"),
                true,
                move || {
                    button.set_sensitive(false);
                    let (ctx3, page, button) = (ctx2.clone(), page.clone(), button.clone());
                    request(&ctx2, |c| c.reset_data(), move |r| {
                        button.set_sensitive(true);
                        page.show_failure(&tr("Something went wrong"), r.as_ref().err());
                        if r.is_ok() {
                            tell(
                                &ctx3,
                                &tr("Android's data was reset"),
                                &tr("The next app you open starts Android as it was first installed."),
                            );
                        }
                    });
                },
            );
        });
    }

    *switches.borrow_mut() = Some(Switches {
        file_sharing,
        folders,
        links,
        clipboard,
        arm,
        freeze,
        input_trace,
        resize_trace,
        root_elevation,
        root_elevation_lock,
        root_approval,
        root_approval_lock,
        root_restart,
        root_record,
        root_log,
        root_at_start: Cell::new(None),
    });
    request(ctx, |c| c.settings(), move |r| show(r));
    // A save from elsewhere (dsa settings, another settings window) and a change of the
    // organization's policy come on the service's watch; the page follows them.
    follow_settings(&page.root, ctx, move |now| {
        follow(&now);
        *settings.borrow_mut() = Some(now);
    });
    page.root.clone().upcast()
}

/// What one item of the Advanced page does with the settings each time they are read.
type Follower = Rc<dyn Fn(&Settings)>;

/// What every item of the Advanced page does with the settings each time they are read.
type Followers = Rc<RefCell<Vec<Follower>>>;

/// Shows what the service keeps after a change, or says why the change named by the text was
/// refused and puts everything back where the service has it.
type ShowWith = Rc<dyn Fn(&str, Result<Settings, crate::api::Failure>)>;

/// What reads where the alternative stores stand again, once it is made.
type ReloadStores = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// The Management item: which installs Android lets through (each mode with what it lets
/// through) and the install allowlist, with adding and removing entries. Both apply to every
/// user of the computer. What the organization's policy decides is locked and says so.
fn management(ctx: &Shared, page: &Rc<Page>, show_with: &ShowWith, followers: &Followers) {
    use crate::model::managed_names;

    let modes_group = group(
        &tr("Management"),
        Some(&tr("Which apps Android may install. This applies to every user of this computer. Loosening it asks for an administrator's permission; tightening it does not.")),
    );
    let modes_lock = managed_row();
    modes_group.add(&modes_lock);
    // Set while the page moves the choice itself, so only the user's choice is sent.
    let quiet = Rc::new(Cell::new(false));
    let mut first: Option<gtk::CheckButton> = None;
    let mut modes: Vec<(adw::ActionRow, gtk::CheckButton)> = Vec::new();
    for (code, title, explanation) in view::install_modes() {
        let row = action_row(&title, &explanation);
        let check = gtk::CheckButton::new();
        accessible_name(&check, &title);
        check.set_valign(gtk::Align::Center);
        // The three are one choice: checking one clears the others.
        if let Some(group_head) = first.as_ref() {
            check.set_group(Some(group_head));
        } else {
            first = Some(check.clone());
        }
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        {
            let (ctx, show_with, quiet) = (ctx.clone(), show_with.clone(), quiet.clone());
            check.connect_toggled(move |check| {
                if quiet.get() || !check.is_active() {
                    return;
                }
                let show_with = show_with.clone();
                request(
                    &ctx,
                    move |c| c.set_install_policy(code),
                    move |r| show_with(&tr("The install policy was not changed"), r),
                );
            });
        }
        modes_group.add(&row);
        modes.push((row, check));
    }
    page.add(&modes_group);

    let list_group = group(
        &tr("Install allowlist"),
        Some(&tr("Apps signed by a certificate on the list may install in every mode. Enter the certificate's SHA-256, then a package name after a space to allow only that app.")),
    );
    let list_lock = managed_row();
    list_group.add(&list_lock);
    let add = entry_row(&tr("Add a certificate"));
    add.set_show_apply_button(true);
    list_group.add(&add);
    let entries = Rows::new(list_group.clone());
    page.add(&list_group);
    {
        let (ctx, page, show_with) = (ctx.clone(), page.clone(), show_with.clone());
        add.connect_changed(|entry| entry.remove_css_class("error"));
        add.connect_apply(move |entry| {
            let text = entry.text().trim().to_string();
            if text.is_empty() {
                return;
            }
            // An entry that is not a certificate (or names no valid package) is refused here,
            // with why, before anything is sent.
            if let Err(why) = dsa_host_core::install_policy::AllowEntry::parse(&text) {
                entry.add_css_class("error");
                reveal_banner(
                    &page.banner,
                    &format!("{}: {why}", tr("The allowlist was not changed")),
                );
                return;
            }
            let (show_with, entry) = (show_with.clone(), entry.clone());
            request(
                &ctx,
                move |c| c.add_install_allowlist_entry(&text),
                move |r| {
                    if r.is_ok() {
                        entry.set_text("");
                    }
                    show_with(&tr("The allowlist was not changed"), r);
                },
            );
        });
    }

    let follower: Rc<dyn Fn(&Settings)> = {
        let (ctx, show_with) = (ctx.clone(), show_with.clone());
        Rc::new(move |now: &Settings| {
            let modes_managed = now.is_managed(managed_names::INSTALL_POLICY);
            modes_lock.set_visible(modes_managed);
            quiet.set(true);
            let chosen = view::install_mode_index(&now.install_policy);
            for (index, (row, check)) in modes.iter().enumerate() {
                if index == chosen {
                    check.set_active(true);
                }
                row.set_sensitive(!modes_managed);
            }
            quiet.set(false);

            let list_managed = now.is_managed(managed_names::INSTALL_ALLOWLIST);
            list_lock.set_visible(list_managed);
            add.set_sensitive(!list_managed);
            entries.clear();
            if now.install_allowlist.is_empty() {
                entries.note(&tr("The allowlist is empty."));
            }
            for item in &now.install_allowlist {
                let (title, subtitle) = view::allowlist_entry(item);
                let row = action_row(&title, &subtitle);
                row.set_subtitle_selectable(true);
                let remove = item_button(&tr("Remove"), &title);
                remove.add_css_class("destructive-action");
                remove.set_sensitive(!list_managed);
                row.add_suffix(&remove);
                let (ctx, show_with, item) = (ctx.clone(), show_with.clone(), item.clone());
                remove.connect_clicked(move |button| {
                    button.set_sensitive(false);
                    let (show_with, item) = (show_with.clone(), item.clone());
                    request(
                        &ctx,
                        move |c| c.remove_install_allowlist_entry(&item),
                        move |r| show_with(&tr("The allowlist was not changed"), r),
                    );
                });
                entries.add(&row);
            }
        })
    };
    followers.borrow_mut().push(follower);
}

/// Developer mode: whether adb reaches Android through this computer's loopback port, the
/// port, attaching it to the adb server by itself, and the command that connects. It is on
/// the Network page, since it is how a program on this computer reaches Android.
fn developer(ctx: &Shared, page: &Rc<Page>) -> adw::PreferencesGroup {
    let settings: Rc<RefCell<Option<Settings>>> = Rc::default();
    let switches: Rc<RefCell<Option<(Switch, Switch)>>> = Rc::default();
    let developer_group = group(&tr("Developer"), None);
    let auto_connect_state = action_row(
        &tr("Automatic connection"),
        &view::adb_auto_connect_text(AdbAutoConnectState::Off),
    );
    let (adb_row, adb_command) = value_row(
        &tr("Connect adb"),
        &format!("adb connect 127.0.0.1:{}", crate::model::DEFAULT_ADB_PORT),
    );
    let port = entry_row(&tr("Port"));
    port.set_show_apply_button(true);
    port.set_input_purpose(gtk::InputPurpose::Digits);
    let developer_lock: Rc<RefCell<Option<Lock>>> = Rc::default();
    // The switches, the state row and the organization's lock follow `now`. While the policy
    // decides developer mode, its adb items cannot be changed either.
    let follow: Rc<dyn Fn(&Settings)> = {
        let (switches, developer_lock) = (switches.clone(), developer_lock.clone());
        let (state, port) = (auto_connect_state.clone(), port.clone());
        Rc::new(move |now: &Settings| {
            let managed = now.is_managed(crate::model::managed_names::DEVELOPER_MODE);
            if let Some((developer, auto_connect)) = switches.borrow().as_ref() {
                developer.set(now.developer_mode);
                auto_connect.set(now.adb_auto_connect);
                developer.row.set_sensitive(!managed);
                auto_connect.row.set_sensitive(!managed);
            }
            if let Some(lock) = developer_lock.borrow().as_ref() {
                lock.set(managed);
            }
            port.set_sensitive(!managed);
            state.set_subtitle_words(&view::adb_auto_connect_text(now.adb_auto_connect_state));
        })
    };
    // Shows what the service now keeps; every row follows it.
    let show: Rc<dyn Fn(Result<Settings, crate::api::Failure>)> = {
        let (page, settings, follow) = (page.clone(), settings.clone(), follow.clone());
        let (command, port) = (adb_command.clone(), port.clone());
        Rc::new(move |r: Result<Settings, crate::api::Failure>| {
            page.show_failure(&tr("The setting was not changed"), r.as_ref().err());
            let now = match r {
                Ok(now) => now,
                Err(_) => match settings.borrow().clone() {
                    Some(kept) => kept,
                    None => return,
                },
            };
            follow(&now);
            command.set_label(&now.adb_connect());
            port.set_text(&now.adb_port.to_string());
            *settings.borrow_mut() = Some(now);
        })
    };
    let user_switch = |name: &'static str, title: String, subtitle: String| {
        let (ctx, show) = (ctx.clone(), show.clone());
        Switch::new(&title, &subtitle, move |on| {
            let show = show.clone();
            request(&ctx, move |c| c.switch(name, on), move |r| show(r));
        })
    };
    let developer = user_switch(
        "developer-mode",
        tr("Developer mode"),
        tr("Off by default. When on, adb on this computer connects to Android without asking in Android. The port is reachable only from this computer. Turn it off when you are done."),
    );
    developer_group.add(&developer.row);
    *developer_lock.borrow_mut() = Some(Lock::new(&developer.row));
    let auto_connect = user_switch(
        "adb-auto-connect",
        tr("Connect adb automatically"),
        tr("On by default. While developer mode is on, Android shows in adb devices and Android Studio without adb connect. After adb disconnect, it stays off until the adb server restarts."),
    );
    developer_group.add(&auto_connect.row);
    developer_group.add(&auto_connect_state);
    adb_row.set_subtitle_words(&tr(
        "While developer mode is on and Android is running, run this command:",
    ));
    adb_command.add_css_class("monospace");
    adb_row.add_suffix(&copy_button(&adb_command));
    developer_group.add(&adb_row);
    {
        let (ctx, show) = (ctx.clone(), show.clone());
        port.connect_apply(move |entry| {
            let value = entry.text().trim().to_string();
            let show = show.clone();
            request(&ctx, move |c| c.set("adb-port", &value), move |r| show(r));
        });
    }
    developer_group.add(&port);
    *switches.borrow_mut() = Some((developer, auto_connect));
    {
        let show = show.clone();
        request(ctx, |c| c.settings(), move |r| show(r));
    }
    // The settings are read again when the service's watch says they changed: a move of
    // auto-connect, a save from elsewhere, or a change of the organization's policy. The
    // switches, the state row and the lock follow it; the port is left alone, so a port being
    // typed is kept.
    follow_settings(&auto_connect_state, ctx, move |now| {
        follow(&now);
        let mut kept = settings.borrow_mut();
        if let Some(known) = kept.as_mut() {
            known.adb_auto_connect_state = now.adb_auto_connect_state;
            known.developer_mode = now.developer_mode;
            known.adb_auto_connect = now.adb_auto_connect;
            known.managed = now.managed;
        } else {
            *kept = Some(now);
        }
    });
    developer_group
}

/// The rows of the ARM apps section for Google's ARM translator: getting it, the notice while
/// it downloads, and Google's terms. They show only where dsa can fetch it.
#[derive(Clone)]
struct GoogleArm {
    get_row: adw::ActionRow,
    get: gtk::Button,
    busy: adw::ActionRow,
    terms: adw::ActionRow,
}

fn google_arm_rows(arm_group: &adw::PreferencesGroup) -> GoogleArm {
    let (get_row, get) = button_row(
        &tr("Google's ARM translator"),
        &tr("Installs the ARM translator from the Android emulator image Google offers for this Android version. Downloads about 2 GB from Google, under Google's Android SDK License, and keeps only the translator. Nothing is downloaded until you agree. DSA does not include or pass on Google's translator. A package built from another translator, such as Digitalis, does the same job."),
        &tr("Get"),
    );
    get.add_css_class("suggested-action");
    let busy = action_row(&view::arm_google_busy_text(), "");
    let terms = link_row(
        &tr("Android SDK License"),
        &tr("Google's terms for the emulator image the translator comes from."),
    );
    for row in [&get_row, &busy, &terms] {
        row.set_visible(false);
        arm_group.add(row);
    }
    GoogleArm {
        get_row,
        get,
        busy,
        terms,
    }
}

impl GoogleArm {
    /// Shows the rows where dsa can fetch Google's translator, and hides them elsewhere.
    fn offer(&self, available: bool) {
        self.get_row.set_visible(available);
        self.terms.set_visible(available);
    }

    /// Asks first, saying where the download comes from and under which terms, then fetches
    /// the translator and shows the section as dsa reports it.
    fn connect(
        &self,
        ctx: &Shared,
        show: Rc<dyn Fn(Result<crate::model::ArmTranslation, crate::api::Failure>)>,
    ) {
        let this = self.clone();
        let asking = ctx.clone();
        self.get.connect_clicked(move |_| {
            let (this, ctx, show) = (this.clone(), asking.clone(), show.clone());
            confirm(
                &asking,
                &tr("Get Google's ARM translator?"),
                &view::arm_google_notice(),
                &tr("Accept and download"),
                false,
                move || {
                    this.busy.set_visible(true);
                    this.get_row.set_sensitive(false);
                    let (this, show) = (this.clone(), show.clone());
                    request(
                        &ctx,
                        |c| c.fetch_google_arm_translator(),
                        move |r| {
                            this.busy.set_visible(false);
                            this.get_row.set_sensitive(true);
                            show(r);
                        },
                    );
                },
            );
        });
        let ctx = ctx.clone();
        self.terms.connect_activated(move |_| {
            open_page(&ctx, crate::model::GOOGLE_ARM_TERMS_URL);
        });
    }
}

/// The Google Play item: whether Google's apps are installed, installing and removing them,
/// Google's terms and how to register this device with Google. Install is off while the
/// organization's policy forbids Google Play (the row shows the lock), and otherwise, with the
/// reason, while microG is installed. Returns what reads where Google Play stands again; after
/// an install or removal it runs `reload_stores`, so the microG row follows.
fn google_play(
    ctx: &Shared,
    page: &Rc<Page>,
    reload_stores: ReloadStores,
    followers: &Followers,
) -> Rc<dyn Fn()> {
    let gapps_group = group(
        &tr("Google Play"),
        Some(&tr("Google Play services and the Play Store are not part of DSA. When you ask, DSA downloads LiteGapps Core, a public package of Google's apps, and installs it in your Android. Without it, the rest of DSA works as before.")),
    );
    let (status_row, status) = value_row(&tr("Status"), "");
    gapps_group.add(&status_row);
    let busy_row = action_row(&view::gapps_busy_text(), "");
    busy_row.set_visible(false);
    gapps_group.add(&busy_row);
    let restart = action_row(
        &tr("Restart Android to apply"),
        &tr("Android started before this change. Stop and start Android for Google Play to follow it."),
    );
    restart.set_visible(false);
    gapps_group.add(&restart);
    let blocked = action_row("", "");
    blocked.set_visible(false);
    gapps_group.add(&blocked);
    let (install_row, install) = button_row(
        &tr("Install Google Play"),
        &tr("Downloads LiteGapps Core for your Android version (about 120 to 260 MB) from the LiteGapps project, checks it and installs it. Android starts if it is not running. Google Play is there from the next start of Android."),
        &tr("Install"),
    );
    install.add_css_class("suggested-action");
    gapps_group.add(&install_row);
    let install_lock = Lock::new(&install_row);
    let (remove_row, remove) = button_row(
        &tr("Remove Google Play"),
        &tr("Deletes Google's apps from your add-on disk. They are gone from the next start of Android."),
        &tr("Remove"),
    );
    remove.add_css_class("destructive-action");
    gapps_group.add(&remove_row);
    let terms = link_row(
        &tr("Google's terms"),
        &tr("Google's apps belong to Google and follow Google's terms. DSA does not distribute them: it downloads the public LiteGapps package when you ask."),
    );
    gapps_group.add(&terms);
    let register = link_row(
        &tr("Register this device with Google"),
        &tr("Google has not certified this Android, so Google may refuse to sign you in until you register it. Open Google's registration page, sign in with your Google account and enter the Android ID below."),
    );
    gapps_group.add(&register);
    let (id_row, id) = value_row(&tr("Android ID"), "");
    gapps_group.add(&id_row);
    page.add(&gapps_group);

    let now: Rc<RefCell<Option<crate::model::Gapps>>> = Rc::default();
    let busy: Rc<Cell<bool>> = Rc::default();
    // Whether the organization's policy lets Google Play be installed; removing it stays open.
    let allowed = Rc::new(Cell::new(true));
    // The buttons and the reason Install is off follow what is installed and the policy, and
    // neither button works while a request is under way.
    let buttons: Rc<dyn Fn()> = {
        let (now, busy, allowed, blocked) =
            (now.clone(), busy.clone(), allowed.clone(), blocked.clone());
        Rc::new(move || {
            let now = now.borrow().as_ref().map(|g| g.under_policy(allowed.get()));
            let busy = busy.get();
            install_row.set_sensitive(now.as_ref().is_some_and(|g| g.can_install(busy)));
            remove_row.set_sensitive(now.as_ref().is_some_and(|g| g.can_remove(busy)));
            if let Some(gapps) = &now {
                blocked.set_title_words(&view::gapps_blocked_text(gapps));
                blocked.set_visible(gapps.blocked());
            }
        })
    };
    {
        let buttons = buttons.clone();
        followers
            .borrow_mut()
            .push(Rc::new(move |settings: &Settings| {
                allowed.set(settings.google_play_allowed);
                install_lock.set(!settings.google_play_allowed);
                buttons();
            }));
    }
    let show: Rc<dyn Fn(String, Result<crate::model::Gapps, crate::api::Failure>)> = {
        let (page, now, buttons) = (page.clone(), now.clone(), buttons.clone());
        Rc::new(
            move |failed: String, r: Result<crate::model::Gapps, crate::api::Failure>| {
                page.show_failure(&failed, r.as_ref().err());
                if let Ok(gapps) = r {
                    status.set_label(&view::gapps_status(&gapps));
                    status_row.set_subtitle_words(&view::gapps_source(&gapps));
                    restart.set_visible(gapps.restart_needed);
                    id.set_label(gapps.device_id.as_deref().unwrap_or_default());
                    id_row.set_subtitle_words(&view::gapps_device_id(&gapps));
                    *now.borrow_mut() = Some(gapps);
                }
                buttons();
            },
        )
    };
    {
        let (ctx, show, busy, buttons, reload_stores) = (
            ctx.clone(),
            show.clone(),
            busy.clone(),
            buttons.clone(),
            reload_stores.clone(),
        );
        install.connect_clicked(move |_| {
            busy.set(true);
            busy_row.set_visible(true);
            buttons();
            let (show, busy, busy_row, reload_stores) = (
                show.clone(),
                busy.clone(),
                busy_row.clone(),
                reload_stores.clone(),
            );
            request(
                &ctx,
                |c| c.install_gapps(),
                move |r| {
                    busy.set(false);
                    busy_row.set_visible(false);
                    show(tr("Google Play was not installed"), r);
                    if let Some(reload) = reload_stores.borrow().as_ref() {
                        reload();
                    }
                },
            );
        });
    }
    {
        let (ctx, show, busy, buttons, reload_stores) = (
            ctx.clone(),
            show.clone(),
            busy.clone(),
            buttons.clone(),
            reload_stores.clone(),
        );
        remove.connect_clicked(move |_| {
            busy.set(true);
            buttons();
            let (show, busy, reload_stores) = (show.clone(), busy.clone(), reload_stores.clone());
            request(
                &ctx,
                |c| c.remove_gapps(),
                move |r| {
                    busy.set(false);
                    show(tr("Google Play was not removed"), r);
                    if let Some(reload) = reload_stores.borrow().as_ref() {
                        reload();
                    }
                },
            );
        });
    }
    {
        let (ctx, now) = (ctx.clone(), now.clone());
        terms.connect_activated(move |_| {
            let url = now.borrow().as_ref().map(|g| g.terms_url.clone());
            open_page(
                &ctx,
                &url.unwrap_or_else(|| crate::model::GAPPS_TERMS_URL.into()),
            );
        });
    }
    {
        let (ctx, now) = (ctx.clone(), now.clone());
        register.connect_activated(move |_| {
            let url = now.borrow().as_ref().map(|g| g.registration_url.clone());
            open_page(
                &ctx,
                &url.unwrap_or_else(|| crate::model::GAPPS_REGISTRATION_URL.into()),
            );
        });
    }
    let reload: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        Rc::new(move || {
            let show = show.clone();
            request(
                &ctx,
                |c| c.gapps(),
                move |r| show(tr("Where Google Play stands could not be read"), r),
            );
        })
    };
    reload();
    reload
}

/// microG and the alternative stores, under Google Play. microG has a group of its own, since it
/// is no store but stands in for the Google services apps are built on; the stores are in the
/// next. Each has a row with its plain name
/// (no logo, as each name is its owner's trademark), where it stands, and Install or Open.
/// A store is removed from the app list like any other app. Install is off while the
/// organization's policy forbids the stores and microG (each row shows the lock), and
/// otherwise, with the reason, for microG while Google Play is installed. Returns what reads
/// where the stores stand again; after microG is installed it runs `reload_gapps`, so the
/// Google Play item follows.
fn alt_stores(
    ctx: &Shared,
    page: &Rc<Page>,
    reload_gapps: Rc<dyn Fn()>,
    followers: &Followers,
) -> Rc<dyn Fn()> {
    let foundation_group = group(
        &tr("Replacement for Google services"),
        Some(&tr("microG is not a store. Many apps use Google services for notifications and location, and microG takes their place so that those apps work without Google Play. Some apps do not work with it. It becomes part of Android from its next start. It cannot be installed together with Google Play, because both take the same package names.")),
    );
    page.add(&foundation_group);
    let stores_group = group(
        &tr("Alternative stores"),
        Some(&tr("DSA downloads a store from its official site, checks who signed it, and installs it like any other app. DSA does not ship these stores, and each name is a trademark of its owner. Installed stores appear in the app list like any other app, and you uninstall them there.")),
    );
    page.add(&stores_group);
    // microG is a part of the system, so it is not in the list of apps to remove it there.
    let (remove_row, remove) = button_row(&tr("Remove microG"), "", &tr("Remove"));
    remove.add_css_class("destructive-action");
    type Row = (adw::ActionRow, gtk::Button, gtk::Button, Lock);
    let rows: Rc<Vec<Row>> = Rc::new(
        crate::model::AltStore::defaults()
            .iter()
            .map(|store| {
                let (row, install) = button_row(&store.name, "", &tr("Install"));
                install.add_css_class("suggested-action");
                let open = item_button(&tr("Open"), &store.name);
                open.set_visible(false);
                row.add_suffix(&open);
                if store.foundation {
                    foundation_group.add(&row);
                    foundation_group.add(&remove_row);
                } else {
                    stores_group.add(&row);
                }
                let lock = Lock::new(&row);
                (row, install, open, lock)
            })
            .collect(),
    );
    let now: Rc<RefCell<Vec<crate::model::AltStore>>> =
        Rc::new(RefCell::new(crate::model::AltStore::defaults()));
    let installing: Rc<RefCell<Option<String>>> = Rc::default();
    let failures: Rc<RefCell<Vec<(String, crate::api::Failure)>>> = Rc::default();
    // Whether the organization's policy lets the stores be installed. An installed store
    // still opens; it is removed from the app list like any other app.
    let allowed = Rc::new(Cell::new(true));
    // Every row follows what is installed; no button works while a store is being installed.
    let show: Rc<dyn Fn()> = {
        let (rows, now, installing, failures, allowed) = (
            rows.clone(),
            now.clone(),
            installing.clone(),
            failures.clone(),
            allowed.clone(),
        );
        let (remove_row, remove) = (remove_row.clone(), remove.clone());
        Rc::new(move || {
            let busy = installing.borrow().is_some();
            let microg = now.borrow().iter().find(|store| store.foundation).cloned();
            remove_row.set_visible(microg.as_ref().is_some_and(|store| store.installed));
            remove.set_sensitive(microg.is_some_and(|store| store.can_remove(busy)));
            for (store, (row, install, open, lock)) in now.borrow().iter().zip(rows.iter()) {
                let store = &store.under_policy(allowed.get());
                let failures = failures.borrow();
                let failure = failures
                    .iter()
                    .find(|(id, _)| id == &store.id)
                    .map(|(_, f)| f);
                let this = installing.borrow().as_deref() == Some(store.id.as_str());
                row.set_title_words(&store.name);
                let mut status = view::alt_store_status(store, this, failure);
                if !this && failure.is_none() {
                    if let Some(updated) = view::alt_store_updated(store, super::backup::local_time)
                    {
                        status = format!("{status}\n{updated}");
                    }
                }
                lock.set_subtitle_words(&status);
                lock.set(!allowed.get());
                install.set_visible(store.offers_install());
                install.set_sensitive(store.can_install(busy));
                open.set_visible(store.installed);
                open.set_sensitive(store.can_open(busy));
            }
        })
    };
    {
        let show = show.clone();
        followers
            .borrow_mut()
            .push(Rc::new(move |settings: &Settings| {
                allowed.set(settings.alternative_stores_allowed);
                show();
            }));
    }
    for (index, (_, install, open, _)) in rows.iter().enumerate() {
        {
            let (ctx, now, installing, failures, show, reload_gapps) = (
                ctx.clone(),
                now.clone(),
                installing.clone(),
                failures.clone(),
                show.clone(),
                reload_gapps.clone(),
            );
            install.connect_clicked(move |_| {
                let Some(id) = now.borrow().get(index).map(|s| s.id.clone()) else {
                    return;
                };
                *installing.borrow_mut() = Some(id.clone());
                failures.borrow_mut().retain(|(f, _)| f != &id);
                show();
                let (now, installing, failures, show, reload_gapps) = (
                    now.clone(),
                    installing.clone(),
                    failures.clone(),
                    show.clone(),
                    reload_gapps.clone(),
                );
                let asked = id.clone();
                request(
                    &ctx,
                    move |c| c.install_store(&asked),
                    move |r| {
                        *installing.borrow_mut() = None;
                        let microg = id == "microg";
                        match r {
                            Ok(stores) if !stores.is_empty() => *now.borrow_mut() = stores,
                            Ok(_) => {}
                            Err(failure) => failures.borrow_mut().push((id, failure)),
                        }
                        show();
                        if microg {
                            reload_gapps();
                        }
                    },
                );
            });
        }
        {
            let (ctx, now, failures, show) =
                (ctx.clone(), now.clone(), failures.clone(), show.clone());
            open.connect_clicked(move |_| {
                let Some(store) = now.borrow().get(index).cloned() else {
                    return;
                };
                let (failures, show) = (failures.clone(), show.clone());
                let package = store.package.clone();
                request(
                    &ctx,
                    move |c| c.launch(&package),
                    move |r| {
                        failures.borrow_mut().retain(|(f, _)| f != &store.id);
                        if let Err(failure) = r {
                            failures.borrow_mut().push((store.id, failure));
                        }
                        show();
                    },
                );
            });
        }
    }
    {
        let (ctx, now, installing, failures, show, reload_gapps) = (
            ctx.clone(),
            now.clone(),
            installing.clone(),
            failures.clone(),
            show.clone(),
            reload_gapps.clone(),
        );
        remove.connect_clicked(move |_| {
            let is_app = now.borrow().iter().any(|store| store.user_app);
            let body = if is_app {
                tr("The accounts and data you put into microG are deleted.\n\nThis applies at once.")
            } else {
                tr("The accounts and data you put into microG are deleted.\n\nThis applies from the next start of Android.")
            };
            let (ctx2, now, installing, failures, show, reload_gapps) = (
                ctx.clone(),
                now.clone(),
                installing.clone(),
                failures.clone(),
                show.clone(),
                reload_gapps.clone(),
            );
            confirm(&ctx, &tr("Remove microG?"), &body, &tr("Remove"), true, move || {
                // No button works meanwhile; no row says it is being installed.
                *installing.borrow_mut() = Some(String::new());
                failures.borrow_mut().retain(|(id, _)| id != "microg");
                show();
                let (now, installing, failures, show, reload_gapps) = (
                    now.clone(),
                    installing.clone(),
                    failures.clone(),
                    show.clone(),
                    reload_gapps.clone(),
                );
                request(
                    &ctx2,
                    |client| client.remove_microg(),
                    move |answer| {
                        *installing.borrow_mut() = None;
                        match answer {
                            Ok(stores) if !stores.is_empty() => *now.borrow_mut() = stores,
                            Ok(_) => {}
                            Err(failure) => {
                                failures.borrow_mut().push(("microg".into(), failure));
                            }
                        }
                        show();
                        reload_gapps();
                    },
                );
            });
        });
    }
    show();
    let reload: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        Rc::new(move || {
            let (now, show) = (now.clone(), show.clone());
            request(
                &ctx,
                |c| c.stores(),
                move |r| {
                    if let Ok(stores) = r {
                        // The rows are the core's list, which the service answers in the same order.
                        if stores.len() == now.borrow().len() {
                            *now.borrow_mut() = stores;
                        }
                    }
                    show();
                },
            );
        })
    };
    reload();
    reload
}

/// The protected content item: whether Widevine is installed, taking it from Google's image
/// with the user's agreement, removing it, and what L3 means for streaming.
fn widevine(ctx: &Shared, page: &Rc<Page>) {
    let group_ = group(
        &tr("Protected content"),
        Some(&tr("Widevine lets streaming apps play protected video. DSA does not include or pass on Widevine. When you ask, your computer takes it unchanged from Google's emulator image.")),
    );
    let (status_row, status) = value_row(&tr("Status"), "");
    group_.add(&status_row);
    let busy_row = action_row(&view::widevine_busy_text(), "");
    busy_row.set_visible(false);
    group_.add(&busy_row);
    let restart = action_row(
        &tr("Restart Android to apply"),
        &tr(
            "Android started before this change. Stop and start Android for Widevine to follow it.",
        ),
    );
    restart.set_visible(false);
    group_.add(&restart);
    let quality = action_row(&tr("Standard definition only"), &view::widevine_quality());
    group_.add(&quality);
    let (install_row, install) = button_row(
        &tr("Get Widevine"),
        &tr("Downloads about 2 GB from Google, under Google's Android SDK License, and keeps only Widevine. Nothing is downloaded until you agree. Widevine is there from the next start of Android."),
        &tr("Get"),
    );
    install.add_css_class("suggested-action");
    group_.add(&install_row);
    let (remove_row, remove) = button_row(
        &tr("Remove Widevine"),
        &tr("Removes the module and the device certificates it kept, from the next start of Android."),
        &tr("Remove"),
    );
    remove.add_css_class("destructive-action");
    group_.add(&remove_row);
    let terms = link_row(
        &tr("Android SDK License"),
        &tr(
            "Widevine is Google's software and follows Google's terms. DSA does not distribute it.",
        ),
    );
    group_.add(&terms);
    page.add(&group_);

    let now: Rc<RefCell<Option<crate::model::Widevine>>> = Rc::default();
    let busy: Rc<Cell<bool>> = Rc::default();
    let buttons: Rc<dyn Fn()> = {
        let (now, busy) = (now.clone(), busy.clone());
        Rc::new(move || {
            let (now, busy) = (now.borrow(), busy.get());
            install_row.set_sensitive(now.as_ref().is_none_or(|w| w.can_install(busy)) && !busy);
            remove_row.set_sensitive(now.as_ref().is_some_and(|w| w.can_remove(busy)));
        })
    };
    let show: Rc<dyn Fn(String, Result<crate::model::Widevine, crate::api::Failure>)> = {
        let (page, now, buttons) = (page.clone(), now.clone(), buttons.clone());
        Rc::new(
            move |failed: String, r: Result<crate::model::Widevine, crate::api::Failure>| {
                page.show_failure(&failed, r.as_ref().err());
                if let Ok(widevine) = r {
                    status.set_label(&view::widevine_status(&widevine));
                    restart.set_visible(widevine.restart_needed);
                    *now.borrow_mut() = Some(widevine);
                }
                buttons();
            },
        )
    };
    {
        let (ctx, show, busy, buttons) = (ctx.clone(), show.clone(), busy.clone(), buttons.clone());
        install.connect_clicked(move |_| {
            let (asking, show, busy, buttons, busy_row) = (
                ctx.clone(),
                show.clone(),
                busy.clone(),
                buttons.clone(),
                busy_row.clone(),
            );
            confirm(
                &ctx,
                &tr("Get Widevine from Google?"),
                &view::widevine_notice(),
                &tr("Accept and download"),
                false,
                move || {
                    busy.set(true);
                    busy_row.set_visible(true);
                    buttons();
                    let (show, busy, busy_row) = (show.clone(), busy.clone(), busy_row.clone());
                    request(
                        &asking,
                        |c| c.install_widevine(),
                        move |r| {
                            busy.set(false);
                            busy_row.set_visible(false);
                            show(tr("Widevine was not installed"), r);
                        },
                    );
                },
            );
        });
    }
    {
        let (ctx, show, busy, buttons) = (ctx.clone(), show.clone(), busy.clone(), buttons.clone());
        remove.connect_clicked(move |_| {
            busy.set(true);
            buttons();
            let (show, busy) = (show.clone(), busy.clone());
            request(
                &ctx,
                |c| c.remove_widevine(),
                move |r| {
                    busy.set(false);
                    show(tr("Widevine was not removed"), r);
                },
            );
        });
    }
    {
        let ctx = ctx.clone();
        terms.connect_activated(move |_| open_page(&ctx, crate::model::WIDEVINE_TERMS_URL));
    }
    request(
        ctx,
        |c| c.widevine(),
        move |r| show(tr("Where Widevine stands could not be read"), r),
    );
}

/// Opens a web page in the user's browser, or says why it cannot.
fn open_page(ctx: &Shared, url: &str) {
    if let Err(error) =
        gtk::gio::AppInfo::launch_default_for_uri(url, None::<&gtk::gio::AppLaunchContext>)
    {
        tell(ctx, &tr("The page could not be opened"), error.message());
    }
}

fn apply(s: &Switches, now: &Settings) {
    s.file_sharing.set(now.file_sharing);
    for (folder, switch) in &s.folders {
        switch.set(now.shared_folders.iter().any(|f| f == folder));
        switch.row.set_sensitive(now.file_sharing);
    }
    s.links.set(now.links_in_android);
    s.clipboard.set(now.clipboard);
    s.arm.set(now.arm_translation);
    s.freeze.set(now.freeze);
    s.input_trace.set(now.input_trace);
    s.resize_trace.set(now.resize_trace);
    s.root_elevation.set(now.root_elevation);
    let elevation_managed = now.is_managed(crate::model::managed_names::ROOT_ELEVATION);
    s.root_elevation_lock.set(elevation_managed);
    s.root_elevation.row.set_sensitive(!elevation_managed);
    s.root_approval.set(
        &view::root_approval_choices(),
        view::root_approval_index(&now.root_approval),
    );
    // The mode does nothing while root elevation is off for the computer, and cannot be
    // changed while the organization's policy decides it.
    let approval_managed = now.is_managed(crate::model::managed_names::ROOT_APPROVAL);
    s.root_approval_lock.set(approval_managed);
    s.root_approval
        .row
        .set_sensitive(now.root_elevation && !approval_managed);
    if s.root_at_start.get().is_none() {
        s.root_at_start.set(Some(now.root_elevation));
    }
    s.root_restart.set_visible(view::root_restart_needed(
        s.root_at_start.get(),
        now.root_elevation,
    ));
    match view::root_record_notice(now.root_approver_unrecorded) {
        Some((title, subtitle)) => {
            s.root_record.set_title_words(&title);
            s.root_record.set_subtitle_words(&subtitle);
            s.root_record.set_visible(true);
        }
        None => s.root_record.set_visible(false),
    }
    s.root_log
        .set_subtitle_words(&view::root_log_text(now.log_dir.as_deref()));
}
