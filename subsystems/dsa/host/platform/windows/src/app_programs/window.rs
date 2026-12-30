//! How the user's programs reach the window program of an app: the window manager to show an app,
//! the shortcuts to open it, and a program of an earlier release to give way to the present one.
//!
//! The service makes the programs, so it is asked for each ([`ServicePrograms`]) by whoever may
//! need one made first. Everybody else finds it by its note ([`super::window_program`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dsa_host_core::android_api::AndroidClient;
use dsa_host_core::app_programs::WindowProgram;
use dsa_host_core::compositor::window_hosts::{is_valid_package, PACKAGE_ARGUMENT};
use dsa_host_core::host_api::HostApiClient;
use dsa_host_core::tasks::AppInfo;
use dsa_transport::Connector;
use dsx_apps::groups::{start_alone, start_window};
use dsx_process::above::Above;
use dsx_process::child::Child;

use crate::compositor::hosts::{HostLauncher, ProgramIcon};
use crate::compositor::log::{note, CompositorLogger};

/// The name of the installed window host, which every app's window program is a further name of.
pub const TEMPLATE_NAME: &str = "dsa-app-window.exe";

/// The argument a program of an earlier release runs the installed window host with, to open the
/// app in its place: `--refresh-app-program <pid> <program> <arguments>`. Earlier releases have it
/// built in, so it keeps its words.
pub const HAND_OVER_ARGUMENT: &str = "--refresh-app-program";

/// The argument a program is run with once it was handed over to, so it never hands over again.
pub const HANDED_OVER_ARGUMENT: &str = "--refreshed";

/// The argument of a window program that another started in its place, among the app's processes.
pub const AMONG_OTHERS_ARGUMENT: &str = "--among-others";

/// The longest the service is waited for. It answers as soon as the files are there, and a
/// connection that ends is an answer too.
const ANSWER: Duration = Duration::from_secs(10);

/// How the user's programs name themselves to the service here.
const BUILD: &str = "dsa app programs";

/// Starts the process of an app's windows ([`WindowPrograms::window_opens`]).
pub type StartWindow<'a> = dyn FnMut(&WindowProgram, Result<u32, &str>) -> Option<Child> + 'a;

/// Who has the window programs of apps.
pub trait WindowPrograms: Send + Sync {
    /// Those of `packages`, in their order, each made first when it is not there. `Err` where one
    /// has none, or for all when they cannot be asked for.
    fn window_programs(
        &self,
        packages: &[&str],
    ) -> Result<Vec<Result<WindowProgram, String>>, String>;
    /// The windows of `package` get a process now: `start` starts it from the app's program, made
    /// first when it is not there, as a child of the process of the number it is given, or else
    /// says why there is none. It returns the new process, if there is one. `Err` without a call of
    /// `start` when the app has no program, and after it when the app's processes are not known to
    /// be shown with the window.
    fn window_opens(&self, package: &str, start: &mut StartWindow<'_>) -> Result<(), String>;
    /// This process is the one of the windows of `package`. Returns whether the app's other
    /// processes are shown with it.
    fn window_runs(&self, package: &str) -> Result<bool, String>;
    /// Every shortcut the user has to `package` runs the program of its present name.
    fn shortcuts_followed(&self, package: &str) -> Result<(), String>;
}

/// The one of `package` alone.
pub fn window_program_of(
    programs: &dyn WindowPrograms,
    package: &str,
) -> Result<WindowProgram, String> {
    let mut programs = programs.window_programs(&[package])?;
    (programs.pop()).unwrap_or_else(|| Err(format!("nobody answered for {package}")))
}

/// The service's. A connection to it lasts as long as the question.
pub struct ServicePrograms(Mutex<Box<dyn Connector>>);

impl ServicePrograms {
    pub fn new(connector: Box<dyn Connector>) -> Self {
        Self(Mutex::new(connector))
    }

    /// The service of this computer.
    pub fn of_this_computer() -> Self {
        Self::new(Box::new(crate::pipe::NamedPipeConnector {
            name: crate::host_config::DEFAULT_PIPE_NAME.to_owned(),
        }))
    }

