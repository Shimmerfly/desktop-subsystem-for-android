//! The first setup: the recommended first choices the settings app goes through with a user once,
//! after DSA was installed.
//!
//! Everything about it that no host decides is here, and the command line (`dsa first-setup`)
//! hands it to the settings apps: the steps and what each offers ([`steps`]), what is recommended
//! and what is chosen to begin with, what cannot be chosen and why, what the choices come to
//! ([`plan`]), and doing it ([`carry_out`]). The words are the settings apps' own, which know each
//! step and choice by its name here.
//!
//! Nothing is done before the last step, so somebody who closes the dialog keeps what DSA does
//! without it. What is done then is what the settings already do one by one: each task is one of
//! the command line's own commands, and Android starts again once, at the end, for all of them.
//!
//! # When it is shown
//!
//! To a user of a new installation who has neither finished it nor put it off ([`due`]). Whether
//! an installation is new is recorded by the service at its first start
//! ([`record_installation`]): it has settings in its folder from the first start of any DSA on,
//! so a folder without any is a computer DSA was not on before. An update finds them, and so does
//! an installation over what an earlier one left behind, whose user knew DSA already.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::alt_stores::{self, Role, StoreId};
use crate::file_share;
use crate::settings::{Section, Sections, SettingsStore};

/// The section the machine's record and each user's are kept in.
pub const SECTION: &str = "first-setup";

/// What the machine's section holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Installation {
    /// Whether DSA was not on this computer before.
    new: bool,
}

/// What a user's section holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    /// The user finished the first setup or put it off.
    seen: bool,
}

/// Whether a DSA kept settings in the service's folder `dir` before: the machine's file, which
/// every service writes at its first start, or any user's.
fn used_before(dir: &Path) -> bool {
    dir.join("machine.json").exists()
        || std::fs::read_dir(dir.join("users")).is_ok_and(|mut files| files.next().is_some())
}

/// Records whether this installation is a new one, once: at the first start of a service that
/// knows the first setup, before it writes anything else into its folder `dir`.
pub fn record_installation(store: &impl SettingsStore, dir: &Path) -> Result<(), String> {
    let place = Section::Machine(SECTION);
    if store.section(place)?.is_some() {
        return Ok(());
    }
    let new = !used_before(dir);
    store.write_section(place, Some(&Installation { new }))
}

/// Whether the first setup is to be shown to `user` now. A record that does not read counts as
/// one of somebody who has seen it: it is never shown again by mistake.
pub fn due(store: &(impl SettingsStore + ?Sized), user: &str) -> bool {
    let new = store
        .read_section::<Installation>(Section::Machine(SECTION))
        .is_ok_and(|record| record.is_some_and(|installation| installation.new));
    new && matches!(
        store.read_section::<Seen>(Section::User(user, SECTION)),
        Ok(None | Some(Seen { seen: false }))
    )
}

/// Records that `user` finished the first setup or put it off, so it does not come up again.
pub fn seen(store: &(impl SettingsStore + ?Sized), user: &str) -> Result<(), String> {
    store.write_section(Section::User(user, SECTION), Some(&Seen { seen: true }))
}

/// Which of Google Play and its stand-in the user has. Both are parts of the system, so what is
/// installed or removed applies from the next start of Android, and until then the one that leaves
/// still stands in the other's way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Play {
    Neither,
    /// Also while it waits for the next start.
    GooglePlay,
    /// Removed, and gone from the next start.
    GooglePlayLeaves,
    /// Also while it waits for the next start.
    MicroG,
    /// microG as an app of the user's, as a DSA from before installed it. Installing it makes it a
    /// part of the system and keeps its data.
    MicrogApp,
    /// Removed, and gone from the next start.
    MicrogLeaves,
}

impl Play {
    /// Whether the user has one of the two, not counting one that leaves.
    fn has_one(self) -> bool {
        matches!(self, Play::GooglePlay | Play::MicroG | Play::MicrogApp)
    }

    fn is_microg(self) -> bool {
        matches!(self, Play::MicroG | Play::MicrogApp | Play::MicrogLeaves)
    }

    fn is_google_play(self) -> bool {
        matches!(self, Play::GooglePlay | Play::GooglePlayLeaves)
    }
}

/// Which translator runs ARM apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Translator {
    /// The one the image carries.
    Default,
    Google,
    /// One the user installed from a folder.
    Own,
    Off,
}

