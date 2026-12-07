//! What every page is built from: running a request off the main thread, the rows and
//! groups of a GNOME Settings page, the banner that says what went wrong, and the questions
//! the app asks.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::api::Failure;
use crate::i18n::tr;
use crate::model::Client;
use crate::view;

/// What the pages share: the client of the local API and the window they are in.
pub struct Ctx {
    pub client: Client,
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    /// The app whose row the Apps page opens and brings into view the next time it lists the
    /// apps, as `--app` asks.
    pub focus_app: RefCell<Option<String>>,
    /// The widget whose stack the next widget the Widgets page places joins, as a widget's
    /// Create widget stack asks (`--stack-with`); 0 for none.
    pub stack_with: std::cell::Cell<i32>,
}

pub type Shared = Rc<Ctx>;

impl Ctx {
    /// Says `text` for a moment at the bottom of the window, and to a screen reader, which
    /// would not hear a toast that takes no focus.
    pub fn toast(&self, text: &str) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        self.toasts.add_toast(toast);
        announce(&self.window, text, false);
    }
}

/// Has a screen reader say `text` now, through GTK's announcements (GTK 4.14 and later). The
/// app builds against GTK 4.12, which has none, so the function is looked up when the app runs;
/// with an older GTK nothing is said and the text stays on screen as before. An `important`
/// text (something that went wrong) is read at once; any other waits its turn.
pub fn announce(widget: &impl IsA<gtk::Widget>, text: &str, important: bool) {
    use gtk::glib::translate::ToGlibPtr;
    use std::os::raw::{c_char, c_int};
    type AnnounceFn = unsafe extern "C" fn(*mut gtk::ffi::GtkAccessible, *const c_char, c_int);
    static FOUND: std::sync::OnceLock<Option<AnnounceFn>> = std::sync::OnceLock::new();
    let found = *FOUND.get_or_init(|| {
        // SAFETY: dlsym only looks the name up in what the process has loaded.
        let symbol =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"gtk_accessible_announce".as_ptr()) };
        // SAFETY: GTK's gtk_accessible_announce takes an accessible, a message and a priority.
        (!symbol.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut libc::c_void, AnnounceFn>(symbol) })
    });
    let (Some(call), Ok(message)) = (found, std::ffi::CString::new(text.trim())) else {
        return;
    };
    if message.as_bytes().is_empty() {
        return;
    }
    let widget: &gtk::Widget = widget.upcast_ref();
    let accessible: &gtk::Accessible = widget.upcast_ref();
    // GTK's announcement priorities: 0 low, 1 medium, 2 high.
    let priority: c_int = if important { 2 } else { 1 };
    // SAFETY: the widget and the message live through the call, and GTK copies the message.
    unsafe { call(accessible.to_glib_none().0, message.as_ptr(), priority) };
}

/// Shows `text` on `banner` and tells a screen reader, when the banner opens or its words
/// change: a banner takes no focus, so nothing else would say it.
pub fn reveal_banner(banner: &adw::Banner, text: &str) {
    let changed = !banner.is_revealed() || banner.title().as_str() != text;
    banner.set_title(text);
    banner.set_revealed(true);
    if changed {
        announce(banner, text, true);
    }
}

/// The accessible name `label` gets in its own words: for a button that shows only an icon,
/// or that says one word in every row of a list.
pub fn accessible_name(widget: &impl IsA<gtk::Accessible>, label: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(label)]);
}

/// Tells a screen reader, with `widget`'s description, that changing it asks for an
/// administrator's permission. The page says so in its group's description, which a screen
/// reader does not read with the control. `subtitle` is what the control's description says
/// already (its row's subtitle), which the description keeps first.
pub fn needs_administrator(widget: &impl IsA<gtk::Accessible>, subtitle: &str) {
    let why = tr("This setting applies to every user of this computer, so changing it asks for an administrator's permission.");
    let description = if subtitle.is_empty() {
        why
    } else {
        format!("{subtitle}\n{why}")
    };
    widget.update_property(&[gtk::accessible::Property::Description(&description)]);
}

