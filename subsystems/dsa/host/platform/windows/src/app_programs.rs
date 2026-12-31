//! Each app's own programs: its window's and its processes', named after the app and signed by DSA.
//!
//! Windows' task manager, its firewall and other programs that tell programs apart go by the file
//! a process runs from. So every app has files in a folder of its own, one for each program, and
//! each is a further name (a hard link) of the program DSA installed:
//!
//! ```text
//! <DSA>\apps\<user>\<package>\<App> (DSA).exe                 dsa-app-window.exe
//! <DSA>\apps\<user>\<package>\en-US\<App> (DSA).exe.mui       its name and icon
//! <DSA>\apps\<user>\<package>\process\<App> (DSA).exe         dsa-process.exe
//! <DSA>\apps\<user>\<package>\process\en-US\<App> (DSA).exe.mui
//! <DSA>\apps\<user>\<package>\group\<App> (DSA).exe           dsa-app.exe, what the others are below
//! <DSA>\apps\<user>\<package>\group\en-US\<App> (DSA).exe.mui
//! <DSA>\apps\<user>\<package>\made.json                 what they were made from
//! ```
//!
//! The name says that the program is DSA's, as Windows has settings that go by a file name alone
//! ([`ends`]). The desktop shows the app's own name, from the file beside the program.
//!
//! Not a byte of the program differs, so its signature holds, and processes of all apps share its
//! pages in memory. What Windows shows comes from the file of resources beside it
//! ([`dsa_exe_resources::mui`]), which holds nothing to run.
//!
//! - Only the service makes them ([`maker`]), as nobody but administrators may write there: a
//!   program at a place anybody may write to could be another. The user's window manager asks for
//!   them, and points the shortcuts at them.
//! - An app that no launcher lists has them too: its processes run like any other's. A process of
//!   Android's own runs from the installed program, and so does an app's whose files cannot be made.
//! - They are there before the app's first process starts. An app that comes with Android can start
//!   before Android lists anything, so its files are made from the image's own list
//!   ([`dsa_host_core::image_apps`]): all of them as a user's Android first starts, and those of an
//!   app that an update of the image added as they are first asked for. The files of any other are
//!   made as Android lists the app. They go when it is uninstalled, and another icon or name makes
//!   them again.
//! - A new release of DSA is another file, and the names stay with the one before. The service
//!   makes every app's again as it starts, without Android, with the pictures of the earlier ones.
//! - A program that runs, or a file that is read, cannot be replaced, but it can get another name:
//!   it does, and is removed later. So nothing waits for a window to close.
//! - An app that is renamed has a program of its new name at once. The window's of the earlier name
//!   stays until every shortcut the user has to the app runs the new one.
//! - While an app runs its processes are below one of their own, so they are one row in the task
//!   manager ([`groups`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use dsa_host_core::app_programs::{AppPrograms, Opening, Unlisted, WindowProgram};
use dsa_host_core::image_apps::{AppList, ImageApps};
use dsa_host_core::tasks::AppInfo;
use dsa_protocol::guest_programs;
use dsa_protocol::host_api::types::GuestProgram;

use groups::Groups;

pub use dsx_apps::groups;
pub use dsx_apps::programs::*;

pub mod earlier;
pub mod names;
pub mod window;

/// DSA's own of what the core makes them with.
pub static DSA: Subsystem = Subsystem {
    mark: names::MARK,
    product: dsa_exe_resources::names::PRODUCT,
    company: dsa_exe_resources::names::COMPANY,
    version: crate::VERSION,
    window: window::TEMPLATE_NAME,
    process: crate::host_config::GUEST_PROGRAM,
    group: crate::host_config::GROUP_PROGRAM,
    notice: "dsa-notice.exe",
    drawings: Some(Drawings {
        splash: dsa_exe_resources::SPLASH_ICON_ID,
        caption: dsa_exe_resources::CAPTION_ICON_ID,
    }),
    is_app: dsa_host_core::compositor::window_hosts::is_valid_package,
    is_asked_under: crate::root_approval::is_program_key,
};

