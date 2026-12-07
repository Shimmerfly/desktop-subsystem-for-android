//! Which side a failed start of Android failed on: the host, or the guest.
//!
//! A start the host refused (its hypervisor or network service would not create or start the
//! VM, the VM's process ended before the guest's kernel printed anything, the network could not
//! be attached) says nothing about the Android image: the same image starts once the host is
//! fixed. Such a failure never marks the image failed or rolls it back, and the user is told
//! it is a problem with this computer, with its reason. Only a failure after the guest ran
//! (the boot never finishes, the guest dies while booting) counts against the image.
//!
//! One kind of start fails before any VM is made and is still the image's: the image does not
//! bring a file its boot needs ([`image_problem`]), such as its initrd, or brings one whose
//! contents its boot cannot use ([`unusable_file`]), such as a system disk that is not a disk.
//! No host can boot that image, so the session reports it as the guest's failure and an update
//! on trial is rolled back, whatever the launcher says about a start that made no VM. Which
//! errors reading a file are the image's and which the host's is decided once, by the error's
//! kind ([`read_error_side`]).
//!
//! Every platform's launcher says which side its last failed start failed on
//! ([`crate::session::GuestLauncher::failure_side`]); the session and the update service act
//! on it the same way on every host.
//!
//! One host-side failure gets words of its own: a computer whose virtualization is off
//! ([`virtualization_off`]) runs no VM at all until the user turns it on, so every surface
//! says so instead of the raw error, and names the causes the host found and how to fix each
//! ([`virtualization_text`], from [`crate::host_virtualization`]). When the host could not
//! tell, it names all three ([`virtualization_off_text`]).

use crate::ui_language::UiLanguage;

/// Where a failed start failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FailureSide {
    /// The host did not run the guest: nothing of the image was run.
    Host,
    /// The guest ran and failed: the image may be to blame.
    #[default]
    Guest,
}

impl FailureSide {
    /// The side of a start whose guest `printed` something (its kernel ran) or not.
    pub fn from_guest_output(printed: bool) -> FailureSide {
        if printed {
            FailureSide::Guest
        } else {
            FailureSide::Host
        }
    }

    /// The side of a boot that ended, from its console: `Some(printed)` when the console was
    /// kept, `None` when it could not be kept for this boot. Without a console nothing shows
    /// that the guest's kernel ran, and a VM process that died at start looks the same as a
    /// guest that died later, so the image is not blamed: it stays on trial, and the next
    /// start tries it again.
    pub fn from_console(printed: Option<bool>) -> FailureSide {
        FailureSide::from_guest_output(printed.unwrap_or(false))
    }

    /// The side of a boot whose VM ended: the host's when `host_ended_it` (the process that
    /// runs the VM died or was killed, or a device the host gives the VM failed), whatever the
    /// guest printed, since the same image starts once the host works; otherwise as
    /// [`from_console`](Self::from_console) reads `printed`. Each platform says only what it
    /// saw; this decides.
    pub fn from_ended_vm(host_ended_it: bool, printed: Option<bool>) -> FailureSide {
        if host_ended_it {
            FailureSide::Host
        } else {
            FailureSide::from_console(printed)
        }
    }
}

/// What a host-side failure's reason starts with, in the session's English account of it
/// (the status's last reason). Every surface that shows the status finds a host problem by it.
pub const HOST_PROBLEM_PREFIX: &str =
    "this computer could not run Android (a problem with the host, not with Android's image): ";

/// The English account of a host-side failure for `why`.
pub fn host_problem(why: &str) -> String {
    format!("{HOST_PROBLEM_PREFIX}{why}")
}

/// The reason of a host-side failure, when `reason` (a status's last reason) is one.
pub fn host_problem_reason(reason: &str) -> Option<&str> {
    reason.strip_prefix(HOST_PROBLEM_PREFIX)
}

/// The sentence that tells the user, in `lang`, that this computer could not run Android, with
/// `why` after it as the host reported it.
pub fn host_problem_text(lang: UiLanguage, why: &str) -> String {
    let words = match lang {
        UiLanguage::English => {
            "This computer could not run Android. This is a problem with the computer, not with Android; the Android version in use is kept. Reason: {why}"
        }
        UiLanguage::Korean => {
            "이 컴퓨터에서 Android를 실행하지 못했습니다. Android가 아닌 컴퓨터 쪽 문제이며, 쓰던 Android 버전은 그대로 유지됩니다. 이유: {why}"
        }
        UiLanguage::Japanese => {
            "このコンピューターで Android を実行できませんでした。Android ではなくコンピューター側の問題で、使用中の Android のバージョンはそのまま保たれます。理由: {why}"
        }
        UiLanguage::ChineseSimplified => {
            "此电脑无法运行 Android。这是电脑的问题，不是 Android 的问题，正在使用的 Android 版本会保留。原因：{why}"
        }
        UiLanguage::ChineseTraditional => {
            "這台電腦無法執行 Android。這是電腦的問題，不是 Android 的問題，正在使用的 Android 版本會保留。原因：{why}"
        }
        UiLanguage::Spanish => {
            "Este equipo no pudo ejecutar Android. Es un problema del equipo, no de Android; se conserva la versión de Android en uso. Motivo: {why}"
        }
        UiLanguage::French => {
            "Cet ordinateur n'a pas pu exécuter Android. Le problème vient de l'ordinateur, pas d'Android ; la version d'Android utilisée est conservée. Raison : {why}"
        }
        UiLanguage::German => {
            "Dieser Computer konnte Android nicht ausführen. Das Problem liegt am Computer, nicht an Android; die verwendete Android-Version bleibt erhalten. Grund: {why}"
        }
        UiLanguage::PortugueseBrazil => {
            "Este computador não conseguiu executar o Android. O problema é do computador, não do Android; a versão do Android em uso é mantida. Motivo: {why}"
        }
        UiLanguage::Russian => {
            "Этому компьютеру не удалось запустить Android. Проблема в компьютере, а не в Android; используемая версия Android сохраняется. Причина: {why}"
        }
        UiLanguage::Italian => {
            "Questo computer non è riuscito a eseguire Android. Il problema è del computer, non di Android; la versione di Android in uso viene mantenuta. Motivo: {why}"
        }
        UiLanguage::Vietnamese => {
            "Máy tính này không chạy được Android. Đây là sự cố của máy tính, không phải của Android; phiên bản Android đang dùng được giữ nguyên. Lý do: {why}"
        }
        UiLanguage::Indonesian => {
            "Komputer ini tidak dapat menjalankan Android. Ini masalah komputer, bukan Android; versi Android yang digunakan tetap dipertahankan. Alasan: {why}"
        }
        UiLanguage::Turkish => {
            "Bu bilgisayar Android'i çalıştıramadı. Sorun Android'de değil bilgisayardadır; kullanılan Android sürümü korunur. Neden: {why}"
        }
    };
    words.replace("{why}", why)
}