/// A flat button that shows only `icon`, with `label` as its tool tip and as the name a screen
/// reader says. A tool tip alone gives it no name.
pub fn icon_button(icon: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(label));
    button.add_css_class("flat");
    accessible_name(&button, label);
    button
}

/// A button that says `label` in a row of a list, named for a screen reader as `label` and
/// `item`, such as "Open, Notes": every row has one, and "Open" alone does not say whose.
pub fn item_button(label: &str, item: &str) -> gtk::Button {
    let button = button(label);
    accessible_name(&button, &view::item_name(label, item));
    button
}

/// The first label under `root` that says `text`.
fn find_label(root: &gtk::Widget, text: &str) -> Option<gtk::Label> {
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            if label.label().as_str() == text {
                return Some(label.clone());
            }
        }
        if let Some(found) = find_label(&widget, text) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// A label that a screen reader lists as a heading of `level`.
fn heading_label(text: &str, level: i32) -> gtk::Label {
    let heading: gtk::Label = glib::Object::builder()
        .property("accessible-role", gtk::AccessibleRole::Heading)
        .property("label", text)
        .property("use-markup", false)
        .build();
    heading.update_property(&[gtk::accessible::Property::Level(level)]);
    heading
}

/// Makes the title of `group` a heading of the second level, under the page's title. A
/// screen reader lists a page's headings and jumps between them, and libadwaita draws a
/// group's title as a plain label. The role of a GTK widget is fixed when it is made, so the
/// title is drawn by a heading label in the same place, with the same style, and libadwaita's
/// own label is hidden. A libadwaita whose title is a heading already only gets the level.
fn mark_group_heading(group: &adw::PreferencesGroup, text: &str) {
    let Some(title) = find_label(group.upcast_ref(), text) else {
        return;
    };
    if title.accessible_role() == gtk::AccessibleRole::Heading {
        title.update_property(&[gtk::accessible::Property::Level(2)]);
        return;
    }
    let Some(parent) = title.parent().and_then(|p| p.downcast::<gtk::Box>().ok()) else {
        return;
    };
    let heading = heading_label(text, 2);
    heading.set_wrap(title.wraps());
    heading.set_wrap_mode(title.wrap_mode());
    heading.set_xalign(title.xalign());
    heading.set_halign(title.halign());
    let classes: Vec<String> = title.css_classes().iter().map(|c| c.to_string()).collect();
    let classes: Vec<&str> = classes.iter().map(String::as_str).collect();
    heading.set_css_classes(&classes);
    parent.insert_child_after(&heading, title.prev_sibling().as_ref());
    title.set_visible(false);
}

/// The title of a page in its header bar, which a screen reader lists as the page's first
/// heading, as the Windows settings app's page title is.
pub fn page_title(text: &str) -> gtk::Label {
    let title = heading_label(text, 1);
    title.set_single_line_mode(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.add_css_class("title");
    title
}

/// Runs `work` on a worker thread, so a request that waits for the service never holds the
/// window, then `done` with its result on the main thread.
pub fn spawn<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    glib::spawn_future_local(async move {
        if let Ok(value) = gio::spawn_blocking(work).await {
            done(value);
        }
    });
}

/// Runs a request of the client on a worker thread.
pub fn request<T: Send + 'static>(
    ctx: &Shared,
    work: impl FnOnce(Client) -> Result<T, Failure> + Send + 'static,
    done: impl FnOnce(Result<T, Failure>) + 'static,
) {
    let client = ctx.client.clone();
    spawn(move || work(client), done);
}

/// A page of groups with a banner above it that says what went wrong.
pub struct Page {
    pub root: gtk::Box,
    pub prefs: adw::PreferencesPage,
    pub banner: adw::Banner,
}