/// How things stand as the first setup opens, or as its choices are carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// It is shown by itself, to somebody new. Otherwise the user opened it again, and it starts
    /// from what they have.
    pub due: bool,
    /// Android runs ARM code itself here, so there is no translator to choose.
    pub arm_computer: bool,
    pub google_play_allowed: bool,
    pub stores_allowed: bool,
    pub play: Play,
    /// The app stores that are installed.
    pub stores: Vec<StoreId>,
    pub translator: Translator,
    /// What the translator the image carries calls itself, where an image says.
    pub default_translator: Option<String>,
    pub widevine: bool,
    /// The shared folders; none while file sharing is off.
    pub folders: Vec<String>,
    pub start_at_sign_in: bool,
    /// Something installed before waits for Android to start again.
    pub restart_waits: bool,
}

/// A step of the first setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepId {
    Welcome,
    Google,
    Stores,
    Arm,
    Video,
    Computer,
    Check,
}

/// Whether a choice can be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Can {
    /// It can be chosen and taken back.
    Choose,
    /// It is there already: it stays chosen, and the settings remove it.
    Installed,
    /// The organization's policy decides it.
    Managed,
    /// Its rival is in Android: Google Play and microG take the same package names.
    Rival,
    /// microG is an app of the user's: it stays chosen, and going through with the first setup
    /// makes it a part of the system.
    AsApp,
}

/// Something a step offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Choice {
    /// Its name, which the words and [`plan`] go by.
    pub id: String,
    /// The proper name of what it installs or uses, the same in every language.
    pub name: Option<String>,
    pub recommended: bool,
    /// It is recommended only while this other choice is not made.
    pub unless: Option<&'static str>,
    pub chosen: bool,
    pub can: Can,
    /// The user points at a folder with it.
    pub needs_folder: bool,
}

/// A step and what it offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    pub id: StepId,
    /// At most one of its choices is made.
    pub single: bool,
    /// Its list may be long and scrolls by itself.
    pub scrolls: bool,
    pub choices: Vec<Choice>,
}

/// The names of the choices, beside those of the stores ([`StoreId::code`]).
pub mod choices {
    pub const GOOGLE_PLAY: &str = "google-play";
    pub const NO_GOOGLE: &str = "no-google";
    pub const ARM_DEFAULT: &str = "arm-default";
    pub const ARM_GOOGLE: &str = "arm-google";
    pub const ARM_OWN: &str = "arm-own";
    pub const ARM_OFF: &str = "arm-off";
    pub const WIDEVINE: &str = "widevine";
    /// Before the name of a shared folder.
    pub const FOLDER: &str = "folder-";
    pub const START_AT_SIGN_IN: &str = "start-at-sign-in";
}
use choices::*;

fn choice(id: impl Into<String>, chosen: bool) -> Choice {
    Choice {
        id: id.into(),
        name: None,
        recommended: false,
        unless: None,
        chosen,
        can: Can::Choose,
        needs_folder: false,
    }
}

fn step(id: StepId, choices: Vec<Choice>) -> Step {
    Step {
        id,
        single: matches!(id, StepId::Google | StepId::Arm),
        scrolls: id == StepId::Stores,
        choices,
    }
}

fn google_step(facts: &Facts) -> Step {
    let offered = |id, name: &str, here: bool, rival: bool, allowed: bool| Choice {
        name: Some(name.to_string()),
        can: match facts.play {
            Play::MicrogApp if here && allowed => Can::AsApp,
            _ if here => Can::Installed,
            _ if !allowed => Can::Managed,
            _ if rival => Can::Rival,
            _ => Can::Choose,
        },
        ..choice(id, here)
    };
    // Google Play is recommended, but never chosen beforehand: DSA ships none of it, and it is
    // downloaded only for somebody who asked for it.
    let play = Choice {
        recommended: true,
        ..offered(
            GOOGLE_PLAY,
            "Google Play",
            facts.play == Play::GooglePlay,
            facts.play.is_microg(),
            facts.google_play_allowed,
        )
    };
    let microg = StoreId::MicroG;
    let microg = offered(
        microg.code(),
        microg.store().name,
        matches!(facts.play, Play::MicroG | Play::MicrogApp),
        facts.play.is_google_play(),
        facts.stores_allowed,
    );
    let mut choices = vec![play, microg];
    if !facts.play.has_one() {
        choices.push(choice(NO_GOOGLE, false));
    }
    step(StepId::Google, choices)
}

/// The app stores: what apps are built on (microG) is offered beside Google Play instead.
fn app_stores() -> impl Iterator<Item = StoreId> {
    alt_stores::ALL
        .into_iter()
        .filter(|id| id.store().role == Role::Store)
}

fn stores_step(facts: &Facts) -> Step {
    let choices = app_stores()
        .map(|id| {
            let installed = facts.stores.contains(&id);
            // Somebody without Google Play needs a place to get apps from.
            let recommended = matches!(id, StoreId::Aurora | StoreId::FDroid);
            Choice {
                name: Some(id.store().name.to_string()),
                recommended,
                unless: recommended.then_some(GOOGLE_PLAY),
                can: match (installed, facts.stores_allowed) {
                    (true, _) => Can::Installed,
                    (false, false) => Can::Managed,
                    (false, true) => Can::Choose,
                },
                ..choice(id.code(), installed)
            }
        })
        .collect();
    step(StepId::Stores, choices)
}