/// Something Android said, until it is done.
enum Work {
    Follow(Said),
    /// The apps installed now, when Android could name all.
    Keep(BTreeSet<String>),
    /// Every app's files, as DSA may be of another release.
    Renew,
    /// The apps with a program of an earlier release's in this folder of the user's.
    Carry(PathBuf),
    /// The apps of the image that Android starts from, and whether no app had files as it started.
    Image(bool),
    /// Those of them that are left, and the image's list.
    Ahead(Box<AppList>, Vec<String>),
}

/// The apps of the image that Android starts from, and the languages it starts in.
struct OfImage {
    apps: ImageApps,
    languages: Vec<String>,
}

#[derive(Default)]
struct Waiting {
    work: VecDeque<Work>,
    /// Whether a thread is at it.
    at_it: bool,
    /// The icons of apps no launcher lists, until the list names them.
    icons: BTreeMap<String, Vec<u8>>,
}

/// Keeps the programs of one user's apps as Android says of them. What Android says is done on a
/// thread that is there while there is something to do, so nobody who hears it waits for a disk.
pub struct Keeper(Arc<Kept>, Groups);

struct Kept {
    programs: PathBuf,
    guest_program: PathBuf,
    sid: String,
    rules: Arc<dyn Rules>,
    ends: Arc<dyn Ends>,
    waiting: Mutex<Waiting>,
    image: Mutex<Option<Arc<OfImage>>>,
    making: Turns,
}

/// Whose turn it is to make files: one at a time does. Who is asked for a program goes before what
/// only waits to be done, however much of it there is, and so waits for one app at most.
#[derive(Default)]
struct Turns {
    now: Mutex<Now>,
    free: Condvar,
}

#[derive(Default)]
struct Now {
    taken: bool,
    /// How many wait who were asked for something.
    asked: usize,
}

/// A turn, until it is dropped.
struct Turn<'a>(&'a Turns);

impl Turns {
    /// The turn of who is asked for a program.
    fn asked(&self) -> Turn<'_> {
        let mut now = held(&self.now);
        now.asked += 1;
        now = (self.free)
            .wait_while(now, |now| now.taken)
            .unwrap_or_else(PoisonError::into_inner);
        now.asked -= 1;
        now.taken = true;
        Turn(self)
    }

    /// The turn of who does what waits, once nobody asks.
    fn spare(&self) -> Turn<'_> {
        let now = held(&self.now);
        let mut now = (self.free)
            .wait_while(now, |now| now.taken || now.asked > 0)
            .unwrap_or_else(PoisonError::into_inner);
        now.taken = true;
        Turn(self)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        held(&self.0.now).taken = false;
        self.0.free.notify_all();
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Keeper {
    /// Of the user `sid`, with DSA's programs in `programs` and the one that Android's kernel
    /// starts for each process at `guest_program`. Files of another release are made again
    /// from here on, with what the copies that an earlier one made in `copies` show.
    /// `container` opens the one that the user's Android runs in.
    pub fn new(
        programs: &Path,
        guest_program: &Path,
        sid: &str,
        (rules, ends): (Arc<dyn Rules>, Arc<dyn Ends>),
        copies: Option<PathBuf>,
        container: Box<groups::OpenContainer>,
    ) -> Self {
        let kept = Arc::new(Kept {
            programs: programs.to_path_buf(),
            guest_program: guest_program.to_path_buf(),
            sid: sid.to_owned(),
            rules,
            ends,
            waiting: Mutex::default(),
            image: Mutex::default(),
            making: Turns::default(),
        });
        kept.wants(Work::Renew);
        if let Some(copies) = copies {
            kept.wants(Work::Carry(copies));
        }
        Self(kept, Groups::new(container))
    }

    /// Android is about to start in `languages` from an image that comes with `apps`. What Android
    /// itself says of an app counts more.
    pub fn starts_from(&self, apps: Option<ImageApps>, languages: Vec<String>) {
        // From here on an app may be asked for, which has files then, and the others still have none.
        let none_made = apps.is_some().then(|| self.0.maker().is_empty());
        *held(&self.0.image) = apps.map(|apps| Arc::new(OfImage { apps, languages }));
        if let Some(none_made) = none_made {
            self.0.wants(Work::Image(none_made));
        }
    }

    /// The programs of `package`, as Android last described the app, or as the image does until
    /// then. `None` when it is no app of the user's.
    pub fn programs(&self, package: &str) -> Result<Option<Programs>, String> {
        let _making = self.0.making.asked();
        let maker = self.0.maker();
        // What waits is done first when it is of this app, and no other.
        let mut own = Vec::new();
        {
            let mut waiting = held(&self.0.waiting);
            let all = std::mem::take(&mut waiting.work);
            for work in all {
                match work {
                    Work::Follow(said) if said.package == package => own.push(said),
                    work => waiting.work.push_back(work),
                }
            }
        }
        for said in own {
            self.0.say(maker.follow(&said));
        }
        if let Some(programs) = maker.programs(package)? {
            return Ok(Some(programs));
        }
        let Some(image) = self.0.image() else {
            return Ok(None);
        };
        let made = (image.apps.open()).and_then(|mut list| {
            self.0
                .make_of_image(&maker, &mut list, package, &image.languages)
        });
        self.0.say(made);
        maker.programs(package)
    }

    fn described(&self, package: &str) -> Result<Programs, String> {
        (self.programs(package)?).ok_or_else(|| format!("Android has not described {package}"))
    }
}