impl Default for Page {
    fn default() -> Page {
        Page::new()
    }
}

impl Page {
    pub fn new() -> Page {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let banner = adw::Banner::builder()
            .revealed(false)
            .use_markup(false)
            .build();
        let prefs = adw::PreferencesPage::new();
        prefs.set_vexpand(true);
        root.append(&banner);
        root.append(&prefs);
        Page {
            root,
            prefs,
            banner,
        }
    }

    pub fn add(&self, group: &adw::PreferencesGroup) {
        self.prefs.add(group);
    }

    /// Shows what went wrong, or hides the banner when `failure` is `None`.
    pub fn show_failure(&self, title: &str, failure: Option<&Failure>) {
        match failure {
            Some(failure) => {
                let detail = view::problem_text(failure).replace('\n', " ");
                reveal_banner(&self.banner, &format!("{title}: {detail}"));
            }
            None => self.banner.set_revealed(false),
        }
    }
}

pub fn group(title: &str, description: Option<&str>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    if !title.is_empty() {
        group.set_title(title);
        mark_group_heading(&group, title);
    }
    if let Some(description) = description {
        group.set_description(Some(description));
    }
    group
}

pub fn action_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .use_markup(false)
        .build();
    if !subtitle.is_empty() {
        row.set_subtitle(subtitle);
    }
    row
}

/// A row that shows a property: its name as the title and its value under it, which can be
/// selected and copied.
pub fn property_row(title: &str) -> adw::ActionRow {
    let row = action_row(title, "");
    row.set_subtitle_selectable(true);
    row.add_css_class("property");
    row
}

/// A row with a box to type a value in.
pub fn entry_row(title: &str) -> adw::EntryRow {
    adw::EntryRow::builder()
        .title(title)
        .use_markup(false)
        .build()
}

/// A row that opens to show more rows under it.
pub fn expander_row(title: &str, subtitle: &str) -> adw::ExpanderRow {
    let row = adw::ExpanderRow::builder()
        .title(title)
        .use_markup(false)
        .build();
    if !subtitle.is_empty() {
        row.set_subtitle(subtitle);
    }
    row
}

/// A block of text at the top of a group, such as a device's name over its maker, spaced from
/// the rows below it as GNOME's About shows the device.
pub fn heading_block() -> gtk::Box {
    let block = gtk::Box::new(gtk::Orientation::Vertical, 4);
    block.set_margin_bottom(6);
    block
}

/// The content of a window a page opens, such as a picker: a column spaced from the window's
/// edges and between its parts as libadwaita's dialogs are.
pub fn dialog_content() -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content
}

/// A row that shows a value on its right, which can be selected and copied.
pub fn value_row(title: &str, value: &str) -> (adw::ActionRow, gtk::Label) {
    let row = action_row(title, "");
    let label = gtk::Label::builder()
        .label(value)
        .selectable(true)
        .wrap(true)
        .xalign(1.0)
        .build();
    label.add_css_class("dim-label");
    row.add_suffix(&label);
    (row, label)
}

/// A flat copy button that puts what `source` shows at the moment of the click on the
/// clipboard, and shows a check mark for a moment so the user sees that the copy happened.
pub fn copy_button(source: &gtk::Label) -> gtk::Button {
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text(tr("Copy"))
        .valign(gtk::Align::Center)
        .build();
    copy.add_css_class("flat");
    copy.update_property(&[gtk::accessible::Property::Label(&tr("Copy"))]);
    let source = source.clone();
    copy.connect_clicked(move |button| {
        button.clipboard().set_text(&source.label());
        // The check mark is only seen; a screen reader says it in words.
        announce(button, &tr("Copied"), false);
        button.set_icon_name("object-select-symbolic");
        let button = button.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            button.set_icon_name("edit-copy-symbolic");
        });
    });
    copy
}

