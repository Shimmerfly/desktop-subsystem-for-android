//! [Fix and restart]: turning on what keeps the hypervisor off, for the causes software can
//! change, once the user has seen what changes and approved it.
//!
//! Of the three causes in [`crate::host_virtualization`], two are settings of the operating
//! system: the feature that brings the hypervisor, and the boot configuration that keeps it from
//! starting. The third, the processor's virtualization in the firmware, cannot be changed from
//! the running system, so it is never offered; the user is told how to turn it on.
//!
//! The rules, decided here once for every host and surface:
//!
//! - Only a cause the host read as off is changed. A value it could not read is never changed,
//!   even when nothing else explains the failure: some users turn the hypervisor off on purpose
//!   (another hypervisor that cannot run beside it, a game's anti-cheat, performance), and a
//!   guess would undo their choice. [`fixes_in_reason`] gives the causes the button offers, and
//!   [`decide`] the ones the helper changes after reading them again, as an administrator.
//! - Nothing changes until the user has seen exactly what will change ([`plan`]) and approved
//!   it, and the operating system has asked an administrator. The service, which runs with the
//!   system's rights, never changes them on a user's click: the boot configuration is the whole
//!   computer's, so only an administrator may change it. A settings app runs the helper
//!   (`dsa virtualization fix`, [`fix_arguments`]) with the administrator's approval instead.
//! - The order is the one the user would fix them in: the feature first, then the boot
//!   configuration.
//! - The helper says how it went by its exit code ([`FixOutcome`]); after a change the user is
//!   asked whether to restart the computer now, since neither takes effect before.
//!
//! A host that cannot read these values (Linux, macOS) reports nothing as off, so it offers no
//! button. Nothing here names an operating system API: the platform reads and changes the values
//! its own way.

use crate::host_virtualization::{
    HostVirtualization, HypervisorLaunch, Reading, VirtualizationCause,
};
use crate::ui_language::UiLanguage;

/// Whether software can change `cause`: the feature and the boot configuration, not the
/// firmware.
pub fn is_fixable(cause: VirtualizationCause) -> bool {
    !matches!(cause, VirtualizationCause::FirmwareOff)
}

/// The causes [Fix and restart] may change for `reading`: those it read as off that software can
/// change, in the order the user fixes them. Empty when it read none of them as off, as when it
/// could read nothing.
pub fn fixable_causes(reading: &HostVirtualization) -> Vec<VirtualizationCause> {
    reading
        .causes()
        .into_iter()
        .filter(|cause| is_fixable(*cause))
        .collect()
}

/// The causes [Fix and restart] offers for a status's last reason: none when the reason is not
/// that virtualization is off or carries no reading; otherwise [`fixable_causes`] of its reading.
/// Unlike the causes a surface names, nothing read does not mean all of them.
pub fn fixes_in_reason(reason: &str) -> Vec<VirtualizationCause> {
    if !crate::start_failure::virtualization_off(reason) {
        return Vec::new();
    }
    HostVirtualization::from_reason(reason)
        .map(|reading| fixable_causes(&reading))
        .unwrap_or_default()
}

/// What the helper does about one cause it was asked to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// It reads as off now: change it.
    Change,
    /// It reads as on now (the feature is on; the boot configuration does not turn the
    /// hypervisor off): leave it.
    AlreadyOn,
    /// It cannot be read now: leave it, since only what reads as off is changed.
    NotRead,
}

/// What the helper does about each of the causes `asked` (those software can change, each once,
/// in the order the user fixes them), after reading the computer again as `now`. Only a cause
/// both asked for and read as off now is changed.
pub fn decide(
    asked: &[VirtualizationCause],
    now: &HostVirtualization,
) -> Vec<(VirtualizationCause, Decision)> {
    VirtualizationCause::ALL
        .into_iter()
        .filter(|cause| is_fixable(*cause) && asked.contains(cause))
        .map(|cause| {
            let decision = match cause {
                VirtualizationCause::PlatformFeatureOff => match now.vm_platform_feature {
                    Reading::Known(false) => Decision::Change,
                    Reading::Known(true) => Decision::AlreadyOn,
                    Reading::Unknown => Decision::NotRead,
                },
                VirtualizationCause::HypervisorLaunchOff => match now.hypervisor_launch {
                    Reading::Known(HypervisorLaunch::Off) => Decision::Change,
                    Reading::Known(_) => Decision::AlreadyOn,
                    Reading::Unknown => Decision::NotRead,
                },
                VirtualizationCause::FirmwareOff => Decision::NotRead,
            };
            (cause, decision)
        })
        .collect()
}

/// The `dsa` subcommand that changes causes as an administrator.
pub const FIX_COMMAND: [&str; 2] = ["virtualization", "fix"];

/// The word that asks the helper for every cause software can change that reads as off, as setup
/// does when the user (or an unattended installation's `DSA_ENABLE_VIRTUALIZATION=1`) agreed.
pub const ALL_FIXABLE: &str = "all";

/// The arguments of `dsa` that change `causes` as an administrator: [`FIX_COMMAND`], then each
/// cause software can change by its name, once, in the order the user fixes them. `None` when
/// none of them can be changed, and then no button shows.
pub fn fix_arguments(causes: &[VirtualizationCause]) -> Option<Vec<String>> {
    let causes = ordered_fixable(causes);
    if causes.is_empty() {
        return None;
    }
    Some(
        FIX_COMMAND
            .iter()
            .map(|word| word.to_string())
            .chain(causes.iter().map(|cause| cause.as_str().to_string()))
            .collect(),
    )
}