fn arm_step(facts: &Facts) -> Step {
    let offered = |id, this| choice(id, facts.translator == this);
    step(
        StepId::Arm,
        vec![
            Choice {
                name: facts.default_translator.clone(),
                recommended: true,
                ..offered(ARM_DEFAULT, Translator::Default)
            },
            offered(ARM_GOOGLE, Translator::Google),
            Choice {
                needs_folder: true,
                ..offered(ARM_OWN, Translator::Own)
            },
            offered(ARM_OFF, Translator::Off),
        ],
    )
}

fn computer_step(facts: &Facts) -> Step {
    // Every one is chosen for somebody new; they see what they share before it is done.
    let mut choices: Vec<Choice> = file_share::FOLDERS
        .iter()
        .map(|folder| {
            let shared = facts.folders.iter().any(|its| its == folder);
            choice(format!("{FOLDER}{folder}"), facts.due || shared)
        })
        .collect();
    choices.push(choice(
        START_AT_SIGN_IN,
        facts.due || facts.start_at_sign_in,
    ));
    step(StepId::Computer, choices)
}

/// The steps in their order, each with what it offers here and now. A step that would do nothing
/// on this computer is left out.
pub fn steps(facts: &Facts) -> Vec<Step> {
    let mut steps = vec![
        step(StepId::Welcome, Vec::new()),
        google_step(facts),
        stores_step(facts),
    ];
    if !facts.arm_computer {
        steps.push(arm_step(facts));
    }
    let widevine = Choice {
        can: if facts.widevine {
            Can::Installed
        } else {
            Can::Choose
        },
        ..choice(WIDEVINE, facts.widevine)
    };
    steps.push(step(StepId::Video, vec![widevine]));
    steps.push(computer_step(facts));
    steps.push(step(StepId::Check, Vec::new()));
    steps
}

/// One thing that is done at the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Task {
    /// The shared folders and the start at sign-in.
    Computer {
        folders: Vec<String>,
        start_at_sign_in: bool,
    },
    ArmOff,
    ArmDefault,
    ArmGoogle,
    ArmOwn(PathBuf),
    /// microG or an app store.
    Store(StoreId),
    GooglePlay,
    Widevine,
    /// Android starts again, once for everything before it.
    Restart,
}

impl Task {
    /// The choice it carries out, whose words name it; the step of the computer and the start of
    /// Android have words of their own.
    pub fn id(&self) -> &'static str {
        match self {
            Task::Computer { .. } => "computer",
            Task::ArmOff => ARM_OFF,
            Task::ArmDefault => ARM_DEFAULT,
            Task::ArmGoogle => ARM_GOOGLE,
            Task::ArmOwn(_) => ARM_OWN,
            Task::Store(id) => id.code(),
            Task::GooglePlay => GOOGLE_PLAY,
            Task::Widevine => WIDEVINE,
            Task::Restart => "restart",
        }
    }

    /// Whether Android may have it only once it has started again. Whether it does is asked of
    /// the service when everything is done ([`Work::restart_needed`]).
    fn may_need_restart(&self) -> bool {
        match self {
            Task::Computer { .. } | Task::Restart => false,
            Task::Store(id) => id.store().role == Role::Foundation,
            _ => true,
        }
    }
}

