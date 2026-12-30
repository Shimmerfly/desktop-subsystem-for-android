//! The names, version information and icons every DSA program carries, as resources.
//!
//! The desktop names a program by its version information (`FileDescription`) and shows the
//! first icon group in it. Task Manager and the taskbar take both from the executable, so
//! every DSA program carries them: the service, the window manager, the graphics renderer,
//! Android's kernel and the host process of each of Android's processes, the `dsa` command and
//! the app window host. Each app's own programs show the app's name and icon instead, from a file of
//! resources beside them ([`mui`]; see `dsa_host_windows::app_programs`).
//!
//! What such resources are made of is the core's ([`dsx_exe_resources`]), and all of it can be
//! named from here too. This holds what is DSA's: [`names`] has every name the desktop shows, in one
//! place, in the languages of [`languages`], and [`shell`] the words of the desktop's menus.

pub use dsx_exe_resources::*;

pub mod names {
    //! What the desktop calls each DSA program. Renaming one is a change here alone.

    use super::languages::COUNT;

    /// The product every DSA program belongs to, as version resources name it. In English,
    /// a program's name that says "for Android" carries the trademark sign.
    pub const PRODUCT: &str = "Desktop Subsystem for Android\u{2122}";
    /// Who publishes it.
    pub const COMPANY: &str = "ThisIsThePy";
    /// The service (`dsa-hostd.exe`), as Task Manager lists it.
    pub const SERVICE: &str = "Desktop Subsystem for Android\u{2122} Service";
    /// The window manager (`dsa-wm.exe`), as Task Manager lists it.
    pub const WINDOW_MANAGER: &str = "DSA Window Manager";
    /// The window manager's name in every language, in [`super::languages::TAGS`]' order.
    /// Android is never the first word of a name, so a language that would put "for Android"
    /// first puts it after the name.
    pub const WINDOW_MANAGER_NAMES: [&str; COUNT] = [
        WINDOW_MANAGER,
        "Android용 창 관리자",
        "ウィンドウ マネージャー (Android 用)",
        "适用于 Android 的窗口管理器",
        "適用於 Android 的視窗管理員",
        "Administrador de ventanas para Android",
        "Gestionnaire de fenêtres pour Android",
        "Fenster-Manager für Android",
        "Gerenciador de janelas para Android",
        "Диспетчер окон для Android",
        "Gestore finestre per Android",
        "Trình quản lý cửa sổ cho Android",
        "Pengelola jendela untuk Android",
        "Pencere yöneticisi (Android için)",
    ];
    /// The graphics renderer (`dsa-gfx.exe`), which the window manager starts.
    pub const RENDERER: &str = "Graphics renderer for Android\u{2122}";
    /// The graphics renderer's name in every language, in [`super::languages::TAGS`]' order.
    pub const RENDERER_NAMES: [&str; COUNT] = [
        RENDERER,
        "Android용 그래픽 렌더러",
        "グラフィックス レンダラー (Android 用)",
        "适用于 Android 的图形渲染器",
        "適用於 Android 的圖形轉譯器",
        "Representador de gráficos para Android",
        "Moteur de rendu graphique pour Android",
        "Grafikrenderer für Android",
        "Renderizador gráfico para Android",
        "Графический отрисовщик для Android",
        "Renderer grafico per Android",
        "Trình kết xuất đồ họa cho Android",
        "Perender grafis untuk Android",
        "Grafik işleyici (Android için)",
    ];
    /// The kernel's process (`dsa-kernel.exe`), which runs Android's kernel as a program of
    /// this computer.
    pub const KERNEL: &str = "Kernel for Android\u{2122}";
    /// Its name in every language, in [`super::languages::TAGS`]' order.
    pub const KERNEL_NAMES: [&str; COUNT] = [
        KERNEL,
        "Android용 커널",
        "カーネル (Android 用)",
        "适用于 Android 的内核",
        "適用於 Android 的核心",
        "Kernel para Android",
        "Noyau pour Android",
        "Kernel für Android",
        "Kernel para Android",
        "Ядро для Android",
        "Kernel per Android",
        "Nhân cho Android",
        "Kernel untuk Android",
        "Çekirdek (Android için)",
    ];
    /// The host process of each of Android's processes (`dsa-process.exe`), which the kernel's
    /// process starts.
    pub const PROCESS: &str = "Process host for Android\u{2122}";
    /// Its name in every language, in [`super::languages::TAGS`]' order.
    pub const PROCESS_NAMES: [&str; COUNT] = [
        PROCESS,
        "Android용 프로세스 호스트",
        "プロセス ホスト (Android 用)",
        "适用于 Android 的进程主机",
        "適用於 Android 的處理程序主機",
        "Host de procesos para Android",
        "Hôte de processus pour Android",
        "Prozesshost für Android",
        "Host de processos para Android",
        "Узел процессов для Android",
        "Host dei processi per Android",
        "Máy chủ tiến trình cho Android",
        "Host proses untuk Android",
        "İşlem ana bilgisayarı (Android için)",
    ];
    /// DSA's notification area icon (`dsa-tray.exe`), which offers [Stop all] and [Start].
    pub const TRAY: &str = "DSA notification area icon";
    /// Its name in every language, in [`super::languages::TAGS`]' order.
    pub const TRAY_NAMES: [&str; COUNT] = [
        TRAY,
        "DSA 알림 영역 아이콘",
        "DSA 通知領域アイコン",
        "DSA 通知区域图标",
        "DSA 通知區域圖示",
        "Icono del área de notificación de DSA",
        "Icône de la zone de notification de DSA",
        "DSA-Symbol im Infobereich",
        "Ícone da área de notificação do DSA",
        "Значок DSA в области уведомлений",
        "Icona di DSA nell'area di notifica",
        "Biểu tượng DSA trong vùng thông báo",
        "Ikon DSA di area pemberitahuan",
        "DSA bildirim alanı simgesi",
    ];
    /// What Windows starts before one of Android's processes is ended from outside (`dsa-notice.exe`).
    pub const NOTICE: &str = "App closing notice for Android\u{2122}";
    /// Its name in every language, in [`super::languages::TAGS`]' order.
    pub const NOTICE_NAMES: [&str; COUNT] = [
        NOTICE,
        "Android용 앱 종료 알림",
        "アプリ終了通知 (Android 用)",
        "适用于 Android 的应用关闭通知",
        "適用於 Android 的應用程式關閉通知",
        "Aviso de cierre de aplicaciones para Android",
        "Avis de fermeture d'applications pour Android",
        "App-Schließmeldung für Android",
        "Aviso de encerramento de apps para Android",
        "Уведомление о закрытии приложений для Android",
        "Avviso di chiusura app per Android",
        "Thông báo đóng ứng dụng cho Android",
        "Pemberitahuan penutupan aplikasi untuk Android",
        "Uygulama kapanış bildirimi (Android için)",
    ];
    /// The command line tool (`dsa.exe`).
    pub const CLI: &str = "Desktop Subsystem for Android\u{2122} command line";
    /// The app window host as installed (`dsa-app-window.exe`). Each app's copy carries the
    /// app's own name instead.
    pub const APP_WINDOW: &str = "DSA app window";
    /// What an app's window and processes are children of, as installed (`dsa-app.exe`). Each app's
    /// carries the app's own name instead.
    pub const APP_GROUP: &str = "DSA app group";
}

