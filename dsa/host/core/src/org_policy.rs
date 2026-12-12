//! The policy an organization sets for DSA on the computers it manages, which wins over what a
//! user chooses.
//!
//! Each host OS keeps it where its own management tools write: on Windows the values under
//! `HKLM\Software\Policies\Desktop Subsystem for Android` (Group Policy, with DSA's
//! administrative templates), on macOS the managed preferences of DSA's domain (a
//! configuration profile), on Linux the files in `/etc/dsa/policy.d/`, which only root can
//! write. The platform reads those values as they are ([`PolicySource::read`]) and says when
//! the OS reports a change ([`PolicySource::follow`]); everything else is here, once for every
//! host: what each value means ([`OrgPolicy::from_values`]), following the changes without a
//! restart ([`OrganizationPolicy`]), and making the values win over the user's settings
//! ([`ManagedSettings`]).
//!
//! The values, by name (the same on every host):
//!
//! | Name | Value | Setting it decides |
//! |---|---|---|
//! | `InstallPolicy` | `open`, `no-sideload` or `allowlist` | `install-policy` |
//! | `InstallAllowlist` | a list of `<sha256> [package]` | the install allowlist |
//! | `RootElevation` | 0 or 1 | `root-elevation` |
//! | `RootApproval` | `admin` or `owner` | `root-approval`, for every account |
//! | `DeveloperMode` | 0 or 1 | `developer-mode` (and with it adb), for every user |
//! | `AlternativeStores` | 0 or 1 | whether the alternative stores and microG may be installed |
//! | `GooglePlay` | 0 or 1 | whether Google Play may be installed and used |
//!
//! A value that is not there leaves the setting to the user. A value that does not read is
//! left out too, and the log says which and why, so a mistyped value never locks a setting to
//! something nobody chose.

use std::sync::{Arc, Mutex, RwLock, Weak};

use crate::app_windows::AppWindowSettings;
use crate::arm_translation::{Package, Translator};
use crate::games::GameSettings;
use crate::gapps::GappsPackage;
use crate::install_policy::{parse_allowlist, AllowEntry, InstallPolicy, Locks, Mode};
use crate::root_approval::ApprovalMode;
use crate::settings::{MachineSettings, RootApp, Settings, SettingsStore};
use crate::widevine::WidevinePackage;

/// The value names, as every host's policy store keeps them.
pub mod names {
    pub const INSTALL_POLICY: &str = "InstallPolicy";
    pub const INSTALL_ALLOWLIST: &str = "InstallAllowlist";
    pub const ROOT_ELEVATION: &str = "RootElevation";
    pub const ROOT_APPROVAL: &str = "RootApproval";
    pub const DEVELOPER_MODE: &str = "DeveloperMode";
    pub const ALTERNATIVE_STORES: &str = "AlternativeStores";
    pub const GOOGLE_PLAY: &str = "GooglePlay";

    /// Every name, in the order the table above lists them.
    pub const ALL: [&str; 7] = [
        INSTALL_POLICY,
        INSTALL_ALLOWLIST,
        ROOT_ELEVATION,
        ROOT_APPROVAL,
        DEVELOPER_MODE,
        ALTERNATIVE_STORES,
        GOOGLE_PLAY,
    ];
}

/// The settings names (as `dsa settings` and the settings apps know them) an organization's
/// policy can decide.
pub mod settings_names {
    pub const INSTALL_POLICY: &str = "install-policy";
    pub const INSTALL_ALLOWLIST: &str = "install-allowlist";
    pub const ROOT_ELEVATION: &str = "root-elevation";
    pub const ROOT_APPROVAL: &str = "root-approval";
    pub const DEVELOPER_MODE: &str = "developer-mode";
    pub const ALTERNATIVE_STORES: &str = "alternative-stores";
    pub const GOOGLE_PLAY: &str = "google-play";
}

/// One value as the host OS keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyValue {
    Text(String),
    Number(u64),
    Flag(bool),
    List(Vec<String>),
}