/// A row that shows one command in monospaced, selectable text, with a copy button that
/// copies exactly that command.
pub fn command_row(command: &str) -> (adw::ActionRow, gtk::Label) {
    let row = action_row("", "");
    let label = gtk::Label::builder()
        .label(command)
        .selectable(true)
        .wrap(true)
        .xalign(0.0)
        .hexpand(true)
        .build();
    label.add_css_class("monospace");
    row.add_prefix(&label);
    row.add_suffix(&copy_button(&label));
    (row, label)
}

pub fn button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .build()
}

/// A row with a button on its right that the whole row activates. The button's name says the
/// row's title too: several rows have a Remove or a Get button, and a screen reader that
/// reads only "Remove" does not say what goes.
pub fn button_row(title: &str, subtitle: &str, label: &str) -> (adw::ActionRow, gtk::Button) {
    let row = action_row(title, subtitle);
    let button = if title.is_empty() || title == label {
        button(label)
    } else {
        item_button(label, title)
    };
    row.add_suffix(&button);
    row.set_activatable_widget(Some(&button));
    (row, button)
}

/// A row that opens something elsewhere, with the arrow GNOME Settings shows for it.
pub fn link_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = action_row(title, subtitle);
    row.set_activatable(true);
    row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
    row
}

/// A switch whose changes by the user run `changed`, and which [`Switch::set`] moves without
/// running it.
#[derive(Clone)]
pub struct Switch {
    pub row: adw::SwitchRow,
    quiet: Rc<Cell<bool>>,
}

impl Switch {
    pub fn new(title: &str, subtitle: &str, changed: impl Fn(bool) + 'static) -> Switch {
        let row = adw::SwitchRow::builder()
            .title(title)
            .use_markup(false)
            .build();
        if !subtitle.is_empty() {
            row.set_subtitle(subtitle);
        }
        let quiet = Rc::new(Cell::new(false));
        let q = quiet.clone();
        row.connect_active_notify(move |row| {
            if !q.get() {
                changed(row.is_active());
            }
        });
        Switch { row, quiet }
    }

    pub fn set(&self, on: bool) {
        self.quiet.set(true);
        self.row.set_active(on);
        self.quiet.set(false);
    }
}

/// A drop-down list whose choices by the user run `changed`, and which [`Combo::set`] moves
/// without running it.
#[derive(Clone)]
pub struct Combo {
    pub row: adw::ComboRow,
    quiet: Rc<Cell<bool>>,
}

impl Combo {
    pub fn new(title: &str, subtitle: &str, changed: impl Fn(u32) + 'static) -> Combo {
        let row = adw::ComboRow::builder()
            .title(title)
            .use_markup(false)
            .build();
        if !subtitle.is_empty() {
            row.set_subtitle(subtitle);
        }
        let quiet = Rc::new(Cell::new(false));
        let q = quiet.clone();
        row.connect_selected_notify(move |row| {
            if !q.get() && row.selected() != gtk::INVALID_LIST_POSITION {
                changed(row.selected());
            }
        });
        Combo { row, quiet }
    }

    /// Replaces the choices with `labels` and selects `selected`.
    pub fn set(&self, labels: &[String], selected: u32) {
        self.quiet.set(true);
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.row.set_model(Some(&gtk::StringList::new(&refs)));
        self.row.set_selected(selected);
        self.quiet.set(false);
    }
}

/// The lock GNOME shows on what cannot be changed, named for a screen reader and with a tool
/// tip that says the organization manages it.
pub fn lock_icon() -> gtk::Image {
    let icon = gtk::Image::from_icon_name("changes-prevent-symbolic");
    let text = view::managed_text();
    icon.set_tooltip_text(Some(&text));
    accessible_name(&icon, &text);
    icon
}

/// A row that says, with the lock, that the organization manages the settings of its group;
/// hidden until it does. A group of several rows shows it once instead of a lock on each.
pub fn managed_row() -> adw::ActionRow {
    let row = action_row(&view::managed_text(), "");
    row.add_prefix(&lock_icon());
    row.set_visible(false);
    row
}