pub mod shell {
    //! The words Explorer, the Start menu and the Services console show for DSA, in every
    //! language they are translated into. They are a string table in the installed
    //! `dsa-app-window.exe`, and the installer points at them as indirect strings
    //! (`@<file>,-<id>`), so Windows shows each user the words in that user's display
    //! language. Product names (DSA Files, DSA Settings) are not translated; the verbs are.

    /// "Open in an Android app", the context menu entry of every file.
    pub const OPEN_IN_ANDROID_APP: u16 = 101;
    /// "Share with an Android app", the context menu entry of every file.
    pub const SHARE_WITH_ANDROID_APP: u16 = 102;
    /// The description of the "DSA Settings" Start menu shortcut.
    pub const SETTINGS_SHORTCUT_DESCRIPTION: u16 = 104;
    /// "Install in Android", the open verb of an `.apk` file.
    pub const INSTALL_IN_ANDROID: u16 = 105;
    /// The kind of file an `.apk` file is, as Explorer's Type column shows it.
    pub const APK_FILE_TYPE: u16 = 106;
    /// The name of the entry in Explorer's navigation pane. Android is a trademark and is
    /// never transliterated, so it reads the same in every language.
    pub const NAVIGATION_NAME: u16 = 107;
    /// The tooltip of the entry in Explorer's navigation pane.
    pub const NAVIGATION_TIP: u16 = 108;
    /// The description of the DSA service, as the Services console shows it.
    pub const SERVICE_DESCRIPTION: u16 = 109;
    /// The APK Installer's name, as Open with and the taskbar show it.
    pub const APK_INSTALLER_NAME: u16 = 110;
    /// The kind of file a split-APK bundle (`.xapk`, `.apks`, `.apkm`) is, as Explorer's Type
    /// column shows it.
    pub const APK_BUNDLE_FILE_TYPE: u16 = 111;
    /// The description of the firewall's rules for Android apps, as Windows Defender Firewall
    /// shows it.
    pub const FIREWALL_RULE_DESCRIPTION: u16 = 112;