impl PolicyValue {
    fn flag(&self) -> Result<bool, String> {
        match self {
            PolicyValue::Flag(on) => Ok(*on),
            PolicyValue::Number(0) => Ok(false),
            PolicyValue::Number(1) => Ok(true),
            PolicyValue::Text(text) => match text.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "off" | "no" => Ok(false),
                "1" | "true" | "on" | "yes" => Ok(true),
                _ => Err(format!("{text:?} is neither 0 nor 1")),
            },
            other => Err(format!("{other:?} is neither 0 nor 1")),
        }
    }

    fn text(&self) -> Result<&str, String> {
        match self {
            PolicyValue::Text(text) => Ok(text),
            other => Err(format!("{other:?} is not text")),
        }
    }

    fn list(&self) -> Vec<String> {
        match self {
            PolicyValue::List(items) => items.clone(),
            // A single text value holds one entry per line, or entries split by `;`.
            PolicyValue::Text(text) => text
                .split(['\n', ';'])
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// What an organization's policy decides; `None` leaves that setting to the user.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OrgPolicy {
    pub install_policy: Option<Mode>,
    pub install_allowlist: Option<Vec<AllowEntry>>,
    pub root_elevation: Option<bool>,
    pub root_approval: Option<ApprovalMode>,
    pub developer_mode: Option<bool>,
    pub alternative_stores: Option<bool>,
    pub google_play: Option<bool>,
    /// The values that did not read, with why, for the log.
    pub problems: Vec<String>,
}

impl OrgPolicy {
    /// The policy `values` (name and value, as the OS keeps them) say. Names are matched
    /// without regard to case, as the Windows registry does; an unknown name is left out.
    pub fn from_values(values: &[(String, PolicyValue)]) -> OrgPolicy {
        let mut policy = OrgPolicy::default();
        for (name, value) in values {
            let Some(known) = names::ALL
                .into_iter()
                .find(|known| known.eq_ignore_ascii_case(name.trim()))
            else {
                continue;
            };
            let read: Result<(), String> = (|| {
                match known {
                    names::INSTALL_POLICY => {
                        policy.install_policy = Some(Mode::parse(value.text()?)?)
                    }
                    names::INSTALL_ALLOWLIST => {
                        policy.install_allowlist = Some(parse_allowlist(&value.list())?)
                    }
                    names::ROOT_ELEVATION => policy.root_elevation = Some(value.flag()?),
                    names::ROOT_APPROVAL => {
                        let text = value.text()?;
                        policy.root_approval = Some(
                            ApprovalMode::from_code(text.trim())
                                .ok_or_else(|| format!("{text:?} is neither admin nor owner"))?,
                        )
                    }
                    names::DEVELOPER_MODE => policy.developer_mode = Some(value.flag()?),
                    names::ALTERNATIVE_STORES => policy.alternative_stores = Some(value.flag()?),
                    names::GOOGLE_PLAY => policy.google_play = Some(value.flag()?),
                    _ => {}
                }
                Ok(())
            })();
            if let Err(why) = read {
                policy
                    .problems
                    .push(format!("{known} is left out because {why}"));
            }
        }
        policy
    }

    /// The values a JSON object holds, as `/etc/dsa/policy.d/` files write them:
    /// `{"InstallPolicy": "no-sideload", "InstallAllowlist": ["<sha256> com.example"],
    /// "DeveloperMode": 0}`. Anything but an object is refused with why.
    pub fn values_from_json(text: &str) -> Result<Vec<(String, PolicyValue)>, String> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("it is not JSON: {e}"))?;
        let serde_json::Value::Object(map) = value else {
            return Err("it is not a JSON object of policy names and values".into());
        };
        Ok(map
            .into_iter()
            .filter_map(|(name, value)| {
                let value = match value {
                    serde_json::Value::String(text) => PolicyValue::Text(text),
                    serde_json::Value::Bool(on) => PolicyValue::Flag(on),
                    serde_json::Value::Number(n) => PolicyValue::Number(n.as_u64()?),
                    serde_json::Value::Array(items) => PolicyValue::List(
                        items
                            .into_iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect(),
                    ),
                    _ => return None,
                };
                Some((name, value))
            })
            .collect())
    }

    /// The settings names this policy decides, so the settings apps lock them and show
    /// "managed by your organization".
    pub fn managed(&self) -> Vec<&'static str> {
        use settings_names as s;
        [
            (self.install_policy.is_some(), s::INSTALL_POLICY),
            (self.install_allowlist.is_some(), s::INSTALL_ALLOWLIST),
            (self.root_elevation.is_some(), s::ROOT_ELEVATION),
            (self.root_approval.is_some(), s::ROOT_APPROVAL),
            (self.developer_mode.is_some(), s::DEVELOPER_MODE),
            (self.alternative_stores.is_some(), s::ALTERNATIVE_STORES),
            (self.google_play.is_some(), s::GOOGLE_PLAY),
        ]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect()
    }

    /// Whether nothing is decided.
    pub fn is_empty(&self) -> bool {
        self.managed().is_empty()
    }

    /// What the policy locks besides the settings, as the install rule needs it.
    pub fn locked(&self) -> Locked {
        Locked {
            alternative_stores: self.alternative_stores,
            google_play: self.google_play,
        }
    }

    /// The policy in words, for the log.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(mode) = self.install_policy {
            parts.push(format!("install policy {mode}"));
        }
        if let Some(list) = &self.install_allowlist {
            parts.push(format!("an allowlist of {} entries", list.len()));
        }
        let on_off = |on: bool| if on { "on" } else { "off" };
        if let Some(on) = self.root_elevation {
            parts.push(format!("root elevation {}", on_off(on)));
        }
        if let Some(mode) = self.root_approval {
            parts.push(format!("root approval {}", mode.code()));
        }
        if let Some(on) = self.developer_mode {
            parts.push(format!("developer mode {}", on_off(on)));
        }
        if let Some(on) = self.alternative_stores {
            parts.push(format!(
                "alternative stores and microG {}",
                if on { "allowed" } else { "not allowed" }
            ));
        }
        if let Some(on) = self.google_play {
            parts.push(format!(
                "Google Play {}",
                if on { "allowed" } else { "not allowed" }
            ));
        }
        if parts.is_empty() {
            "nothing (every setting is the user's)".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// What an organization's policy locks that is not a setting of its own: whether the
/// alternative stores and microG, and Google Play, may be installed. `None` (the default)
/// leaves it to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Locked {
    pub alternative_stores: Option<bool>,
    pub google_play: Option<bool>,
}