impl Keeper {
    /// The icon of `package`, as Windows' volume mixer takes it: its window program and the icon's
    /// resource (`path,-id`). `None` when the app has no program yet.
    pub fn icon_of(&self, package: &str) -> Option<String> {
        let program = window_program(&user_folder(&self.0.programs, &self.0.sid), package)?;
        let icon = dsa_exe_resources::ICON_GROUP_ID;
        Some(format!("{},-{icon}", program.display()))
    }

    /// Answers the kernel's process, which knows an app's process by the app's package. `None` says
    /// that it is gone.
    pub fn answer(&self, said: Option<guest_programs::Said>) -> GuestProgram {
        let name = match said {
            Some(guest_programs::Said::Wants(name)) => name,
            Some(guest_programs::Said::Ended(number)) => {
                self.1.guest_ended(number);
                return GuestProgram::default();
            }
            None => {
                self.1.guests_gone();
                return GuestProgram::default();
            }
        };
        let programs = match self.programs(&name) {
            Ok(Some(programs)) => programs,
            none => {
                let why = (none.err()).unwrap_or_else(|| format!("{name} is no installed app"));
                return GuestProgram {
                    name,
                    why,
                    ..Default::default()
                };
            }
        };
        let (number, under) = self.1.guest(&name, &programs.group);
        let (parent, why) = parent_of(under);
        GuestProgram {
            name,
            program: programs.process.to_string_lossy().into(),
            parent: parent.into(),
            number,
            why,
        }
    }

    /// The program that something is asked under for `app`: the app's own window program, or one
    /// that is made for the question where `app` is none that is installed.
    pub fn program_to_ask_under(&self, app: &AppInfo) -> Result<PathBuf, String> {
        let package = &*app.package_name;
        if !crate::root_approval::is_program_key(package) {
            if let Some(programs) = self.programs(package)? {
                return Ok(programs.window);
            }
        }
        let _making = self.0.making.asked();
        let maker = self.0.maker();
        maker.follow(&Said {
            package: package.to_owned(),
            label: app.label.clone(),
            icon: Some(app.icon_png.clone()),
            window: Some((app.icon_png.clone(), app.caption_icon_png.clone())),
            listed: true,
            window_only: true,
            ..Said::default()
        })?;
        let programs = maker.programs(package)?;
        Ok(programs.ok_or("the program is not there")?.window)
    }
}