    /// Every string, as its ID and its words in every language, in
    /// [`super::languages::TAGS`]' order (English first).
    pub const STRINGS: &[(u16, [&str; super::languages::COUNT])] = &[
        (
            OPEN_IN_ANDROID_APP,
            [
                "Open in an Android app",
                "Android 앱에서 열기",
                "Android アプリで開く",
                "在 Android 应用中打开",
                "在 Android 應用程式中開啟",
                "Abrir en una aplicación de Android",
                "Ouvrir dans une application Android",
                "In einer Android-App öffnen",
                "Abrir em um app Android",
                "Открыть в приложении Android",
                "Apri in un'app Android",
                "Mở trong ứng dụng Android",
                "Buka di aplikasi Android",
                "Bir Android uygulamasında aç",
            ],
        ),
        (
            SHARE_WITH_ANDROID_APP,
            [
                "Share with an Android app",
                "Android 앱으로 공유",
                "Android アプリで共有",
                "使用 Android 应用共享",
                "使用 Android 應用程式分享",
                "Compartir con una aplicación de Android",
                "Partager avec une application Android",
                "Mit einer Android-App teilen",
                "Compartilhar com um app Android",
                "Поделиться с приложением Android",
                "Condividi con un'app Android",
                "Chia sẻ với ứng dụng Android",
                "Bagikan dengan aplikasi Android",
                "Bir Android uygulamasıyla paylaş",
            ],
        ),
        (
            SETTINGS_SHORTCUT_DESCRIPTION,
            [
                "Settings and state of Desktop Subsystem for Android",
                "Desktop Subsystem for Android의 설정과 상태",
                "Desktop Subsystem for Android の設定と状態",
                "Desktop Subsystem for Android 的设置和状态",
                "Desktop Subsystem for Android 的設定與狀態",
                "Configuración y estado de Desktop Subsystem for Android",
                "Paramètres et état de Desktop Subsystem for Android",
                "Einstellungen und Status von Desktop Subsystem for Android",
                "Configurações e estado do Desktop Subsystem for Android",
                "Параметры и состояние Desktop Subsystem for Android",
                "Impostazioni e stato di Desktop Subsystem for Android",
                "Cài đặt và trạng thái của Desktop Subsystem for Android",
                "Pengaturan dan status Desktop Subsystem for Android",
                "Desktop Subsystem for Android ayarları ve durumu",
            ],
        ),
        (
            INSTALL_IN_ANDROID,
            [
                "Install in Android",
                "Android에 설치",
                "Android にインストール",
                "安装到 Android",
                "安裝到 Android",
                "Instalar en Android",
                "Installer dans Android",
                "In Android installieren",
                "Instalar no Android",
                "Установить в Android",
                "Installa in Android",
                "Cài đặt vào Android",
                "Instal di Android",
                "Android'e yükle",
            ],
        ),
        (
            APK_FILE_TYPE,
            [
                "APK app package",
                "APK 앱 패키지",
                "APK アプリ パッケージ",
                "APK 应用包",
                "APK 應用程式套件",
                "Paquete de aplicación APK",
                "Package d'application APK",
                "APK-App-Paket",
                "Pacote de app APK",
                "Пакет приложения APK",
                "Pacchetto app APK",
                "Gói ứng dụng APK",
                "Paket aplikasi APK",
                "APK uygulama paketi",
            ],
        ),
        (NAVIGATION_NAME, ["Android"; super::languages::COUNT]),
        (
            NAVIGATION_TIP,
            [
                "The shared storage of your Android",
                "내 Android의 공유 저장소",
                "お使いの Android の共有ストレージ",
                "你的 Android 的共享存储",
                "您的 Android 的共用儲存空間",
                "El almacenamiento compartido de su Android",
                "Le stockage partagé de votre Android",
                "Der gemeinsame Speicher Ihres Android",
                "O armazenamento compartilhado do seu Android",
                "Общее хранилище вашего Android",
                "Lo spazio di archiviazione condiviso del tuo Android",
                "Bộ nhớ dùng chung của Android của bạn",
                "Penyimpanan bersama Android Anda",
                "Android'inizin paylaşılan depolama alanı",
            ],
        ),
        (
            SERVICE_DESCRIPTION,
            [
                "Runs each user's Android in its own virtual machine and answers the dsa command and the desktop apps.",
                "사용자마다 Android를 자체 가상 머신에서 실행하고, dsa 명령과 데스크톱 앱의 요청에 응답합니다.",
                "ユーザーごとに Android を専用の仮想マシンで実行し、dsa コマンドとデスクトップ アプリの要求に応答します。",
                "在各自的虚拟机中运行每个用户的 Android，并响应 dsa 命令和桌面应用的请求。",
                "在各自的虛擬機器中執行每位使用者的 Android，並回應 dsa 命令和桌面應用程式的要求。",
                "Ejecuta el Android de cada usuario en su propia máquina virtual y responde al comando dsa y a las aplicaciones de escritorio.",
                "Exécute l'Android de chaque utilisateur dans sa propre machine virtuelle et répond à la commande dsa et aux applications de bureau.",
                "Führt das Android jedes Benutzers in einem eigenen virtuellen Computer aus und beantwortet den Befehl dsa und die Desktop-Apps.",
                "Executa o Android de cada usuário em sua própria máquina virtual e responde ao comando dsa e aos apps da área de trabalho.",
                "Запускает Android каждого пользователя в отдельной виртуальной машине и отвечает на команду dsa и запросы классических приложений.",
                "Esegue l'Android di ogni utente nella propria macchina virtuale e risponde al comando dsa e alle app desktop.",
                "Chạy Android của từng người dùng trong máy ảo riêng và phản hồi lệnh dsa cùng các ứng dụng máy tính.",
                "Menjalankan Android setiap pengguna di mesin virtualnya sendiri dan menjawab perintah dsa serta aplikasi desktop.",
                "Her kullanıcının Android'ini kendi sanal makinesinde çalıştırır ve dsa komutuna ve masaüstü uygulamalarına yanıt verir.",
            ],
        ),
        (
            APK_INSTALLER_NAME,
            [
                "APK Installer",
                "APK 설치 관리자",
                "APK インストーラー",
                "APK 安装程序",
                "APK 安裝程式",
                "Instalador de APK",
                "Programme d'installation d'APK",
                "APK-Installationsprogramm",
                "Instalador de APK",
                "Установщик APK",
                "Programma di installazione APK",
                "Trình cài đặt APK",
                "Penginstal APK",
                "APK Yükleyici",
            ],
        ),
        (
            APK_BUNDLE_FILE_TYPE,
            [
                "Split APK bundle",
                "분할 APK 묶음",
                "分割 APK バンドル",
                "拆分 APK 包",
                "分割 APK 套件組合",
                "Paquete de APK dividido",
                "Ensemble d'APK fractionnés",
                "Geteiltes APK-Bundle",
                "Pacote de APK dividido",
                "Разделенный пакет APK",
                "Bundle APK suddiviso",
                "Gói APK tách",
                "Bundel APK terpisah",
                "Bölünmüş APK paketi",
            ],
        ),
        (
            FIREWALL_RULE_DESCRIPTION,
            [
                "Decides whether Android apps can receive connections from other devices on this kind of network. You can change this rule, and an update keeps your change.",
                "Android 앱이 이 종류의 네트워크에 있는 다른 기기의 연결을 받을 수 있는지 정합니다. 이 규칙은 바꿀 수 있고, 업데이트해도 바꾼 내용이 유지됩니다.",
                "Android アプリがこの種類のネットワーク上の他のデバイスからの接続を受けられるかどうかを決めます。この規則は変更でき、更新後も変更は保持されます。",
                "决定 Android 应用能否接收来自此类网络中其他设备的连接。您可以更改此规则，更新后仍会保留您的更改。",
                "決定 Android 應用程式能否接收來自此類網路中其他裝置的連線。您可以變更此規則，更新後仍會保留您的變更。",
                "Decide si las aplicaciones de Android pueden recibir conexiones de otros dispositivos en este tipo de red. Puede cambiar esta regla y las actualizaciones conservan el cambio.",
                "Détermine si les applications Android peuvent recevoir des connexions d'autres appareils sur ce type de réseau. Vous pouvez modifier cette règle, et les mises à jour conservent votre modification.",
                "Legt fest, ob Android-Apps Verbindungen von anderen Geräten in dieser Art von Netzwerk annehmen können. Sie können diese Regel ändern, und Updates behalten Ihre Änderung bei.",
                "Decide se os apps Android podem receber conexões de outros dispositivos neste tipo de rede. Você pode alterar esta regra, e as atualizações mantêm a alteração.",
                "Определяет, могут ли приложения Android принимать подключения от других устройств в сети этого типа. Это правило можно изменить, и обновления сохранят изменение.",
                "Decide se le app Android possono ricevere connessioni da altri dispositivi in questo tipo di rete. È possibile modificare questa regola e gli aggiornamenti mantengono la modifica.",
                "Quyết định ứng dụng Android có thể nhận kết nối từ các thiết bị khác trên loại mạng này hay không. Bạn có thể thay đổi quy tắc này và bản cập nhật sẽ giữ nguyên thay đổi.",
                "Menentukan apakah aplikasi Android dapat menerima koneksi dari perangkat lain di jenis jaringan ini. Anda dapat mengubah aturan ini, dan pembaruan mempertahankan perubahan Anda.",
                "Android uygulamalarının bu tür ağdaki diğer cihazlardan bağlantı alıp alamayacağını belirler. Bu kuralı değiştirebilirsiniz; güncellemeler değişikliğinizi korur.",
            ],
        ),
    ];