/// The text a surface shows for a status's last reason, in `lang`: a host problem in the
/// user's language with its reason, and what to turn on when virtualization is off; `None` for
/// any other reason.
pub fn localized_host_problem(lang: UiLanguage, reason: &str) -> Option<String> {
    if virtualization_off(reason) {
        return Some(virtualization_text(lang, reason));
    }
    let first = reason.lines().next().unwrap_or_default();
    host_problem_reason(first).map(|why| host_problem_text(lang, why))
}

/// The account a host gives when it found, without trying to start a VM, that its hypervisor
/// is not running. A start failure that says it is read as [`virtualization_off`].
pub const HYPERVISOR_NOT_RUNNING: &str =
    "the hypervisor is not running on this computer, so virtualization is off";

/// Phrases of a start failure that mean the computer runs no hypervisor, in lower case: the
/// hypervisor service's own words for it, and [`HYPERVISOR_NOT_RUNNING`].
const VIRTUALIZATION_OFF_PHRASES: [&str; 3] = [
    "host compute system is not available",
    "hyper-v is not installed",
    HYPERVISOR_NOT_RUNNING,
];

/// Error codes a hypervisor service answers with when no hypervisor runs on the computer: the
/// hypervisor is not installed (`0x80370102`), and none is present (`0xc0351000`). They arrive
/// as text in the start failure's reason.
const VIRTUALIZATION_OFF_CODES: [&str; 2] = ["0x80370102", "0xc0351000"];

/// The error codes (`0x` and eight hex digits) in `line`, in lower case.
fn error_codes(line: &str) -> impl Iterator<Item = String> + '_ {
    line.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| {
            token.len() == 10
                && token.starts_with("0x")
                && token[2..].chars().all(|c| c.is_ascii_hexdigit())
        })
        .map(str::to_ascii_lowercase)
}

/// Whether a start failure's reason (or a status's last reason) says the computer could not
/// run the VM because virtualization is off: the processor's virtualization is turned off in
/// the firmware, the hypervisor feature is not installed, or the hypervisor is kept from
/// starting by the boot configuration. Only the first line counts: the lines below it are the
/// guest's console, whose hex numbers are addresses.
///
/// Such a failure is always the host's: no image is to blame for it.
pub fn virtualization_off(reason: &str) -> bool {
    let first = reason.lines().next().unwrap_or_default();
    let lower = first.to_ascii_lowercase();
    VIRTUALIZATION_OFF_PHRASES
        .iter()
        .any(|phrase| lower.contains(phrase))
        || error_codes(first).any(|code| VIRTUALIZATION_OFF_CODES.contains(&code.as_str()))
}

/// Whether a failed image's recorded reason (the first line of its trial's reason) says the
/// host, not the image, kept it from starting.
pub fn host_side_reason(reason: &str) -> bool {
    let first = reason.lines().next().unwrap_or_default();
    host_problem_reason(first).is_some() || virtualization_off(first)
}

/// What a start's error starts with when Android's image does not bring a file its boot needs.
/// Nothing of the image ran, but fixing the computer does not make it boot, so it counts
/// against the image.
pub const IMAGE_PROBLEM_PREFIX: &str =
    "Android's image lacks a file its boot needs, so it was not started: ";

/// The account of a start whose image lacks what `why` says.
pub fn image_problem(why: &str) -> String {
    format!("{IMAGE_PROBLEM_PREFIX}{why}")
}

/// What a start's error starts with when a file Android's boot needs is there but its contents
/// are not what the boot needs: a system disk that is not a disk, one cut short or without a
/// partition table, a disk header that is not one. Nothing of the image ran, but no host boots
/// it, so it counts against the image.
pub const UNUSABLE_FILE_PREFIX: &str =
    "Android's image has a file its boot cannot use, so it was not started: ";

/// The account of a start whose image has the unusable file `why` says.
pub fn unusable_file(why: &str) -> String {
    format!("{UNUSABLE_FILE_PREFIX}{why}")
}