impl Locked {
    /// Whether the alternative stores and microG may be installed.
    pub fn alternative_stores_allowed(&self) -> bool {
        self.alternative_stores != Some(false)
    }

    /// Whether Google Play may be installed and used.
    pub fn google_play_allowed(&self) -> bool {
        self.google_play != Some(false)
    }

    /// The locks the install rule applies.
    pub fn install_locks(&self) -> Locks {
        Locks {
            alternative_stores: self.alternative_stores_allowed(),
        }
    }
}

/// Where the platform reads the organization's policy, and how it hears that it changed.
pub trait PolicySource: Send + Sync {
    /// The policy's values as the OS keeps them now; empty when there is no policy.
    fn read(&self) -> Result<Vec<(String, PolicyValue)>, String>;
    /// Calls `changed` each time the OS reports that the policy may have changed, for as long
    /// as the service runs. The platform waits on the OS's own change notification and never
    /// reads on a timer. `Err` says why changes cannot be followed; the policy read at start
    /// then stays until the service starts again.
    fn follow(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<(), String>;
}

/// A listener of [`OrganizationPolicy`]: called with the policy before and after a change.
type Listener = Box<dyn Fn(&OrgPolicy, &OrgPolicy) + Send + Sync>;

/// The organization's policy as it stands, followed through the OS's change notifications.
#[derive(Default)]
pub struct OrganizationPolicy {
    current: RwLock<OrgPolicy>,
    listeners: Mutex<Vec<Listener>>,
}

impl OrganizationPolicy {
    /// No organization policy: every setting is the user's.
    pub fn none() -> Arc<OrganizationPolicy> {
        Arc::new(OrganizationPolicy::default())
    }

    /// A policy that stays `policy`; for tests and for a host that has no policy store.
    pub fn fixed(policy: OrgPolicy) -> Arc<OrganizationPolicy> {
        Arc::new(OrganizationPolicy {
            current: RwLock::new(policy),
            listeners: Mutex::new(Vec::new()),
        })
    }