    /// The English string `id`, which the installer also writes as the plain fallback.
    pub fn english(id: u16) -> Option<&'static str> {
        in_language(id, 0)
    }

    /// The string `id` in the language at `language` in [`super::languages::TAGS`].
    pub fn in_language(id: u16, language: usize) -> Option<&'static str> {
        STRINGS
            .iter()
            .find(|s| s.0 == id)
            .and_then(|s| s.1.get(language).copied())
    }
}

/// The `RT_RCDATA` ID of the app's icon as the guest drew it, a PNG larger than the 256 pixel
/// icon image, in an app's window program. The window's splash is drawn from it, so the icon
/// is scaled down to its size on a monitor of any scale up to 320% rather than up from 256.
pub const SPLASH_ICON_ID: u16 = 1;

/// The `RT_RCDATA` ID of the icon a window's title bar shows, a PNG, in an app's window
/// program: an adaptive icon's foreground layer alone, without its background plate. An app
/// whose icon is not adaptive has none, and its title bar shows the program's icon.
pub const CAPTION_ICON_ID: u16 = 2;

/// The ID of the second icon group the installed window host carries: the icon of Android's
/// entry in Explorer's navigation pane (DSA Files), which the entry names as
/// `dsa-app-window.exe,-3`. It was 2 while the icon carried a Files badge; Explorer caches
/// an icon by file and index, so a new index makes an upgrade show the new drawing.
pub const FILES_ICON_GROUP_ID: u16 = 3;
/// The `RT_ICON` ID of the Files icon's first image, clear of the program icon's images.
pub const FILES_ICON_FIRST_IMAGE_ID: u16 = 101;