/// Whether `reason` (a start's error, or a status's last reason) says the image lacks a file
/// its boot needs, or has one its boot cannot use ([`unusable_file`]). Only the first line
/// counts: the lines below it are the guest's console.
pub fn is_image_problem(reason: &str) -> bool {
    reason.lines().next().is_some_and(|first| {
        first.contains(IMAGE_PROBLEM_PREFIX) || first.contains(UNUSABLE_FILE_PREFIX)
    })
}

/// Which side an `error` reading a file a boot needs is on. `image_brings` says whether the
/// file is one of the image's (in its folder) rather than one the host made or installed.
///
/// The error's kind decides, never its words:
///
/// - A file the image brings whose contents are not what the boot needs (`InvalidData`: not the
///   format it should be, a read past the end of the disk it holds; `UnexpectedEof`: the file
///   is cut short), or that is not there (`NotFound`), is the image's. No host boots it.
/// - The same in a file the host made is the host's: its copy of the image's system disk, cut
///   short by a crash or a full disk, is made again from the image
///   ([`crate::verified_boot::Verifier::verify_remaking`]), and a user's disk holds the user's
///   data, which says nothing about the image.
/// - Everything else is the host's: access denied, a file another program locked or holds
///   without sharing, a device error. The host can fix those, and the same image boots then.
pub fn read_error_side(error: &std::io::Error, image_brings: bool) -> FailureSide {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof | ErrorKind::NotFound if image_brings => {
            FailureSide::Guest
        }
        _ => FailureSide::Host,
    }
}

/// Whether `error`, reading a file, says the file's contents are not what they should be or the
/// file is not there: what making a file of the host's again mends, as against a file the host
/// may not open now (access denied, held by another program), which making it again does not.
pub(crate) fn is_content_error(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof | ErrorKind::NotFound
    )
}

/// The account of a start that could not read a file its boot needs, for `why` (which names
/// the file) and the `error` it got, when the image is to blame ([`read_error_side`]):
/// [`image_problem`] for a file that is not there, [`unusable_file`] for one whose contents are
/// not what the boot needs. `None` when the host is, and the caller says so with `why`.
pub fn image_read_error(why: &str, error: &std::io::Error, image_brings: bool) -> Option<String> {
    match read_error_side(error, image_brings) {
        FailureSide::Host => None,
        FailureSide::Guest if error.kind() == std::io::ErrorKind::NotFound => {
            Some(image_problem(why))
        }
        FailureSide::Guest => Some(unusable_file(why)),
    }
}

/// The account of a start whose image brings no initrd. The initrd carries the boot's secret
/// to the guest, so no boot goes without it.
pub fn no_initrd() -> String {
    image_problem(
        "the image brings no initrd, which is what carries the boot's secret to the guest",
    )
}

/// Reads `initrd`, the initrd the image brings, for a boot. One that is not there is the
/// image's problem ([`image_problem`]): the image names it, or the host looked for it in the
/// image's folder, and it is missing. Any other error reading it (access denied, the file
/// locked) is the host's, and the same image boots once the host can read it
/// ([`read_error_side`]).
pub fn read_image_initrd(initrd: &std::path::Path) -> Result<Vec<u8>, String> {
    std::fs::read(initrd).map_err(|e| {
        let why = format!("could not read the initrd {}: {e}", initrd.display());
        image_read_error(&why, &e, true).unwrap_or(why)
    })
}