    /// Reads the policy from `source` now, and again each time the OS reports a change. The
    /// log says what the policy decides at start and after each change.
    pub fn follow(source: Arc<dyn PolicySource>) -> Arc<OrganizationPolicy> {
        let policy = Arc::new(OrganizationPolicy::default());
        policy.reload(source.as_ref());
        let weak: Weak<OrganizationPolicy> = Arc::downgrade(&policy);
        let reader = Arc::clone(&source);
        let followed = source.follow(Box::new(move || {
            if let Some(policy) = weak.upgrade() {
                policy.reload(reader.as_ref());
            }
        }));
        if let Err(why) = followed {
            eprintln!(
                "organization policy: changes cannot be followed ({why}); the policy read now \
                 stays until the service starts again"
            );
        }
        policy
    }

    /// Reads `source` again and, when the policy changed, keeps it, logs it and tells the
    /// listeners.
    pub fn reload(&self, source: &dyn PolicySource) {
        let read = match source.read() {
            Ok(values) => OrgPolicy::from_values(&values),
            Err(why) => {
                // Nothing read is no policy at all; a policy that cannot be read now keeps
                // what was read last, so a passing failure does not unlock anything.
                eprintln!("organization policy: reading it failed: {why}; keeping the last one");
                return;
            }
        };
        self.set(read);
    }

    /// Replaces the policy with `policy`, logging it and telling the listeners when it
    /// differs.
    pub fn set(&self, policy: OrgPolicy) {
        let before = {
            let mut current = self.current.write().unwrap_or_else(|e| e.into_inner());
            if *current == policy {
                return;
            }
            std::mem::replace(&mut *current, policy.clone())
        };
        for problem in &policy.problems {
            eprintln!("organization policy: {problem}");
        }
        eprintln!("organization policy: decides {}", policy.describe());
        for listener in self
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            listener(&before, &policy);
        }
    }

    /// The policy as it stands.
    pub fn current(&self) -> OrgPolicy {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Calls `listener` with the policy before and after each change from now on.
    pub fn on_change(&self, listener: Listener) {
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(listener);
    }
}

/// Why a setting the organization's policy decides cannot be changed, in words the person can
/// act on.
pub fn managed_refusal(setting: &str, value: &str) -> String {
    format!(
        "{setting} is managed by your organization on this computer (its policy sets it to \
         {value}), so it cannot be changed here; ask whoever manages this computer"
    )
}

/// The settings with the organization's policy over them: what it decides wins over what is
/// stored, a change that would differ from it is refused with why, and the user's own value
/// is kept underneath so it applies again once the policy no longer decides it. Every reader
/// of the settings (the sessions, the boot, the local API) sees the same effective values.
pub struct ManagedSettings {
    inner: Arc<dyn SettingsStore>,
    policy: Arc<OrganizationPolicy>,
}

impl ManagedSettings {
    pub fn new(inner: Arc<dyn SettingsStore>, policy: Arc<OrganizationPolicy>) -> ManagedSettings {
        ManagedSettings { inner, policy }
    }

    /// The organization's policy the settings follow.
    pub fn policy(&self) -> &Arc<OrganizationPolicy> {
        &self.policy
    }

    fn overlay(&self, settings: &mut Settings) {
        let policy = self.policy.current();
        if let Some(on) = policy.root_elevation {
            settings.root_elevation = on;
        }
        if let Some(on) = policy.developer_mode {
            settings.developer_mode = on;
        }
    }