/// The number of a parent, with nothing to say, or 0, with why.
fn parent_of(under: groups::Under) -> (u32, String) {
    match under {
        Ok(parent) => (parent, String::new()),
        Err(why) => (0, why),
    }
}

fn shown(programs: Programs) -> WindowProgram {
    WindowProgram {
        program: programs.window.to_string_lossy().into_owned(),
        icon: programs.icon,
    }
}

impl Kept {
    /// Makes the files of the apps that have a copy in `copies` and nothing here yet.
    fn carry(&self, maker: &maker::Maker<'_>, copies: &Path) -> Vec<String> {
        let read = crate::safe_fs::as_user(&self.sid, || earlier::packages_in(copies));
        let mut problems = Vec::new();
        for package in read.unwrap_or_default() {
            if maker.programs(&package).is_ok_and(|made| made.is_some()) {
                continue;
            }
            let said = crate::safe_fs::as_user(&self.sid, || earlier::said_in(copies, &package));
            match said {
                Ok(Some(said)) => match maker.follow(&said) {
                    Ok(left) => problems.extend(left),
                    Err(why) => problems.push(why),
                },
                Ok(None) => {}
                Err(why) => problems.push(why),
            }
        }
        problems
    }

    fn image(&self) -> Option<Arc<OfImage>> {
        held(&self.image).clone()
    }

    /// Makes the files of `package` as `list` describes the app, if it does.
    fn make_of_image(
        &self,
        maker: &maker::Maker<'_>,
        list: &mut AppList,
        package: &str,
        languages: &[String],
    ) -> Result<Vec<String>, String> {
        let Some(app) = list.app(package, languages)? else {
            return Ok(Vec::new());
        };
        maker.follow(&Said {
            package: app.package,
            label: app.label,
            icon: app.icon_png,
            ..Said::default()
        })
    }

    /// Makes the files of one app of `left`, and has the others wait for their turns: whoever asks
    /// for a program meanwhile goes before them.
    fn make_ahead(
        &self,
        maker: &maker::Maker<'_>,
        mut list: Box<AppList>,
        mut left: Vec<String>,
    ) -> Result<Vec<String>, String> {
        let (Some(image), Some(package)) = (self.image(), left.pop()) else {
            return Ok(Vec::new());
        };
        let done = match maker.programs(&package) {
            Ok(None) => self.make_of_image(maker, &mut list, &package, &image.languages),
            there => there.map(|_| Vec::new()),
        };
        if !left.is_empty() {
            (held(&self.waiting).work).push_front(Work::Ahead(list, left));
        }
        done
    }

    fn maker(&self) -> maker::Maker<'_> {
        maker::Maker::of(&DSA, &self.programs, &self.sid, &*self.rules)
            .with_guest_program(&self.guest_program)
            .with_ends(&*self.ends)
    }

    fn say(&self, done: Result<Vec<String>, String>) {
        for problem in done.unwrap_or_else(|why| vec![why]) {
            eprintln!("{}: programs of apps: {problem}", self.sid);
        }
    }

    fn wants(self: &Arc<Self>, work: Work) {
        let mut waiting = held(&self.waiting);
        waiting.work.push_back(work);
        if waiting.at_it {
            return;
        }
        let kept = Arc::clone(self);
        let started = (std::thread::Builder::new())
            .name("dsa-app-programs".into())
            .spawn(move || kept.work());
        match started {
            Ok(_) => waiting.at_it = true,
            Err(why) => eprintln!("{}: programs of apps: no thread: {why}", self.sid),
        }
    }

    /// Does what waits, and returns when nothing does.
    fn work(&self) {
        let maker = self.maker();
        loop {
            let _making = self.making.spare();
            let work = {
                let mut waiting = held(&self.waiting);
                let Some(work) = waiting.work.pop_front() else {
                    waiting.at_it = false;
                    return;
                };
                work
            };
            self.say(match work {
                Work::Follow(said) => maker.follow(&said),
                Work::Keep(installed) => {
                    Ok(maker.keep(&installed.iter().map(String::as_str).collect()))
                }
                Work::Renew => Ok(maker.renew()),
                Work::Carry(copies) => Ok(self.carry(&maker, &copies)),
                Work::Image(none_made) => {
                    let list = (self.image())
                        .map_or(Ok(None), |image| image.apps.to_make_ahead(none_made));
                    list.and_then(|list| match list {
                        Some(list) => {
                            let left = list.packages();
                            self.make_ahead(&maker, Box::new(list), left)
                        }
                        None => Ok(Vec::new()),
                    })
                }
                Work::Ahead(list, left) => self.make_ahead(&maker, list, left),
            });
        }
    }
}