/// The organization's lock on one row: while the setting is managed, the row shows the lock
/// before its title and "Managed by your organization" above its own subtitle. Whether the row
/// can be used is up to its page, which knows what else keeps it from being used.
#[derive(Clone)]
pub struct Lock {
    row: adw::ActionRow,
    icon: gtk::Image,
    subtitle: Rc<RefCell<String>>,
    managed: Rc<Cell<bool>>,
}

impl Lock {
    pub fn new(row: &impl IsA<adw::ActionRow>) -> Lock {
        let row: adw::ActionRow = row.clone().upcast();
        let icon = lock_icon();
        icon.set_visible(false);
        row.add_prefix(&icon);
        let subtitle = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
        Lock {
            row,
            icon,
            subtitle: Rc::new(RefCell::new(subtitle)),
            managed: Rc::default(),
        }
    }

    /// Shows the lock while `managed`, and takes it away when the policy no longer decides it.
    pub fn set(&self, managed: bool) {
        self.managed.set(managed);
        self.icon.set_visible(managed);
        self.show();
    }

    /// Changes what the row says under its title, keeping the lock's words above it.
    pub fn set_subtitle(&self, subtitle: &str) {
        *self.subtitle.borrow_mut() = subtitle.to_string();
        self.show();
    }

    fn show(&self) {
        let text = view::managed_subtitle(&self.subtitle.borrow(), self.managed.get());
        self.row.set_subtitle(&text);
    }
}

/// Reads the settings again each time the service's watch says they changed (a save, or a
/// change of the organization's policy), while `widget` is in a window, and hands them to
/// `apply`. A change told while a read is under way is read once more after it, so the last
/// one is never missed. Nothing is asked on a timer.
pub fn follow_settings(
    widget: &impl IsA<gtk::Widget>,
    ctx: &Shared,
    apply: impl Fn(crate::model::Settings) + 'static,
) {
    struct Reads {
        asking: Cell<bool>,
        again: Cell<bool>,
    }
    fn read(ctx: &Shared, reads: Rc<Reads>, apply: Rc<dyn Fn(crate::model::Settings)>) {
        reads.asking.set(true);
        let again = ctx.clone();
        request(
            ctx,
            |c| c.settings(),
            move |r| {
                reads.asking.set(false);
                if let Ok(now) = r {
                    apply(now);
                }
                if reads.again.replace(false) {
                    read(&again, reads, apply);
                }
            },
        );
    }
    let reads = Rc::new(Reads {
        asking: Cell::new(false),
        again: Cell::new(false),
    });
    let apply: Rc<dyn Fn(crate::model::Settings)> = Rc::new(apply);
    let shown = widget.upcast_ref::<gtk::Widget>().downgrade();
    let ctx = ctx.clone();
    follow_status(widget, move |news| {
        if !matches!(news, News::Settings) {
            return;
        }
        // A page the window no longer shows reads nothing; the page built in its place reads
        // the settings when it is made.
        if !shown.upgrade().is_some_and(|w| w.root().is_some()) {
            return;
        }
        if reads.asking.get() {
            reads.again.set(true);
            return;
        }
        read(&ctx, reads.clone(), apply.clone());
    });
}

/// Rows added to a group that are replaced together.
pub struct Rows {
    pub group: adw::PreferencesGroup,
    rows: RefCell<Vec<gtk::Widget>>,
}

impl Rows {
    pub fn new(group: adw::PreferencesGroup) -> Rc<Rows> {
        Rc::new(Rows {
            group,
            rows: RefCell::new(Vec::new()),
        })
    }

    pub fn clear(&self) {
        for row in self.rows.borrow_mut().drain(..) {
            self.group.remove(&row);
        }
    }

