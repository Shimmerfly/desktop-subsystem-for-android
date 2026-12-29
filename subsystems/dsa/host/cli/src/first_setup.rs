//! `dsa first-setup`: the recommended first choices the settings app goes through with a user
//! after DSA was installed.
//!
//! `status` says whether it is to be shown now and what each step offers, `downloads` what the
//! choices made would download and from whom, `apply` carries them out, and `close` puts it off.
//! What there is to choose, in which order it is done and what is left out is core's
//! ([`dsa_host_core::first_setup`]). Each task is done by the command that does it alone, such as
//! `dsa gapps install`, so there is one way to install everything.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dsa_host_core::alt_stores::{self, Source, StoreId};
use dsa_host_core::android_api::{AndroidClient, ArmTranslationStatus};
use dsa_host_core::android_settings::{AndroidOptions, AndroidOptionsOf};
use dsa_host_core::arm_translation::{self, google};
use dsa_host_core::first_setup::{self, Facts, Outcome, Play, State, Task, Translator, Work};
use dsa_host_core::host_api::HostApiClient;
use dsa_host_core::update::store::Fetch;
use dsa_host_core::wanted_fetch::WhileWanted;
use dsa_host_core::{gapps, widevine};
use dsa_transport::Connector;
use serde_json::{json, Value};

use super::{connect, Command, Invocation, USAGE};

/// What `dsa first-setup` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirstSetupAction {
    /// Say whether it is to be shown now, and what its steps offer.
    Status,
    /// Say what these choices would download.
    Downloads(Choices),
    /// Carry these choices out.
    Apply(Choices),
    /// It was closed or put off: it does not come up by itself again.
    Close,
}

/// The choices made in the first setup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choices {
    pub chosen: Vec<String>,
    /// `--arm-folder <folder>`: where the user's own ARM translator is.
    pub arm_folder: Option<PathBuf>,
    /// `--cancel-with-input`: a line `cancel` on standard input, or its end, stops the work.
    pub cancel_with_input: bool,
}

/// Reads the words after `dsa first-setup`.
pub(crate) fn parse(words: &[String]) -> Result<FirstSetupAction, String> {
    let (action, words) = match words.split_first() {
        None => return Ok(FirstSetupAction::Status),
        Some((action, rest)) => (action.as_str(), rest),
    };
    let mut made = Choices::default();
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        match word.as_str() {
            "--arm-folder" => {
                let folder = rest
                    .next()
                    .ok_or("--arm-folder needs the folder of the ARM translator")?;
                made.arm_folder = Some(folder.into());
            }
            "--cancel-with-input" => made.cancel_with_input = true,
            other if other.starts_with("--") => {
                return Err(format!("dsa first-setup does not take {other}\n{USAGE}"))
            }
            other => made.chosen.push(other.to_string()),
        }
    }
    match action {
        "downloads" => Ok(FirstSetupAction::Downloads(made)),
        "apply" => Ok(FirstSetupAction::Apply(made)),
        "status" | "close" if made != Choices::default() => Err(format!(
            "dsa first-setup {action} takes no choices\n{USAGE}"
        )),
        "status" => Ok(FirstSetupAction::Status),
        "close" => Ok(FirstSetupAction::Close),
        other => Err(format!(
            "dsa first-setup takes status, downloads, apply or close, not {other:?}\n{USAGE}"
        )),
    }
}

/// The translator that is chosen, from what the service says.
pub fn translator_of(status: &ArmTranslationStatus) -> Translator {
    match status.translator.as_ref().map(|chosen| chosen.source) {
        _ if !status.enabled => Translator::Off,
        Some(arm_translation::Source::Google) => Translator::Google,
        Some(arm_translation::Source::User) => Translator::Own,
        Some(arm_translation::Source::Default) | None => Translator::Default,
    }
}