    fn refusal(&self, wanted: &Settings) -> Option<String> {
        settings_refusal(&self.policy.current(), wanted)
    }
}

/// Why `wanted` cannot be the settings, when it differs from what `policy` decides.
pub fn settings_refusal(policy: &OrgPolicy, wanted: &Settings) -> Option<String> {
    let on_off = |on: bool| if on { "on" } else { "off" };
    if let Some(on) = policy
        .root_elevation
        .filter(|on| *on != wanted.root_elevation)
    {
        return Some(managed_refusal(settings_names::ROOT_ELEVATION, on_off(on)));
    }
    if let Some(on) = policy
        .developer_mode
        .filter(|on| *on != wanted.developer_mode)
    {
        return Some(managed_refusal(settings_names::DEVELOPER_MODE, on_off(on)));
    }
    None
}

/// Why `wanted` cannot be the install policy, when `policy` decides a part of it otherwise.
pub fn install_policy_refusal(policy: &OrgPolicy, wanted: &InstallPolicy) -> Option<String> {
    if let Some(mode) = policy.install_policy.filter(|mode| *mode != wanted.mode) {
        return Some(managed_refusal(settings_names::INSTALL_POLICY, mode.code()));
    }
    if let Some(list) = &policy.install_allowlist {
        if *list != wanted.allowlist {
            return Some(managed_refusal(
                settings_names::INSTALL_ALLOWLIST,
                &format!("a list of {} entries", list.len()),
            ));
        }
    }
    None
}

/// Why `mode` cannot be an account's root approval, when `policy` decides another.
pub fn root_approval_refusal(policy: &OrgPolicy, mode: ApprovalMode) -> Option<String> {
    policy
        .root_approval
        .filter(|decided| *decided != mode)
        .map(|decided| managed_refusal(settings_names::ROOT_APPROVAL, decided.code()))
}

impl SettingsStore for ManagedSettings {
    fn get(&self, user: &str) -> Result<Settings, String> {
        let mut settings = self.inner.get(user)?;
        self.overlay(&mut settings);
        Ok(settings)
    }

    fn set(&self, user: &str, settings: &Settings) -> Result<Settings, String> {
        if let Some(why) = self.refusal(settings) {
            return Err(why);
        }
        // The user's own values of what the policy decides stay as they were stored.
        let policy = self.policy.current();
        let stored = self.inner.get(user)?;
        let mut kept = settings.clone();
        if policy.root_elevation.is_some() {
            kept.root_elevation = stored.root_elevation;
        }
        if policy.developer_mode.is_some() {
            kept.developer_mode = stored.developer_mode;
        }
        let mut saved = self.inner.set(user, &kept)?;
        self.overlay(&mut saved);
        Ok(saved)
    }

    fn machine(&self) -> MachineSettings {
        let mut machine = self.inner.machine();
        if let Some(on) = self.policy.current().root_elevation {
            machine.root_elevation = on;
        }
        machine
    }

    fn set_machine(&self, machine: MachineSettings) -> Result<(), String> {
        let mut kept = machine;
        if self.policy.current().root_elevation.is_some() {
            kept.root_elevation = self.inner.machine().root_elevation;
        }
        self.inner.set_machine(kept)
    }

    fn arm_translation(&self, user: &str) -> Result<Option<Package>, String> {
        self.inner.arm_translation(user)
    }

    fn set_arm_translation(&self, user: &str, package: Option<&Package>) -> Result<(), String> {
        self.inner.set_arm_translation(user, package)
    }

    fn arm_translation_boot(&self, user: &str) -> Result<Option<Translator>, String> {
        self.inner.arm_translation_boot(user)
    }

    fn set_arm_translation_boot(
        &self,
        user: &str,
        translator: Option<&Translator>,
    ) -> Result<(), String> {
        self.inner.set_arm_translation_boot(user, translator)
    }

    fn app_windows(&self, user: &str) -> Result<Vec<AppWindowSettings>, String> {
        self.inner.app_windows(user)
    }

    fn set_app_windows(&self, user: &str, apps: &[AppWindowSettings]) -> Result<(), String> {
        self.inner.set_app_windows(user, apps)
    }

    fn games(&self, user: &str) -> Result<GameSettings, String> {
        self.inner.games(user)
    }

    fn set_games(&self, user: &str, games: &GameSettings) -> Result<(), String> {
        self.inner.set_games(user, games)
    }

    /// No build of Google's apps while the policy does not allow Google Play: the next start of
    /// Android does not mount it. What the user installed is kept for when the policy allows it
    /// again.
    fn gapps(&self, user: &str) -> Result<Option<GappsPackage>, String> {
        if !self.locks().google_play_allowed() {
            return Ok(None);
        }
        self.inner.gapps(user)
    }