    pub fn add(&self, row: &impl IsA<gtk::Widget>) {
        self.group.add(row);
        self.rows.borrow_mut().push(row.clone().upcast());
    }

    /// Adds a row that only says `text`, for an empty list.
    pub fn note(&self, text: &str) {
        let row = action_row(text, "");
        row.add_css_class("dim-label");
        self.add(&row);
    }
}

/// An icon from PNG bytes, or `fallback` from the icon theme when there are none.
pub fn png_image(png: &[u8], fallback: &str, size: i32) -> gtk::Image {
    let texture = (!png.is_empty())
        .then(|| gtk::gdk::Texture::from_bytes(&glib::Bytes::from(png)).ok())
        .flatten();
    let image = match texture {
        Some(texture) => gtk::Image::from_paintable(Some(&texture)),
        None => gtk::Image::from_icon_name(fallback),
    };
    image.set_pixel_size(size);
    image
}

/// Asks before doing something that cannot be undone, and runs `then` when the user agrees.
pub fn confirm(
    ctx: &Shared,
    heading: &str,
    body: &str,
    action: &str,
    destructive: bool,
    then: impl Fn() + 'static,
) {
    let dialog = adw::MessageDialog::new(Some(&ctx.window), Some(heading), Some(body));
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("ok", action);
    if destructive {
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
    } else {
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    }
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        if response == "ok" {
            then();
        }
    });
    dialog.present();
}

/// Tells the user something that needs their attention.
pub fn tell(ctx: &Shared, heading: &str, body: &str) {
    let dialog = adw::MessageDialog::new(Some(&ctx.window), Some(heading), Some(body));
    dialog.add_response("ok", &tr("OK"));
    dialog.present();
}

/// Opens a folder in the file manager, or says why it cannot.
pub fn open_folder(ctx: &Shared, path: &std::path::Path) {
    if !path.is_dir() {
        tell(
            ctx,
            &tr("The folder could not be opened"),
            &crate::i18n::trf(
                "{0} does not exist yet, or you may not open it.",
                &[&path.display().to_string()],
            ),
        );
        return;
    }
    let uri = gio::File::for_path(path).uri();
    open_uri(ctx, &uri);
}

/// Opens `uri` in the program the desktop opens it with.
pub fn open_uri(ctx: &Shared, uri: &str) {
    if let Err(error) = gio::AppInfo::launch_default_for_uri(uri, None::<&gio::AppLaunchContext>) {
        tell(ctx, &tr("The folder could not be opened"), error.message());
    }
}

/// Starts a program of the desktop and does not wait for it. Returns why it could not.
pub fn start_program(command: &[&str]) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("no program")?; // not translated
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{program}: {e}"))
}

/// What the service's watch of the status says, for the pages that follow it
/// ([`follow_status`]).
pub enum News {
    /// The status as it is: when a watch begins, and at each change.
    Status(crate::model::Status),
    /// Settings were saved, or where adb auto-connect stands moved.
    Settings,
    /// The Android versions changed.
    AndroidVersions,
    /// The service cannot be reached until it starts listening again.
    Unreachable,
}

/// What a page does with each piece of news.
type Told = Rc<dyn Fn(&News)>;

/// A page's widget and what it does with the news, while the widget lives.
type Follower = (glib::WeakRef<gtk::Widget>, Told);