/// How things stand, as the service and the running Android tell it.
fn facts(client: &mut HostApiClient) -> Result<Facts, String> {
    let due = client.first_setup_due().map_err(|e| e.to_string())?;
    let report = client.android_settings().map_err(|e| e.to_string())?;
    let gapps = client.gapps().map_err(|e| e.to_string())?;
    let arm = client.arm_translation().map_err(|e| e.to_string())?;
    let widevine = client.widevine().map_err(|e| e.to_string())?;
    let rows = super::current_store_rows(client)?;
    let installed = |id: StoreId| {
        rows.iter().any(|row| {
            row.store.id == id && matches!(row.state, alt_stores::State::Installed { .. })
        })
    };
    let microg = rows
        .iter()
        .find(|row| row.store.id == StoreId::MicroG)
        .map(|row| &row.state);
    let google_play = gapps.of(gapps::Kind::GooglePlay);
    use alt_stores::State as At;
    let play = match microg {
        Some(At::Installed { .. } | At::WaitsForRestart { .. }) => Play::MicroG,
        Some(At::UserApp { .. }) => Play::MicrogApp,
        _ if google_play.package.is_some() => Play::GooglePlay,
        Some(At::LeavesAtRestart) => Play::MicrogLeaves,
        _ if google_play.active.is_some() => Play::GooglePlayLeaves,
        _ => Play::Neither,
    };
    let settings = &report.settings;
    Ok(Facts {
        due,
        arm_computer: !super::GOOGLE_FETCH_AVAILABLE,
        google_play_allowed: report.install.google_play_allowed,
        stores_allowed: report.install.alternative_stores_allowed,
        play,
        stores: alt_stores::ALL
            .into_iter()
            .filter(|id| *id != StoreId::MicroG && installed(*id))
            .collect(),
        translator: translator_of(&arm),
        default_translator: arm.default.as_ref().map(|package| package.name.clone()),
        widevine: widevine.package.is_some(),
        folders: if settings.file_sharing {
            settings.shared_folders.clone()
        } else {
            Vec::new()
        },
        start_at_sign_in: settings.start_at_sign_in,
        // Google Play and microG alike: they are on one image.
        restart_waits: gapps.restart_needed || arm.restart_needed || widevine.restart_needed,
    })
}

/// The steps as JSON: `due`, and `steps`, each with its `id`, whether only one of its choices is
/// made (`single`), whether its list `scrolls`, and its `choices`.
pub fn status_json(facts: &Facts) -> Value {
    json!({ "due": facts.due, "steps": first_setup::steps(facts) })
}

fn describe_status(facts: &Facts) -> String {
    let mut lines = vec![if facts.due {
        "The first setup is shown when DSA Settings opens the next time".to_string()
    } else {
        "The first setup is not shown by itself; DSA Settings opens it again".to_string()
    }];
    for step in first_setup::steps(facts) {
        for choice in &step.choices {
            let mark = if choice.chosen { "x" } else { " " };
            let mut line = format!("  [{mark}] {}", choice.id);
            if let Some(name) = &choice.name {
                line.push_str(&format!(" ({name})"));
            }
            if choice.recommended {
                line.push_str(", recommended");
            }
            match choice.can {
                first_setup::Can::Choose => {}
                first_setup::Can::Installed => line.push_str(", installed"),
                first_setup::Can::Managed => line.push_str(", managed by your organization"),
                first_setup::Can::Rival => line.push_str(", its rival is in Android"),
                first_setup::Can::AsApp => {
                    line.push_str(", installed as an app; applying makes it part of Android")
                }
            }
            lines.push(line);
        }
    }
    lines.push("dsa first-setup apply <choice>... carries out the choices named".into());
    lines.join("\n")
}

/// Something the choices download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    /// The choice it is for.
    pub id: &'static str,
    /// Whose server it comes from.
    pub from: String,
    /// Its size in bytes, where the publisher's list says it.
    pub size: Option<u64>,
    /// The terms that somebody accepts by downloading it, and where they are.
    pub terms: Option<&'static str>,
}

/// The server in an address.
fn server_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