/// What the choices `chosen` come to where things stand as `facts` say: the tasks that are still
/// to do, in the order they are done in. `folder` is where the user's own translator is.
///
/// What is there already is no task, so carrying out the same choices again does what failed the
/// first time and nothing else. The settings come first, since they take no time; then what a
/// running Android installs, before it is started again; then what the next start brings; and the
/// one start at the end. Only a store that has code for ARM alone waits for that start where
/// Android runs no such code until then.
pub fn plan(facts: &Facts, chosen: &[String], folder: Option<&Path>) -> Result<Vec<Task>, String> {
    let steps = steps(facts);
    for id in chosen {
        let choice = steps
            .iter()
            .flat_map(|step| &step.choices)
            .find(|choice| choice.id == *id);
        match choice.map(|choice| choice.can) {
            Some(Can::Choose | Can::Installed | Can::AsApp) => {}
            Some(Can::Managed) => {
                return Err(format!(
                    "{id} is managed by your organization on this computer, so it cannot be \
                     chosen here"
                ))
            }
            Some(Can::Rival) => {
                return Err(format!(
                "{id} cannot be installed while its rival is in Android: Google Play and microG \
                     take the same package names. Remove the other one and restart Android first"
            ))
            }
            // Offered only while neither is installed, and it asks for nothing: a second try
            // after Google Play was installed may still name it.
            None if id == NO_GOOGLE => {}
            None => return Err(format!("the first setup has no choice {id:?} here")),
        }
    }
    for step in steps.iter().filter(|step| step.single) {
        let made = step.choices.iter().filter(|its| chosen.contains(&its.id));
        if made.count() > 1 {
            return Err(
                "only one of Google Play, microG and neither, and only one ARM \
                        translator, can be chosen"
                    .into(),
            );
        }
    }
    let is = |id: &str| chosen.iter().any(|its| its == id);

    let mut tasks = Vec::new();
    let folders: Vec<String> = file_share::FOLDERS
        .iter()
        .filter(|name| is(&format!("{FOLDER}{name}")))
        .map(|name| name.to_string())
        .collect();
    let start_at_sign_in = is(START_AT_SIGN_IN);
    if folders != facts.folders || start_at_sign_in != facts.start_at_sign_in {
        tasks.push(Task::Computer {
            folders,
            start_at_sign_in,
        });
    }

    let wanted = if is(ARM_DEFAULT) {
        Translator::Default
    } else if is(ARM_GOOGLE) {
        Translator::Google
    } else if is(ARM_OWN) {
        Translator::Own
    } else if is(ARM_OFF) {
        Translator::Off
    } else {
        facts.translator
    };
    let changes = wanted != facts.translator;
    match wanted {
        Translator::Default if changes => tasks.push(Task::ArmDefault),
        Translator::Off if changes => tasks.push(Task::ArmOff),
        _ => {}
    }

    // Android runs ARM code from its next start on, and does not yet.
    let arm_later = !facts.arm_computer && changes && facts.translator == Translator::Off;
    if is(StoreId::MicroG.code())
        && (facts.play != Play::MicrogApp || facts.stores_allowed)
        && facts.play != Play::MicroG
    {
        tasks.push(Task::Store(StoreId::MicroG));
    }
    let stores = || app_stores().filter(|id| is(id.code()) && !facts.stores.contains(id));
    let waits = |id: &StoreId| arm_later && id.store().arm_only;
    tasks.extend(stores().filter(|id| !waits(id)).map(Task::Store));
    if is(GOOGLE_PLAY) && facts.play != Play::GooglePlay {
        tasks.push(Task::GooglePlay);
    }
    match wanted {
        Translator::Google if changes => tasks.push(Task::ArmGoogle),
        Translator::Own if changes => tasks.push(Task::ArmOwn(
            folder
                .ok_or("choose the folder of your own ARM translator")?
                .to_path_buf(),
        )),
        _ => {}
    }
    if is(WIDEVINE) && !facts.widevine {
        tasks.push(Task::Widevine);
    }
    if facts.restart_waits || tasks.iter().any(Task::may_need_restart) {
        tasks.push(Task::Restart);
    }
    tasks.extend(stores().filter(waits).map(Task::Store));
    Ok(tasks)
}

/// Why `task` cannot be done with the ARM translator the tasks leave Android with; `None` when it
/// can. A store with code for ARM alone runs nowhere else.
fn without_translator(facts: &Facts, tasks: &[Task], task: &Task) -> Option<String> {
    let Task::Store(id) = task else { return None };
    let store = id.store();
    let off = tasks.contains(&Task::ArmOff)
        || (facts.translator == Translator::Off
            && !tasks
                .iter()
                .any(|task| matches!(task, Task::ArmDefault | Task::ArmGoogle | Task::ArmOwn(_))));
    (store.arm_only && !facts.arm_computer && off).then(|| {
        format!(
            "{} is made for ARM processors only, and ARM translation is off; turn it on and try \
             again",
            store.name
        )
    })
}

/// How a task stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// It is being done; how far it is in percent, where that is known.
    Working(Option<u8>),
    Done,
    Failed(String),
    /// It was not begun, or was broken off, since the user stopped it.
    Canceled,
    /// It turned out that nothing needs it.
    NotNeeded,
}

impl State {
    /// Its name on the command line.
    pub fn code(&self) -> &'static str {
        match self {
            State::Working(_) => "working",
            State::Done => "done",
            State::Failed(_) => "failed",
            State::Canceled => "canceled",
            State::NotNeeded => "not-needed",
        }
    }
}

/// What does the tasks: the command line, with its own commands.
pub trait Work {
    /// Does `task`, telling `progress` how far it is in percent. The error says why it was not
    /// done.
    fn run(&mut self, task: &Task, progress: &mut dyn FnMut(Option<u8>)) -> Result<(), String>;

    /// Whether what was installed waits for Android, which runs, to start again.
    fn restart_needed(&mut self) -> Result<bool, String>;
}