    fn service(&self) -> Result<HostApiClient, String> {
        let mut connector = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        HostApiClient::connect(&mut **connector, BUILD, ANSWER)
            .map_err(|why| format!("DSA's service cannot be reached: {why}"))
    }
}

impl WindowPrograms for ServicePrograms {
    fn window_programs(
        &self,
        packages: &[&str],
    ) -> Result<Vec<Result<WindowProgram, String>>, String> {
        let mut service = self.service()?;
        (packages.iter())
            .map(|package| match service.open_app_program(package) {
                Ok(opened) if !opened.program.is_empty() => Ok(Ok(WindowProgram {
                    program: opened.program,
                    icon: opened.icon,
                })),
                Ok(none) => Ok(Err(none.why)),
                Err(why) => Err(why.to_string()),
            })
            .collect()
    }

    fn window_opens(&self, package: &str, start: &mut StartWindow<'_>) -> Result<(), String> {
        let mut service = self.service()?;
        let opened = (service.open_app_window(package)).map_err(|why| why.to_string())?;
        if opened.program.is_empty() {
            return Err(opened.why);
        }
        let program = WindowProgram {
            program: opened.program,
            icon: opened.icon,
        };
        let parent = match u32::try_from(opened.parent) {
            Ok(0) => Err(&*opened.why),
            Ok(parent) => Ok(parent),
            Err(_) => Err("the service named no process of Windows"),
        };
        // The process is kept until the service opened it, so its number is no other's.
        let Some(process) = start(&program, parent) else {
            return Ok(());
        };
        match service.join_app(package, process.id()) {
            Ok(true) => Ok(()),
            Ok(false) => Err("its other processes run elsewhere".into()),
            Err(why) => Err(why.to_string()),
        }
    }

    fn window_runs(&self, package: &str) -> Result<bool, String> {
        let mut service = self.service()?;
        (service.join_app(package, std::process::id())).map_err(|why| why.to_string())
    }

    fn shortcuts_followed(&self, package: &str) -> Result<(), String> {
        let mut service = self.service()?;
        (service.app_shortcuts_followed(package)).map_err(|why| why.to_string())
    }
}

/// DSA's own folder: the one this program is in, or, in an app's program, the one its folders are
/// in.
pub fn installed_folder() -> Option<PathBuf> {
    folder_of(&std::env::current_exe().ok()?)
}

fn folder_of(program: &Path) -> Option<PathBuf> {
    // `<DSA>\apps\<user>\<package>\<App>.exe`.
    let above = if super::app_of(program).is_some() {
        4
    } else {
        1
    };
    program.ancestors().nth(above).map(Path::to_path_buf)
}

/// The installed window host.
pub fn installed_window_host() -> Option<PathBuf> {
    installed_folder().map(|folder| folder.join(TEMPLATE_NAME))
}

/// The installed window host of the DSA whose apps' programs, a user's, are in `programs_dir`.
pub fn window_host_of(programs_dir: &Path) -> PathBuf {
    // `<DSA>\apps\<user>`.
    let dsa = programs_dir.ancestors().nth(2).unwrap_or(programs_dir);
    dsa.join(TEMPLATE_NAME)
}

/// The folder of the programs of this user's apps.
pub fn folder_of_this_user() -> Option<PathBuf> {
    let sid = crate::paths::current_sid().ok()?;
    Some(super::user_folder(&installed_folder()?, &sid))
}

/// Starts each app's window program.
pub struct ProgramLauncher {
    pub programs: Arc<dyn WindowPrograms>,
    /// The installed window host, which shows the app when it has no program of its own.
    pub window_host: PathBuf,
    pub logger: Option<Arc<CompositorLogger>>,
}

impl HostLauncher<AppInfo> for ProgramLauncher {
    fn start(&mut self, package: &str, app: Option<&AppInfo>) -> Result<(), String> {
        self.start_showing(package, app).map(drop)
    }