/// What `tasks` download, in their order. Only the lists of the publishers are read, for the
/// sizes; one that cannot be read leaves its size out. What two of them take out of one and the
/// same file is downloaded once, so only the first has its size.
pub fn downloads(tasks: &[Task], major: u32, fetch: &dyn Fetch) -> Vec<Download> {
    let abi = widevine::guest_abi();
    let repository = repository();
    let mut image: Option<String> = None;
    let mut of_google = |found: Result<google::SdkImage, String>| {
        let found = found.ok()?;
        let again = image.replace(found.url.clone()) == Some(found.url);
        (!again).then_some(found.size)
    };
    tasks
        .iter()
        .filter_map(|task| {
            let (from, size, terms) = match task {
                Task::GooglePlay => (
                    format!("LiteGapps, {}", server_of(gapps::listing::PROJECT)),
                    google_play_size(major, abi, fetch),
                    Some(gapps::TERMS_URL),
                ),
                Task::ArmGoogle => (
                    server_of(google::REPOSITORY).to_string(),
                    of_google(google::find_image(fetch, &repository, major)),
                    Some(google::TERMS),
                ),
                Task::Widevine => (
                    server_of(google::REPOSITORY).to_string(),
                    of_google(widevine::find_image(fetch, &repository, major, abi)),
                    Some(widevine::TERMS),
                ),
                Task::Store(id) => {
                    let from = match id.store().source {
                        Source::Direct { url, .. } => server_of(url),
                        Source::AuroraListing => server_of(alt_stores::AURORA_SITE),
                        Source::MicrogRelease | Source::GithubRelease { .. } => {
                            server_of(alt_stores::GITHUB_SITE)
                        }
                    };
                    (from.to_string(), None, None)
                }
                Task::Computer { .. }
                | Task::ArmOff
                | Task::ArmDefault
                | Task::ArmOwn(_)
                | Task::Restart => return None,
            };
            Some(Download {
                id: task.id(),
                from,
                size,
                terms,
            })
        })
        .collect()
}

/// The size of the LiteGapps build for Android `major`, with the one Google Play services come
/// from where that is another.
fn google_play_size(major: u32, abi: &str, fetch: &dyn Fetch) -> Option<u64> {
    let target = gapps::Target::for_guest(google::api_level(major)?, abi).ok()?;
    let size = |target: &gapps::Target| {
        gapps::listing::newest(fetch, gapps::listing::PROJECT, target)
            .ok()
            .map(|build| build.size)
    };
    let own = size(&target)?;
    match gapps::services_sdk(target.sdk) {
        None => Some(own),
        Some(sdk) => Some(own + size(&gapps::Target { sdk, ..target })?),
    }
}

fn downloads_json(downloads: &[Download]) -> Value {
    let list: Vec<Value> = downloads
        .iter()
        .map(|it| json!({ "id": it.id, "from": it.from, "size": it.size, "terms_url": it.terms }))
        .collect();
    json!({ "downloads": list })
}

/// Google's repository of emulator images, or the mirror the environment names.
fn repository() -> String {
    std::env::var(widevine::REPOSITORY_ENV).unwrap_or_else(|_| google::REPOSITORY.to_string())
}

/// A task's news as one JSON line.
pub fn news_json(task: &Task, state: &State) -> Value {
    let mut line = json!({ "task": task.id(), "state": state.code() });
    match state {
        State::Working(Some(percent)) => line["percent"] = (*percent).into(),
        State::Failed(why) => line["problem"] = why.as_str().into(),
        _ => {}
    }
    line
}

/// The folder of the files the work passes through, which goes with it.
struct WorkFolder(PathBuf);

impl Drop for WorkFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Does the tasks through this program's own commands.
struct Worker<'a> {
    /// The invocation the commands are run as: quiet, and agreed to.
    quiet: Invocation,
    connector: &'a mut dyn Connector,
    fetch: &'a dyn Fetch,
    wanted: &'a dyn Fn() -> bool,
    folder: WorkFolder,
    /// How many tasks still take something out of an image of Google's, which is downloaded once
    /// for them.
    images_to_read: usize,
    /// The image that is here, by its address.
    image: Option<String>,
}