/// The sentence that virtualization is off, and the three things to check, in `lang`.
fn virtualization_words(lang: UiLanguage) -> (&'static str, &'static str) {
    match lang {
        UiLanguage::English => (
            "This computer cannot run Android because virtualization is off",
            "The Android version in use is kept. Check these three, then restart the computer: 1. Turn on virtualization (Intel VT-x or AMD-V) in the computer's UEFI/BIOS settings; when it is on, Task Manager shows \"Virtualization: Enabled\" under Performance, CPU. 2. Turn on the Windows feature \"Virtual Machine Platform\" (Turn Windows features on or off). 3. The hypervisor must not be turned off in the boot configuration: if `bcdedit` shows `hypervisorlaunchtype Off`, run `bcdedit /set hypervisorlaunchtype auto` as an administrator.",
        ),
        UiLanguage::Korean => (
            "가상화가 꺼져 있어 이 컴퓨터에서 Android를 실행할 수 없습니다",
            "쓰던 Android 버전은 그대로 유지됩니다. 다음 세 가지를 확인한 뒤 컴퓨터를 다시 시작하십시오. 1. 컴퓨터의 UEFI/BIOS 설정에서 가상화(Intel VT-x 또는 AMD-V)를 켭니다. 켜져 있으면 작업 관리자의 성능, CPU에 \"가상화: 사용\"이라고 표시됩니다. 2. Windows 기능 \"가상 머신 플랫폼\"을 켭니다(Windows 기능 켜기/끄기). 3. 부팅 구성에서 하이퍼바이저가 꺼져 있으면 안 됩니다. `bcdedit`에 `hypervisorlaunchtype Off`가 보이면 관리자 권한으로 `bcdedit /set hypervisorlaunchtype auto`를 실행합니다.",
        ),
        UiLanguage::Japanese => (
            "仮想化がオフになっているため、このコンピューターで Android を実行できません",
            "使用中の Android のバージョンはそのまま保たれます。次の 3 つを確認してから、コンピューターを再起動してください。1. コンピューターの UEFI/BIOS 設定で仮想化 (Intel VT-x または AMD-V) をオンにします。オンのときは、タスク マネージャーの [パフォーマンス] の CPU に「仮想化: 有効」と表示されます。2. Windows の機能「仮想マシン プラットフォーム」をオンにします ([Windows の機能の有効化または無効化])。3. ブート構成でハイパーバイザーがオフになっていてはいけません。`bcdedit` に `hypervisorlaunchtype Off` と表示される場合は、管理者として `bcdedit /set hypervisorlaunchtype auto` を実行します。",
        ),
        UiLanguage::ChineseSimplified => (
            "此电脑的虚拟化已关闭，因此无法运行 Android",
            "正在使用的 Android 版本会保留。请检查以下三项，然后重新启动电脑：1. 在电脑的 UEFI/BIOS 设置中开启虚拟化（Intel VT-x 或 AMD-V）。开启后，任务管理器的“性能”>“CPU”中会显示“虚拟化: 已启用”。2. 开启 Windows 功能“虚拟机平台”（启用或关闭 Windows 功能）。3. 启动配置中不能关闭虚拟机监控程序：如果 `bcdedit` 显示 `hypervisorlaunchtype Off`，请以管理员身份运行 `bcdedit /set hypervisorlaunchtype auto`。",
        ),
        UiLanguage::ChineseTraditional => (
            "這台電腦的虛擬化已關閉，因此無法執行 Android",
            "正在使用的 Android 版本會保留。請檢查以下三項，然後重新啟動電腦：1. 在電腦的 UEFI/BIOS 設定中開啟虛擬化（Intel VT-x 或 AMD-V）。開啟後，工作管理員的「效能」>「CPU」中會顯示「虛擬化: 已啟用」。2. 開啟 Windows 功能「虛擬機器平台」（開啟或關閉 Windows 功能）。3. 開機設定中不能關閉 Hypervisor：如果 `bcdedit` 顯示 `hypervisorlaunchtype Off`，請以系統管理員身分執行 `bcdedit /set hypervisorlaunchtype auto`。",
        ),
        UiLanguage::Spanish => (
            "Este equipo no puede ejecutar Android porque la virtualización está desactivada",
            "Se conserva la versión de Android en uso. Comprueba estos tres puntos y reinicia el equipo: 1. Activa la virtualización (Intel VT-x o AMD-V) en la configuración UEFI/BIOS del equipo; cuando está activada, el Administrador de tareas muestra \"Virtualización: Habilitado\" en Rendimiento, CPU. 2. Activa la característica de Windows \"Plataforma de máquina virtual\" (Activar o desactivar las características de Windows). 3. El hipervisor no debe estar desactivado en la configuración de arranque: si `bcdedit` muestra `hypervisorlaunchtype Off`, ejecuta `bcdedit /set hypervisorlaunchtype auto` como administrador.",
        ),
        UiLanguage::French => (
            "Cet ordinateur ne peut pas exécuter Android, car la virtualisation est désactivée",
            "La version d'Android utilisée est conservée. Vérifiez ces trois points, puis redémarrez l'ordinateur : 1. Activez la virtualisation (Intel VT-x ou AMD-V) dans les paramètres UEFI/BIOS de l'ordinateur ; lorsqu'elle est activée, le Gestionnaire des tâches affiche « Virtualisation : Activé » dans Performance, Processeur. 2. Activez la fonctionnalité Windows « Plateforme de machine virtuelle » (Activer ou désactiver des fonctionnalités Windows). 3. L'hyperviseur ne doit pas être désactivé dans la configuration de démarrage : si `bcdedit` affiche `hypervisorlaunchtype Off`, exécutez `bcdedit /set hypervisorlaunchtype auto` en tant qu'administrateur.",
        ),
        UiLanguage::German => (
            "Dieser Computer kann Android nicht ausführen, weil die Virtualisierung ausgeschaltet ist",
            "Die verwendete Android-Version bleibt erhalten. Prüfen Sie diese drei Punkte und starten Sie den Computer dann neu: 1. Schalten Sie die Virtualisierung (Intel VT-x oder AMD-V) in den UEFI/BIOS-Einstellungen des Computers ein; ist sie an, zeigt der Task-Manager unter Leistung, CPU „Virtualisierung: Aktiviert“. 2. Schalten Sie das Windows-Feature „VM-Plattform“ ein (Windows-Features aktivieren oder deaktivieren). 3. Der Hypervisor darf in der Startkonfiguration nicht ausgeschaltet sein: Zeigt `bcdedit` `hypervisorlaunchtype Off`, führen Sie `bcdedit /set hypervisorlaunchtype auto` als Administrator aus.",
        ),
        UiLanguage::PortugueseBrazil => (
            "Este computador não pode executar o Android porque a virtualização está desativada",
            "A versão do Android em uso é mantida. Verifique estes três itens e reinicie o computador: 1. Ative a virtualização (Intel VT-x ou AMD-V) nas configurações UEFI/BIOS do computador; quando ativada, o Gerenciador de Tarefas mostra \"Virtualização: Habilitado\" em Desempenho, CPU. 2. Ative o recurso do Windows \"Plataforma de Máquina Virtual\" (Ativar ou desativar recursos do Windows). 3. O hipervisor não pode estar desativado na configuração de inicialização: se `bcdedit` mostrar `hypervisorlaunchtype Off`, execute `bcdedit /set hypervisorlaunchtype auto` como administrador.",
        ),
        UiLanguage::Russian => (
            "Этот компьютер не может запустить Android, потому что виртуализация выключена",
            "Используемая версия Android сохраняется. Проверьте три пункта и перезагрузите компьютер: 1. Включите виртуализацию (Intel VT-x или AMD-V) в настройках UEFI/BIOS компьютера; когда она включена, диспетчер задач показывает «Виртуализация: Включено» в разделе «Производительность», «ЦП». 2. Включите компонент Windows «Платформа виртуальной машины» (Включение или отключение компонентов Windows). 3. Гипервизор не должен быть отключён в конфигурации загрузки: если `bcdedit` показывает `hypervisorlaunchtype Off`, выполните `bcdedit /set hypervisorlaunchtype auto` от имени администратора.",
        ),
        UiLanguage::Italian => (
            "Questo computer non può eseguire Android perché la virtualizzazione è disattivata",
            "La versione di Android in uso viene mantenuta. Controlla questi tre punti, poi riavvia il computer: 1. Attiva la virtualizzazione (Intel VT-x o AMD-V) nelle impostazioni UEFI/BIOS del computer; quando è attiva, Gestione attività mostra \"Virtualizzazione: Abilitato\" in Prestazioni, CPU. 2. Attiva la funzionalità di Windows \"Piattaforma macchina virtuale\" (Attiva o disattiva funzionalità Windows). 3. L'hypervisor non deve essere disattivato nella configurazione di avvio: se `bcdedit` mostra `hypervisorlaunchtype Off`, esegui `bcdedit /set hypervisorlaunchtype auto` come amministratore.",
        ),
        UiLanguage::Vietnamese => (
            "Máy tính này không chạy được Android vì ảo hóa đang tắt",
            "Phiên bản Android đang dùng được giữ nguyên. Hãy kiểm tra ba điều sau rồi khởi động lại máy tính: 1. Bật ảo hóa (Intel VT-x hoặc AMD-V) trong cài đặt UEFI/BIOS của máy tính; khi đã bật, Trình quản lý Tác vụ hiển thị \"Ảo hóa: Đã bật\" trong Hiệu suất, CPU. 2. Bật tính năng Windows \"Nền tảng Máy ảo\" (Bật hoặc tắt tính năng Windows). 3. Hypervisor không được tắt trong cấu hình khởi động: nếu `bcdedit` hiển thị `hypervisorlaunchtype Off`, hãy chạy `bcdedit /set hypervisorlaunchtype auto` với quyền quản trị.",
        ),
        UiLanguage::Indonesian => (
            "Komputer ini tidak dapat menjalankan Android karena virtualisasi mati",
            "Versi Android yang digunakan tetap dipertahankan. Periksa tiga hal ini, lalu mulai ulang komputer: 1. Aktifkan virtualisasi (Intel VT-x atau AMD-V) di pengaturan UEFI/BIOS komputer; jika sudah aktif, Pengelola Tugas menampilkan \"Virtualisasi: Diaktifkan\" di Kinerja, CPU. 2. Aktifkan fitur Windows \"Platform Mesin Virtual\" (Aktifkan atau nonaktifkan fitur Windows). 3. Hypervisor tidak boleh dimatikan di konfigurasi boot: jika `bcdedit` menampilkan `hypervisorlaunchtype Off`, jalankan `bcdedit /set hypervisorlaunchtype auto` sebagai administrator.",
        ),
        UiLanguage::Turkish => (
            "Sanallaştırma kapalı olduğu için bu bilgisayar Android'i çalıştıramıyor",
            "Kullanılan Android sürümü korunur. Şu üç noktayı denetleyin, ardından bilgisayarı yeniden başlatın: 1. Bilgisayarın UEFI/BIOS ayarlarında sanallaştırmayı (Intel VT-x veya AMD-V) açın; açıkken Görev Yöneticisi Performans, CPU altında \"Sanallaştırma: Etkin\" gösterir. 2. \"Sanal Makine Platformu\" Windows özelliğini açın (Windows özelliklerini aç veya kapat). 3. Hipervizör önyükleme yapılandırmasında kapatılmamış olmalıdır: `bcdedit` `hypervisorlaunchtype Off` gösteriyorsa `bcdedit /set hypervisorlaunchtype auto` komutunu yönetici olarak çalıştırın.",
        ),
    }
}

