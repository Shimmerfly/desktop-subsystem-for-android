//! The words of the keyboard to touch map on a game's window: the window menu item that opens
//! the editor, the editor's instructions and menu, and the notes shown when the shortcut turns
//! the map on or off or the editor left out a control, in each of the languages the interface
//! is shown in.

use crate::ui_language::UiLanguage;

/// The key map's words in one language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyMapText {
    /// The window menu item that opens the editor over the game.
    pub menu_item: &'static str,
    /// The line across the top of the editor.
    pub instructions: &'static str,
    pub tap: &'static str,
    pub hold: &'static str,
    pub joystick: &'static str,
    pub swipe: &'static str,
    pub repeat: &'static str,
    /// Removes the control the menu was opened on.
    pub delete: &'static str,
    /// Makes the right mouse button work the control the menu was opened on.
    pub right_button: &'static str,
    /// Makes the left mouse button work the control the menu was opened on, and says it does
    /// so only while the mouse view is on.
    pub left_button: &'static str,
    /// A repeat's interval, with `{ms}` for the milliseconds.
    pub every_ms: &'static str,
    pub save_close: &'static str,
    pub discard: &'static str,
    /// The note when the shortcut turns the map on.
    pub on: &'static str,
    /// The note when the shortcut turns the map off.
    pub off: &'static str,
    /// The note when the editor closed and left out controls it could not keep: those with no
    /// key or mouse button, which would do nothing.
    pub not_kept: &'static str,
    /// The control that turns the mouse's motion into a drag of a touch.
    pub mouse_view: &'static str,
    /// A mouse view's sensitivity, with `{value}` for it ("x1.5").
    pub sensitivity: &'static str,
    /// The note when the shortcut turns the mouse view on.
    pub view_on: &'static str,
    /// The note when the shortcut turns the mouse view off.
    pub view_off: &'static str,
}