impl Worker<'_> {
    fn client(&mut self) -> Result<HostApiClient, String> {
        connect(&mut *self.connector, None, false, Duration::from_secs(10))
    }

    /// Changes the settings as `change` says.
    fn change(
        &mut self,
        change: impl FnOnce(&mut dsa_host_core::settings::Settings),
    ) -> Result<(), String> {
        let mut client = self.client()?;
        let report = client.android_settings().map_err(|e| e.to_string())?;
        let mut wanted = report.settings;
        change(&mut wanted);
        client
            .set_android_settings(&wanted)
            .map(drop)
            .map_err(|e| e.to_string())
    }

    fn translate_arm(&mut self, on: bool) -> Result<(), String> {
        self.change(|settings| {
            settings.set_android(AndroidOptions {
                arm_translation: on,
                ..settings.android()
            })
        })
    }

    /// Has `image` here and gives its place to `take`, which goes on with it. It is deleted once
    /// the last task that needs it has read it, and before the next one when that wants another.
    fn with_image<T>(
        &mut self,
        image: &google::SdkImage,
        progress: &mut dyn FnMut(Option<u8>),
        take: impl FnOnce(google::Zip<'_>, &Path, &mut dyn FnMut(google::Progress)) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut told = |news: google::Progress| {
            progress(match news {
                google::Progress::Downloading { done, total } => percent(done, total),
                google::Progress::Extracting | google::Progress::Building => None,
            })
        };
        self.images_to_read = self.images_to_read.saturating_sub(1);
        let zip = self.folder.0.join("image.zip");
        if self.image.as_deref() != Some(image.url.as_str()) {
            self.image = None;
            std::fs::create_dir_all(&self.folder.0)
                .map_err(|e| format!("{}: {e}", self.folder.0.display()))?;
            google::download(self.fetch, image, &zip, &mut told)?;
            self.image = Some(image.url.clone());
        }
        let work = self.folder.0.join("work");
        let _ = std::fs::remove_dir_all(&work);
        let taken = if self.images_to_read == 0 {
            self.image = None;
            take(google::Zip::Last(&zip), &work, &mut told)
        } else {
            take(google::Zip::Kept(&zip), &work, &mut told)
        };
        let _ = std::fs::remove_dir_all(&work);
        taken
    }

    fn google_translator(&mut self, progress: &mut dyn FnMut(Option<u8>)) -> Result<(), String> {
        let major = super::android_major(&mut self.client()?);
        let image = google::find_image(self.fetch, &repository(), major)?;
        let package = self.folder.0.join("package");
        let _ = std::fs::remove_dir_all(&package);
        self.with_image(&image, progress, |zip, work, told| {
            google::make_package_of(&image, zip, work, &package, told)
        })?;
        self.own_translator(&package)
    }

    fn own_translator(&mut self, folder: &Path) -> Result<(), String> {
        // A folder that is no translator changes nothing.
        arm_translation::open_package(folder)?;
        let client = self.client()?;
        super::install_package(&self.quiet, client, &mut *self.connector, folder)?;
        self.translate_arm(true)
    }

    fn widevine(&mut self, progress: &mut dyn FnMut(Option<u8>)) -> Result<(), String> {
        let major = super::android_major(&mut self.client()?);
        let abi = widevine::guest_abi();
        let image = widevine::find_image(self.fetch, &repository(), major, abi)?;
        let apex = self.folder.0.join("module.apex");
        let _ = std::fs::remove_file(&apex);
        let package = self.with_image(&image, progress, |zip, work, told| {
            widevine::take_apex_of(&image, zip, major, abi, work, &apex, told)
        })?;
        let mut file = std::fs::File::open(&apex)
            .map_err(|e| format!("{} cannot be read: {e}", apex.display()))?;
        self.client()?
            .install_widevine(&package, &mut file)
            .map(drop)
            .map_err(|e| format!("Widevine was not installed: {e}"))
    }

    /// Has the service install Google Play or microG, and stops it once it is not wanted.
    fn play(
        &mut self,
        kind: gapps::Kind,
        progress: &mut dyn FnMut(Option<u8>),
    ) -> Result<(), String> {
        let client = self.client()?;
        let wanted = self.wanted;
        let mut told = |news: gapps::Progress| {
            progress(percent(news.done, news.total));
            wanted()
        };
        super::install_gapps_told(&self.quiet, client, &mut *self.connector, kind, &mut told)
            .map(drop)
    }
}

