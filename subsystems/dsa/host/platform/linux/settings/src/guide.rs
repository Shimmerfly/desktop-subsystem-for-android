//! The first setup: the recommended first choices, step by step, as `dsa first-setup` describes
//! them. The last step sums up what was chosen, and then all of it is done, with one start of
//! Android for everything. Which steps there are, what each offers and in which order it is done
//! is what the command says; the words and the way through it are here, without a display.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::i18n::{tr, trf};

fn text(json: &Value, name: &str) -> Option<String> {
    json.get(name).and_then(Value::as_str).map(str::to_string)
}

fn is(json: &Value, name: &str) -> bool {
    json.get(name).and_then(Value::as_bool).unwrap_or(false)
}

/// Something that is chosen or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub title: String,
    /// What it says of itself; empty for a folder, whose name says it.
    pub text: String,
    /// Why it cannot be changed here, or empty.
    pub note: String,
    pub can_change: bool,
    pub chosen: bool,
    recommended: bool,
    /// The choice it is no longer recommended beside.
    unless: Option<String>,
    /// The user points at a folder with it.
    pub takes_folder: bool,
    pub folder: Option<String>,
}

/// What a choice is called and what it says of itself. `name` is the proper name of what it
/// installs or uses.
fn words(id: &str, name: Option<&str>) -> (String, String) {
    let named = || name.unwrap_or(id).to_string();
    match id {
        "google-play" => (named(), tr("Uses the Play Store and Play services. You sign in with a Google Account. Google's terms apply.")),
        "microg" => (named(), tr("Open source that stands in for Google services. It runs apps that use notifications and location without Google Play. Some apps do not work.")),
        "no-google" => (tr("Install neither"), tr("Only for apps that need no Google services.")),
        "arm-default" => (
            match name {
                Some(name) => trf("Default translator ({0})", &[name]),
                None => tr("Default translator"),
            },
            tr("The open source translator that comes with DSA. Nothing is downloaded."),
        ),
        "arm-google" => (tr("Google's translator"), tr("Downloaded from Google's servers. It is a highly compatible translator; choose it when an app does not work with the default one.")),
        "arm-own" => (tr("A translator you have"), tr("You choose the translator's folder.")),
        "arm-off" => (tr("Off"), tr("Only apps with code for PCs can be installed.")),
        "widevine" => (tr("Get Widevine"), tr("Not needed if you use no video apps.")),
        "start-at-sign-in" => (tr("Start ahead when you sign in to Linux"), tr("The first app opens faster. It uses a little memory even while you use no app.")),
        "folder-Documents" => (tr("Documents"), String::new()),
        "folder-Downloads" => (tr("Downloads"), String::new()),
        "folder-Pictures" => (tr("Pictures"), String::new()),
        "folder-Music" => (tr("Music"), String::new()),
        "folder-Videos" => (tr("Videos"), String::new()),
        "folder-Desktop" => (tr("Desktop"), String::new()),
        _ => (named(), store_text(id)),
    }
}

/// What the store `id` is, in a line; empty for one this app does not know.
pub fn store_text(id: &str) -> String {
    match id {
        "onestore" => tr("A Korean store for apps and games."),
        "aurora" => tr("Gets apps from Google Play without the Play Store."),
        "fdroid" => tr("A store of open source apps only."),
        "epic" => tr("Epic's games and those of its partners."),
        "appgallery" => tr("Huawei's app store."),
        "taptap" => tr("A store for games, with many from China and the rest of Asia."),
        "qooapp" => tr("Games from Japan and the rest of Asia."),
        "droidify" => tr("Another way to browse F-Droid's apps."),
        "neostore" => tr("Another way to browse F-Droid's apps."),
        "obtainium" => tr("Gets and updates apps straight from their developers' release pages, such as on GitHub."),
        "accrescent" => tr("A small store that puts security first."),
        "apkpure" => tr("Apps and older versions from many countries. They may not have been uploaded by their developers."),
        _ => String::new(),
    }
}

impl Choice {
    fn read(json: &Value) -> Choice {
        let id = text(json, "id").unwrap_or_default();
        let (title, about) = words(&id, text(json, "name").as_deref());
        let can = text(json, "can");
        Choice {
            title,
            text: about,
            note: match can.as_deref() {
                Some("installed") => tr("Installed"),
                Some("managed") => crate::view::managed_text(),
                Some("rival") => tr("The other one is in Android, and both take the same package names. To change, remove it in the settings and restart Android first. That deletes its accounts and data."),
                Some("as-app") => tr("Installed as an app. Going through with this makes it part of Android; its data stays."),
                _ => String::new(),
            },
            can_change: matches!(can.as_deref(), None | Some("choose")),
            chosen: is(json, "chosen"),
            recommended: is(json, "recommended"),
            unless: text(json, "unless"),
            takes_folder: is(json, "needs_folder"),
            folder: None,
            id,
        }
    }
}