/// The same of `dsa-app-window.exe`, the program of its windows: the drawings of the splash and
/// the title bar too, of which the program has none.
pub const WINDOW_BY_APP: [u16; 4] = [3, 10, 14, 16];
pub const WINDOW_KEPT: [u16; 4] = [3, 6, 14, 16];

/// The string tables of the words in [`shell`]: one in every language, under each of its
/// Windows language IDs ([`languages::LANGIDS`]).
pub fn shell_string_tables() -> Vec<Resource> {
    let mut tables = Vec::new();
    for (language, ids) in languages::LANGIDS.iter().enumerate() {
        let strings: Vec<(u16, &str)> = shell::STRINGS
            .iter()
            .map(|(id, words)| (*id, words[language]))
            .collect();
        for id in *ids {
            tables.extend(string_table(&strings, *id));
        }
    }
    tables
}

/// Where every program of DSA is from.
const PRODUCT: Product<'_> = Product {
    name: names::PRODUCT,
    company: names::COMPANY,
    version_variable: "DSA_VERSION",
};

/// For a build script: the version of the programs it builds, `DSA_VERSION` when the installer
/// build sets it, else the crate's.
pub fn build_version() -> String {
    PRODUCT.build_version()
}

/// For a build script: gives the program `bin` its version information and icon
/// ([`Product::embed`]). `descriptions` is the program's name in every language, or `None` for a
/// name that is not translated.
pub fn embed(
    bin: &str,
    description: &str,
    descriptions: Option<&[&str; languages::COUNT]>,
    icon_file: &str,
) {
    embed_with(bin, description, descriptions, icon_file, Vec::new());
}

