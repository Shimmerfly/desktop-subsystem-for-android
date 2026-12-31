//! What `dsa-portable.exe` does on Windows: checks the folder's drive, installs or updates DSA
//! from the folder's setup program, points the installation at the folder (its drive letter
//! may have changed), carries an account's folder over to its SID on this computer, sets the
//! folders' access lists, writes `apps` for the account, and moves the account's KeyMint root
//! key with its key backup. The decisions are the host core's ([`dsa_host_core::portable`]);
//! this module only does them.
//!
//! The steps that need an administrator (the access lists, the account folder's rename, the
//! service and the installation's registry values) run in a second copy of the program,
//! started elevated with `--prepare` and waited for. The account is read before, in the
//! user's own process, so an administrator who elevates for another user is never mistaken
//! for the account that runs DSA.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dsa_host_core::portable::{PortableAccount, PortableFile, PortableLayout};
use dsa_host_core::ui_language::UiLanguage;
use dsx_api::web::Policy;

use crate::scm;

/// The folders' access list for `configs` and `images`: SYSTEM and Administrators change them,
/// and nothing is inherited from the drive, whose root lets any user change files. The same
/// list the installer gives its own data folder.
pub const MACHINE_FOLDER_SDDL: &str = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// One account's folder in `datas`: that account, SYSTEM and Administrators.
pub fn account_dir_sddl(sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})")
}

/// `apps`: the account that last ran `dsa-portable.exe` writes its shortcuts there.
pub fn apps_dir_sddl(sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})")
}