/// A step: what it is about, and what is chosen there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub id: String,
    pub title: String,
    pub text: String,
    /// One of the choices is made, and not any number of them.
    pub single: bool,
    pub choices: Vec<Choice>,
}

impl Step {
    fn read(json: &Value) -> Step {
        let id = text(json, "id").unwrap_or_default();
        let (title, about) = match id.as_str() {
            "google" => (tr("Google services"), tr("Many Android apps use Google services to sign in, for notifications and for maps. The two cannot be installed together, because both take the same package names. DSA ships neither; the one you choose is downloaded from its own source.")),
            "stores" => (tr("Other stores"), tr("Add stores to get apps from. You can choose several. Each is downloaded from its publisher's official source and installed only when its signature matches.")),
            "arm" => (tr("ARM apps"), tr("Many Android apps contain only ARM code for phones. To run them on this PC, a translator is needed.")),
            "video" => (tr("Video services"), tr("Video apps such as Netflix need copy protection (Widevine) to play. It is downloaded from Google's servers. Each app decides the picture quality and may keep it low.")),
            "computer" => (tr("Together with your PC"), tr("Choose the folders of this PC that Android apps can open, and what happens when you sign in to Linux.")),
            "check" => (tr("Check"), tr("Everything you chose is downloaded at once, and Android starts again only once at the end. App windows open at that time close.")),
            _ => (tr("Getting started"), tr("DSA opens Android apps one window each, like Linux apps. Choose a few things you need to use apps. You can change all of it later in the settings.")),
        };
        Step {
            id,
            title,
            text: about,
            single: is(json, "single"),
            choices: json
                .get("choices")
                .and_then(Value::as_array)
                .map(|choices| choices.iter().map(Choice::read).collect())
                .unwrap_or_default(),
        }
    }

    /// What was chosen here, in a line.
    pub fn answer(&self) -> String {
        let chosen: Vec<&str> = self
            .choices
            .iter()
            .filter(|choice| choice.chosen)
            .map(|choice| choice.title.as_str())
            .collect();
        if chosen.is_empty() {
            tr("Nothing chosen")
        } else {
            chosen.join(", ")
        }
    }
}

/// Something that is downloaded: from whom and how large, and whose terms apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub title: String,
    pub detail: String,
    pub terms: Option<String>,
}

/// How something that is done stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    Waiting,
    Working(Option<u64>),
    Done,
    Failed(String),
    Canceled,
}

/// Something that is done once all was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub state: TaskState,
}

impl Task {
    pub fn state_text(&self) -> String {
        match &self.state {
            TaskState::Waiting => tr("Waiting"),
            TaskState::Working(Some(percent)) => trf("In progress, {0}%", &[&percent.to_string()]),
            TaskState::Working(None) => tr("In progress"),
            TaskState::Done => tr("Done"),
            TaskState::Failed(why) => trf("Not done: {0}", &[why]),
            TaskState::Canceled => tr("Canceled"),
        }
    }
}

/// Where the whole of it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Choosing,
    /// What the last step needs is being asked.
    Asking,
    Working,
    Stopping,
    Done,
    Failed,
    Canceled,
}

/// What the button that goes on does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Another step is shown.
    Shown,
    /// The last step is shown: ask what the choices download ([`Guide::command`]).
    Ask,
    /// What was chosen is to be done ([`Guide::command`]).
    Work,
    /// It cannot go on; the text says why.
    Stay(String),
}

/// The way through the steps, and what came of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guide {
    pub steps: Vec<Step>,
    at: usize,
    furthest: usize,
    pub phase: Phase,
    pub downloads: Vec<Download>,
    pub tasks: Vec<Task>,
}

impl Guide {
    /// Reads what `dsa first-setup status --json` printed.
    pub fn read(json: &Value) -> Guide {
        Guide {
            steps: json
                .get("steps")
                .and_then(Value::as_array)
                .map(|steps| steps.iter().map(Step::read).collect())
                .unwrap_or_default(),
            at: 0,
            furthest: 0,
            phase: Phase::Choosing,
            downloads: Vec::new(),
            tasks: Vec::new(),
        }
    }