/// [`embed`], with `extra` resources (such as [`shell_string_tables`]) beside them.
pub fn embed_with(
    bin: &str,
    description: &str,
    descriptions: Option<&[&str; languages::COUNT]>,
    icon_file: &str,
    extra: Vec<Resource>,
) {
    let program = Program {
        bin,
        description,
        descriptions,
        icon: std::path::Path::new(icon_file),
    };
    PRODUCT.embed(&program, extra);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings() -> VersionStrings {
        VersionStrings {
            description: names::WINDOW_MANAGER.into(),
            product: names::PRODUCT.into(),
            company: names::COMPANY.into(),
            internal_name: "dsa-wm".into(),
            version: "0.1.8".into(),
        }
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// The string `id` as LoadString reads it from the string tables of `language`.
    fn load_string(tables: &[Resource], language: u16, id: u16) -> Option<Vec<u8>> {
        let block = tables
            .iter()
            .find(|r| r.kind == RT_STRING && r.language == language && r.id == id / 16 + 1)?;
        // Walk to the entry the way LoadString does.
        let mut at = 0;
        for _ in 0..id % 16 {
            let len = u16::from_le_bytes([block.data[at], block.data[at + 1]]) as usize;
            at += 2 + 2 * len;
        }
        let len = u16::from_le_bytes([block.data[at], block.data[at + 1]]) as usize;
        Some(block.data[at + 2..at + 2 + 2 * len].to_vec())
    }

    #[test]
    fn fr9_shell_words_have_a_korean_string_table() {
        let tables = shell_string_tables();
        let korean = languages::index("ko").unwrap();
        for (id, words) in shell::STRINGS {
            let (english, ko) = (words[0], words[korean]);
            assert!(!ko.contains("안드로이드"), "{id} transliterates Android");
            assert_eq!(load_string(&tables, 0x0412, *id), Some(utf16(ko)));
            if *id != shell::NAVIGATION_NAME {
                assert_ne!(english, ko, "{id} has no Korean");
            }
        }
        assert_eq!(
            shell::in_language(shell::OPEN_IN_ANDROID_APP, korean),
            Some("Android 앱에서 열기")
        );
        assert_eq!(
            shell::english(shell::SHARE_WITH_ANDROID_APP),
            Some("Share with an Android app")
        );
    }

    #[test]
    fn fr17_shell_words_have_a_string_table_for_every_language_id() {
        let tables = shell_string_tables();
        // Every language, and the regions that read the same translation.
        let expected: [(u16, &str); 20] = [
            (0x0409, "en"),
            (0x0412, "ko"),
            (0x0411, "ja"),
            (0x0804, "zh-CN"),
            (0x1004, "zh-CN"),
            (0x0404, "zh-TW"),
            (0x0C04, "zh-TW"),
            (0x1404, "zh-TW"),
            (0x0C0A, "es"),
            (0x040C, "fr"),
            (0x0407, "de"),
            (0x0416, "pt-BR"),
            (0x0816, "pt-BR"),
            (0x0419, "ru"),
            (0x0410, "it"),
            (0x042A, "vi"),
            (0x0421, "id"),
            (0x041F, "tr"),
            (0x0004, "zh-CN"),
            (0x7C04, "zh-TW"),
        ];
        for (langid, tag) in expected {
            let language = languages::index(tag).unwrap();
            assert!(
                languages::LANGIDS[language].contains(&langid),
                "{langid:#06x}"
            );
            for (id, words) in shell::STRINGS {
                assert_eq!(
                    load_string(&tables, langid, *id),
                    Some(utf16(words[language])),
                    "{id} under {langid:#06x}"
                );
            }
        }
        // No language ID is listed for two languages.
        let mut all: Vec<u16> = languages::LANGIDS
            .iter()
            .flat_map(|ids| ids.iter().copied())
            .collect();
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count);
    }

    #[test]
    fn fr17_every_shell_word_is_translated_into_every_language() {
        assert_eq!(languages::TAGS.len(), languages::COUNT);
        for (id, words) in shell::STRINGS {
            for (language, text) in words.iter().enumerate() {
                let tag = languages::TAGS[language];
                assert!(!text.trim().is_empty(), "{id} is empty in {tag}");
                assert!(
                    !text.contains(char::from_u32(0x2014).unwrap()),
                    "{id} has an em dash in {tag}"
                );
                // Android and the product name are never translated or transliterated.
                if words[0].contains("Android") {
                    assert!(text.contains("Android"), "{id} in {tag}: {text}");
                }
                if words[0].contains("Desktop Subsystem for Android") {
                    assert!(
                        text.contains("Desktop Subsystem for Android"),
                        "{id} in {tag}"
                    );
                }
                if words[0].contains("dsa") {
                    assert!(text.contains("dsa"), "{id} in {tag}");
                }
                if language != 0 && *id != shell::NAVIGATION_NAME {
                    assert_ne!(*text, words[0], "{id} has no translation in {tag}");
                }
            }
        }
        for names in [
            names::WINDOW_MANAGER_NAMES,
            names::RENDERER_NAMES,
            names::KERNEL_NAMES,
            names::PROCESS_NAMES,
            names::NOTICE_NAMES,
        ] {
            for (language, name) in names.iter().enumerate() {
                let tag = languages::TAGS[language];
                assert!(!name.trim().is_empty(), "{tag}");
                assert!(!name.contains(char::from_u32(0x2014).unwrap()), "{tag}");
                assert!(
                    name.contains("Android") || name.contains("DSA"),
                    "{tag}: {name}"
                );
                // Android is never the first word of a name, but where Korean grammar puts
                // it there, as it always has.
                if tag != "ko" {
                    assert!(!name.starts_with("Android"), "{tag}: {name}");
                }
            }
        }
    }

    #[test]
    fn nfr5_the_renderer_process_names_itself_in_english_and_korean() {
        // Task Manager lists dsa-gfx.exe by these, beside the window manager.
        assert_eq!(names::RENDERER, "Graphics renderer for Android\u{2122}");
        assert_eq!(names::RENDERER_NAMES[1], "Android용 그래픽 렌더러");
        assert_eq!(names::RENDERER_NAMES[0], names::RENDERER);
        let renderer = VersionStrings {
            description: names::RENDERER.into(),
            internal_name: "dsa-gfx".into(),
            ..strings()
        };
        let resources = program_resources(
            &renderer,
            Some(&names::RENDERER_NAMES),
            &parse_ico(include_bytes!("../../installer/setup-ui/assets/logo.ico")).unwrap(),
        );
        let english = resources
            .iter()
            .find(|r| r.kind == RT_VERSION && r.language == LANG_EN_US)
            .expect("an English version block");
        assert!(contains(
            &english.data,
            &utf16("Graphics renderer for Android\u{2122}")
        ));
        assert!(contains(
            &english.data,
            &utf16("Desktop Subsystem for Android\u{2122}")
        ));
        let korean = resources
            .iter()
            .find(|r| r.kind == RT_VERSION && r.language == 0x0412)
            .expect("a Korean version block");
        assert!(contains(&korean.data, &utf16("Android용 그래픽 렌더러")));
        assert!(resources.iter().any(|r| r.kind == RT_GROUP_ICON));
    }

    #[test]
    fn fr44_the_kernel_and_androids_processes_name_themselves_in_task_manager() {
        // Task Manager lists dsa-kernel.exe and each dsa-process.exe by these.
        assert_eq!(names::KERNEL_NAMES[0], names::KERNEL);
        assert_eq!(names::PROCESS_NAMES[0], names::PROCESS);
        assert_eq!(names::KERNEL_NAMES[1], "Android용 커널");
        for (program, name, names) in [
            ("dsa-kernel", names::KERNEL, &names::KERNEL_NAMES),
            ("dsa-process", names::PROCESS, &names::PROCESS_NAMES),
        ] {
            let strings = VersionStrings {
                description: name.into(),
                internal_name: program.into(),
                ..strings()
            };
            let resources = program_resources(
                &strings,
                Some(names),
                &parse_ico(include_bytes!("../../installer/setup-ui/assets/logo.ico")).unwrap(),
            );
            let english = resources
                .iter()
                .find(|r| r.kind == RT_VERSION && r.language == LANG_EN_US)
                .expect("an English version block");
            assert!(contains(&english.data, &utf16(name)));
            assert!(contains(&english.data, &utf16(program)));
            assert!(resources.iter().any(|r| r.kind == RT_GROUP_ICON));
        }
    }

    #[test]
    fn nfr6_english_program_names_reach_the_version_resource_with_the_trademark_sign() {
        for (bin, name) in [
            ("dsa-hostd", names::SERVICE),
            ("dsa-gfx", names::RENDERER),
            ("dsa-kernel", names::KERNEL),
            ("dsa-process", names::PROCESS),
            ("dsa", names::CLI),
        ] {
            let resources = program_resources(
                &VersionStrings {
                    description: name.into(),
                    internal_name: bin.into(),
                    ..strings()
                },
                None,
                &[],
            );
            let file = res_file(&resources);
            // The whole value as the linker takes it: UTF-16 up to its NUL, the sign being
            // the one unit 0x2122, so no code page has had a say in it.
            for value in [name, names::PRODUCT] {
                assert!(value.contains("for Android\u{2122}"), "{value}");
                assert!(
                    contains(&file, &utf16(&format!("{value}\0"))),
                    "{bin}: {value}"
                );
            }
            assert!(contains(&file, &[b'd', 0, 0x22, 0x21]), "{bin}");
        }
    }

    #[test]
    fn fr17_the_translated_names_are_version_information_in_every_language_id() {
        for names in [
            names::WINDOW_MANAGER_NAMES,
            names::RENDERER_NAMES,
            names::KERNEL_NAMES,
            names::PROCESS_NAMES,
            names::NOTICE_NAMES,
        ] {
            let strings = VersionStrings {
                description: names[0].into(),
                ..strings()
            };
            let resources = program_resources(&strings, Some(&names), &[]);
            let versions: Vec<&Resource> =
                resources.iter().filter(|r| r.kind == RT_VERSION).collect();
            // One block per language ID, none twice.
            let ids: usize = languages::LANGIDS.iter().map(|ids| ids.len()).sum();
            assert_eq!(versions.len(), ids);
            for (language, ids) in languages::LANGIDS.iter().enumerate() {
                for id in *ids {
                    let block = versions
                        .iter()
                        .find(|r| r.language == *id)
                        .unwrap_or_else(|| panic!("no version block under {id:#06x}"));
                    assert!(
                        contains(&block.data, &utf16(names[language])),
                        "{id:#06x} does not name {}",
                        names[language]
                    );
                    assert!(contains(&block.data, &utf16(&format!("{id:04X}04B0"))));
                    assert!(contains(&block.data, &utf16(names::PRODUCT)));
                }
            }
        }
        // A program whose name is not translated has English alone.
        let english = program_resources(&strings(), None, &[]);
        assert_eq!(english.len(), 1);
        assert_eq!(english[0].language, LANG_EN_US);
    }

    #[test]
    fn fr3_the_programs_icon_file_reads_back() {
        let file = include_bytes!("../../installer/setup-ui/assets/logo.ico");
        let images = parse_ico(file).unwrap();
        assert!(images.len() >= 4);
        assert!(images.iter().any(|image| image.width == 32));
        assert!(parse_ico(b"nonsense").is_err());
    }

    #[test]
    fn fr29_the_files_icon_is_a_second_icon_group_with_every_size() {
        let file = include_bytes!("../icons/files.ico");
        let resources =
            icon_resources(file, FILES_ICON_GROUP_ID, FILES_ICON_FIRST_IMAGE_ID).unwrap();
        let images: Vec<_> = resources.iter().filter(|r| r.kind == RT_ICON).collect();
        assert_eq!(images.len(), 8);
        assert_eq!(images[0].id, FILES_ICON_FIRST_IMAGE_ID);
        let group = resources.iter().find(|r| r.kind == RT_GROUP_ICON).unwrap();
        assert_eq!(group.id, FILES_ICON_GROUP_ID);
        assert_eq!(&group.data[4..6], &8u16.to_le_bytes());
        assert!(icon_resources(b"nonsense", 2, 101).is_err());
    }

    #[test]
    fn fr29_the_files_icon_is_the_plain_symbol_without_a_badge() {
        // The navigation pane entry shows the DSA symbol alone, the same drawing as the
        // program icon, with no folder badge in its corner.
        let files = include_bytes!("../icons/files.ico");
        let program = include_bytes!("../../installer/setup-ui/assets/logo.ico");
        assert!(
            files[..] == program[..],
            "files.ico is not the plain DSA symbol"
        );
        assert_ne!(
            FILES_ICON_GROUP_ID, 2,
            "index 2 is the badged icon Explorer may have cached"
        );
        assert_ne!(FILES_ICON_GROUP_ID, ICON_GROUP_ID);
    }

    #[test]
    fn fr37_every_icon_is_in_english_for_a_language_file_to_take_its_place() {
        let icon = parse_ico(include_bytes!("../../installer/setup-ui/assets/logo.ico")).unwrap();
        let mut all = program_resources(&strings(), None, &icon);
        all.extend(
            icon_resources(
                include_bytes!("../icons/files.ico"),
                FILES_ICON_GROUP_ID,
                FILES_ICON_FIRST_IMAGE_ID,
            )
            .unwrap(),
        );
        for one in all {
            assert_eq!(one.language, LANG_EN_US, "{:?} {}", one.kind, one.id);
        }
    }
}
