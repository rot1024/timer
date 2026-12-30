//! 設定ファイルの読み書き。置き場所は OS の設定フォルダの `rot1024.Timer/settings.json`
//! （Windows では `%APPDATA%\rot1024.Timer\settings.json` で、WinForms 版と同じ）。
//! 読み書きに失敗しても、アプリは止めない。

use std::path::PathBuf;

use tauri::{AppHandle, Manager};
use timer_core::{Settings, Tracker};

fn dir(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok()
}

fn path(app: &AppHandle) -> Option<PathBuf> {
    dir(app).map(|dir| dir.join("settings.json"))
}

/// TODO と時間の記録。設定と同じフォルダの `timer.db`
pub fn open_tracker(app: &AppHandle) -> Option<Tracker> {
    let dir = dir(app)?;
    let _ = std::fs::create_dir_all(&dir);
    let mut tracker = Tracker::open(&dir.join("timer.db")).ok()?;
    // 入れられなくても、記録はできる
    let _ = tracker.add_default_templates(&crate::text::default_templates());
    Some(tracker)
}

pub fn load(app: &AppHandle) -> Option<Settings> {
    let text = std::fs::read_to_string(path(app)?).ok()?;
    // WinForms 版は BOM 付きで書いていないが、手で編集されたときのために外しておく
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

pub fn save(app: &AppHandle, settings: &Settings) {
    let Some(path) = path(app) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = std::fs::write(path, json);
    }
}