/// `causes` that software can change, each once, in the order the user fixes them.
fn ordered_fixable(causes: &[VirtualizationCause]) -> Vec<VirtualizationCause> {
    VirtualizationCause::ALL
        .into_iter()
        .filter(|cause| is_fixable(*cause) && causes.contains(cause))
        .collect()
}

/// The causes the helper is asked to change, from its arguments. Each word may hold several names
/// separated by commas, as setup passes them in one property; [`ALL_FIXABLE`] (or `1`, an
/// unattended installation's yes) asks for every cause software can change. A name this build
/// does not know, or the firmware's, which software cannot change, is refused.
pub fn parse_requested(words: &[&str]) -> Result<Vec<VirtualizationCause>, String> {
    let mut asked = Vec::new();
    for name in words
        .iter()
        .flat_map(|word| word.split([',', ' ']))
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if name == ALL_FIXABLE || name == "1" {
            asked.extend(VirtualizationCause::ALL);
            continue;
        }
        match VirtualizationCause::from_name(name) {
            Some(cause) if is_fixable(cause) => asked.push(cause),
            Some(_) => {
                return Err(format!(
                    "{name} cannot be changed by software: virtualization is turned on in the \
                     computer's firmware settings"
                ))
            }
            None => {
                return Err(format!(
                    "{name:?} is not a cause DSA can change; name {} or {}, or {ALL_FIXABLE}",
                    VirtualizationCause::PlatformFeatureOff.as_str(),
                    VirtualizationCause::HypervisorLaunchOff.as_str()
                ))
            }
        }
    }
    let asked = ordered_fixable(&asked);
    if asked.is_empty() {
        return Err(format!(
            "name what to change: {}, {} or {ALL_FIXABLE}",
            VirtualizationCause::PlatformFeatureOff.as_str(),
            VirtualizationCause::HypervisorLaunchOff.as_str()
        ));
    }
    Ok(asked)
}

/// How one change went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeResult {
    /// It was off and is turned on; it takes effect when the computer restarts.
    Changed,
    /// It was on already, so nothing was done.
    AlreadyOn,
    /// It could not be read, so nothing was done.
    NotRead,
    /// Changing it failed, for the reason given.
    Failed(String),
}

/// How the helper's run went, as its exit code tells the settings app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixOutcome {
    /// Everything that read as off was turned on.
    Changed,
    /// Nothing read as off: everything asked for was on already.
    NothingToChange,
    /// Some changes were made and others failed or could not be read.
    PartlyChanged,
    /// Nothing was changed, and something asked for failed or could not be read.
    Failed,
    /// The helper did not run as an administrator, so it changed nothing.
    NotAdministrator,
    /// This host has nothing software can change for it.
    Unsupported,
}

impl FixOutcome {
    /// Every outcome.
    pub const ALL: [FixOutcome; 6] = [
        FixOutcome::Changed,
        FixOutcome::NothingToChange,
        FixOutcome::PartlyChanged,
        FixOutcome::Failed,
        FixOutcome::NotAdministrator,
        FixOutcome::Unsupported,
    ];

    /// The helper's exit code. They are above the codes `dsa` itself ends with (1 for a refused
    /// command, 2 for a command line it cannot read), which a settings app reads as
    /// [`FixOutcome::Failed`].
    pub fn exit_code(self) -> u8 {
        match self {
            FixOutcome::Changed => 0,
            FixOutcome::NothingToChange => 20,
            FixOutcome::PartlyChanged => 21,
            FixOutcome::Failed => 22,
            FixOutcome::NotAdministrator => 23,
            FixOutcome::Unsupported => 24,
        }
    }

    /// The outcome an exit code stands for: any code it does not know is a failure.
    pub fn from_exit_code(code: i32) -> FixOutcome {
        FixOutcome::ALL
            .into_iter()
            .find(|outcome| i32::from(outcome.exit_code()) == code)
            .unwrap_or(FixOutcome::Failed)
    }

    /// Whether the user is asked to restart the computer now: after a change, and when nothing
    /// needed changing (a restart since the settings were turned on may be all that is left).
    pub fn asks_restart(self) -> bool {
        matches!(
            self,
            FixOutcome::Changed | FixOutcome::NothingToChange | FixOutcome::PartlyChanged
        )
    }

    /// The outcome's name in `dsa virtualization plan --json` and the helper's log.
    pub fn as_str(self) -> &'static str {
        match self {
            FixOutcome::Changed => "changed",
            FixOutcome::NothingToChange => "nothing_to_change",
            FixOutcome::PartlyChanged => "partly_changed",
            FixOutcome::Failed => "failed",
            FixOutcome::NotAdministrator => "not_administrator",
            FixOutcome::Unsupported => "unsupported",
        }
    }
}

/// How the helper's run went, from how each change went.
pub fn outcome(results: &[(VirtualizationCause, ChangeResult)]) -> FixOutcome {
    let changed = results
        .iter()
        .filter(|(_, result)| *result == ChangeResult::Changed)
        .count();
    let failed = results
        .iter()
        .filter(|(_, result)| matches!(result, ChangeResult::Failed(_) | ChangeResult::NotRead))
        .count();
    match (changed, failed) {
        (0, 0) => FixOutcome::NothingToChange,
        (_, 0) => FixOutcome::Changed,
        (0, _) => FixOutcome::Failed,
        _ => FixOutcome::PartlyChanged,
    }
}