/// The words that name only the causes the host found, in one language.
struct FoundWords {
    /// That the Android version in use is kept.
    kept: &'static str,
    /// The firmware's virtualization is off, and how to turn it on.
    firmware: &'static str,
    /// The Windows feature is off, and how to turn it on.
    feature: &'static str,
    /// The boot configuration keeps the hypervisor from starting, and the command that lets
    /// it start.
    launch_off: &'static str,
    /// After one cause: restart the computer.
    restart: &'static str,
    /// Before several numbered causes: fix them, then restart the computer.
    fix_these: &'static str,
}

/// The words that name only the causes found, in `lang`.
fn found_words(lang: UiLanguage) -> FoundWords {
    match lang {
        UiLanguage::English => FoundWords {
            kept: "The Android version in use is kept.",
            firmware: "Virtualization (Intel VT-x or AMD-V) is off in the computer's UEFI/BIOS settings: turn it on there; when it is on, Task Manager shows \"Virtualization: Enabled\" under Performance, CPU.",
            feature: "The Windows feature \"Virtual Machine Platform\" is off: turn it on (Turn Windows features on or off).",
            launch_off: "The boot configuration keeps the hypervisor from starting (`hypervisorlaunchtype Off`): run `bcdedit /set hypervisorlaunchtype auto` as an administrator.",
            restart: "Then restart the computer.",
            fix_these: "Fix these, then restart the computer:",
        },
        UiLanguage::Korean => FoundWords {
            kept: "쓰던 Android 버전은 그대로 유지됩니다.",
            firmware: "컴퓨터의 UEFI/BIOS 설정에서 가상화(Intel VT-x 또는 AMD-V)가 꺼져 있습니다. 그곳에서 켜십시오. 켜져 있으면 작업 관리자의 성능, CPU에 \"가상화: 사용\"이라고 표시됩니다.",
            feature: "Windows 기능 \"가상 머신 플랫폼\"이 꺼져 있습니다. Windows 기능 켜기/끄기에서 켜십시오.",
            launch_off: "부팅 구성이 하이퍼바이저가 시작되지 않게 막고 있습니다(`hypervisorlaunchtype Off`). 관리자 권한으로 `bcdedit /set hypervisorlaunchtype auto`를 실행하십시오.",
            restart: "그런 다음 컴퓨터를 다시 시작하십시오.",
            fix_these: "다음을 고친 뒤 컴퓨터를 다시 시작하십시오.",
        },
        UiLanguage::Japanese => FoundWords {
            kept: "使用中の Android のバージョンはそのまま保たれます。",
            firmware: "コンピューターの UEFI/BIOS 設定で仮想化 (Intel VT-x または AMD-V) がオフになっています。そこでオンにしてください。オンのときは、タスク マネージャーの [パフォーマンス] の CPU に「仮想化: 有効」と表示されます。",
            feature: "Windows の機能「仮想マシン プラットフォーム」がオフになっています。[Windows の機能の有効化または無効化] でオンにしてください。",
            launch_off: "ブート構成でハイパーバイザーが起動しないようになっています (`hypervisorlaunchtype Off`)。管理者として `bcdedit /set hypervisorlaunchtype auto` を実行してください。",
            restart: "その後、コンピューターを再起動してください。",
            fix_these: "次の点を直してから、コンピューターを再起動してください。",
        },
        UiLanguage::ChineseSimplified => FoundWords {
            kept: "正在使用的 Android 版本会保留。",
            firmware: "电脑的 UEFI/BIOS 设置中关闭了虚拟化（Intel VT-x 或 AMD-V）：请在那里开启。开启后，任务管理器的“性能”>“CPU”中会显示“虚拟化: 已启用”。",
            feature: "Windows 功能“虚拟机平台”已关闭：请开启它（启用或关闭 Windows 功能）。",
            launch_off: "启动配置阻止了虚拟机监控程序启动（`hypervisorlaunchtype Off`）：请以管理员身份运行 `bcdedit /set hypervisorlaunchtype auto`。",
            restart: "然后重新启动电脑。",
            fix_these: "请修复以下各项，然后重新启动电脑：",
        },
        UiLanguage::ChineseTraditional => FoundWords {
            kept: "正在使用的 Android 版本會保留。",
            firmware: "電腦的 UEFI/BIOS 設定中關閉了虛擬化（Intel VT-x 或 AMD-V）：請在那裡開啟。開啟後，工作管理員的「效能」>「CPU」中會顯示「虛擬化: 已啟用」。",
            feature: "Windows 功能「虛擬機器平台」已關閉：請開啟它（開啟或關閉 Windows 功能）。",
            launch_off: "開機設定阻止了 Hypervisor 啟動（`hypervisorlaunchtype Off`）：請以系統管理員身分執行 `bcdedit /set hypervisorlaunchtype auto`。",
            restart: "然後重新啟動電腦。",
            fix_these: "請修正以下各項，然後重新啟動電腦：",
        },
        UiLanguage::Spanish => FoundWords {
            kept: "Se conserva la versión de Android en uso.",
            firmware: "La virtualización (Intel VT-x o AMD-V) está desactivada en la configuración UEFI/BIOS del equipo: actívala allí; cuando está activada, el Administrador de tareas muestra \"Virtualización: Habilitado\" en Rendimiento, CPU.",
            feature: "La característica de Windows \"Plataforma de máquina virtual\" está desactivada: actívala (Activar o desactivar las características de Windows).",
            launch_off: "La configuración de arranque impide que se inicie el hipervisor (`hypervisorlaunchtype Off`): ejecuta `bcdedit /set hypervisorlaunchtype auto` como administrador.",
            restart: "Después, reinicia el equipo.",
            fix_these: "Corrige estos puntos y reinicia el equipo:",
        },
        UiLanguage::French => FoundWords {
            kept: "La version d'Android utilisée est conservée.",
            firmware: "La virtualisation (Intel VT-x ou AMD-V) est désactivée dans les paramètres UEFI/BIOS de l'ordinateur : activez-la à cet endroit ; lorsqu'elle est activée, le Gestionnaire des tâches affiche « Virtualisation : Activé » dans Performance, Processeur.",
            feature: "La fonctionnalité Windows « Plateforme de machine virtuelle » est désactivée : activez-la (Activer ou désactiver des fonctionnalités Windows).",
            launch_off: "La configuration de démarrage empêche l'hyperviseur de démarrer (`hypervisorlaunchtype Off`) : exécutez `bcdedit /set hypervisorlaunchtype auto` en tant qu'administrateur.",
            restart: "Redémarrez ensuite l'ordinateur.",
            fix_these: "Corrigez ces points, puis redémarrez l'ordinateur :",
        },
        UiLanguage::German => FoundWords {
            kept: "Die verwendete Android-Version bleibt erhalten.",
            firmware: "Die Virtualisierung (Intel VT-x oder AMD-V) ist in den UEFI/BIOS-Einstellungen des Computers ausgeschaltet: Schalten Sie sie dort ein; ist sie an, zeigt der Task-Manager unter Leistung, CPU „Virtualisierung: Aktiviert“.",
            feature: "Das Windows-Feature „VM-Plattform“ ist ausgeschaltet: Schalten Sie es ein (Windows-Features aktivieren oder deaktivieren).",
            launch_off: "Die Startkonfiguration verhindert, dass der Hypervisor startet (`hypervisorlaunchtype Off`): Führen Sie `bcdedit /set hypervisorlaunchtype auto` als Administrator aus.",
            restart: "Starten Sie den Computer danach neu.",
            fix_these: "Beheben Sie diese Punkte und starten Sie den Computer dann neu:",
        },
        UiLanguage::PortugueseBrazil => FoundWords {
            kept: "A versão do Android em uso é mantida.",
            firmware: "A virtualização (Intel VT-x ou AMD-V) está desativada nas configurações UEFI/BIOS do computador: ative-a ali; quando ativada, o Gerenciador de Tarefas mostra \"Virtualização: Habilitado\" em Desempenho, CPU.",
            feature: "O recurso do Windows \"Plataforma de Máquina Virtual\" está desativado: ative-o (Ativar ou desativar recursos do Windows).",
            launch_off: "A configuração de inicialização impede que o hipervisor inicie (`hypervisorlaunchtype Off`): execute `bcdedit /set hypervisorlaunchtype auto` como administrador.",
            restart: "Depois, reinicie o computador.",
            fix_these: "Corrija estes itens e reinicie o computador:",
        },
        UiLanguage::Russian => FoundWords {
            kept: "Используемая версия Android сохраняется.",
            firmware: "Виртуализация (Intel VT-x или AMD-V) выключена в настройках UEFI/BIOS компьютера: включите её там; когда она включена, диспетчер задач показывает «Виртуализация: Включено» в разделе «Производительность», «ЦП».",
            feature: "Компонент Windows «Платформа виртуальной машины» выключен: включите его (Включение или отключение компонентов Windows).",
            launch_off: "Конфигурация загрузки не даёт запуститься гипервизору (`hypervisorlaunchtype Off`): выполните `bcdedit /set hypervisorlaunchtype auto` от имени администратора.",
            restart: "Затем перезагрузите компьютер.",
            fix_these: "Исправьте эти пункты и перезагрузите компьютер:",
        },
        UiLanguage::Italian => FoundWords {
            kept: "La versione di Android in uso viene mantenuta.",
            firmware: "La virtualizzazione (Intel VT-x o AMD-V) è disattivata nelle impostazioni UEFI/BIOS del computer: attivala lì; quando è attiva, Gestione attività mostra \"Virtualizzazione: Abilitato\" in Prestazioni, CPU.",
            feature: "La funzionalità di Windows \"Piattaforma macchina virtuale\" è disattivata: attivala (Attiva o disattiva funzionalità Windows).",
            launch_off: "La configurazione di avvio impedisce l'avvio dell'hypervisor (`hypervisorlaunchtype Off`): esegui `bcdedit /set hypervisorlaunchtype auto` come amministratore.",
            restart: "Poi riavvia il computer.",
            fix_these: "Correggi questi punti, poi riavvia il computer:",
        },
        UiLanguage::Vietnamese => FoundWords {
            kept: "Phiên bản Android đang dùng được giữ nguyên.",
            firmware: "Ảo hóa (Intel VT-x hoặc AMD-V) đang tắt trong cài đặt UEFI/BIOS của máy tính: hãy bật nó ở đó; khi đã bật, Trình quản lý Tác vụ hiển thị \"Ảo hóa: Đã bật\" trong Hiệu suất, CPU.",
            feature: "Tính năng Windows \"Nền tảng Máy ảo\" đang tắt: hãy bật nó (Bật hoặc tắt tính năng Windows).",
            launch_off: "Cấu hình khởi động đang ngăn hypervisor khởi chạy (`hypervisorlaunchtype Off`): hãy chạy `bcdedit /set hypervisorlaunchtype auto` với quyền quản trị.",
            restart: "Sau đó khởi động lại máy tính.",
            fix_these: "Hãy sửa các điểm sau rồi khởi động lại máy tính:",
        },
        UiLanguage::Indonesian => FoundWords {
            kept: "Versi Android yang digunakan tetap dipertahankan.",
            firmware: "Virtualisasi (Intel VT-x atau AMD-V) mati di pengaturan UEFI/BIOS komputer: aktifkan di sana; jika sudah aktif, Pengelola Tugas menampilkan \"Virtualisasi: Diaktifkan\" di Kinerja, CPU.",
            feature: "Fitur Windows \"Platform Mesin Virtual\" mati: aktifkan (Aktifkan atau nonaktifkan fitur Windows).",
            launch_off: "Konfigurasi boot mencegah hypervisor berjalan (`hypervisorlaunchtype Off`): jalankan `bcdedit /set hypervisorlaunchtype auto` sebagai administrator.",
            restart: "Lalu mulai ulang komputer.",
            fix_these: "Perbaiki hal-hal ini, lalu mulai ulang komputer:",
        },
        UiLanguage::Turkish => FoundWords {
            kept: "Kullanılan Android sürümü korunur.",
            firmware: "Sanallaştırma (Intel VT-x veya AMD-V) bilgisayarın UEFI/BIOS ayarlarında kapalı: orada açın; açıkken Görev Yöneticisi Performans, CPU altında \"Sanallaştırma: Etkin\" gösterir.",
            feature: "\"Sanal Makine Platformu\" Windows özelliği kapalı: açın (Windows özelliklerini aç veya kapat).",
            launch_off: "Önyükleme yapılandırması hipervizörün başlamasını engelliyor (`hypervisorlaunchtype Off`): `bcdedit /set hypervisorlaunchtype auto` komutunu yönetici olarak çalıştırın.",
            restart: "Ardından bilgisayarı yeniden başlatın.",
            fix_these: "Şu noktaları düzeltin, ardından bilgisayarı yeniden başlatın:",
        },
    }
}