    fn set_gapps(&self, user: &str, package: Option<&GappsPackage>) -> Result<(), String> {
        if package.is_some() && !self.locks().google_play_allowed() {
            return Err(managed_refusal(settings_names::GOOGLE_PLAY, "not allowed"));
        }
        self.inner.set_gapps(user, package)
    }

    fn widevine(&self, user: &str) -> Result<Option<WidevinePackage>, String> {
        self.inner.widevine(user)
    }

    fn set_widevine(&self, user: &str, package: Option<&WidevinePackage>) -> Result<(), String> {
        self.inner.set_widevine(user, package)
    }

    fn root_apps(&self, user: &str) -> Result<Vec<RootApp>, String> {
        self.inner.root_apps(user)
    }

    fn set_root_app(&self, user: &str, package: &str, level: &str) -> Result<(), String> {
        self.inner.set_root_app(user, package, level)
    }

    fn root_approval(&self, user: &str) -> Result<ApprovalMode, String> {
        match self.policy.current().root_approval {
            Some(mode) => Ok(mode),
            None => self.inner.root_approval(user),
        }
    }

    fn set_root_approval(&self, user: &str, mode: ApprovalMode) -> Result<(), String> {
        if let Some(why) = root_approval_refusal(&self.policy.current(), mode) {
            return Err(why);
        }
        if self.policy.current().root_approval.is_some() {
            // Decided by the policy: the account's own choice stays as it was.
            return Ok(());
        }
        self.inner.set_root_approval(user, mode)
    }

    fn root_owner_key(&self, user: &str) -> Result<Option<Vec<u8>>, String> {
        self.inner.root_owner_key(user)
    }

    fn set_root_owner_key(&self, user: &str, key: Option<&[u8]>) -> Result<(), String> {
        self.inner.set_root_owner_key(user, key)
    }

    fn install_policy(&self) -> Result<InstallPolicy, String> {
        let mut stored = self.inner.install_policy()?;
        let policy = self.policy.current();
        if let Some(mode) = policy.install_policy {
            stored.mode = mode;
        }
        if let Some(list) = policy.install_allowlist {
            stored.allowlist = list;
        }
        Ok(stored)
    }

    fn set_install_policy(&self, wanted: &InstallPolicy) -> Result<(), String> {
        if let Some(why) = install_policy_refusal(&self.policy.current(), wanted) {
            return Err(why);
        }
        let policy = self.policy.current();
        let mut kept = wanted.clone();
        let stored = self.inner.install_policy()?;
        if policy.install_policy.is_some() {
            kept.mode = stored.mode;
        }
        if policy.install_allowlist.is_some() {
            kept.allowlist = stored.allowlist;
        }
        self.inner.set_install_policy(&kept)
    }