impl AppPrograms for Keeper {
    fn window_program(&self, package: &str) -> Result<WindowProgram, String> {
        self.described(package).map(shown)
    }

    fn window_opens(&self, package: &str) -> Result<Opening, String> {
        let programs = self.described(package)?;
        let (kept, under) = self.1.window_opens(package, &programs.group);
        let (parent, why) = parent_of(under);
        Ok(Opening {
            program: shown(programs),
            parent,
            why,
            kept: Box::new(kept),
        })
    }

    fn window_runs(&self, package: &str, process: u32) -> Result<bool, String> {
        self.described(package)?;
        self.1.window_runs(package, process, &self.0.sid)
    }

    fn shortcuts_followed(&self, package: &str) -> Result<(), String> {
        let _making = self.0.making.asked();
        self.0.maker().shortcuts_followed(package)
    }

    fn window_described(&self, app: &AppInfo) {
        self.0.wants(Work::Follow(Said {
            package: app.package_name.clone(),
            label: app.label.clone(),
            icon: None,
            window: Some((app.icon_png.clone(), app.caption_icon_png.clone())),
            ..Said::default()
        }));
    }

    fn listed(&self, app: &AppInfo) {
        self.0.wants(Work::Follow(Said {
            package: app.package_name.clone(),
            label: app.label.clone(),
            icon: Some(app.icon_png.clone()),
            listed: true,
            ..Said::default()
        }));
    }

    fn unlisted_icon(&self, package: &str, icon_png: Vec<u8>) {
        held(&self.0.waiting)
            .icons
            .insert(package.to_owned(), icon_png);
    }

    fn installed_are(&self, listed: &[String], unlisted: &[Unlisted], complete: bool) {
        for app in unlisted {
            let icon = held(&self.0.waiting).icons.remove(&app.package);
            self.0.wants(Work::Follow(Said {
                package: app.package.clone(),
                label: app.label.clone(),
                icon,
                listed: true,
                ..Said::default()
            }));
        }
        held(&self.0.waiting).icons = BTreeMap::new();
        if complete {
            let all = listed.iter().cloned();
            let all = all.chain(unlisted.iter().map(|app| app.package.clone()));
            self.0.wants(Work::Keep(all.collect()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr37_who_asks_for_a_program_goes_before_what_waits() {
        let turns = Turns::default();
        let order = Mutex::new(Vec::new());
        let waiting = |asked: usize| {
            // The turns are taken here, so who waits is waiting for good once it is counted.
            while held(&turns.now).asked < asked {
                std::thread::yield_now();
            }
        };
        std::thread::scope(|scope| {
            let first = turns.spare();
            scope.spawn(|| {
                let _turn = turns.asked();
                held(&order).push("asked");
            });
            waiting(1);
            scope.spawn(|| {
                let _turn = turns.spare();
                held(&order).push("spare");
            });
            drop(first);
        });
        assert_eq!(*held(&order), ["asked", "spare"]);
    }
}