/// What goes between two sentences in `lang`: nothing after a full-width stop, a space
/// otherwise.
fn sentence_gap(lang: UiLanguage) -> &'static str {
    match lang {
        UiLanguage::Japanese | UiLanguage::ChineseSimplified | UiLanguage::ChineseTraditional => "",
        _ => " ",
    }
}

/// The sentence, in `lang`, that names `cause` and how to fix it.
pub fn virtualization_cause_text(
    lang: UiLanguage,
    cause: crate::host_virtualization::VirtualizationCause,
) -> &'static str {
    use crate::host_virtualization::VirtualizationCause;
    let words = found_words(lang);
    match cause {
        VirtualizationCause::FirmwareOff => words.firmware,
        VirtualizationCause::PlatformFeatureOff => words.feature,
        VirtualizationCause::HypervisorLaunchOff => words.launch_off,
    }
}

/// The title of the notice that virtualization is off, in `lang`.
pub fn virtualization_off_title(lang: UiLanguage) -> &'static str {
    virtualization_words(lang).0
}

/// What a surface says, in `lang`, when the computer cannot run Android because
/// virtualization is off and nothing tells which cause it is: that sentence, then the three
/// causes and how to fix each.
pub fn virtualization_off_text(lang: UiLanguage) -> String {
    let (title, steps) = virtualization_words(lang);
    format!("{title}. {steps}")
}