/// The helper's log line for its run: each cause and how it went, and the outcome with its exit
/// code.
pub fn log_line(results: &[(VirtualizationCause, ChangeResult)], outcome: FixOutcome) -> String {
    let each = results
        .iter()
        .map(|(cause, result)| {
            let how = match result {
                ChangeResult::Changed => "changed".to_string(),
                ChangeResult::AlreadyOn => "already on, left as it is".to_string(),
                ChangeResult::NotRead => "not read, so left as it is".to_string(),
                ChangeResult::Failed(why) => format!("failed: {why}"),
            };
            format!("{}: {how}", cause.as_str())
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "virtualization fix: {}; outcome {} (exit code {})",
        if each.is_empty() {
            "nothing asked"
        } else {
            &each
        },
        outcome.as_str(),
        outcome.exit_code()
    )
}

/// The words of [Fix and restart] in one language.
struct FixWords {
    /// The button.
    button: &'static str,
    /// The title of the question that shows what will change.
    confirm_title: &'static str,
    /// Before the list of changes: only these change, Windows asks an administrator, and they
    /// take effect after a restart.
    confirm_intro: &'static str,
    /// The answer that makes the change.
    confirm_action: &'static str,
    /// The change for the feature.
    feature_change: &'static str,
    /// The change for the boot configuration.
    launch_change: &'static str,
    /// The title of the question whether to restart now.
    restart_title: &'static str,
    /// The question whether to restart now.
    restart_question: &'static str,
    /// The answer that restarts now.
    restart_now: &'static str,
    /// The answer that restarts later.
    restart_later: &'static str,
    /// After [`FixOutcome::Changed`].
    changed: &'static str,
    /// After [`FixOutcome::NothingToChange`].
    nothing: &'static str,
    /// After [`FixOutcome::PartlyChanged`].
    partly: &'static str,
    /// After [`FixOutcome::Failed`].
    failed: &'static str,
    /// After [`FixOutcome::NotAdministrator`].
    not_administrator: &'static str,
    /// After [`FixOutcome::Unsupported`].
    unsupported: &'static str,
    /// When the administrator's approval was not given.
    declined: &'static str,
}

fn fix_words(lang: UiLanguage) -> FixWords {
    match lang {
        UiLanguage::English => FixWords {
            button: "Fix and restart",
            confirm_title: "Change these Windows settings?",
            confirm_intro: "DSA changes only what is listed here. Windows then asks for an administrator's approval, and the change takes effect when the computer restarts.",
            confirm_action: "Change",
            feature_change: "Turn on the Windows feature \"Virtual Machine Platform\" (it is off now).",
            launch_change: "Set hypervisorlaunchtype to Auto in the boot configuration of the running Windows (it is Off now), so the hypervisor starts with Windows.",
            restart_title: "Restart the computer?",
            restart_question: "Restart the computer now? Save your work in other programs first. Android can start after the restart.",
            restart_now: "Restart now",
            restart_later: "Later",
            changed: "The settings were changed. They take effect when the computer restarts.",
            nothing: "Nothing needed changing: these settings are on already. If the computer has not restarted since they were turned on, restart it.",
            partly: "Only some of the settings were changed; the others could not be. The ones changed take effect when the computer restarts, and the others must be changed as the steps above say. The details are in virtualization-fix.log in DSA's logs folder.",
            failed: "The settings could not be changed. Change them as the steps above say. The details are in virtualization-fix.log in DSA's logs folder.",
            not_administrator: "Nothing was changed: the change must run as an administrator.",
            unsupported: "Nothing was changed: this computer's system has nothing DSA can change for this.",
            declined: "Nothing was changed: Windows did not get an administrator's approval.",
        },
        UiLanguage::Korean => FixWords {
            button: "고치고 다시 시작",
            confirm_title: "다음 Windows 설정을 바꾸시겠습니까?",
            confirm_intro: "DSA는 아래에 적힌 것만 바꿉니다. 그런 다음 Windows가 관리자 승인을 요청하며, 바뀐 설정은 컴퓨터를 다시 시작하면 적용됩니다.",
            confirm_action: "바꾸기",
            feature_change: "Windows 기능 \"가상 머신 플랫폼\"을 켭니다(지금 꺼져 있습니다).",
            launch_change: "하이퍼바이저가 Windows와 함께 시작되도록, 실행 중인 Windows의 부팅 구성에서 hypervisorlaunchtype을 Auto로 바꿉니다(지금 Off입니다).",
            restart_title: "컴퓨터를 다시 시작하시겠습니까?",
            restart_question: "지금 컴퓨터를 다시 시작하시겠습니까? 먼저 다른 프로그램의 작업을 저장하십시오. 다시 시작하면 Android를 시작할 수 있습니다.",
            restart_now: "지금 다시 시작",
            restart_later: "나중에",
            changed: "설정을 바꿨습니다. 컴퓨터를 다시 시작하면 적용됩니다.",
            nothing: "바꿀 것이 없었습니다. 이 설정은 이미 켜져 있습니다. 켠 뒤 컴퓨터를 다시 시작하지 않았다면 다시 시작하십시오.",
            partly: "설정의 일부만 바꿨고 나머지는 바꾸지 못했습니다. 바꾼 설정은 컴퓨터를 다시 시작하면 적용되며, 나머지는 위의 안내대로 바꿔야 합니다. 자세한 내용은 DSA 로그 폴더의 virtualization-fix.log에 있습니다.",
            failed: "설정을 바꾸지 못했습니다. 위의 안내대로 바꾸십시오. 자세한 내용은 DSA 로그 폴더의 virtualization-fix.log에 있습니다.",
            not_administrator: "아무것도 바꾸지 않았습니다. 이 변경은 관리자 권한으로 실행해야 합니다.",
            unsupported: "아무것도 바꾸지 않았습니다. 이 컴퓨터의 시스템에는 DSA가 바꿀 수 있는 것이 없습니다.",
            declined: "아무것도 바꾸지 않았습니다. Windows에서 관리자 승인을 받지 못했습니다.",
        },
        UiLanguage::Japanese => FixWords {
            button: "修正して再起動",
            confirm_title: "次の Windows の設定を変更しますか?",
            confirm_intro: "DSA はここに挙げたものだけを変更します。その後 Windows が管理者の承認を求め、変更はコンピューターを再起動すると有効になります。",
            confirm_action: "変更",
            feature_change: "Windows の機能「仮想マシン プラットフォーム」をオンにします (現在はオフです)。",
            launch_change: "ハイパーバイザーが Windows と一緒に起動するように、実行中の Windows のブート構成で hypervisorlaunchtype を Auto にします (現在は Off です)。",
            restart_title: "コンピューターを再起動しますか?",
            restart_question: "今すぐコンピューターを再起動しますか? 先に他のプログラムの作業を保存してください。再起動すると Android を起動できます。",
            restart_now: "今すぐ再起動",
            restart_later: "後で",
            changed: "設定を変更しました。コンピューターを再起動すると有効になります。",
            nothing: "変更するものはありませんでした。これらの設定は既にオンです。オンにしてからコンピューターを再起動していない場合は、再起動してください。",
            partly: "一部の設定だけを変更し、残りは変更できませんでした。変更した設定はコンピューターを再起動すると有効になります。残りは上の手順どおりに変更してください。詳細は DSA のログ フォルダーの virtualization-fix.log にあります。",
            failed: "設定を変更できませんでした。上の手順どおりに変更してください。詳細は DSA のログ フォルダーの virtualization-fix.log にあります。",
            not_administrator: "何も変更していません。この変更は管理者として実行する必要があります。",
            unsupported: "何も変更していません。このコンピューターのシステムには、DSA が変更できるものはありません。",
            declined: "何も変更していません。Windows で管理者の承認が得られませんでした。",
        },
        UiLanguage::ChineseSimplified => FixWords {
            button: "修复并重启",
            confirm_title: "要更改以下 Windows 设置吗？",
            confirm_intro: "DSA 只更改这里列出的项目。随后 Windows 会请求管理员批准，更改在电脑重新启动后生效。",
            confirm_action: "更改",
            feature_change: "开启 Windows 功能“虚拟机平台”（当前已关闭）。",
            launch_change: "将正在运行的 Windows 的启动配置中的 hypervisorlaunchtype 设为 Auto（当前为 Off），让虚拟机监控程序随 Windows 一起启动。",
            restart_title: "要重新启动电脑吗？",
            restart_question: "现在重新启动电脑吗？请先保存其他程序中的工作。重新启动后即可启动 Android。",
            restart_now: "立即重新启动",
            restart_later: "稍后",
            changed: "设置已更改，将在电脑重新启动后生效。",
            nothing: "没有需要更改的内容：这些设置已经开启。如果开启后还没有重新启动电脑，请重新启动。",
            partly: "只更改了部分设置，其余设置无法更改。已更改的设置会在电脑重新启动后生效，其余设置请按上面的步骤更改。详细信息在 DSA 日志文件夹的 virtualization-fix.log 中。",
            failed: "无法更改设置。请按上面的步骤更改。详细信息在 DSA 日志文件夹的 virtualization-fix.log 中。",
            not_administrator: "未做任何更改：此更改必须以管理员身份运行。",
            unsupported: "未做任何更改：此电脑的系统中没有 DSA 可以为此更改的内容。",
            declined: "未做任何更改：Windows 未获得管理员批准。",
        },
        UiLanguage::ChineseTraditional => FixWords {
            button: "修正並重新啟動",
            confirm_title: "要變更以下 Windows 設定嗎？",
            confirm_intro: "DSA 只會變更這裡列出的項目。接著 Windows 會要求系統管理員核准，變更會在電腦重新啟動後生效。",
            confirm_action: "變更",
            feature_change: "開啟 Windows 功能「虛擬機器平台」（目前已關閉）。",
            launch_change: "將正在執行的 Windows 的開機設定中的 hypervisorlaunchtype 設為 Auto（目前為 Off），讓 Hypervisor 隨 Windows 一起啟動。",
            restart_title: "要重新啟動電腦嗎？",
            restart_question: "現在要重新啟動電腦嗎？請先儲存其他程式中的工作。重新啟動後即可啟動 Android。",
            restart_now: "立即重新啟動",
            restart_later: "稍後",
            changed: "設定已變更，會在電腦重新啟動後生效。",
            nothing: "沒有需要變更的項目：這些設定已經開啟。如果開啟後還沒有重新啟動電腦，請重新啟動。",
            partly: "只變更了部分設定，其餘設定無法變更。已變更的設定會在電腦重新啟動後生效，其餘設定請依照上面的步驟變更。詳細資訊在 DSA 記錄資料夾的 virtualization-fix.log 中。",
            failed: "無法變更設定。請依照上面的步驟變更。詳細資訊在 DSA 記錄資料夾的 virtualization-fix.log 中。",
            not_administrator: "未做任何變更：此變更必須以系統管理員身分執行。",
            unsupported: "未做任何變更：這台電腦的系統中沒有 DSA 可以為此變更的項目。",
            declined: "未做任何變更：Windows 未取得系統管理員核准。",
        },
        UiLanguage::Spanish => FixWords {
            button: "Corregir y reiniciar",
            confirm_title: "¿Cambiar esta configuración de Windows?",
            confirm_intro: "DSA cambia solo lo que se indica aquí. Después, Windows pide la aprobación de un administrador, y el cambio se aplica al reiniciar el equipo.",
            confirm_action: "Cambiar",
            feature_change: "Activar la característica de Windows \"Plataforma de máquina virtual\" (ahora está desactivada).",
            launch_change: "Establecer hypervisorlaunchtype en Auto en la configuración de arranque del Windows en ejecución (ahora es Off), para que el hipervisor se inicie con Windows.",
            restart_title: "¿Reiniciar el equipo?",
            restart_question: "¿Reiniciar el equipo ahora? Guarda antes tu trabajo en otros programas. Después del reinicio, Android podrá iniciarse.",
            restart_now: "Reiniciar ahora",
            restart_later: "Más tarde",
            changed: "Se cambió la configuración. Se aplicará al reiniciar el equipo.",
            nothing: "No había nada que cambiar: esta configuración ya está activada. Si no has reiniciado el equipo desde que se activó, reinícialo.",
            partly: "Solo se cambió parte de la configuración; el resto no se pudo cambiar. Lo que se cambió se aplicará al reiniciar el equipo, y el resto debe cambiarse como indican los pasos de arriba. Los detalles están en virtualization-fix.log, en la carpeta de registros de DSA.",
            failed: "No se pudo cambiar la configuración. Cámbiala como indican los pasos de arriba. Los detalles están en virtualization-fix.log, en la carpeta de registros de DSA.",
            not_administrator: "No se cambió nada: el cambio debe ejecutarse como administrador.",
            unsupported: "No se cambió nada: el sistema de este equipo no tiene nada que DSA pueda cambiar para esto.",
            declined: "No se cambió nada: Windows no obtuvo la aprobación de un administrador.",
        },
        UiLanguage::French => FixWords {
            button: "Corriger et redémarrer",
            confirm_title: "Modifier ces paramètres Windows ?",
            confirm_intro: "DSA ne modifie que ce qui est indiqué ici. Windows demande ensuite l'approbation d'un administrateur, et la modification s'applique au redémarrage de l'ordinateur.",
            confirm_action: "Modifier",
            feature_change: "Activer la fonctionnalité Windows « Plateforme de machine virtuelle » (elle est désactivée).",
            launch_change: "Mettre hypervisorlaunchtype à Auto dans la configuration de démarrage du Windows en cours d'exécution (il est à Off), pour que l'hyperviseur démarre avec Windows.",
            restart_title: "Redémarrer l'ordinateur ?",
            restart_question: "Redémarrer l'ordinateur maintenant ? Enregistrez d'abord votre travail dans les autres programmes. Après le redémarrage, Android pourra démarrer.",
            restart_now: "Redémarrer maintenant",
            restart_later: "Plus tard",
            changed: "Les paramètres ont été modifiés. Ils s'appliquent au redémarrage de l'ordinateur.",
            nothing: "Rien n'était à modifier : ces paramètres sont déjà activés. Si l'ordinateur n'a pas redémarré depuis leur activation, redémarrez-le.",
            partly: "Seule une partie des paramètres a été modifiée ; le reste n'a pas pu l'être. Ce qui a été modifié s'applique au redémarrage de l'ordinateur, et le reste doit être modifié comme l'indiquent les étapes ci-dessus. Les détails se trouvent dans virtualization-fix.log, dans le dossier des journaux de DSA.",
            failed: "Les paramètres n'ont pas pu être modifiés. Modifiez-les comme l'indiquent les étapes ci-dessus. Les détails se trouvent dans virtualization-fix.log, dans le dossier des journaux de DSA.",
            not_administrator: "Rien n'a été modifié : la modification doit s'exécuter en tant qu'administrateur.",
            unsupported: "Rien n'a été modifié : le système de cet ordinateur n'a rien que DSA puisse modifier pour cela.",
            declined: "Rien n'a été modifié : Windows n'a pas obtenu l'approbation d'un administrateur.",
        },
        UiLanguage::German => FixWords {
            button: "Beheben und neu starten",
            confirm_title: "Diese Windows-Einstellungen ändern?",
            confirm_intro: "DSA ändert nur, was hier aufgeführt ist. Danach fragt Windows nach der Zustimmung eines Administrators, und die Änderung wirkt nach einem Neustart des Computers.",
            confirm_action: "Ändern",
            feature_change: "Das Windows-Feature „VM-Plattform“ einschalten (es ist jetzt ausgeschaltet).",
            launch_change: "In der Startkonfiguration des laufenden Windows hypervisorlaunchtype auf Auto setzen (jetzt Off), damit der Hypervisor mit Windows startet.",
            restart_title: "Computer neu starten?",
            restart_question: "Den Computer jetzt neu starten? Speichern Sie zuerst Ihre Arbeit in anderen Programmen. Nach dem Neustart kann Android starten.",
            restart_now: "Jetzt neu starten",
            restart_later: "Später",
            changed: "Die Einstellungen wurden geändert. Sie wirken nach einem Neustart des Computers.",
            nothing: "Es gab nichts zu ändern: Diese Einstellungen sind bereits eingeschaltet. Wurde der Computer seit dem Einschalten nicht neu gestartet, starten Sie ihn neu.",
            partly: "Nur ein Teil der Einstellungen wurde geändert, der Rest ließ sich nicht ändern. Was geändert wurde, wirkt nach einem Neustart des Computers; den Rest ändern Sie wie in den Schritten oben beschrieben. Die Einzelheiten stehen in virtualization-fix.log im Protokollordner von DSA.",
            failed: "Die Einstellungen ließen sich nicht ändern. Ändern Sie sie wie in den Schritten oben beschrieben. Die Einzelheiten stehen in virtualization-fix.log im Protokollordner von DSA.",
            not_administrator: "Nichts wurde geändert: Die Änderung muss als Administrator ausgeführt werden.",
            unsupported: "Nichts wurde geändert: Das System dieses Computers hat nichts, was DSA dafür ändern kann.",
            declined: "Nichts wurde geändert: Windows hat keine Zustimmung eines Administrators erhalten.",
        },
        UiLanguage::PortugueseBrazil => FixWords {
            button: "Corrigir e reiniciar",
            confirm_title: "Alterar estas configurações do Windows?",
            confirm_intro: "O DSA altera somente o que está listado aqui. Em seguida, o Windows pede a aprovação de um administrador, e a alteração vale depois que o computador reiniciar.",
            confirm_action: "Alterar",
            feature_change: "Ativar o recurso do Windows \"Plataforma de Máquina Virtual\" (agora está desativado).",
            launch_change: "Definir hypervisorlaunchtype como Auto na configuração de inicialização do Windows em execução (agora é Off), para que o hipervisor inicie com o Windows.",
            restart_title: "Reiniciar o computador?",
            restart_question: "Reiniciar o computador agora? Salve antes seu trabalho em outros programas. Depois de reiniciar, o Android poderá iniciar.",
            restart_now: "Reiniciar agora",
            restart_later: "Mais tarde",
            changed: "As configurações foram alteradas. Elas valem depois que o computador reiniciar.",
            nothing: "Não havia nada a alterar: essas configurações já estão ativadas. Se o computador não reiniciou desde que elas foram ativadas, reinicie-o.",
            partly: "Só parte das configurações foi alterada; o restante não pôde ser alterado. O que foi alterado vale depois que o computador reiniciar, e o restante deve ser alterado como dizem as etapas acima. Os detalhes estão em virtualization-fix.log, na pasta de logs do DSA.",
            failed: "Não foi possível alterar as configurações. Altere-as como dizem as etapas acima. Os detalhes estão em virtualization-fix.log, na pasta de logs do DSA.",
            not_administrator: "Nada foi alterado: a alteração precisa ser executada como administrador.",
            unsupported: "Nada foi alterado: o sistema deste computador não tem nada que o DSA possa alterar para isso.",
            declined: "Nada foi alterado: o Windows não obteve a aprovação de um administrador.",
        },
        UiLanguage::Russian => FixWords {
            button: "Исправить и перезагрузить",
            confirm_title: "Изменить эти параметры Windows?",
            confirm_intro: "DSA изменит только то, что указано здесь. Затем Windows запросит подтверждение администратора, а изменения вступят в силу после перезагрузки компьютера.",
            confirm_action: "Изменить",
            feature_change: "Включить компонент Windows «Платформа виртуальной машины» (сейчас он выключен).",
            launch_change: "Установить hypervisorlaunchtype в Auto в конфигурации загрузки запущенной Windows (сейчас Off), чтобы гипервизор запускался вместе с Windows.",
            restart_title: "Перезагрузить компьютер?",
            restart_question: "Перезагрузить компьютер сейчас? Сначала сохраните работу в других программах. После перезагрузки Android сможет запуститься.",
            restart_now: "Перезагрузить сейчас",
            restart_later: "Позже",
            changed: "Параметры изменены. Они вступят в силу после перезагрузки компьютера.",
            nothing: "Менять было нечего: эти параметры уже включены. Если компьютер не перезагружался после их включения, перезагрузите его.",
            partly: "Изменена только часть параметров, остальные изменить не удалось. Изменённое вступит в силу после перезагрузки компьютера, а остальное нужно изменить, как сказано в шагах выше. Подробности в файле virtualization-fix.log в папке журналов DSA.",
            failed: "Не удалось изменить параметры. Измените их, как сказано в шагах выше. Подробности в файле virtualization-fix.log в папке журналов DSA.",
            not_administrator: "Ничего не изменено: изменение нужно запускать от имени администратора.",
            unsupported: "Ничего не изменено: в системе этого компьютера нет ничего, что DSA может для этого изменить.",
            declined: "Ничего не изменено: Windows не получила подтверждения администратора.",
        },
        UiLanguage::Italian => FixWords {
            button: "Correggi e riavvia",
            confirm_title: "Modificare queste impostazioni di Windows?",
            confirm_intro: "DSA modifica solo ciò che è elencato qui. Poi Windows chiede l'approvazione di un amministratore, e la modifica ha effetto al riavvio del computer.",
            confirm_action: "Modifica",
            feature_change: "Attivare la funzionalità di Windows \"Piattaforma macchina virtuale\" (ora è disattivata).",
            launch_change: "Impostare hypervisorlaunchtype su Auto nella configurazione di avvio del Windows in esecuzione (ora è Off), così l'hypervisor si avvia con Windows.",
            restart_title: "Riavviare il computer?",
            restart_question: "Riavviare il computer adesso? Prima salva il lavoro negli altri programmi. Dopo il riavvio, Android potrà avviarsi.",
            restart_now: "Riavvia ora",
            restart_later: "Più tardi",
            changed: "Le impostazioni sono state modificate. Hanno effetto al riavvio del computer.",
            nothing: "Non c'era niente da modificare: queste impostazioni sono già attive. Se il computer non è stato riavviato da quando sono state attivate, riavvialo.",
            partly: "Solo una parte delle impostazioni è stata modificata; il resto non si è potuto modificare. Ciò che è stato modificato ha effetto al riavvio del computer, e il resto va modificato come indicano i passaggi sopra. I dettagli sono in virtualization-fix.log, nella cartella dei log di DSA.",
            failed: "Non è stato possibile modificare le impostazioni. Modificale come indicano i passaggi sopra. I dettagli sono in virtualization-fix.log, nella cartella dei log di DSA.",
            not_administrator: "Non è stato modificato nulla: la modifica deve essere eseguita come amministratore.",
            unsupported: "Non è stato modificato nulla: il sistema di questo computer non ha nulla che DSA possa modificare per questo.",
            declined: "Non è stato modificato nulla: Windows non ha ottenuto l'approvazione di un amministratore.",
        },
        UiLanguage::Vietnamese => FixWords {
            button: "Sửa và khởi động lại",
            confirm_title: "Thay đổi các cài đặt Windows này?",
            confirm_intro: "DSA chỉ thay đổi những gì được liệt kê ở đây. Sau đó Windows sẽ yêu cầu quản trị viên chấp thuận, và thay đổi có hiệu lực khi máy tính khởi động lại.",
            confirm_action: "Thay đổi",
            feature_change: "Bật tính năng Windows \"Nền tảng Máy ảo\" (hiện đang tắt).",
            launch_change: "Đặt hypervisorlaunchtype thành Auto trong cấu hình khởi động của Windows đang chạy (hiện là Off), để hypervisor khởi chạy cùng Windows.",
            restart_title: "Khởi động lại máy tính?",
            restart_question: "Khởi động lại máy tính ngay bây giờ? Hãy lưu công việc trong các chương trình khác trước. Sau khi khởi động lại, Android có thể khởi chạy.",
            restart_now: "Khởi động lại ngay",
            restart_later: "Để sau",
            changed: "Đã thay đổi cài đặt. Cài đặt có hiệu lực khi máy tính khởi động lại.",
            nothing: "Không có gì cần thay đổi: các cài đặt này đã bật. Nếu máy tính chưa khởi động lại kể từ khi bật, hãy khởi động lại.",
            partly: "Chỉ thay đổi được một phần cài đặt; phần còn lại không thay đổi được. Phần đã thay đổi có hiệu lực khi máy tính khởi động lại, còn phần còn lại cần thay đổi theo các bước ở trên. Chi tiết có trong virtualization-fix.log ở thư mục nhật ký của DSA.",
            failed: "Không thể thay đổi cài đặt. Hãy thay đổi theo các bước ở trên. Chi tiết có trong virtualization-fix.log ở thư mục nhật ký của DSA.",
            not_administrator: "Không có gì được thay đổi: thay đổi này phải chạy với quyền quản trị.",
            unsupported: "Không có gì được thay đổi: hệ thống của máy tính này không có gì DSA có thể thay đổi cho việc này.",
            declined: "Không có gì được thay đổi: Windows không nhận được sự chấp thuận của quản trị viên.",
        },
        UiLanguage::Indonesian => FixWords {
            button: "Perbaiki dan mulai ulang",
            confirm_title: "Ubah pengaturan Windows ini?",
            confirm_intro: "DSA hanya mengubah yang tercantum di sini. Lalu Windows meminta persetujuan administrator, dan perubahan berlaku saat komputer dimulai ulang.",
            confirm_action: "Ubah",
            feature_change: "Aktifkan fitur Windows \"Platform Mesin Virtual\" (saat ini mati).",
            launch_change: "Setel hypervisorlaunchtype ke Auto di konfigurasi boot Windows yang sedang berjalan (saat ini Off), agar hypervisor berjalan bersama Windows.",
            restart_title: "Mulai ulang komputer?",
            restart_question: "Mulai ulang komputer sekarang? Simpan dulu pekerjaan Anda di program lain. Setelah dimulai ulang, Android dapat berjalan.",
            restart_now: "Mulai ulang sekarang",
            restart_later: "Nanti",
            changed: "Pengaturan telah diubah. Pengaturan berlaku saat komputer dimulai ulang.",
            nothing: "Tidak ada yang perlu diubah: pengaturan ini sudah aktif. Jika komputer belum dimulai ulang sejak pengaturan diaktifkan, mulai ulang komputer.",
            partly: "Hanya sebagian pengaturan yang diubah; sisanya tidak dapat diubah. Yang telah diubah berlaku saat komputer dimulai ulang, dan sisanya harus diubah sesuai langkah di atas. Detailnya ada di virtualization-fix.log dalam folder log DSA.",
            failed: "Pengaturan tidak dapat diubah. Ubah sesuai langkah di atas. Detailnya ada di virtualization-fix.log dalam folder log DSA.",
            not_administrator: "Tidak ada yang diubah: perubahan ini harus dijalankan sebagai administrator.",
            unsupported: "Tidak ada yang diubah: sistem komputer ini tidak memiliki apa pun yang dapat diubah DSA untuk hal ini.",
            declined: "Tidak ada yang diubah: Windows tidak mendapat persetujuan administrator.",
        },
        UiLanguage::Turkish => FixWords {
            button: "Düzelt ve yeniden başlat",
            confirm_title: "Bu Windows ayarları değiştirilsin mi?",
            confirm_intro: "DSA yalnızca burada listelenenleri değiştirir. Ardından Windows bir yöneticinin onayını ister ve değişiklik bilgisayar yeniden başlatıldığında geçerli olur.",
            confirm_action: "Değiştir",
            feature_change: "\"Sanal Makine Platformu\" Windows özelliği açılır (şu anda kapalı).",
            launch_change: "Hipervizörün Windows ile başlaması için çalışan Windows'un önyükleme yapılandırmasında hypervisorlaunchtype Auto yapılır (şu anda Off).",
            restart_title: "Bilgisayar yeniden başlatılsın mı?",
            restart_question: "Bilgisayar şimdi yeniden başlatılsın mı? Önce diğer programlardaki çalışmanızı kaydedin. Yeniden başlattıktan sonra Android başlayabilir.",
            restart_now: "Şimdi yeniden başlat",
            restart_later: "Daha sonra",
            changed: "Ayarlar değiştirildi. Bilgisayar yeniden başlatıldığında geçerli olur.",
            nothing: "Değiştirilecek bir şey yoktu: bu ayarlar zaten açık. Açıldıklarından beri bilgisayar yeniden başlatılmadıysa yeniden başlatın.",
            partly: "Ayarların yalnızca bir kısmı değiştirildi, geri kalanı değiştirilemedi. Değiştirilenler bilgisayar yeniden başlatıldığında geçerli olur; geri kalanı yukarıdaki adımlarda anlatıldığı gibi değiştirilmelidir. Ayrıntılar DSA'nın günlük klasöründeki virtualization-fix.log dosyasındadır.",
            failed: "Ayarlar değiştirilemedi. Yukarıdaki adımlarda anlatıldığı gibi değiştirin. Ayrıntılar DSA'nın günlük klasöründeki virtualization-fix.log dosyasındadır.",
            not_administrator: "Hiçbir şey değiştirilmedi: değişikliğin yönetici olarak çalıştırılması gerekir.",
            unsupported: "Hiçbir şey değiştirilmedi: bu bilgisayarın sisteminde DSA'nın bunun için değiştirebileceği bir şey yok.",
            declined: "Hiçbir şey değiştirilmedi: Windows bir yöneticinin onayını alamadı.",
        },
    }
}

/// The button's label, in `lang`.
pub fn button_text(lang: UiLanguage) -> &'static str {
    fix_words(lang).button
}