/// The key map's words in `language`.
pub fn key_map_text(language: UiLanguage) -> KeyMapText {
    match language {
        UiLanguage::English => KeyMapText {
            menu_item: "Key mapping",
            instructions: "Right-click to add a control. Drag a control to move it, or its edge \
                           to resize it. Select one and press a key or mouse button to assign \
                           it. Esc saves and closes.",
            tap: "Tap",
            hold: "Hold",
            joystick: "Joystick",
            swipe: "Swipe",
            repeat: "Repeat",
            delete: "Delete",
            right_button: "Use the right mouse button",
            left_button: "Use the left mouse button (only while the mouse view is on)",
            every_ms: "Every {ms} ms",
            save_close: "Save and close",
            discard: "Close without saving",
            on: "Key mapping on",
            off: "Key mapping off",
            not_kept: "Controls with no key or button were not kept",
            mouse_view: "Mouse view",
            sensitivity: "Sensitivity {value}",
            view_on: "Mouse view on",
            view_off: "Mouse view off",
        },
        UiLanguage::Korean => KeyMapText {
            menu_item: "키 매핑",
            instructions: "오른쪽 단추를 눌러 컨트롤을 추가합니다. 컨트롤을 끌어 옮기고, \
                           가장자리를 끌어 크기를 바꿉니다. 컨트롤을 고른 뒤 키나 마우스 \
                           단추를 누르면 지정됩니다. Esc를 누르면 저장하고 닫습니다.",
            tap: "탭",
            hold: "누르고 있기",
            joystick: "조이스틱",
            swipe: "스와이프",
            repeat: "반복",
            delete: "삭제",
            right_button: "마우스 오른쪽 단추 사용",
            left_button: "마우스 왼쪽 단추 사용(마우스 시점이 켜져 있을 때만)",
            every_ms: "{ms}ms마다",
            save_close: "저장하고 닫기",
            discard: "저장하지 않고 닫기",
            on: "키 매핑 켜짐",
            off: "키 매핑 꺼짐",
            not_kept: "키나 단추가 없는 컨트롤은 저장되지 않았습니다",
            mouse_view: "마우스 시점",
            sensitivity: "감도 {value}",
            view_on: "마우스 시점 켜짐",
            view_off: "마우스 시점 꺼짐",
        },
        UiLanguage::Japanese => KeyMapText {
            menu_item: "キー割り当て",
            instructions: "右クリックでコントロールを追加します。コントロールをドラッグして\
                           移動し、端をドラッグしてサイズを変更します。選んでからキーか\
                           マウスボタンを押すと割り当てます。Esc で保存して閉じます。",
            tap: "タップ",
            hold: "長押し",
            joystick: "ジョイスティック",
            swipe: "スワイプ",
            repeat: "連打",
            delete: "削除",
            right_button: "マウスの右ボタンを使う",
            left_button: "マウスの左ボタンを使う（マウス視点がオンのときのみ）",
            every_ms: "{ms} ミリ秒ごと",
            save_close: "保存して閉じる",
            discard: "保存せずに閉じる",
            on: "キー割り当てオン",
            off: "キー割り当てオフ",
            not_kept: "キーやボタンのないコントロールは保存されませんでした",
            mouse_view: "マウス視点",
            sensitivity: "感度 {value}",
            view_on: "マウス視点オン",
            view_off: "マウス視点オフ",
        },
        UiLanguage::ChineseSimplified => KeyMapText {
            menu_item: "按键映射",
            instructions: "右键单击添加控件。拖动控件可移动，拖动其边缘可调整大小。选中控件后\
                           按下按键或鼠标按钮即可分配。按 Esc 保存并关闭。",
            tap: "点击",
            hold: "按住",
            joystick: "摇杆",
            swipe: "滑动",
            repeat: "连点",
            delete: "删除",
            right_button: "使用鼠标右键",
            left_button: "使用鼠标左键（仅在鼠标视角开启时）",
            every_ms: "每 {ms} 毫秒",
            save_close: "保存并关闭",
            discard: "关闭但不保存",
            on: "按键映射已开启",
            off: "按键映射已关闭",
            not_kept: "未分配按键或按钮的控件未保存",
            mouse_view: "鼠标视角",
            sensitivity: "灵敏度 {value}",
            view_on: "鼠标视角已开启",
            view_off: "鼠标视角已关闭",
        },
        UiLanguage::ChineseTraditional => KeyMapText {
            menu_item: "按鍵對應",
            instructions: "按滑鼠右鍵新增控制項。拖曳控制項可移動，拖曳其邊緣可調整大小。選取\
                           控制項後按下按鍵或滑鼠按鈕即可指派。按 Esc 儲存並關閉。",
            tap: "點按",
            hold: "按住",
            joystick: "搖桿",
            swipe: "滑動",
            repeat: "連點",
            delete: "刪除",
            right_button: "使用滑鼠右鍵",
            left_button: "使用滑鼠左鍵（僅在滑鼠視角開啟時）",
            every_ms: "每 {ms} 毫秒",
            save_close: "儲存並關閉",
            discard: "關閉但不儲存",
            on: "按鍵對應已開啟",
            off: "按鍵對應已關閉",
            not_kept: "未指派按鍵或按鈕的控制項未儲存",
            mouse_view: "滑鼠視角",
            sensitivity: "靈敏度 {value}",
            view_on: "滑鼠視角已開啟",
            view_off: "滑鼠視角已關閉",
        },
        UiLanguage::Spanish => KeyMapText {
            menu_item: "Asignación de teclas",
            instructions: "Haz clic derecho para añadir un control. Arrastra un control para \
                           moverlo, o su borde para cambiar su tamaño. Selecciónalo y pulsa una \
                           tecla o un botón del ratón para asignarlo. Esc guarda y cierra.",
            tap: "Toque",
            hold: "Mantener",
            joystick: "Joystick",
            swipe: "Deslizar",
            repeat: "Repetir",
            delete: "Eliminar",
            right_button: "Usar el botón derecho del ratón",
            left_button:
                "Usar el botón izquierdo del ratón (solo con la vista con el ratón activada)",
            every_ms: "Cada {ms} ms",
            save_close: "Guardar y cerrar",
            discard: "Cerrar sin guardar",
            on: "Asignación de teclas activada",
            off: "Asignación de teclas desactivada",
            not_kept: "No se guardaron los controles sin tecla ni botón",
            mouse_view: "Vista con el ratón",
            sensitivity: "Sensibilidad {value}",
            view_on: "Vista con el ratón activada",
            view_off: "Vista con el ratón desactivada",
        },
        UiLanguage::French => KeyMapText {
            menu_item: "Mappage des touches",
            instructions: "Faites un clic droit pour ajouter une commande. Faites glisser une \
                           commande pour la déplacer, ou son bord pour la redimensionner. \
                           Sélectionnez-la et appuyez sur une touche ou un bouton de la souris \
                           pour l'attribuer. Échap enregistre et ferme.",
            tap: "Appui",
            hold: "Maintien",
            joystick: "Joystick",
            swipe: "Balayage",
            repeat: "Répétition",
            delete: "Supprimer",
            right_button: "Utiliser le bouton droit de la souris",
            left_button:
                "Utiliser le bouton gauche de la souris (seulement avec la vue à la souris activée)",
            every_ms: "Toutes les {ms} ms",
            save_close: "Enregistrer et fermer",
            discard: "Fermer sans enregistrer",
            on: "Mappage des touches activé",
            off: "Mappage des touches désactivé",
            not_kept: "Les commandes sans touche ni bouton n'ont pas été enregistrées",
            mouse_view: "Vue à la souris",
            sensitivity: "Sensibilité {value}",
            view_on: "Vue à la souris activée",
            view_off: "Vue à la souris désactivée",
        },
        UiLanguage::German => KeyMapText {
            menu_item: "Tastenbelegung",
            instructions: "Mit einem Rechtsklick fügen Sie ein Steuerelement hinzu. Ziehen Sie \
                           ein Steuerelement, um es zu verschieben, oder seinen Rand, um die \
                           Größe zu ändern. Wählen Sie es aus und drücken Sie eine Taste oder \
                           Maustaste, um sie zuzuweisen. Esc speichert und schließt.",
            tap: "Tippen",
            hold: "Halten",
            joystick: "Joystick",
            swipe: "Wischen",
            repeat: "Wiederholen",
            delete: "Löschen",
            right_button: "Rechte Maustaste verwenden",
            left_button: "Linke Maustaste verwenden (nur bei eingeschaltetem Mausblick)",
            every_ms: "Alle {ms} ms",
            save_close: "Speichern und schließen",
            discard: "Schließen ohne Speichern",
            on: "Tastenbelegung ein",
            off: "Tastenbelegung aus",
            not_kept: "Steuerelemente ohne Taste oder Maustaste wurden nicht gespeichert",
            mouse_view: "Mausblick",
            sensitivity: "Empfindlichkeit {value}",
            view_on: "Mausblick ein",
            view_off: "Mausblick aus",
        },
        UiLanguage::PortugueseBrazil => KeyMapText {
            menu_item: "Mapeamento de teclas",
            instructions: "Clique com o botão direito para adicionar um controle. Arraste um \
                           controle para movê-lo, ou a borda para redimensioná-lo. Selecione-o e \
                           pressione uma tecla ou botão do mouse para atribuí-lo. Esc salva e \
                           fecha.",
            tap: "Toque",
            hold: "Segurar",
            joystick: "Joystick",
            swipe: "Deslizar",
            repeat: "Repetir",
            delete: "Excluir",
            right_button: "Usar o botão direito do mouse",
            left_button: "Usar o botão esquerdo do mouse (só com a visão com o mouse ativada)",
            every_ms: "A cada {ms} ms",
            save_close: "Salvar e fechar",
            discard: "Fechar sem salvar",
            on: "Mapeamento de teclas ativado",
            off: "Mapeamento de teclas desativado",
            not_kept: "Os controles sem tecla ou botão não foram salvos",
            mouse_view: "Visão com o mouse",
            sensitivity: "Sensibilidade {value}",
            view_on: "Visão com o mouse ativada",
            view_off: "Visão com o mouse desativada",
        },
        UiLanguage::Russian => KeyMapText {
            menu_item: "Назначение клавиш",
            instructions: "Щелкните правой кнопкой, чтобы добавить элемент. Перетащите элемент, \
                           чтобы переместить его, или его край, чтобы изменить размер. Выберите \
                           элемент и нажмите клавишу или кнопку мыши, чтобы назначить ее. Esc \
                           сохраняет и закрывает.",
            tap: "Нажатие",
            hold: "Удержание",
            joystick: "Джойстик",
            swipe: "Свайп",
            repeat: "Повтор",
            delete: "Удалить",
            right_button: "Использовать правую кнопку мыши",
            left_button: "Использовать левую кнопку мыши (только при включенном обзоре мышью)",
            every_ms: "Каждые {ms} мс",
            save_close: "Сохранить и закрыть",
            discard: "Закрыть без сохранения",
            on: "Назначение клавиш включено",
            off: "Назначение клавиш выключено",
            not_kept: "Элементы без клавиши или кнопки не сохранены",
            mouse_view: "Обзор мышью",
            sensitivity: "Чувствительность {value}",
            view_on: "Обзор мышью включен",
            view_off: "Обзор мышью выключен",
        },
        UiLanguage::Italian => KeyMapText {
            menu_item: "Mappatura dei tasti",
            instructions: "Fai clic con il pulsante destro per aggiungere un controllo. \
                           Trascina un controllo per spostarlo, o il suo bordo per \
                           ridimensionarlo. Selezionalo e premi un tasto o un pulsante del mouse \
                           per assegnarlo. Esc salva e chiude.",
            tap: "Tocco",
            hold: "Tieni premuto",
            joystick: "Joystick",
            swipe: "Scorrimento",
            repeat: "Ripeti",
            delete: "Elimina",
            right_button: "Usa il pulsante destro del mouse",
            left_button:
                "Usa il pulsante sinistro del mouse (solo con la visuale con il mouse attivata)",
            every_ms: "Ogni {ms} ms",
            save_close: "Salva e chiudi",
            discard: "Chiudi senza salvare",
            on: "Mappatura dei tasti attivata",
            off: "Mappatura dei tasti disattivata",
            not_kept: "I controlli senza tasto o pulsante non sono stati salvati",
            mouse_view: "Visuale con il mouse",
            sensitivity: "Sensibilità {value}",
            view_on: "Visuale con il mouse attivata",
            view_off: "Visuale con il mouse disattivata",
        },
        UiLanguage::Vietnamese => KeyMapText {
            menu_item: "Gán phím",
            instructions: "Nhấp chuột phải để thêm điều khiển. Kéo điều khiển để di chuyển, hoặc \
                           kéo viền để đổi kích thước. Chọn một điều khiển rồi nhấn phím hoặc \
                           nút chuột để gán. Esc lưu và đóng.",
            tap: "Chạm",
            hold: "Giữ",
            joystick: "Cần điều khiển",
            swipe: "Vuốt",
            repeat: "Lặp lại",
            delete: "Xóa",
            right_button: "Dùng nút chuột phải",
            left_button: "Dùng nút chuột trái (chỉ khi đã bật góc nhìn bằng chuột)",
            every_ms: "Mỗi {ms} ms",
            save_close: "Lưu và đóng",
            discard: "Đóng không lưu",
            on: "Đã bật gán phím",
            off: "Đã tắt gán phím",
            not_kept: "Các điều khiển chưa gán phím hoặc nút không được lưu",
            mouse_view: "Góc nhìn bằng chuột",
            sensitivity: "Độ nhạy {value}",
            view_on: "Đã bật góc nhìn bằng chuột",
            view_off: "Đã tắt góc nhìn bằng chuột",
        },
        UiLanguage::Indonesian => KeyMapText {
            menu_item: "Pemetaan tombol",
            instructions: "Klik kanan untuk menambahkan kontrol. Seret kontrol untuk \
                           memindahkannya, atau tepinya untuk mengubah ukurannya. Pilih kontrol \
                           lalu tekan tombol keyboard atau mouse untuk menetapkannya. Esc \
                           menyimpan dan menutup.",
            tap: "Ketuk",
            hold: "Tahan",
            joystick: "Joystick",
            swipe: "Geser",
            repeat: "Ulangi",
            delete: "Hapus",
            right_button: "Gunakan tombol kanan mouse",
            left_button: "Gunakan tombol kiri mouse (hanya saat pandangan mouse aktif)",
            every_ms: "Setiap {ms} md",
            save_close: "Simpan dan tutup",
            discard: "Tutup tanpa menyimpan",
            on: "Pemetaan tombol aktif",
            off: "Pemetaan tombol nonaktif",
            not_kept: "Kontrol tanpa tombol tidak disimpan",
            mouse_view: "Pandangan mouse",
            sensitivity: "Sensitivitas {value}",
            view_on: "Pandangan mouse aktif",
            view_off: "Pandangan mouse nonaktif",
        },
        UiLanguage::Turkish => KeyMapText {
            menu_item: "Tuş eşleme",
            instructions: "Denetim eklemek için sağ tıklayın. Taşımak için denetimi, boyutunu \
                           değiştirmek için kenarını sürükleyin. Bir denetim seçip atamak için \
                           bir tuşa veya fare düğmesine basın. Esc kaydeder ve kapatır.",
            tap: "Dokunma",
            hold: "Basılı tutma",
            joystick: "Joystick",
            swipe: "Kaydırma",
            repeat: "Yineleme",
            delete: "Sil",
            right_button: "Farenin sağ düğmesini kullan",
            left_button: "Farenin sol düğmesini kullan (yalnızca fareyle bakış açıkken)",
            every_ms: "Her {ms} ms'de",
            save_close: "Kaydet ve kapat",
            discard: "Kaydetmeden kapat",
            on: "Tuş eşleme açık",
            off: "Tuş eşleme kapalı",
            not_kept: "Tuşu veya düğmesi olmayan denetimler kaydedilmedi",
            mouse_view: "Fareyle bakış",
            sensitivity: "Hassasiyet {value}",
            view_on: "Fareyle bakış açık",
            view_off: "Fareyle bakış kapalı",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(text: KeyMapText) -> [&'static str; 20] {
        [
            text.menu_item,
            text.instructions,
            text.tap,
            text.hold,
            text.joystick,
            text.swipe,
            text.repeat,
            text.delete,
            text.right_button,
            text.left_button,
            text.every_ms,
            text.save_close,
            text.discard,
            text.on,
            text.off,
            text.not_kept,
            text.mouse_view,
            text.sensitivity,
            text.view_on,
            text.view_off,
        ]
    }

    #[test]
    fn fr44_the_key_map_words_are_there_in_every_language() {
        for language in UiLanguage::ALL {
            let text = key_map_text(language);
            assert!(
                fields(text).iter().all(|word| !word.trim().is_empty()),
                "{language:?}"
            );
            assert!(text.every_ms.contains("{ms}"), "{language:?}");
            assert!(text.sensitivity.contains("{value}"), "{language:?}");
            assert_ne!(text.left_button, text.right_button, "{language:?}");
            // The instructions name the key that saves and closes as the keyboard does in that
            // language: French keyboards and French Windows call it "Échap".
            let escape = if language == UiLanguage::French {
                "Échap"
            } else {
                "Esc"
            };
            assert!(text.instructions.contains(escape), "{language:?}");
            if language != UiLanguage::English {
                assert_ne!(
                    text.menu_item,
                    key_map_text(UiLanguage::English).menu_item,
                    "{language:?}"
                );
            }
        }
    }
}