/// What follows the title, in `lang`, for a reason that says virtualization is off: only the
/// causes the host's reading found ([`crate::host_virtualization`]), numbered when there are
/// several; the three causes when it found none or carries no reading.
fn virtualization_steps(lang: UiLanguage, reason: &str) -> String {
    use crate::host_virtualization::{HostVirtualization, VirtualizationCause};
    let causes = HostVirtualization::from_reason(reason)
        .map(|reading| reading.causes_to_name())
        .unwrap_or_else(|| VirtualizationCause::ALL.to_vec());
    if causes == VirtualizationCause::ALL {
        return virtualization_words(lang).1.to_string();
    }
    let words = found_words(lang);
    let gap = sentence_gap(lang);
    match causes.as_slice() {
        [only] => format!(
            "{}{gap}{}{gap}{}",
            words.kept,
            virtualization_cause_text(lang, *only),
            words.restart
        ),
        several => {
            let mut steps = format!("{}{gap}{}", words.kept, words.fix_these);
            for (number, cause) in several.iter().enumerate() {
                steps.push_str(&format!(
                    "{gap}{}. {}",
                    number + 1,
                    virtualization_cause_text(lang, *cause)
                ));
            }
            steps
        }
    }
}

/// What a surface says, in `lang`, for a status's last reason that says virtualization is off:
/// that sentence, then only the causes the host found and how to fix each, or the three causes
/// when it could not tell.
pub fn virtualization_text(lang: UiLanguage, reason: &str) -> String {
    format!(
        "{}. {}",
        virtualization_off_title(lang),
        virtualization_steps(lang, reason)
    )
}

