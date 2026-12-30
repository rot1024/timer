//! 右クリックなどで出すメニュー。
//!
//! Windows の標準のメニューは、アプリから出すと古い見た目になる。そこで Windows では、ポインタのある
//! ディスプレイいっぱいの透明なウィンドウを重ねて、その中のページ（`src/menu.ts`）に描く。
//! 出すたびに作ると遅いので、起動したときに作って、隠しておく。ほかの OS では、標準のメニューを出す。

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, Wry};

pub const LABEL: &str = "menu";

/// ページがメニューを受け取れるようになったか
static READY: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Entry {
    Item {
        id: String,
        label: String,
        /// None なら、チェックの付かない項目
        checked: Option<bool>,
    },
    Submenu {
        label: String,
        entries: Vec<Entry>,
    },
    Separator,
}

impl Entry {
    pub fn item(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::Item {
            id: id.into(),
            label: label.into(),
            checked: None,
        }
    }

    pub fn check(id: impl Into<String>, label: impl Into<String>, checked: bool) -> Self {
        Self::Item {
            id: id.into(),
            label: label.into(),
            checked: Some(checked),
        }
    }

    pub fn submenu(label: impl Into<String>, entries: Vec<Entry>) -> Self {
        Self::Submenu {
            label: label.into(),
            entries,
        }
    }

    fn native(&self, app: &AppHandle) -> tauri::Result<Box<dyn IsMenuItem<Wry>>> {
        Ok(match self {
            Self::Item {
                id,
                label,
                checked: None,
            } => Box::new(MenuItem::with_id(app, id, label, true, None::<&str>)?),
            Self::Item {
                id,
                label,
                checked: Some(checked),
            } => Box::new(CheckMenuItem::with_id(
                app,
                id,
                label,
                true,
                *checked,
                None::<&str>,
            )?),
            Self::Submenu { label, entries } => {
                let menu = Submenu::new(app, label, true)?;
                for entry in entries {
                    menu.append(&*entry.native(app)?)?;
                }
                Box::new(menu)
            }
            Self::Separator => Box::new(PredefinedMenuItem::separator(app)?),
        })
    }
}

/// ページに渡す内容。長さは論理ピクセルで、ウィンドウの左上から測る
#[derive(Debug, Clone, Serialize)]
struct Popup {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    entries: Vec<Entry>,
}

/// 隠したまま作っておく
pub fn prepare(app: &AppHandle) -> tauri::Result<()> {
    if !cfg!(target_os = "windows") {
        return Ok(());
    }
    WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("menu.html".into()))
        .title("Timer")
        .additional_browser_args(crate::BROWSER_ARGS)
        .decorations(false)
        .shadow(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .focused(false)
        .visible(false)
        .build()?;
    Ok(())
}

/// ポインタの位置に出す
pub fn popup(app: &AppHandle, window: &tauri::Window, entries: Vec<Entry>) -> tauri::Result<()> {
    if READY.load(Ordering::Relaxed) && popup_page(app, &entries).is_some() {
        return Ok(());
    }
    let menu = Menu::new(app)?;
    for entry in &entries {
        menu.append(&*entry.native(app)?)?;
    }
    window.popup_menu(&menu)
}

fn popup_page(app: &AppHandle, entries: &[Entry]) -> Option<()> {
    let window = app.get_webview_window(LABEL)?;
    let cursor = app.cursor_position().ok()?;
    let monitor = app.monitor_from_point(cursor.x, cursor.y).ok()??;
    // タスクバーには重ねない
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    // 倍率の違うディスプレイに移ると大きさが変わるので、位置を先に決める
    window.set_position(area.position).ok()?;
    window.set_size(area.size).ok()?;
    let popup = Popup {
        x: (cursor.x - f64::from(area.position.x)) / scale,
        y: (cursor.y - f64::from(area.position.y)) / scale,
        width: f64::from(area.size.width) / scale,
        height: f64::from(area.size.height) / scale,
        entries: entries.to_vec(),
    };
    app.emit_to(LABEL, "menu", popup).ok()
}

/// ページが読み込まれて、メニューを受け取れるようになった
#[tauri::command]
pub fn menu_ready() {
    READY.store(true, Ordering::Relaxed);
}

/// ページがメニューを並べ終わった
#[tauri::command]
pub fn menu_shown(window: tauri::WebviewWindow) {
    let _ = window.show();
    let _ = window.set_focus();
}

/// 閉じる。`id` は選んだ項目。ほかのウィンドウをクリックして閉じたときは、`refocus` を false にする
#[tauri::command]
pub fn menu_closed(
    app: AppHandle,
    window: tauri::WebviewWindow,
    id: Option<String>,
    refocus: bool,
) {
    let _ = window.hide();
    if refocus {
        if let Some(main) = app.get_webview_window(crate::MAIN) {
            let _ = main.set_focus();
        }
    }
    if let Some(id) = id {
        crate::on_menu(&app, &id);
    }
}