    pub fn current(&self) -> &Step {
        &self.steps[self.at]
    }

    pub fn at(&self) -> usize {
        self.at
    }

    pub fn is_last(&self) -> bool {
        self.at + 1 >= self.steps.len()
    }

    fn choosing(&self) -> bool {
        matches!(self.phase, Phase::Choosing | Phase::Asking)
    }

    /// Whether the step at `index` can be opened from the list: one that was not reached cannot.
    pub fn can_open(&self, index: usize) -> bool {
        self.choosing() && index <= self.furthest
    }

    /// Shows the step at `index`, if it can be opened. True when what the choices download is to
    /// be asked, as in [`Next::Ask`].
    pub fn open(&mut self, index: usize) -> bool {
        if !self.can_open(index) {
            return false;
        }
        self.at = index;
        self.phase = if self.is_last() {
            self.downloads.clear();
            Phase::Asking
        } else {
            Phase::Choosing
        };
        self.is_last()
    }

    pub fn can_go_back(&self) -> bool {
        self.choosing() && self.at > 0
    }

    pub fn back(&mut self) {
        if self.can_go_back() {
            self.open(self.at - 1);
        }
    }

    fn chosen(&self) -> impl Iterator<Item = &Choice> {
        self.steps
            .iter()
            .flat_map(|step| &step.choices)
            .filter(|choice| choice.chosen)
    }

    /// Whether `choice` is recommended beside what was chosen so far.
    pub fn is_recommended(&self, choice: &Choice) -> bool {
        let chosen: BTreeSet<&str> = self.chosen().map(|its| its.id.as_str()).collect();
        choice.recommended
            && choice
                .unless
                .as_deref()
                .is_none_or(|other| !chosen.contains(other))
    }

    /// Makes or takes back the choice `id`; in a step with one choice the others go.
    pub fn choose(&mut self, id: &str, on: bool) {
        let Some(step) = self.steps.iter_mut().find(|step| {
            step.choices
                .iter()
                .any(|its| its.id == id && its.can_change)
        }) else {
            return;
        };
        let single = step.single;
        for choice in &mut step.choices {
            if choice.id == id {
                choice.chosen = on || single;
            } else if single {
                choice.chosen = false;
            }
        }
    }

    /// Keeps the folder the user pointed at with the choice `id`.
    pub fn take_folder(&mut self, id: &str, folder: String) {
        let choices = self.steps.iter_mut().flat_map(|step| &mut step.choices);
        if let Some(choice) = choices.into_iter().find(|choice| choice.id == id) {
            choice.folder = Some(folder);
        }
    }

    /// What was chosen in each step before the last one, with the step's title.
    pub fn summary(&self) -> Vec<(String, String)> {
        self.steps
            .iter()
            .filter(|step| !step.choices.is_empty())
            .map(|step| (step.title.clone(), step.answer()))
            .collect()
    }

    /// Goes on, and says what is to be done for it.
    pub fn go_on(&mut self) -> Next {
        match self.phase {
            Phase::Asking | Phase::Working | Phase::Stopping | Phase::Done => {
                return Next::Stay(String::new())
            }
            Phase::Failed | Phase::Canceled => {
                self.phase = Phase::Working;
                return Next::Work;
            }
            Phase::Choosing => {}
        }
        if self.is_last() {
            self.phase = Phase::Working;
            return Next::Work;
        }
        let folder_missing =
            |choice: &Choice| choice.chosen && choice.takes_folder && choice.folder.is_none();
        if self.current().choices.iter().any(folder_missing) {
            return Next::Stay(tr("Choose the translator's folder to go on."));
        }
        self.furthest = self.furthest.max(self.at + 1);
        if self.open(self.at + 1) {
            Next::Ask
        } else {
            Next::Shown
        }
    }

    /// The `dsa` command that does `action` (`downloads` or `apply`) with what was chosen.
    pub fn command(&self, action: &str) -> Vec<String> {
        let mut words: Vec<String> = vec!["first-setup".into(), action.into()];
        words.extend(self.chosen().map(|choice| choice.id.clone()));
        let own = self.chosen().find(|choice| choice.takes_folder);
        if let Some(folder) = own.and_then(|choice| choice.folder.clone()) {
            words.extend(["--arm-folder".into(), folder]);
        }
        if action == "apply" {
            // The last step showed whose terms apply, and the user went on.
            words.extend(["--cancel-with-input", "--yes", "--json"].map(String::from));
        }
        words
    }