fn percent(done: u64, total: u64) -> Option<u8> {
    (total > 0).then(|| (done.min(total) * 100 / total) as u8)
}

impl Work for Worker<'_> {
    fn run(&mut self, task: &Task, progress: &mut dyn FnMut(Option<u8>)) -> Result<(), String> {
        match task {
            Task::Computer {
                folders,
                start_at_sign_in,
            } => self.change(|settings| {
                settings.file_sharing = !folders.is_empty();
                // With none, the list stays for when file sharing is turned on again.
                if !folders.is_empty() {
                    settings.shared_folders = folders.clone();
                }
                settings.start_at_sign_in = *start_at_sign_in;
            }),
            Task::ArmOff => self.translate_arm(false),
            Task::ArmDefault => {
                let mut client = self.client()?;
                let status = client.arm_translation().map_err(|e| e.to_string())?;
                if status.package.is_some() {
                    super::use_default_translator(&self.quiet, client)?;
                }
                self.translate_arm(true)
            }
            Task::ArmGoogle => self.google_translator(progress),
            Task::ArmOwn(folder) => self.own_translator(folder),
            Task::Store(StoreId::MicroG) => self.play(gapps::Kind::Microg, progress),
            Task::Store(id) => {
                let install = Invocation {
                    command: Command::StoresInstall,
                    package: Some(id.code().to_string()),
                    ..self.quiet.clone()
                };
                let client = self.client()?;
                super::install_store_from(&install, client, &mut *self.connector, self.fetch)
                    .map(drop)
            }
            Task::GooglePlay => self.play(gapps::Kind::GooglePlay, progress),
            Task::Widevine => self.widevine(progress),
            Task::Restart => {
                let restart = Invocation {
                    command: Command::AndroidRestart,
                    wait: true,
                    ..self.quiet.clone()
                };
                let mut client = self.client()?;
                super::android_restart(&restart, &mut client, &mut *self.connector).map(drop)
            }
        }
    }

    fn restart_needed(&mut self) -> Result<bool, String> {
        facts(&mut self.client()?).map(|facts| facts.restart_waits)
    }
}

/// Whether standard input asked to stop: a line `cancel`, or its end, which is the end of the
/// program that started this one.
fn canceled_by_input() -> Arc<AtomicBool> {
    let canceled = Arc::new(AtomicBool::new(false));
    let told = canceled.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            match line {
                Ok(line) if line.trim() != "cancel" => {}
                _ => break,
            }
        }
        told.store(true, Ordering::Release);
    });
    canceled
}