/// The key of the host's notice that virtualization is off. It is under the prefix of the
/// host's notices about recoveries, so every platform shows it as DSA's own.
pub const VIRTUALIZATION_NOTICE_KEY: &str = "dsa:recovery:virtualization-off";

/// The host's notice, in `lang`, that the computer cannot run Android because virtualization
/// is off, with what to turn on: only the causes the host found for `reason` (a status's last
/// reason), or the three when it could not tell.
pub fn virtualization_notification(
    lang: UiLanguage,
    reason: &str,
) -> crate::notifications::Notification {
    crate::notifications::Notification {
        key: VIRTUALIZATION_NOTICE_KEY.into(),
        package_name: String::new(),
        app_label: crate::update::alerts::SHOWN_AS.into(),
        title: virtualization_off_title(lang).into(),
        text: virtualization_steps(lang, reason),
        icon_png: Vec::new(),
        importance: 4,
        high_priority: false,
        clearable: true,
        when_millis: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_millis() as i64)
            .unwrap_or(0),
        buttons: Vec::new(),
    }
}

/// Follows the status a window manager reads and says when to tell the user that
/// virtualization is off: at the first look when it is already so, since the user has to act
/// on it before Android can run at all, and again at each new stop for it.
#[derive(Debug, Default)]
pub struct VirtualizationNotices {
    /// The state last seen, and its reason.
    last: Option<(crate::session::SessionState, Option<String>)>,
}

impl VirtualizationNotices {
    pub fn new() -> VirtualizationNotices {
        VirtualizationNotices::default()
    }

    /// Reads the status `state` with `last_reason`. Returns whether to tell the user now.
    pub fn observe(
        &mut self,
        state: crate::session::SessionState,
        last_reason: Option<&str>,
    ) -> bool {
        let now = (state, last_reason.map(str::to_string));
        let before = self.last.replace(now.clone());
        state == crate::session::SessionState::Stopped
            && last_reason.is_some_and(virtualization_off)
            && before.as_ref() != Some(&now)
    }
}