    /// What a task is called: the choice it carries out, or its own words.
    fn title_of(&self, id: &str) -> String {
        match id {
            "computer" => tr("Together with your PC"),
            "restart" => tr("Start Android again"),
            _ => self
                .steps
                .iter()
                .flat_map(|step| &step.choices)
                .find(|choice| choice.id == id)
                .map_or_else(|| id.to_string(), |choice| choice.title.clone()),
        }
    }

    /// Reads what `dsa first-setup downloads --json` printed; nothing when it could not say.
    pub fn take_downloads(&mut self, json: Option<&Value>) {
        if self.phase != Phase::Asking {
            return;
        }
        self.phase = Phase::Choosing;
        let list = json
            .and_then(|json| json.get("downloads"))
            .and_then(Value::as_array);
        self.downloads = list
            .into_iter()
            .flatten()
            .map(|one| {
                let from = text(one, "from").unwrap_or_default();
                Download {
                    title: self.title_of(&text(one, "id").unwrap_or_default()),
                    detail: match one.get("size").and_then(Value::as_u64) {
                        Some(size) => trf(
                            "From {0}, {1} MB",
                            &[&from, &(size >> 20).max(1).to_string()],
                        ),
                        None => trf("From {0}", &[&from]),
                    },
                    terms: text(one, "terms_url").filter(|url| url.starts_with("https://")),
                }
            })
            .collect();
    }

    /// Reads one line of `dsa first-setup apply --json`.
    pub fn take_line(&mut self, json: &Value) {
        if let Some(tasks) = json.get("tasks").and_then(Value::as_array) {
            self.tasks = tasks
                .iter()
                .filter_map(Value::as_str)
                .map(|id| Task {
                    id: id.to_string(),
                    title: self.title_of(id),
                    state: TaskState::Waiting,
                })
                .collect();
            return;
        }
        if is(json, "finished") {
            let failed = json.get("failed").and_then(Value::as_u64).unwrap_or(0);
            self.phase = if is(json, "canceled") {
                Phase::Canceled
            } else if failed > 0 {
                Phase::Failed
            } else {
                Phase::Done
            };
            return;
        }
        let Some(id) = text(json, "task") else { return };
        let state = match text(json, "state").as_deref() {
            Some("working") => TaskState::Working(json.get("percent").and_then(Value::as_u64)),
            Some("done") => TaskState::Done,
            Some("failed") => TaskState::Failed(text(json, "problem").unwrap_or_default()),
            Some("canceled") => TaskState::Canceled,
            // A start of Android that nothing needed is not shown.
            Some("not-needed") => {
                self.tasks.retain(|task| task.id != id);
                return;
            }
            _ => return,
        };
        if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
            task.state = state;
        }
    }

    /// The command ended. One that never said how it went is to be tried again.
    pub fn ended(&mut self) {
        if matches!(self.phase, Phase::Working | Phase::Stopping) {
            self.phase = Phase::Failed;
        }
    }

    /// The user stops what is being done.
    pub fn stop(&mut self) {
        if self.phase == Phase::Working {
            self.phase = Phase::Stopping;
        }
    }

    pub fn has_begun(&self) -> bool {
        !self.choosing()
    }

    /// How it ended, in a sentence; empty until then.
    pub fn result(&self) -> String {
        match self.phase {
            Phase::Done => tr("Everything is done."),
            Phase::Failed => tr("Some parts were not done; the others are in place. Try again to do only what is missing, or do it later in the settings."),
            Phase::Canceled => tr("Canceled. What was done stays, and Android uses it from its next start. Try again to go on with the rest."),
            _ => String::new(),
        }
    }

    /// What the button that goes on says; none when there is nothing more to do.
    pub fn next_text(&self) -> Option<String> {
        Some(match self.phase {
            Phase::Working | Phase::Stopping | Phase::Done => return None,
            Phase::Failed | Phase::Canceled => tr("Try again"),
            Phase::Choosing | Phase::Asking if !self.is_last() => tr("Next"),
            _ if self.downloads.is_empty() => tr("Apply and finish"),
            _ => tr("Get and start"),
        })
    }

    /// What the button that leaves it says.
    pub fn leave_text(&self) -> String {
        match self.phase {
            Phase::Choosing | Phase::Asking => tr("Do this later"),
            Phase::Working => tr("Cancel"),
            Phase::Stopping => tr("Stopping"),
            Phase::Done | Phase::Failed | Phase::Canceled => tr("Close"),
        }
    }
}