thread_local! {
    static FOLLOWERS: RefCell<Vec<Follower>> = RefCell::default();
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

/// Tells `told`, on the main thread, what the service's watch of the status says, for as long
/// as `widget` lives. One thread follows the watch for the whole app, started by the first
/// page that follows it (`dsa_cli::follow_status_json`): it says the status at once and again
/// at each change, and waits for the service to start listening between watches, so no page
/// asks on a timer.
pub fn follow_status(widget: &impl IsA<gtk::Widget>, told: impl Fn(&News) + 'static) {
    FOLLOWERS.with(|followers| {
        followers.borrow_mut().push((
            widget.upcast_ref::<gtk::Widget>().downgrade(),
            Rc::new(told),
        ))
    });
    if WATCHING.replace(true) {
        return;
    }
    let context = glib::MainContext::default();
    let started = std::thread::Builder::new()
        .name("dsa-settings-watch".into())
        .spawn(move || {
            let mut connector = match dsa_cli::connector(None) {
                Ok(connector) => connector,
                Err(why) => {
                    let line = serde_json::json!({ "event": "unreachable", "reason": why });
                    context.invoke(move || tell_followers(&line));
                    return;
                }
            };
            dsa_cli::follow_status_json(None, &mut *connector, |line| {
                context.invoke(move || tell_followers(&line));
            });
        });
    if started.is_err() {
        WATCHING.set(false);
    }
}

/// Hands one line of the watch to every page that follows it.
fn tell_followers(line: &serde_json::Value) {
    let news = match line["event"].as_str() {
        Some("status") => News::Status(crate::model::Status::read(line)),
        Some("settings") => News::Settings,
        Some("android_versions") => News::AndroidVersions,
        Some("unreachable") => News::Unreachable,
        _ => return,
    };
    let followers: Vec<Told> = FOLLOWERS.with(|followers| {
        let mut followers = followers.borrow_mut();
        followers.retain(|(widget, _)| widget.upgrade().is_some());
        followers.iter().map(|(_, told)| Rc::clone(told)).collect()
    });
    for told in followers {
        told(&news);
    }
}

/// Keeps a page of live numbers current while it is seen ([`view::LiveRefresh`]): `start`
/// starts the page's watch (a `dsa ... --watch` that says each change as it comes) when
/// `widget` is mapped in a window that is not suspended, and the watch is ended the moment the
/// widget is unmapped or its window is suspended (minimised, hidden or fully covered; GTK's
/// `GtkWindow:suspended`). The widget's and its window's own signals drive it; no timer does.
pub fn live(widget: &impl IsA<gtk::Widget>, start: Rc<dyn Fn() -> Option<std::process::Child>>) {
    struct Live {
        rule: view::LiveRefresh,
        watch: Option<std::process::Child>,
        window: Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>,
    }
    let state = Rc::new(RefCell::new(Live {
        rule: view::LiveRefresh::default(),
        watch: None,
        window: None,
    }));
    let widget = widget.upcast_ref::<gtk::Widget>().clone();

    let update: Rc<dyn Fn(&gtk::Widget)> = {
        let (state, start) = (state.clone(), start.clone());
        Rc::new(move |widget: &gtk::Widget| {
            let suspended = widget
                .root()
                .and_downcast::<gtk::Window>()
                .is_none_or(|w| w.is_suspended());
            let step = state.borrow_mut().rule.seen(widget.is_mapped(), suspended);
            match step {
                view::LiveStep::Start => {
                    let watch = start();
                    state.borrow_mut().watch = watch;
                }
                view::LiveStep::Stop => {
                    if let Some(mut watch) = state.borrow_mut().watch.take() {
                        let _ = watch.kill();
                        let _ = watch.wait();
                    }
                }
                view::LiveStep::Keep => {}
            }
        })
    };

    {
        let (state, update) = (state.clone(), update.clone());
        widget.connect_map(move |widget| {
            if let Some(window) = widget.root().and_downcast::<gtk::Window>() {
                let weak = widget.downgrade();
                let update = update.clone();
                let handler = window.connect_suspended_notify(move |_| {
                    if let Some(widget) = weak.upgrade() {
                        update(&widget);
                    }
                });
                if let Some((old, handler)) = state
                    .borrow_mut()
                    .window
                    .replace((window.downgrade(), handler))
                {
                    if let Some(old) = old.upgrade() {
                        old.disconnect(handler);
                    }
                }
            }
            update(widget);
        });
    }
    widget.connect_unmap(move |widget| {
        if let Some((window, handler)) = state.borrow_mut().window.take() {
            if let Some(window) = window.upgrade() {
                window.disconnect(handler);
            }
        }
        update(widget);
    });
}

/// What the main thread does with the lines a `dsa` watch queued since it last looked; it
/// returns whether the watch should go on.
type Batch = Box<dyn Fn(Vec<Result<String, crate::api::Failure>>) -> bool>;

/// What the main thread does with the lines of one `dsa` watch ([`line_sink`]).
struct LineHandler {
    items: std::sync::mpsc::Receiver<Result<String, crate::api::Failure>>,
    pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    batch: Batch,
    ended: Option<Box<dyn FnOnce()>>,
}

thread_local! {
    static LINE_HANDLERS: RefCell<std::collections::HashMap<u64, LineHandler>> =
        RefCell::default();
    static NEXT_LINES: Cell<u64> = const { Cell::new(0) };
}

/// The end of a [`line_sink`] that the reading thread holds: it queues each line and wakes the
/// main thread once for all that queued until the main thread takes them.
struct LineSink {
    id: u64,
    items: std::sync::mpsc::Sender<Result<String, crate::api::Failure>>,
    pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    context: glib::MainContext,
}

impl LineSink {
    fn send(&self, item: Result<String, crate::api::Failure>) -> bool {
        use std::sync::atomic::Ordering;
        if self.items.send(item).is_err() {
            return false;
        }
        if !self.pending.swap(true, Ordering::SeqCst) {
            let id = self.id;
            self.context.invoke(move || take_lines(id, false));
        }
        true
    }
}

impl Drop for LineSink {
    fn drop(&mut self) {
        let id = self.id;
        self.context.invoke(move || take_lines(id, true));
    }
}

/// On the main thread: hands what queued for watch `id` to its handler in one batch, and
/// when the watch `ended`, runs its end and forgets it.
fn take_lines(id: u64, ended: bool) {
    use std::sync::atomic::Ordering;
    let Some(mut handler) = LINE_HANDLERS.with(|handlers| handlers.borrow_mut().remove(&id)) else {
        return;
    };
    // Cleared before the queue is read, so a line queued meanwhile wakes the thread again.
    handler.pending.store(false, Ordering::SeqCst);
    let lines: Vec<_> = handler.items.try_iter().collect();
    let listening = lines.is_empty() || (handler.batch)(lines);
    if ended {
        if let Some(end) = handler.ended.take() {
            end();
        }
    } else if listening {
        LINE_HANDLERS.with(|handlers| handlers.borrow_mut().insert(id, handler));
    }
}

/// What to give [`crate::api::spawn_lines`] so its lines reach `batch` on the main thread as
/// they come. The thread that reads them wakes the main thread when a line is queued and none
/// is waiting to be taken, and `batch` gets everything queued by then: a busy watch costs one
/// call per wake, and a quiet one wakes nothing. No other thread waits. `batch` returns false
/// to stop listening; when the reading thread ends, `ended` runs.
pub fn line_sink(
    batch: impl Fn(Vec<Result<String, crate::api::Failure>>) -> bool + 'static,
    ended: impl FnOnce() + 'static,
) -> impl FnMut(Result<String, crate::api::Failure>) -> bool + Send + 'static {
    let (sender, items) = std::sync::mpsc::channel();
    let pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let id = NEXT_LINES.with(|next| {
        let id = next.get().wrapping_add(1);
        next.set(id);
        id
    });
    LINE_HANDLERS.with(|handlers| {
        handlers.borrow_mut().insert(
            id,
            LineHandler {
                items,
                pending: std::sync::Arc::clone(&pending),
                batch: Box::new(batch),
                ended: Some(Box::new(ended)),
            },
        )
    });
    let sink = LineSink {
        id,
        items: sender,
        pending,
        context: glib::MainContext::default(),
    };
    move |item| sink.send(item)
}