/// Refuses a folder that is not on NTFS: Android's data disk is a sparse file, which works
/// only there, so a FAT or exFAT drive would let DSA install and then fail at Android's
/// first start. Returns the file system's name.
pub fn check_ntfs(path: &Path) -> Result<String, String> {
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    let target: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut volume = vec![0u16; 1024];
    // SAFETY: a NUL-terminated path and a buffer of the length given.
    if unsafe { GetVolumePathNameW(target.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0
    {
        return Err(format!(
            "the drive of {} cannot be read: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let mut name = vec![0u16; 64];
    // SAFETY: `volume` holds the NUL-terminated root GetVolumePathNameW wrote; `name` receives
    // the file system's NUL-terminated name.
    let ok = unsafe {
        GetVolumeInformationW(
            volume.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(format!(
            "the file system of {} cannot be read: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    let name = String::from_utf16_lossy(&name[..end]);
    if name.eq_ignore_ascii_case("NTFS") {
        Ok(name)
    } else {
        Err(name)
    }
}

/// What this computer has installed, from the installer's registry values.
pub fn installed() -> Option<dsa_host_core::portable::Installed> {
    crate::paths::read_dsa_value("InstallFolder")?;
    Some(dsa_host_core::portable::Installed {
        version: crate::paths::read_dsa_value("Version").unwrap_or_default(),
        portable_folder: crate::paths::portable_folder(),
    })
}

/// The installed program folder.
pub fn install_folder() -> Option<PathBuf> {
    crate::paths::read_dsa_value("InstallFolder").map(|text| PathBuf::from(text.trim()))
}

fn folder_text(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches('\\').to_string()
}

/// The installer's properties for a portable installation in `layout`.
pub fn setup_arguments(layout: &PortableLayout) -> Vec<String> {
    vec![
        "/quiet".into(),
        format!("DataFolder={}", folder_text(&layout.configs)),
        format!(
            "UserDataFolder={}{}",
            folder_text(&layout.datas),
            crate::paths::SID_FOLDER_SUFFIX
        ),
        format!("ImagesFolder={}", folder_text(&layout.images)),
        format!("AppShortcutsFolder={}", folder_text(&layout.apps)),
        format!("PortableFolder={}", folder_text(&layout.root)),
    ]
}

/// Downloads a setup program of DSA `needed` or newer into the folder, from the signed program
/// lists `portable.json` names, checked as the service checks its own updates, and records it
/// in `file` as the folder's setup program. The download goes to the folder so the next
/// computer finds it there.
pub fn download_setup(file: &mut PortableFile, root: &Path, needed: &str) -> Result<(), String> {
    let source = file
        .update
        .clone()
        .ok_or("this folder names no program list to download a newer DSA from")?;
    let web = dsa_host_core::update::web(crate::VERSION);
    let policy = Policy {
        https_only: true,
        ..Policy::DOWNLOAD
    };
    let fetch = |url: &str, out: &mut Vec<u8>| -> Result<(), String> {
        web.get(url, &policy, out).map(|_| ())
    };
    let (name, version) = dsa_host_core::portable::download_setup(&source, needed, root, &fetch)?;
    let old = std::mem::replace(&mut file.setup, name);
    file.setup_version = version;
    write_file(root, file)?;
    // Only once the file names the new one on the disk, so it never names one that is gone.
    if file.setup != old {
        let _ = std::fs::remove_file(root.join(old));
    }
    Ok(())
}

/// Runs the folder's setup program for `layout` and waits for it. The setup program asks
/// Windows for an administrator itself.
pub fn run_setup(layout: &PortableLayout) -> Result<(), String> {
    let status = Command::new(&layout.setup)
        .args(setup_arguments(layout))
        .status()
        .map_err(|e| format!("{} cannot be run: {e}", layout.setup.display()))?;
    match status.code() {
        Some(0) | Some(3010) => Ok(()),
        Some(1602) => Err("the installation was cancelled".into()),
        code => Err(format!("the setup program ended with {code:?}")),
    }
}

/// The administrator's part, in the elevated copy (`--prepare`): the account's folder taken
/// from `old_sid` to `sid`, the access lists of every folder, the installation's registry
/// values and the service pointed at this folder, and the service restarted on the new paths.
pub fn prepare(layout: &PortableLayout, old_sid: Option<&str>, sid: &str) -> Result<(), String> {
    let account = layout.account_dir(sid);
    if let Some(old_sid) = old_sid.filter(|old| !old.eq_ignore_ascii_case(sid)) {
        let old = layout.account_dir(old_sid);
        if old.is_dir() {
            if account.exists() {
                return Err(format!(
                    "{} is not taken over: {} is there already",
                    old.display(),
                    account.display()
                ));
            }
            std::fs::rename(&old, &account).map_err(|e| {
                format!(
                    "{} cannot be renamed to {}: {e}",
                    old.display(),
                    account.display()
                )
            })?;
        }
    }
    for dir in [
        &layout.configs,
        &layout.images,
        &layout.datas,
        &layout.apps,
        &account,
    ] {
        std::fs::create_dir_all(dir).map_err(|e| format!("making {}: {e}", dir.display()))?;
    }
    let protect = crate::folder_access::protect_folder_as;
    protect(&layout.configs, MACHINE_FOLDER_SDDL)?;
    protect(&layout.images, MACHINE_FOLDER_SDDL)?;
    protect(&layout.datas, crate::user_data_folder::USERS_DIR_SDDL)?;
    protect(&account, &account_dir_sddl(sid))?;
    protect(&layout.apps, &apps_dir_sddl(sid))?;
    repoint(layout)
}

/// Points the installation at `layout`: the registry values the host reads, and the service's
/// command line, which names the settings file in `configs`. The service restarts on them
/// when it was running.
fn repoint(layout: &PortableLayout) -> Result<(), String> {
    let set = |name: &str, value: String| crate::paths::write_dsa_value(name, &value);
    set("DataFolder", format!("{}\\", folder_text(&layout.configs)))?;
    set(
        "UserDataFolder",
        format!(
            "{}{}",
            folder_text(&layout.datas),
            crate::paths::SID_FOLDER_SUFFIX
        ),
    )?;
    set("ImagesFolder", folder_text(&layout.images))?;
    set("AppShortcutsFolder", folder_text(&layout.apps))?;
    set("PortableFolder", folder_text(&layout.root))?;
    let Some(program) = install_folder() else {
        return Ok(());
    };
    let binary = format!(
        "\"{}\" service \"{}\"",
        program.join("dsa-hostd.exe").display(),
        layout.configs.join("dsa-hostd.json").display()
    );
    if scm::query_binary_path(scm::SERVICE_NAME)?.as_deref() == Some(binary.as_str()) {
        return Ok(());
    }
    let was_running = scm::stop_and_wait(scm::SERVICE_NAME, Duration::from_secs(60))?;
    scm::register_or_update_service(
        scm::SERVICE_NAME,
        dsa_exe_resources::names::SERVICE,
        &binary,
        scm::StartType::Automatic,
    )?;
    if was_running {
        scm::WindowsServiceStarter::new(scm::SERVICE_NAME, "DSA", Duration::from_secs(60))
            .start()?;
    }
    Ok(())
}

/// Runs this program again as an administrator with `arguments`, and waits for it to end.
/// Windows asks the user first; a refusal is an error.
/// How the elevated copy went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevated {
    /// It ran and ended with this exit code.
    Ended(u32),
    /// The user did not give the administrator's permission.
    Refused,
}

pub fn run_elevated(arguments: &str) -> Result<Elevated, String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let exe = std::env::current_exe().map_err(|e| format!("this program's path: {e}"))?;
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let parameters = wide(arguments);
    // SAFETY: a zeroed SHELLEXECUTEINFOW is valid; the fields set point at the buffers above,
    // which outlive the call.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_HIDE;
    // SAFETY: as above.
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
        let error = std::io::Error::last_os_error();
        // ERROR_CANCELLED: the user said no to Windows' question.
        if error.raw_os_error() == Some(1223) {
            return Ok(Elevated::Refused);
        }
        return Err(format!(
            "Windows did not run the administrator's part: {error}"
        ));
    }
    let mut code = 1u32;
    // SAFETY: the process handle ShellExecuteExW returned, waited on and closed once.
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    Ok(Elevated::Ended(code))
}

/// Where the elevated copy leaves the reason it failed, for the user's process to show.
pub fn prepare_error_file(root: &Path) -> PathBuf {
    root.join("dsa-portable-error.txt")
}

/// The account's own name: the user name without its domain or computer, which is how the
/// same person is found on another computer.
pub fn account_name() -> String {
    std::env::var("USERNAME").unwrap_or_default()
}

/// This computer's name.
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// Rewrites `apps` for the account with SID `sid`, at the paths the folder has now.
pub fn rewrite_apps(layout: &PortableLayout, sid: &str) -> Vec<String> {
    let root = crate::paths::UserRoot::from_dir(&layout.account_dir(sid));
    let Some(dsa) = install_folder() else {
        return vec!["DSA is not installed".into()];
    };
    crate::start_menu::rewrite_for_account(
        &layout.apps,
        &root.start_menu_note(),
        &root.apps(),
        &crate::app_programs::user_folder(&dsa, sid),
        &dsa.join(crate::app_programs::window::TEMPLATE_NAME),
        &crate::start_menu::ShellLinks,
    )
}

/// Runs the installed `dsa.exe` with `arguments` and returns what it printed, or why it
/// failed. The installed one is used, so it speaks the service's protocol.
pub fn dsa(arguments: &[&str]) -> Result<String, String> {
    let program = install_folder()
        .ok_or("DSA is not installed")?
        .join("dsa.exe");
    let output = Command::new(&program)
        .args(arguments)
        .output()
        .map_err(|e| format!("{} cannot be run: {e}", program.display()))?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() {
        Ok(text)
    } else {
        let why = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if why.is_empty() { text } else { why })
    }
}

/// Takes the account's KeyMint root key from its key backup with `recovery_key`.
pub fn restore_keys(
    layout: &PortableLayout,
    account: &PortableAccount,
    recovery_key: &str,
) -> Result<(), String> {
    let file = layout.key_backup(&account.sid);
    let file = file.to_string_lossy();
    dsa(&["backup", "key", "restore", &file, recovery_key]).map(|_| ())
}

/// Writes the account's key backup into its folder; returns the recovery key when `show_key`.
pub fn back_up_keys(
    layout: &PortableLayout,
    account: &PortableAccount,
    show_key: bool,
) -> Result<Option<String>, String> {
    let file = layout.key_backup(&account.sid);
    let file = file.to_string_lossy();
    dsa(&["backup", "key", "export", &file])?;
    if !show_key {
        return Ok(None);
    }
    let shown = dsa(&["backup", "key", "show", "--json"])?;
    let value: serde_json::Value = serde_json::from_str(&shown)
        .map_err(|e| format!("the recovery key cannot be read: {e}"))?;
    Ok(value["recovery_key"].as_str().map(str::to_string))
}

/// Opens DSA's settings app.
pub fn open_dsa() -> Result<(), String> {
    let program = install_folder()
        .ok_or("DSA is not installed")?
        .join("settings")
        .join("DsaSettings.exe");
    Command::new(&program)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{} cannot be opened: {e}", program.display()))
}

/// Reads `portable.json` beside the program.
pub fn read_file(root: &Path) -> Result<PortableFile, String> {
    let path = root.join(dsa_host_core::portable::FILE_NAME);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
    PortableFile::parse(&text)
}

/// Writes `portable.json`. It is on the disk when this returns: the drive may be pulled out right
/// after, and the next computer finds the user's accounts and folders in it.
pub fn write_file(root: &Path, file: &PortableFile) -> Result<(), String> {
    let path = root.join(dsa_host_core::portable::FILE_NAME);
    dsx_files::file_write::replace_on_disk(&path, file.to_json().as_bytes(), "json.part")
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

/// What `dsa-portable.exe` tells the user.
pub struct Texts {
    pub not_ntfs: &'static str,
    pub installing: &'static str,
    pub downloading: &'static str,
    pub choose_account: &'static str,
    pub no_key_backup: &'static str,
    pub ask_recovery_key: &'static str,
    pub recovery_key: &'static str,
    pub failed: &'static str,
    pub admin_refused: &'static str,
}

/// Fills `{name}` placeholders in `template`.
pub fn say(template: &str, values: &[(&str, &str)]) -> String {
    values
        .iter()
        .fold(template.to_string(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
}

/// The texts in `language`.
pub fn texts(language: UiLanguage) -> Texts {
    let [not_ntfs, installing, downloading, choose_account, no_key_backup, ask_recovery_key, recovery_key, failed, admin_refused] =
        match language {
            UiLanguage::English => [
                "This folder is on a {fs} drive. DSA's portable folder must be on an NTFS drive, because Android's virtual disks work only there.",
                "Installing DSA on this computer. Windows asks for your permission.",
                "This folder was last used with DSA {needed}, newer than its setup program. Downloading DSA {needed} or newer and installing it.",
                "This folder has no data for {name}. Type the number of the account whose data to continue, or press Enter to start anew:",
                "Android was not started: its keys were sealed by the last computer's security chip, and this folder has no key backup. Run dsa-portable.exe on that computer once to make one.",
                "Type your recovery key to open this account's keys on this computer:",
                "Your recovery key is {key}. Write it down: it opens your keys when this folder is used on another computer.",
                "DSA could not be prepared: {why}",
                "Windows did not give DSA the administrator's permission it needs here, so nothing was changed.",
            ],
            UiLanguage::Korean => [
                "이 폴더는 {fs} 드라이브에 있습니다. Android의 가상 디스크는 NTFS에서만 동작하므로 DSA 포터블 폴더는 NTFS 드라이브에 있어야 합니다.",
                "이 컴퓨터에 DSA를 설치합니다. Windows가 권한을 묻습니다.",
                "이 폴더는 마지막으로 폴더의 설치 파일보다 새로운 DSA {needed}에서 사용되었습니다. DSA {needed} 이상을 내려받아 설치합니다.",
                "이 폴더에는 {name}의 데이터가 없습니다. 이어서 사용할 계정의 번호를 입력하거나, 새로 시작하려면 Enter 키를 누르십시오:",
                "Android를 시작하지 않았습니다. 키가 마지막 컴퓨터의 보안 칩으로 봉인되어 있고 이 폴더에는 키 백업이 없습니다. 그 컴퓨터에서 dsa-portable.exe를 한 번 실행하여 키 백업을 만드십시오.",
                "이 컴퓨터에서 이 계정의 키를 열려면 복구 키를 입력하십시오:",
                "복구 키는 {key}입니다. 적어 두십시오. 이 폴더를 다른 컴퓨터에서 사용할 때 키를 여는 데 필요합니다.",
                "DSA를 준비하지 못했습니다: {why}",
                "Windows가 DSA에 필요한 관리자 권한을 주지 않아 아무것도 바꾸지 않았습니다.",
            ],
            UiLanguage::Japanese => [
                "このフォルダーは {fs} ドライブにあります。Android の仮想ディスクは NTFS でのみ動作するため、DSA のポータブル フォルダーは NTFS ドライブに置く必要があります。",
                "このコンピューターに DSA をインストールします。Windows が許可を求めます。",
                "このフォルダーは最後に、フォルダーのセットアップ プログラムより新しい DSA {needed} で使われました。DSA {needed} 以降をダウンロードしてインストールします。",
                "このフォルダーには {name} のデータがありません。引き継ぐアカウントの番号を入力するか、新しく始めるには Enter キーを押してください:",
                "Android は起動されませんでした。キーは前のコンピューターのセキュリティ チップで封印されており、このフォルダーにキーのバックアップがありません。そのコンピューターで dsa-portable.exe を一度実行してバックアップを作成してください。",
                "このコンピューターでこのアカウントのキーを開くには、回復キーを入力してください:",
                "回復キーは {key} です。書き留めてください。このフォルダーを別のコンピューターで使うときにキーを開くのに必要です。",
                "DSA を準備できませんでした: {why}",
                "Windows が DSA に必要な管理者の許可を与えなかったため、何も変更されませんでした。",
            ],
            UiLanguage::ChineseSimplified => [
                "此文件夹位于 {fs} 驱动器上。Android 的虚拟磁盘只能在 NTFS 上工作，因此 DSA 便携文件夹必须位于 NTFS 驱动器上。",
                "正在此电脑上安装 DSA。Windows 会请求你的许可。",
                "此文件夹上次由比其安装程序更新的 DSA {needed} 使用。正在下载并安装 DSA {needed} 或更高版本。",
                "此文件夹中没有 {name} 的数据。请输入要继续使用其数据的帐户编号，或按 Enter 重新开始:",
                "未启动 Android：其密钥由上一台电脑的安全芯片密封，而此文件夹中没有密钥备份。请在那台电脑上运行一次 dsa-portable.exe 以创建备份。",
                "请输入恢复密钥，以在此电脑上打开此帐户的密钥:",
                "你的恢复密钥是 {key}。请记下来：在其他电脑上使用此文件夹时需要用它打开密钥。",
                "无法准备 DSA: {why}",
                "Windows 未授予 DSA 所需的管理员权限，因此未做任何更改。",
            ],
            UiLanguage::ChineseTraditional => [
                "此資料夾位於 {fs} 磁碟機上。Android 的虛擬磁碟只能在 NTFS 上運作，因此 DSA 可攜式資料夾必須位於 NTFS 磁碟機上。",
                "正在此電腦上安裝 DSA。Windows 會要求你的許可。",
                "此資料夾上次由比其安裝程式更新的 DSA {needed} 使用。正在下載並安裝 DSA {needed} 或更新版本。",
                "此資料夾中沒有 {name} 的資料。請輸入要繼續使用其資料的帳戶編號，或按 Enter 重新開始:",
                "未啟動 Android：其金鑰由上一台電腦的安全晶片密封，而此資料夾中沒有金鑰備份。請在那台電腦上執行一次 dsa-portable.exe 以建立備份。",
                "請輸入修復金鑰，以在此電腦上開啟此帳戶的金鑰:",
                "你的修復金鑰是 {key}。請記下來：在其他電腦上使用此資料夾時需要用它開啟金鑰。",
                "無法準備 DSA: {why}",
                "Windows 未授予 DSA 所需的系統管理員權限，因此未做任何變更。",
            ],
            UiLanguage::Spanish => [
                "Esta carpeta está en una unidad {fs}. La carpeta portátil de DSA debe estar en una unidad NTFS, porque los discos virtuales de Android solo funcionan allí.",
                "Instalando DSA en este equipo. Windows te pedirá permiso.",
                "Esta carpeta se usó por última vez con DSA {needed}, más reciente que su programa de instalación. Descargando e instalando DSA {needed} o posterior.",
                "Esta carpeta no tiene datos de {name}. Escribe el número de la cuenta cuyos datos quieres continuar, o pulsa Entrar para empezar de nuevo:",
                "Android no se inició: sus claves las selló el chip de seguridad del último equipo y esta carpeta no tiene copia de las claves. Ejecuta dsa-portable.exe una vez en ese equipo para crearla.",
                "Escribe tu clave de recuperación para abrir las claves de esta cuenta en este equipo:",
                "Tu clave de recuperación es {key}. Anótala: abre tus claves cuando uses esta carpeta en otro equipo.",
                "No se pudo preparar DSA: {why}",
                "Windows no concedió a DSA el permiso de administrador que necesita, así que no se cambió nada.",
            ],
            UiLanguage::French => [
                "Ce dossier se trouve sur un lecteur {fs}. Le dossier portable de DSA doit se trouver sur un lecteur NTFS, car les disques virtuels d'Android ne fonctionnent que là.",
                "Installation de DSA sur cet ordinateur. Windows vous demande l'autorisation.",
                "Ce dossier a été utilisé en dernier avec DSA {needed}, plus récent que son programme d'installation. Téléchargement et installation de DSA {needed} ou plus récent.",
                "Ce dossier ne contient pas de données pour {name}. Tapez le numéro du compte dont vous voulez reprendre les données, ou appuyez sur Entrée pour repartir de zéro :",
                "Android n'a pas été démarré : ses clés ont été scellées par la puce de sécurité du dernier ordinateur, et ce dossier ne contient pas de sauvegarde des clés. Exécutez une fois dsa-portable.exe sur cet ordinateur pour en créer une.",
                "Tapez votre clé de récupération pour ouvrir les clés de ce compte sur cet ordinateur :",
                "Votre clé de récupération est {key}. Notez-la : elle ouvre vos clés quand ce dossier est utilisé sur un autre ordinateur.",
                "DSA n'a pas pu être préparé : {why}",
                "Windows n'a pas accordé à DSA l'autorisation d'administrateur nécessaire, donc rien n'a été modifié.",
            ],
            UiLanguage::German => [
                "Dieser Ordner liegt auf einem {fs}-Laufwerk. Der portable Ordner von DSA muss auf einem NTFS-Laufwerk liegen, weil die virtuellen Datenträger von Android nur dort funktionieren.",
                "DSA wird auf diesem Computer installiert. Windows fragt nach Ihrer Erlaubnis.",
                "Dieser Ordner wurde zuletzt mit DSA {needed} verwendet, das neuer ist als sein Setupprogramm. DSA {needed} oder neuer wird heruntergeladen und installiert.",
                "Dieser Ordner enthält keine Daten für {name}. Geben Sie die Nummer des Kontos ein, dessen Daten fortgeführt werden sollen, oder drücken Sie die Eingabetaste, um neu zu beginnen:",
                "Android wurde nicht gestartet: Seine Schlüssel wurden vom Sicherheitschip des letzten Computers versiegelt, und dieser Ordner enthält keine Schlüsselsicherung. Führen Sie dsa-portable.exe einmal auf diesem Computer aus, um eine zu erstellen.",
                "Geben Sie Ihren Wiederherstellungsschlüssel ein, um die Schlüssel dieses Kontos auf diesem Computer zu öffnen:",
                "Ihr Wiederherstellungsschlüssel ist {key}. Schreiben Sie ihn auf: Er öffnet Ihre Schlüssel, wenn dieser Ordner auf einem anderen Computer verwendet wird.",
                "DSA konnte nicht vorbereitet werden: {why}",
                "Windows hat DSA die nötige Administratorberechtigung nicht erteilt, daher wurde nichts geändert.",
            ],
            UiLanguage::PortugueseBrazil => [
                "Esta pasta está em uma unidade {fs}. A pasta portátil do DSA deve estar em uma unidade NTFS, porque os discos virtuais do Android só funcionam nela.",
                "Instalando o DSA neste computador. O Windows pedirá sua permissão.",
                "Esta pasta foi usada pela última vez com o DSA {needed}, mais novo que o programa de instalação dela. Baixando e instalando o DSA {needed} ou mais recente.",
                "Esta pasta não tem dados de {name}. Digite o número da conta cujos dados deseja continuar, ou pressione Enter para começar do zero:",
                "O Android não foi iniciado: as chaves foram seladas pelo chip de segurança do último computador, e esta pasta não tem backup das chaves. Execute o dsa-portable.exe uma vez naquele computador para criar um.",
                "Digite sua chave de recuperação para abrir as chaves desta conta neste computador:",
                "Sua chave de recuperação é {key}. Anote-a: ela abre suas chaves quando esta pasta é usada em outro computador.",
                "Não foi possível preparar o DSA: {why}",
                "O Windows não deu ao DSA a permissão de administrador necessária, então nada foi alterado.",
            ],
            UiLanguage::Russian => [
                "Эта папка находится на диске {fs}. Переносная папка DSA должна находиться на диске NTFS, потому что виртуальные диски Android работают только на нём.",
                "Установка DSA на этот компьютер. Windows запросит ваше разрешение.",
                "Эта папка в последний раз использовалась с DSA {needed}, более новой, чем её программа установки. Загрузка и установка DSA {needed} или новее.",
                "В этой папке нет данных для {name}. Введите номер учётной записи, данные которой нужно продолжить, или нажмите Enter, чтобы начать заново:",
                "Android не запущен: его ключи запечатаны чипом безопасности прошлого компьютера, а в этой папке нет резервной копии ключей. Запустите dsa-portable.exe на том компьютере один раз, чтобы создать её.",
                "Введите ключ восстановления, чтобы открыть ключи этой учётной записи на этом компьютере:",
                "Ваш ключ восстановления: {key}. Запишите его: он открывает ваши ключи, когда эта папка используется на другом компьютере.",
                "Не удалось подготовить DSA: {why}",
                "Windows не предоставила DSA нужные права администратора, поэтому ничего не изменено.",
            ],
            UiLanguage::Italian => [
                "Questa cartella si trova su un'unità {fs}. La cartella portatile di DSA deve trovarsi su un'unità NTFS, perché i dischi virtuali di Android funzionano solo lì.",
                "Installazione di DSA su questo computer. Windows ti chiederà l'autorizzazione.",
                "Questa cartella è stata usata l'ultima volta con DSA {needed}, più recente del suo programma di installazione. Download e installazione di DSA {needed} o successivo.",
                "Questa cartella non ha dati per {name}. Digita il numero dell'account di cui continuare i dati, oppure premi Invio per ricominciare:",
                "Android non è stato avviato: le sue chiavi sono state sigillate dal chip di sicurezza dell'ultimo computer e questa cartella non ha un backup delle chiavi. Esegui dsa-portable.exe una volta su quel computer per crearne uno.",
                "Digita la chiave di ripristino per aprire le chiavi di questo account su questo computer:",
                "La tua chiave di ripristino è {key}. Annotala: apre le tue chiavi quando questa cartella viene usata su un altro computer.",
                "Impossibile preparare DSA: {why}",
                "Windows non ha concesso a DSA l'autorizzazione di amministratore necessaria, quindi non è stato modificato nulla.",
            ],
            UiLanguage::Vietnamese => [
                "Thư mục này nằm trên ổ {fs}. Thư mục di động của DSA phải nằm trên ổ NTFS, vì ổ đĩa ảo của Android chỉ hoạt động ở đó.",
                "Đang cài đặt DSA trên máy tính này. Windows sẽ hỏi quyền của bạn.",
                "Thư mục này được dùng lần cuối với DSA {needed}, mới hơn chương trình cài đặt của nó. Đang tải xuống và cài đặt DSA {needed} hoặc mới hơn.",
                "Thư mục này không có dữ liệu của {name}. Nhập số của tài khoản có dữ liệu cần tiếp tục, hoặc nhấn Enter để bắt đầu mới:",
                "Android chưa được khởi động: khóa của nó được chip bảo mật của máy tính trước niêm phong, và thư mục này không có bản sao lưu khóa. Hãy chạy dsa-portable.exe một lần trên máy tính đó để tạo bản sao lưu.",
                "Nhập khóa khôi phục để mở khóa của tài khoản này trên máy tính này:",
                "Khóa khôi phục của bạn là {key}. Hãy ghi lại: nó mở khóa của bạn khi thư mục này được dùng trên máy tính khác.",
                "Không thể chuẩn bị DSA: {why}",
                "Windows không cấp cho DSA quyền quản trị viên cần thiết, nên không có gì được thay đổi.",
            ],
            UiLanguage::Indonesian => [
                "Folder ini berada di drive {fs}. Folder portabel DSA harus berada di drive NTFS, karena disk virtual Android hanya berfungsi di sana.",
                "Menginstal DSA di komputer ini. Windows akan meminta izin Anda.",
                "Folder ini terakhir digunakan dengan DSA {needed}, yang lebih baru dari program penyiapannya. Mengunduh dan menginstal DSA {needed} atau yang lebih baru.",
                "Folder ini tidak memiliki data untuk {name}. Ketik nomor akun yang datanya ingin dilanjutkan, atau tekan Enter untuk memulai dari awal:",
                "Android tidak dimulai: kuncinya disegel oleh chip keamanan komputer sebelumnya, dan folder ini tidak memiliki cadangan kunci. Jalankan dsa-portable.exe sekali di komputer itu untuk membuatnya.",
                "Ketik kunci pemulihan Anda untuk membuka kunci akun ini di komputer ini:",
                "Kunci pemulihan Anda adalah {key}. Catatlah: kunci ini membuka kunci Anda saat folder ini digunakan di komputer lain.",
                "DSA tidak dapat disiapkan: {why}",
                "Windows tidak memberi DSA izin administrator yang diperlukan, jadi tidak ada yang diubah.",
            ],
            UiLanguage::Turkish => [
                "Bu klasör bir {fs} sürücüsünde. Android'in sanal diskleri yalnızca NTFS'te çalıştığı için DSA'nın taşınabilir klasörü bir NTFS sürücüsünde olmalıdır.",
                "DSA bu bilgisayara yükleniyor. Windows izninizi isteyecek.",
                "Bu klasör en son, kurulum programından daha yeni olan DSA {needed} ile kullanıldı. DSA {needed} veya daha yenisi indirilip yükleniyor.",
                "Bu klasörde {name} için veri yok. Verilerine devam edilecek hesabın numarasını yazın veya yeniden başlamak için Enter tuşuna basın:",
                "Android başlatılmadı: anahtarları son bilgisayarın güvenlik yongası tarafından mühürlendi ve bu klasörde anahtar yedeği yok. Bir yedek oluşturmak için o bilgisayarda dsa-portable.exe'yi bir kez çalıştırın.",
                "Bu hesabın anahtarlarını bu bilgisayarda açmak için kurtarma anahtarınızı yazın:",
                "Kurtarma anahtarınız {key}. Bir yere yazın: bu klasör başka bir bilgisayarda kullanıldığında anahtarlarınızı açar.",
                "DSA hazırlanamadı: {why}",
                "Windows, DSA'ya gereken yönetici iznini vermedi, bu nedenle hiçbir şey değiştirilmedi.",
            ],
        };
    Texts {
        not_ntfs,
        installing,
        downloading,
        choose_account,
        no_key_backup,
        ask_recovery_key,
        recovery_key,
        failed,
        admin_refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr46_portable_texts_speak_every_language() {
        let english = texts(UiLanguage::English);
        for language in UiLanguage::ALL {
            let words = texts(language);
            for (text, english, names) in [
                (words.not_ntfs, english.not_ntfs, &["{fs}"][..]),
                (words.downloading, english.downloading, &["{needed}"][..]),
                (
                    words.choose_account,
                    english.choose_account,
                    &["{name}"][..],
                ),
                (words.recovery_key, english.recovery_key, &["{key}"][..]),
                (words.failed, english.failed, &["{why}"][..]),
                (words.installing, english.installing, &[][..]),
                (words.no_key_backup, english.no_key_backup, &[][..]),
                (words.ask_recovery_key, english.ask_recovery_key, &[][..]),
                (words.admin_refused, english.admin_refused, &[][..]),
            ] {
                for name in names {
                    assert!(text.contains(name), "{language:?}: {text}");
                }
                if language != UiLanguage::English {
                    assert_ne!(text, english, "{language:?} is not translated");
                }
            }
        }
    }

    #[test]
    fn fr46_portable_file_is_replaced_whole() {
        let root = std::env::temp_dir().join(format!("dsa-portable-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for version in ["1.0.0", "1.0.1"] {
            let text = format!(r#"{{"setup": "setup.exe", "setupVersion": "{version}"}}"#);
            let file = PortableFile::parse(&text).unwrap();
            write_file(&root, &file).unwrap();
            assert_eq!(read_file(&root).unwrap(), file);
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fr53_portable_access_lists_name_the_account_and_no_one_else() {
        let sid = "S-1-5-21-1-2-3-1001";
        let account = account_dir_sddl(sid);
        assert!(account.starts_with("D:P"));
        assert!(account.contains(&format!("(A;OICI;FA;;;{sid})")));
        assert!(!account.contains("S-1-5-83-0"));
        assert!(!account.contains(";BU)"));
        assert!(!MACHINE_FOLDER_SDDL.contains("S-1-5-83-0"));
        assert!(!MACHINE_FOLDER_SDDL.contains(";BU)"));
        assert!(apps_dir_sddl(sid).contains(sid));
    }

    #[test]
    fn fr46_portable_setup_records_every_folder_of_the_layout() {
        let file =
            PortableFile::parse(r#"{"setup": "setup.exe", "setupVersion": "1.0.0"}"#).unwrap();
        let layout = file.layout(Path::new(r"E:\DSA")).unwrap();
        let arguments = setup_arguments(&layout);
        assert_eq!(arguments[0], "/quiet");
        for expected in [
            r"DataFolder=E:\DSA\configs",
            r"UserDataFolder=E:\DSA\datas\%USERSID%",
            r"ImagesFolder=E:\DSA\images",
            r"AppShortcutsFolder=E:\DSA\apps",
            r"PortableFolder=E:\DSA",
        ] {
            assert!(arguments.iter().any(|a| a == expected), "{expected}");
        }
    }
}