fn print_line(line: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The choices whose download accepts Google's terms.
fn needs_agreement(tasks: &[Task]) -> bool {
    tasks
        .iter()
        .any(|task| matches!(task, Task::GooglePlay | Task::ArmGoogle | Task::Widevine))
}

fn apply(
    invocation: &Invocation,
    made: &Choices,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let facts = facts(&mut client)?;
    let tasks = first_setup::plan(&facts, &made.chosen, made.arm_folder.as_deref())?;
    if needs_agreement(&tasks)
        && !invocation.yes
        && !super::agree(&format!(
            "What you chose is downloaded from Google and from LiteGapps, under Google's terms:\n  \
             {}\n  {}\nDSA does not ship or pass on Google's software.",
            gapps::TERMS_URL,
            google::TERMS
        ))
    {
        return Err(
            "nothing was downloaded, and nothing was changed. dsa first-setup apply --yes \
             agrees to Google's terms without asking"
                .into(),
        );
    }
    client.finish_first_setup().map_err(|e| e.to_string())?;
    drop(client);

    let canceled = if made.cancel_with_input {
        canceled_by_input()
    } else {
        Arc::default()
    };
    let wanted = || !canceled.load(Ordering::Acquire);
    let web = dsa_host_core::update::web(super::version());
    let fetch = WhileWanted {
        inner: &web,
        wanted: &wanted,
    };
    // The process ID between dashes keeps the folder while this run uses it.
    let folder = super::user_tmp()?.join(format!("dsa-first-setup-{}-0", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let mut worker = Worker {
        quiet: Invocation {
            json: true,
            progress: false,
            yes: true,
            first_setup: None,
            // As long as Android may take to start, with an app or a translator behind it.
            timeout: super::START_TIMEOUT,
            ..invocation.clone()
        },
        connector,
        fetch: &fetch,
        wanted: &wanted,
        folder: WorkFolder(folder),
        images_to_read: tasks
            .iter()
            .filter(|task| matches!(task, Task::ArmGoogle | Task::Widevine))
            .count(),
        image: None,
    };
    if invocation.json {
        let ids: Vec<&str> = tasks.iter().map(Task::id).collect();
        print_line(&json!({ "tasks": ids }).to_string());
    }
    let mut say = |task: &Task, state: State| {
        if invocation.json {
            print_line(&news_json(task, &state).to_string());
            return;
        }
        match &state {
            State::Working(None) => print_line(&format!("{}: working", task.id())),
            State::Working(Some(_)) => {}
            State::Failed(why) => print_line(&format!("{}: not done: {why}", task.id())),
            other => print_line(&format!("{}: {}", task.id(), other.code())),
        }
    };
    let not_wanted = || !wanted();
    let outcome = first_setup::carry_out(&facts, &tasks, &mut worker, &not_wanted, &mut say);
    ended(invocation.json, &tasks, outcome)
}

fn ended(as_json: bool, tasks: &[Task], outcome: Outcome) -> Result<String, String> {
    if as_json {
        // The lines before say what failed, so the command itself did what it was asked.
        return Ok(json!({
            "finished": true, "failed": outcome.failed, "canceled": outcome.canceled,
        })
        .to_string());
    }
    let again = "run the same command again to do only what is missing";
    if outcome.canceled {
        Err(format!("canceled; {again}"))
    } else if outcome.failed > 0 {
        Err(format!(
            "{} of {} were not done; {again}",
            outcome.failed,
            tasks.len()
        ))
    } else if tasks.is_empty() {
        Ok("Everything is as you chose already".into())
    } else {
        Ok("Everything you chose is done".into())
    }
}

/// Runs `dsa first-setup`.
pub(crate) fn run(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    match invocation
        .first_setup
        .as_ref()
        .unwrap_or(&FirstSetupAction::Status)
    {
        FirstSetupAction::Status => {
            let facts = facts(&mut client)?;
            Ok(if invocation.json {
                status_json(&facts).to_string()
            } else {
                describe_status(&facts)
            })
        }
        FirstSetupAction::Close => {
            client.finish_first_setup().map_err(|e| e.to_string())?;
            Ok(if invocation.json {
                json!({ "due": false }).to_string()
            } else {
                "The first setup does not come up by itself any more".into()
            })
        }
        FirstSetupAction::Downloads(made) => {
            let facts = facts(&mut client)?;
            let tasks = first_setup::plan(&facts, &made.chosen, made.arm_folder.as_deref())?;
            let major = super::android_major(&mut client);
            let web = dsa_host_core::update::web(super::version());
            let downloads = downloads(&tasks, major, &web);
            if invocation.json {
                let mut json = downloads_json(&downloads);
                json["tasks"] = tasks.iter().map(Task::id).collect();
                return Ok(json.to_string());
            }
            Ok(if downloads.is_empty() {
                "Nothing is downloaded".into()
            } else {
                downloads
                    .iter()
                    .map(|it| match it.size {
                        Some(size) => format!("{}: {} MiB from {}", it.id, size >> 20, it.from),
                        None => format!("{}: from {}", it.id, it.from),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        FirstSetupAction::Apply(made) => apply(invocation, made, client, connector),
    }
}