/// What changes for `cause`, in `lang`; `None` for a cause software cannot change.
pub fn change_text(lang: UiLanguage, cause: VirtualizationCause) -> Option<&'static str> {
    let words = fix_words(lang);
    match cause {
        VirtualizationCause::FirmwareOff => None,
        VirtualizationCause::PlatformFeatureOff => Some(words.feature_change),
        VirtualizationCause::HypervisorLaunchOff => Some(words.launch_change),
    }
}

/// The question's text, in `lang`: that only what is listed changes, then each change for
/// `causes` that software can change, one per line, in the order the user fixes them.
pub fn confirm_text(lang: UiLanguage, causes: &[VirtualizationCause]) -> String {
    let mut text = fix_words(lang).confirm_intro.to_string();
    for cause in ordered_fixable(causes) {
        if let Some(change) = change_text(lang, cause) {
            text.push_str("\n\u{2022} ");
            text.push_str(change);
        }
    }
    text
}

/// What the user is told after the helper's run ended with `outcome`, in `lang`.
pub fn outcome_text(lang: UiLanguage, outcome: FixOutcome) -> &'static str {
    let words = fix_words(lang);
    match outcome {
        FixOutcome::Changed => words.changed,
        FixOutcome::NothingToChange => words.nothing,
        FixOutcome::PartlyChanged => words.partly,
        FixOutcome::Failed => words.failed,
        FixOutcome::NotAdministrator => words.not_administrator,
        FixOutcome::Unsupported => words.unsupported,
    }
}