    fn start_showing(
        &mut self,
        package: &str,
        app: Option<&AppInfo>,
    ) -> Result<ProgramIcon, String> {
        if !is_valid_package(package) {
            return Err(format!("{package:?} is not an Android package name"));
        }
        let say = |line: String| note(self.logger.as_deref(), &line);
        let arguments = [
            crate::app_window::STARTED_BY_WINDOW_MANAGER,
            PACKAGE_ARGUMENT,
            package,
        ];
        let mut started = None;
        let opened = (self.programs).window_opens(package, &mut |program, parent| {
            let program = PathBuf::from(&program.program);
            let process = start_window(&program, &arguments, parent, &say);
            let (made, result) = match process {
                Ok(process) => (Some(process), Ok(program)),
                Err(why) => (None, Err(why)),
            };
            started = Some(result);
            made
        });
        let program = match started {
            Some(program) => {
                if let Err(why) = opened {
                    say(format!("{package}: its window is shown by itself: {why}"));
                }
                program?
            }
            None => {
                let why = opened.err().unwrap_or_default();
                say(format!(
                    "{package} opens in DSA's own window program: {why}"
                ));
                start_alone(&self.window_host, &arguments)?;
                self.window_host.clone()
            }
        };
        // Without one to compare with there is none to send it either.
        let given = app.map_or(&[][..], |app| &app.icon_png);
        Ok(match super::draws(&program, given) {
            true => ProgramIcon::AsGiven,
            false => ProgramIcon::Older,
        })
    }

    // Its files change while it runs too, so its end leaves nothing to do.
    fn ended(&mut self, _package: &str, _app: Option<&AppInfo>) {}