    fn locks(&self) -> Locked {
        self.policy.current().locked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::MemorySettings;

    /// A policy store whose values a test changes, telling the follower as the OS would.
    #[derive(Default)]
    struct FakeSource {
        values: Mutex<Vec<(String, PolicyValue)>>,
        changed: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    }

    impl FakeSource {
        fn change(&self, values: Vec<(String, PolicyValue)>) {
            *self.values.lock().unwrap() = values;
            if let Some(changed) = self.changed.lock().unwrap().as_ref() {
                changed();
            }
        }
    }

    impl PolicySource for FakeSource {
        fn read(&self) -> Result<Vec<(String, PolicyValue)>, String> {
            Ok(self.values.lock().unwrap().clone())
        }
        fn follow(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<(), String> {
            *self.changed.lock().unwrap() = Some(changed);
            Ok(())
        }
    }

    fn value(name: &str, value: PolicyValue) -> (String, PolicyValue) {
        (name.to_string(), value)
    }

    const USER: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn fr45_organization_policy_wins_over_user_settings() {
        let source = Arc::new(FakeSource::default());
        let policy = OrganizationPolicy::follow(source.clone());
        let inner: Arc<dyn SettingsStore> = Arc::new(MemorySettings::default());
        let store = ManagedSettings::new(inner.clone(), policy.clone());
        // No policy: the user's choices stand.
        let mine = Settings {
            developer_mode: true,
            ..Settings::default()
        };
        store.set(USER, &mine).unwrap();
        assert!(store.get(USER).unwrap().developer_mode);
        // The organization turns developer mode off and sets no-sideload: they win at once,
        // without anything starting again.
        source.change(vec![
            value(names::DEVELOPER_MODE, PolicyValue::Number(0)),
            value(
                names::INSTALL_POLICY,
                PolicyValue::Text("no-sideload".into()),
            ),
            value(names::ROOT_ELEVATION, PolicyValue::Flag(false)),
            value(names::ROOT_APPROVAL, PolicyValue::Text("admin".into())),
            value(names::GOOGLE_PLAY, PolicyValue::Number(0)),
        ]);
        assert!(!store.get(USER).unwrap().developer_mode);
        assert_eq!(store.install_policy().unwrap().mode, Mode::NoSideload);
        assert!(!store.machine().root_elevation);
        assert!(!store.locks().google_play_allowed());
        assert_eq!(
            policy.current().managed(),
            [
                settings_names::INSTALL_POLICY,
                settings_names::ROOT_ELEVATION,
                settings_names::ROOT_APPROVAL,
                settings_names::DEVELOPER_MODE,
                settings_names::GOOGLE_PLAY,
            ]
        );
        // What it decides cannot be changed, and the refusal says why.
        let why = store.set(USER, &mine).unwrap_err();
        assert!(why.contains("managed by your organization"), "{why}");
        assert!(store
            .set_install_policy(&InstallPolicy::default())
            .unwrap_err()
            .contains("install-policy"));
        assert!(store.set_root_approval(USER, ApprovalMode::Owner).is_err());
        // A change that keeps the decided values goes through, and the user's own choice stays
        // underneath.
        let other = Settings {
            clipboard: false,
            developer_mode: false,
            ..Settings::default()
        };
        store.set(USER, &other).unwrap();
        assert!(!store.get(USER).unwrap().clipboard);
        assert!(inner.get(USER).unwrap().developer_mode);
        // The organization drops the policy: the user's choice applies again.
        source.change(Vec::new());
        assert!(store.get(USER).unwrap().developer_mode);
        assert_eq!(store.install_policy().unwrap().mode, Mode::Open);
        assert!(store.locks().google_play_allowed());
    }

    #[test]
    fn fr45_a_policy_value_that_does_not_read_is_left_out_and_logged() {
        let policy = OrgPolicy::from_values(&[
            value("installpolicy", PolicyValue::Text("closed".into())),
            value(names::DEVELOPER_MODE, PolicyValue::Number(7)),
            value(
                names::INSTALL_ALLOWLIST,
                PolicyValue::List(vec![format!("{} com.example.notes", "ab".repeat(32))]),
            ),
            value("Unknown", PolicyValue::Number(1)),
        ]);
        assert_eq!(policy.install_policy, None);
        assert_eq!(policy.developer_mode, None);
        assert_eq!(policy.install_allowlist.as_ref().map(Vec::len), Some(1));
        assert_eq!(policy.problems.len(), 2);
    }

    #[test]
    fn fr45_policy_files_read_as_json_objects() {
        let values = OrgPolicy::values_from_json(
            r#"{"InstallPolicy": "allowlist", "DeveloperMode": false, "InstallAllowlist": []}"#,
        )
        .unwrap();
        let policy = OrgPolicy::from_values(&values);
        assert_eq!(policy.install_policy, Some(Mode::Allowlist));
        assert_eq!(policy.developer_mode, Some(false));
        assert_eq!(policy.install_allowlist, Some(Vec::new()));
        assert!(OrgPolicy::values_from_json("[1]").is_err());
    }

    #[test]
    fn fr45_a_policy_that_cannot_be_read_keeps_the_last_one() {
        struct Failing;
        impl PolicySource for Failing {
            fn read(&self) -> Result<Vec<(String, PolicyValue)>, String> {
                Err("denied".into())
            }
            fn follow(&self, _: Box<dyn Fn() + Send + Sync>) -> Result<(), String> {
                Ok(())
            }
        }
        let policy = OrganizationPolicy::fixed(OrgPolicy {
            developer_mode: Some(false),
            ..OrgPolicy::default()
        });
        policy.reload(&Failing);
        assert_eq!(policy.current().developer_mode, Some(false));
    }
}