/// What the user is told when the administrator's approval was not given, in `lang`.
pub fn declined_text(lang: UiLanguage) -> &'static str {
    fix_words(lang).declined
}

/// Everything a settings app needs for [Fix and restart] in one language: which causes it
/// changes, the helper's arguments, and every text it shows on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixPlan {
    /// The causes it changes, in the order the user fixes them; empty when none can be.
    pub causes: Vec<VirtualizationCause>,
    /// The helper's arguments ([`fix_arguments`]); `None` when nothing can be changed.
    pub arguments: Option<Vec<String>>,
    pub button: &'static str,
    pub confirm_title: &'static str,
    /// The question's text ([`confirm_text`]).
    pub confirm_text: String,
    pub confirm_action: &'static str,
    pub restart_title: &'static str,
    pub restart_question: &'static str,
    pub restart_now: &'static str,
    pub restart_later: &'static str,
    /// Each outcome with its text.
    pub outcomes: Vec<(FixOutcome, &'static str)>,
    pub declined: &'static str,
}

/// [Fix and restart] for `causes` (as a status names them) in `lang`. Only the causes software
/// can change are kept.
pub fn plan(lang: UiLanguage, causes: &[VirtualizationCause]) -> FixPlan {
    let words = fix_words(lang);
    FixPlan {
        causes: ordered_fixable(causes),
        arguments: fix_arguments(causes),
        button: words.button,
        confirm_title: words.confirm_title,
        confirm_text: confirm_text(lang, causes),
        confirm_action: words.confirm_action,
        restart_title: words.restart_title,
        restart_question: words.restart_question,
        restart_now: words.restart_now,
        restart_later: words.restart_later,
        outcomes: FixOutcome::ALL
            .into_iter()
            .map(|outcome| (outcome, outcome_text(lang, outcome)))
            .collect(),
        declined: words.declined,
    }
}

/// Every text of [Fix and restart] in `lang` with what it is, for tests that check each
/// language.
pub fn all_texts(lang: UiLanguage) -> Vec<(&'static str, &'static str)> {
    let words = fix_words(lang);
    vec![
        ("button", words.button),
        ("confirm_title", words.confirm_title),
        ("confirm_intro", words.confirm_intro),
        ("confirm_action", words.confirm_action),
        ("feature_change", words.feature_change),
        ("launch_change", words.launch_change),
        ("restart_title", words.restart_title),
        ("restart_question", words.restart_question),
        ("restart_now", words.restart_now),
        ("restart_later", words.restart_later),
        ("changed", words.changed),
        ("nothing", words.nothing),
        ("partly", words.partly),
        ("failed", words.failed),
        ("not_administrator", words.not_administrator),
        ("unsupported", words.unsupported),
        ("declined", words.declined),
    ]
}