    fn exited(&mut self, _package: &str) {}
}

/// In an app's program that the user started with `args`: whether another process shows the app in
/// its place, so this one ends before it shows anything. The app's processes that run already have
/// a parent, and a process never gets another one, so the program is started again as a child of
/// that. Where none run they start with this one, and where that cannot be known it goes on.
pub fn gives_way(
    programs: &dyn WindowPrograms,
    package: &str,
    args: &[String],
    note: &dyn Fn(String),
) -> bool {
    if args.iter().any(|arg| arg == AMONG_OTHERS_ARGUMENT) {
        return false;
    }
    match programs.window_runs(package) {
        Ok(true) => return false,
        Ok(false) => {}
        Err(why) => {
            note(format!("{package}: its window is shown by itself: {why}"));
            return false;
        }
    }
    let mut arguments: Vec<&str> = args.iter().map(String::as_str).collect();
    arguments.push(AMONG_OTHERS_ARGUMENT);
    let mut gives = false;
    let opened = programs.window_opens(package, &mut |program, parent| {
        let started = parent.map_err(str::to_owned).and_then(|parent| {
            let above = Above::open(parent).map_err(|why| why.to_string())?;
            let program = Path::new(&program.program);
            (above.start(program, &arguments)).map_err(|why| why.to_string())
        });
        match started {
            Ok(process) => {
                // The user's click gave this process the right to take the foreground.
                crate::foreground::pass_to(process.id());
                gives = true;
                Some(process)
            }
            Err(why) => {
                note(format!("{package}: its window is shown by itself: {why}"));
                None
            }
        }
    });
    if let Err(why) = opened {
        note(format!("{package}: its window is shown by itself: {why}"));
    }
    gives
}

/// In an app's program the user started (from a shortcut, a pin or Windows search) with `args`: when
/// it is of an earlier release than the installed one, has the installed window host open the app in
/// its place ([`run_hand_over`]), as only that one speaks to the service that is there now.
/// `Some(Ok)` when it handed over, so this process ends at once and shows nothing; `None` when it is
/// of the installed release; `Some(Err)` when the window host could not be run, and this one goes on
/// as it is.
pub fn hand_over_if_earlier(program: &Path, args: &[String]) -> Option<Result<(), String>> {
    if args.iter().any(|arg| arg == HANDED_OVER_ARGUMENT) {
        return None;
    }
    super::app_of(program)?;
    let installed = folder_of(program)?.join(TEMPLATE_NAME);
    if !installed.is_file() || super::is_current(program, &installed) {
        return None;
    }
    let mut run = std::process::Command::new(&installed);
    run.arg(HAND_OVER_ARGUMENT)
        .arg(std::process::id().to_string())
        .arg(program)
        .args(args);
    Some(match run.spawn() {
        Ok(child) => {
            // The user's click gave this process the right to take the foreground, which the one
            // it runs gets.
            crate::foreground::pass_to(child.id());
            Ok(())
        }
        Err(why) => Err(format!("could not run {}: {why}", installed.display())),
    })
}

/// What `args` ask the installed window host to open in the place of an earlier program: the app,
/// and the arguments it was opened with. `None` when they ask for something else.
pub fn handed_over(args: &[String]) -> Option<Result<(String, Vec<String>), String>> {
    if args.first().map(String::as_str) != Some(HAND_OVER_ARGUMENT) {
        return None;
    }
    let (Some(program), Some(rest)) = (args.get(2).map(PathBuf::from), args.get(3..)) else {
        return Some(Err(format!("{HAND_OVER_ARGUMENT} names no program")));
    };
    let Some(package) = crate::app_window::package_of(&program, rest) else {
        let why = format!("{} is no app's window program", program.display());
        return Some(Err(why));
    };
    let mut rest = rest.to_vec();
    if !rest.iter().any(|arg| arg == PACKAGE_ARGUMENT) {
        rest.extend([PACKAGE_ARGUMENT.to_owned(), package.clone()]);
    }
    rest.push(HANDED_OVER_ARGUMENT.to_owned());
    Some(Ok((package, rest)))
}

/// In the installed window host at `window_host`, when `args` are [`HAND_OVER_ARGUMENT`]'s: runs
/// the app's program of now with the arguments the earlier one was started with, or, when it has
/// none, this one. So the user's click always opens the app, and nothing is waited for: the program
/// that handed over keeps its file, whatever takes its name. Returns the exit code; `None` when
/// `args` ask for something else.
pub fn run_hand_over(
    args: &[String],
    window_host: &Path,
    programs: &dyn WindowPrograms,
    note: &dyn Fn(&str),
) -> Option<u8> {
    let (package, rest) = match handed_over(args)? {
        Ok(asked) => asked,
        Err(why) => {
            note(&why);
            return Some(2);
        }
    };
    let program = match window_program_of(programs, &package) {
        Ok(program) => PathBuf::from(program.program),
        Err(why) => {
            note(&format!(
                "{package} opens in DSA's own window program: {why}"
            ));
            window_host.to_path_buf()
        }
    };
    match std::process::Command::new(&program).args(rest).spawn() {
        Ok(child) => {
            crate::foreground::pass_to(child.id());
            Some(0)
        }
        Err(why) => {
            note(&format!("could not run {}: {why}", program.display()));
            Some(1)
        }
    }
}

/// Tells Explorer that the programs at `paths` show other icons now, so the Start menu and the
/// taskbar read them again rather than show those Explorer keeps for each file's name.
pub fn tell_explorer_of_icons(paths: &[&Path]) {
    use windows_sys::Win32::UI::Shell::{
        SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM, SHCNF_IDLIST, SHCNF_PATHW,
    };
    if paths.is_empty() {
        return;
    }
    for path in paths {
        let path: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated path that outlives the call.
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEITEM as i32,
                SHCNF_PATHW,
                path.as_ptr().cast(),
                std::ptr::null(),
            )
        };
    }
    // SAFETY: an event with no items.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(all: &[&str]) -> Vec<String> {
        all.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn fr7_a_copy_of_an_earlier_release_hands_its_arguments_over_with_its_app() {
        let copy = r"C:\Users\me\AppData\Local\DSA\apps\com.example.chat\Chat.exe";
        assert_eq!(
            handed_over(&words(&["--package", "com.example.chat"])),
            None
        );
        // The copy's folder names the app when its arguments do not.
        let asked = words(&[HAND_OVER_ARGUMENT, "12", copy, "--shortcut", "new"]);
        let rest = words(&[
            "--shortcut",
            "new",
            PACKAGE_ARGUMENT,
            "com.example.chat",
            HANDED_OVER_ARGUMENT,
        ]);
        assert_eq!(
            handed_over(&asked),
            Some(Ok(("com.example.chat".into(), rest)))
        );
        let named = words(&[
            HAND_OVER_ARGUMENT,
            "12",
            copy,
            PACKAGE_ARGUMENT,
            "org.other",
        ]);
        let rest = words(&[PACKAGE_ARGUMENT, "org.other", HANDED_OVER_ARGUMENT]);
        assert_eq!(handed_over(&named), Some(Ok(("org.other".into(), rest))));
        assert!(handed_over(&words(&[HAND_OVER_ARGUMENT, "12"]))
            .unwrap()
            .is_err());
        let none = words(&[HAND_OVER_ARGUMENT, "12", r"C:\Windows\notepad.exe"]);
        assert!(handed_over(&none).unwrap().is_err());
    }
}