/// How carrying out the choices ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Outcome {
    pub failed: usize,
    pub canceled: bool,
}

/// Does `tasks` one after the other and tells `say` of each as it changes. One that fails leaves
/// the others to be done. Android starts again only if something that was done needs it. Once
/// `canceled` says so nothing more is begun, and Android is not started again: what was done
/// stays, and applies from its next start.
pub fn carry_out(
    facts: &Facts,
    tasks: &[Task],
    work: &mut dyn Work,
    canceled: &dyn Fn() -> bool,
    say: &mut dyn FnMut(&Task, State),
) -> Outcome {
    let mut outcome = Outcome::default();
    for task in tasks {
        if canceled() {
            outcome.canceled = true;
            say(task, State::Canceled);
            continue;
        }
        if let Some(why) = without_translator(facts, tasks, task) {
            outcome.failed += 1;
            say(task, State::Failed(why));
            continue;
        }
        if *task == Task::Restart {
            match work.restart_needed() {
                Ok(true) => {}
                Ok(false) => {
                    say(task, State::NotNeeded);
                    continue;
                }
                Err(why) => {
                    outcome.failed += 1;
                    say(task, State::Failed(why));
                    continue;
                }
            }
        }
        say(task, State::Working(None));
        let mut told = None;
        let done = work.run(task, &mut |percent| {
            if percent != told {
                told = percent;
                say(task, State::Working(percent));
            }
        });
        match done {
            Ok(()) => say(task, State::Done),
            Err(_) if canceled() => {
                outcome.canceled = true;
                say(task, State::Canceled);
            }
            Err(why) => {
                outcome.failed += 1;
                say(task, State::Failed(why));
            }
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{FileSettings, MemorySettings};
    use std::cell::Cell;

    fn new_user() -> Facts {
        Facts {
            due: true,
            arm_computer: false,
            google_play_allowed: true,
            stores_allowed: true,
            play: Play::Neither,
            stores: Vec::new(),
            translator: Translator::Default,
            default_translator: Some("Digitalis".into()),
            widevine: false,
            folders: file_share::all_folders(),
            start_at_sign_in: true,
            restart_waits: false,
        }
    }

    fn one(facts: &Facts, id: StepId) -> Step {
        steps(facts).into_iter().find(|step| step.id == id).unwrap()
    }

    /// The choices made as the dialog opens, and `more`.
    fn chosen(facts: &Facts, more: &[&str]) -> Vec<String> {
        steps(facts)
            .into_iter()
            .flat_map(|step| step.choices)
            .filter(|choice| choice.chosen)
            .map(|choice| choice.id)
            .chain(more.iter().map(|id| id.to_string()))
            .collect()
    }

    fn ids(tasks: &[Task]) -> Vec<&'static str> {
        tasks.iter().map(Task::id).collect()
    }

    #[test]
    fn fr17_the_first_setup_has_its_steps_in_order_and_none_that_does_nothing() {
        let order = |facts: &Facts| steps(facts).iter().map(|s| s.id).collect::<Vec<_>>();
        use StepId::*;
        assert_eq!(
            order(&new_user()),
            [Welcome, Google, Stores, Arm, Video, Computer, Check]
        );
        // An ARM64 computer runs ARM apps itself.
        let arm = Facts {
            arm_computer: true,
            ..new_user()
        };
        assert_eq!(
            order(&arm),
            [Welcome, Google, Stores, Video, Computer, Check]
        );
        assert!(one(&new_user(), Stores).scrolls);
    }

    #[test]
    fn fr17_what_is_recommended_and_what_is_chosen_beforehand() {
        let facts = new_user();
        let google = one(&facts, StepId::Google);
        assert!(google.single);
        assert_eq!(google.choices[0].id, GOOGLE_PLAY);
        assert!(google.choices[0].recommended);
        // Google Play is downloaded only for somebody who asked for it.
        assert!(google.choices.iter().all(|choice| !choice.chosen));

        // Aurora Store and F-Droid, for somebody who does not take Google Play. microG is no
        // store and is offered beside Google Play.
        let stores = one(&facts, StepId::Stores);
        assert_eq!(stores.choices.len(), alt_stores::ALL.len() - 1);
        for choice in &stores.choices {
            let recommended = ["aurora", "fdroid"].contains(&choice.id.as_str());
            assert_eq!(choice.recommended, recommended, "{}", choice.id);
            assert_eq!(choice.unless, recommended.then_some(GOOGLE_PLAY));
            assert!(!choice.chosen);
        }

        assert!(!one(&facts, StepId::Video).choices[0].chosen);
        // All of this step is chosen for somebody new, whatever the settings say.
        let bare = Facts {
            folders: Vec::new(),
            start_at_sign_in: false,
            ..new_user()
        };
        let computer = one(&bare, StepId::Computer);
        assert_eq!(computer.choices.len(), file_share::FOLDERS.len() + 1);
        assert!(computer.choices.iter().all(|choice| choice.chosen));
    }

    #[test]
    fn fr25_the_default_translator_is_chosen_and_goes_by_its_own_name() {
        let arm = one(&new_user(), StepId::Arm);
        assert!(arm.single);
        assert_eq!(arm.choices[0].id, ARM_DEFAULT);
        assert!(arm.choices[0].recommended && arm.choices[0].chosen);
        assert!(arm.choices[1..].iter().all(|choice| !choice.chosen));
        assert_eq!(arm.choices[0].name.as_deref(), Some("Digitalis"));
        // Another image may carry another one, and one that is not here yet says nothing.
        for name in [Some("Another".to_string()), None] {
            let facts = Facts {
                default_translator: name.clone(),
                ..new_user()
            };
            assert_eq!(one(&facts, StepId::Arm).choices[0].name, name);
        }
    }

    #[test]
    fn fr17_opened_again_it_starts_from_what_the_user_has() {
        let facts = Facts {
            due: false,
            play: Play::MicroG,
            stores: vec![StoreId::FDroid],
            translator: Translator::Google,
            widevine: true,
            folders: vec!["Pictures".into()],
            start_at_sign_in: false,
            ..new_user()
        };
        assert_eq!(
            chosen(&facts, &[]),
            ["microg", "fdroid", ARM_GOOGLE, WIDEVINE, "folder-Pictures"]
        );
        // Going through it without a change does nothing.
        assert_eq!(plan(&facts, &chosen(&facts, &[]), None).unwrap(), []);
        // Google Play cannot come beside microG.
        let google = one(&facts, StepId::Google);
        assert_eq!(google.choices.len(), 2);
        assert_eq!(google.choices[0].can, Can::Rival);
        assert_eq!(google.choices[1].can, Can::Installed);
        assert!(plan(&facts, &[GOOGLE_PLAY.into()], None).is_err());
    }

    #[test]
    fn fr43_the_one_that_leaves_stands_in_the_way_until_android_starts_again() {
        let google = |play| {
            let facts = Facts {
                due: false,
                play,
                restart_waits: true,
                ..new_user()
            };
            let can: Vec<Can> = one(&facts, StepId::Google)
                .choices
                .iter()
                .map(|choice| choice.can)
                .collect();
            (facts, can)
        };
        use Can::{Choose, Rival};
        // The one that leaves can be taken again, which is no change of hands.
        let (facts, can) = google(Play::MicrogLeaves);
        assert_eq!(can, [Rival, Choose, Choose]);
        assert!(chosen(&facts, &[]).iter().all(|id| id != "microg"));
        assert_eq!(
            ids(&plan(&facts, &chosen(&facts, &["microg"]), None).unwrap()),
            ["microg", "restart"]
        );
        let (_, can) = google(Play::GooglePlayLeaves);
        assert_eq!(can, [Choose, Rival, Choose]);
    }

    #[test]
    fn fr43_a_microg_that_is_an_app_becomes_a_part_of_the_system() {
        let facts = Facts {
            due: false,
            play: Play::MicrogApp,
            ..new_user()
        };
        let microg = &one(&facts, StepId::Google).choices[1];
        assert!(microg.chosen);
        assert_eq!(microg.can, Can::AsApp);
        assert_eq!(
            ids(&plan(&facts, &chosen(&facts, &[]), None).unwrap()),
            ["microg", "restart"]
        );
        // Not where the organization does not allow it: it stays as it is.
        let managed = Facts {
            stores_allowed: false,
            ..facts
        };
        assert_eq!(plan(&managed, &chosen(&managed, &[]), None).unwrap(), []);
    }

    #[test]
    fn fr45_what_the_organization_forbids_is_shown_as_managed_and_not_taken() {
        let facts = Facts {
            google_play_allowed: false,
            stores_allowed: false,
            ..new_user()
        };
        let google = one(&facts, StepId::Google);
        assert_eq!(google.choices[0].can, Can::Managed);
        assert_eq!(google.choices[1].can, Can::Managed);
        assert_eq!(google.choices[2].can, Can::Choose);
        assert!(one(&facts, StepId::Stores)
            .choices
            .iter()
            .all(|choice| choice.can == Can::Managed));
        for id in [GOOGLE_PLAY, "microg", "fdroid"] {
            let why = plan(&facts, &chosen(&facts, &[id]), None).unwrap_err();
            assert!(why.contains("managed by your organization"), "{why}");
        }
    }

    #[test]
    fn fr32_google_play_and_microg_are_never_both_chosen() {
        let facts = new_user();
        assert!(plan(&facts, &[GOOGLE_PLAY.into(), "microg".into()], None).is_err());
        assert!(plan(&facts, &["nothing-of-the-kind".into()], None).is_err());
    }

    #[test]
    fn fr17_the_choices_of_a_new_user_are_done_in_order_with_one_restart_at_the_end() {
        let facts = new_user();
        // Next, next, next: what DSA does without the dialog.
        assert_eq!(plan(&facts, &chosen(&facts, &[]), None).unwrap(), []);
        let mut all = chosen(&facts, &[GOOGLE_PLAY, "taptap", "fdroid", WIDEVINE]);
        all.retain(|id| id != ARM_DEFAULT && id != "folder-Music");
        all.push(ARM_GOOGLE.into());
        let tasks = plan(&facts, &all, None).unwrap();
        assert_eq!(
            ids(&tasks),
            [
                "computer",
                "fdroid",
                "taptap",
                GOOGLE_PLAY,
                ARM_GOOGLE,
                WIDEVINE,
                "restart"
            ]
        );
        let Task::Computer {
            folders,
            start_at_sign_in,
        } = &tasks[0]
        else {
            panic!("{tasks:?}")
        };
        assert!(start_at_sign_in);
        assert!(!folders.contains(&"Music".to_string()) && folders.len() == 5);
        // A store alone needs no restart; microG is part of the system and may.
        let store = plan(&facts, &chosen(&facts, &["fdroid"]), None).unwrap();
        assert_eq!(ids(&store), ["fdroid"]);
        let microg = plan(&facts, &chosen(&facts, &["fdroid", "microg"]), None).unwrap();
        assert_eq!(ids(&microg), ["microg", "fdroid", "restart"]);
    }

    #[test]
    fn fr25_the_users_own_translator_needs_its_folder() {
        let facts = new_user();
        assert!(plan(&facts, &[ARM_OWN.into()], None).is_err());
        let tasks = plan(&facts, &[ARM_OWN.into()], Some(Path::new("mine"))).unwrap();
        assert!(tasks.contains(&Task::ArmOwn("mine".into())));
    }

    #[test]
    fn fr43_a_store_for_arm_alone_waits_for_the_start_that_brings_the_translator() {
        let off = Facts {
            due: false,
            translator: Translator::Off,
            ..new_user()
        };
        let mut all = chosen(&off, &["qooapp", "fdroid", ARM_DEFAULT]);
        all.retain(|id| id != ARM_OFF);
        let tasks = plan(&off, &all, None).unwrap();
        assert_eq!(ids(&tasks), [ARM_DEFAULT, "fdroid", "restart", "qooapp"]);
    }

    /// Does each task but those it is told to fail at, and keeps what it was asked.
    #[derive(Default)]
    struct Fake {
        asked: Vec<&'static str>,
        fails: Vec<&'static str>,
        restart: bool,
    }

    impl Work for Fake {
        fn run(&mut self, task: &Task, progress: &mut dyn FnMut(Option<u8>)) -> Result<(), String> {
            self.asked.push(task.id());
            progress(Some(50));
            progress(Some(50));
            if self.fails.contains(&task.id()) {
                return Err("the server is away".into());
            }
            self.restart |= task.may_need_restart();
            Ok(())
        }

        fn restart_needed(&mut self) -> Result<bool, String> {
            Ok(self.restart)
        }
    }

    /// Does `tasks`, and is stopped once `stop_after` of them have ended.
    fn done(
        facts: &Facts,
        tasks: &[Task],
        work: &mut Fake,
        stop_after: usize,
    ) -> (Outcome, Vec<(&'static str, State)>) {
        let mut said = Vec::new();
        let ended = Cell::new(0);
        let outcome = carry_out(
            facts,
            tasks,
            work,
            &|| ended.get() >= stop_after,
            &mut |task, state| {
                if !matches!(state, State::Working(_)) {
                    ended.set(ended.get() + 1);
                }
                said.push((task.id(), state));
            },
        );
        (outcome, said)
    }

    #[test]
    fn fr17_a_failed_part_leaves_the_others_done_and_is_done_when_tried_again() {
        let mut facts = new_user();
        let picks = chosen(&facts, &["fdroid", "aurora", WIDEVINE]);
        let tasks = plan(&facts, &picks, None).unwrap();
        let mut work = Fake {
            fails: vec!["aurora"],
            ..Fake::default()
        };
        let (outcome, said) = done(&facts, &tasks, &mut work, usize::MAX);
        assert_eq!(work.asked, ["aurora", "fdroid", WIDEVINE, "restart"]);
        assert_eq!((outcome.failed, outcome.canceled), (1, false));
        assert!(said.contains(&("aurora", State::Failed("the server is away".into()))));
        // The same percent is told once.
        let halves = said
            .iter()
            .filter(|(_, state)| *state == State::Working(Some(50)));
        assert_eq!(halves.count(), 4);
        assert_eq!(said.last(), Some(&("restart", State::Done)));

        facts.stores = vec![StoreId::FDroid];
        facts.widevine = true;
        assert_eq!(ids(&plan(&facts, &picks, None).unwrap()), ["aurora"]);
    }

    #[test]
    fn fr17_android_is_not_started_again_for_nothing() {
        let facts = new_user();
        let tasks = plan(&facts, &chosen(&facts, &[WIDEVINE]), None).unwrap();
        let mut work = Fake {
            fails: vec![WIDEVINE],
            ..Fake::default()
        };
        let (_, said) = done(&facts, &tasks, &mut work, usize::MAX);
        assert_eq!(work.asked, [WIDEVINE]);
        assert_eq!(said.last(), Some(&("restart", State::NotNeeded)));
    }

    #[test]
    fn fr17_canceling_begins_nothing_more_and_does_not_start_android_again() {
        let facts = new_user();
        let picks = chosen(&facts, &["fdroid", GOOGLE_PLAY, WIDEVINE]);
        let tasks = plan(&facts, &picks, None).unwrap();
        let mut work = Fake::default();
        let (outcome, said) = done(&facts, &tasks, &mut work, 2);
        assert_eq!(work.asked, ["fdroid", GOOGLE_PLAY]);
        assert!(outcome.canceled && outcome.failed == 0);
        assert_eq!(
            said[said.len() - 2..],
            [(WIDEVINE, State::Canceled), ("restart", State::Canceled)]
        );
        // The start that was not made is made when the choices are carried out again.
        let later = Facts {
            stores: vec![StoreId::FDroid],
            play: Play::GooglePlay,
            restart_waits: true,
            ..facts
        };
        let again = plan(&later, &chosen(&later, &[]), None).unwrap();
        assert_eq!(again, [Task::Restart]);
    }

    #[test]
    fn fr43_a_store_for_arm_alone_is_not_downloaded_while_translation_is_off() {
        let facts = new_user();
        let mut picks = chosen(&facts, &["appgallery", ARM_OFF]);
        picks.retain(|id| id != ARM_DEFAULT);
        let tasks = plan(&facts, &picks, None).unwrap();
        assert_eq!(ids(&tasks), [ARM_OFF, "appgallery", "restart"]);
        let mut work = Fake::default();
        let (outcome, said) = done(&facts, &tasks, &mut work, usize::MAX);
        assert_eq!(work.asked, [ARM_OFF, "restart"]);
        assert_eq!(outcome.failed, 1);
        assert!(said.iter().any(|(id, state)| *id == "appgallery"
            && matches!(state, State::Failed(why) if why.contains("ARM"))));
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-first-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fr17_the_first_setup_is_shown_once_after_a_new_installation() {
        let dir = folder("new");
        let store = FileSettings::new(&dir, &crate::android_settings::LAYOUT);
        // Nothing is recorded before the service's first start, so nothing is shown.
        assert!(!due(&store, "uid:1000"));
        record_installation(&store, &dir).unwrap();
        store.set("uid:1000", &Default::default()).unwrap();
        // The next starts, and the updates they come from, change nothing.
        record_installation(&store, &dir).unwrap();
        assert!(due(&store, "uid:1000"));
        assert!(due(&store, "uid:1001"));
        seen(&store, "uid:1000").unwrap();
        assert!(!due(&store, "uid:1000"));
        assert!(due(&store, "uid:1001"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr17_the_first_setup_is_never_shown_after_an_update() {
        // What an earlier DSA left: the machine's settings, or only a user's.
        for left in ["machine.json", "users/uid_1000.json"] {
            let dir = folder("update");
            std::fs::create_dir_all(dir.join("users")).unwrap();
            std::fs::write(dir.join(left), "{}").unwrap();
            let store = FileSettings::new(&dir, &crate::android_settings::LAYOUT);
            record_installation(&store, &dir).unwrap();
            assert!(!due(&store, "uid:1000"), "{left}");
            assert!(!due(&store, "uid:1001"), "{left}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn fr17_the_service_records_a_new_installation_at_its_first_start() {
        use crate::host_config::service_settings_store;
        use crate::update::program::ReleaseChannel;
        let dir = folder("service");
        let start = || service_settings_store(dir.clone(), ReleaseChannel::Stable, None, "test");
        assert!(due(&*start(), "uid:1000"));
        assert!(due(&*start(), "uid:1000"), "a restart is no update");
        std::fs::remove_file(dir.join(format!("{SECTION}.json"))).unwrap();
        assert!(!due(&*start(), "uid:1000"), "settings without the record");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!due(&MemorySettings::default(), "uid:1000"));
    }
}
