//! OS ごとの処理。Windows と macOS 以外では何もしない。

use std::path::Path;
use std::time::Duration;

use tauri::{LogicalSize, PhysicalPosition, PhysicalSize};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(target_os = "windows")]
use windows as imp;

/// OS のアクセントカラー（`#rrggbb`）。
/// macOS ではページの CSS の `AccentColor` で取れるので、ここでは返さない
#[cfg(target_os = "windows")]
pub fn accent_color() -> Option<String> {
    imp::accent_color()
}

#[cfg(not(target_os = "windows"))]
pub fn accent_color() -> Option<String> {
    None
}

/// 全画面のアプリより上に出す。Windows は `always_on_top` だけで足りるが、
/// macOS は全画面のアプリのレベルより上にウィンドウのレベルを上げる必要がある
#[cfg(target_os = "macos")]
pub fn raise_above_fullscreen(window: &tauri::WebviewWindow) -> Result<(), String> {
    imp::raise_above_fullscreen(window)
}

#[cfg(not(target_os = "macos"))]
pub fn raise_above_fullscreen(_window: &tauri::WebviewWindow) -> Result<(), String> {
    Ok(())
}

/// 最後にキーボードやマウス、ペンを操作してからの時間。ほかのアプリでの操作も含む。
/// わからないときは、操作し続けていることにする（勝手に止めないように）
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn idle() -> Duration {
    imp::idle().unwrap_or_default()
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn idle() -> Duration {
    Duration::ZERO
}

/// マウスのボタンか、ペン先が押されているか
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn pointer_down() -> bool {
    imp::pointer_down()
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn pointer_down() -> bool {
    false
}

/// 音楽を止められる OS か
pub const CAN_PAUSE_MUSIC: bool = cfg!(target_os = "windows");

/// Apple Music が鳴っていたら止める。止めたら true
#[cfg(target_os = "windows")]
pub fn pause_music() -> bool {
    imp::pause_music().unwrap_or(false)
}

#[cfg(target_os = "windows")]
pub fn resume_music() {
    let _ = imp::resume_music();
}

#[cfg(not(target_os = "windows"))]
pub fn pause_music() -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn resume_music() {}

/// タイトルバーとウィンドウの枠の色（赤、緑、青）を変える。None なら元に戻す。Windows 11 だけで効く
#[cfg(target_os = "windows")]
pub fn tint_title_bar(window: &tauri::WebviewWindow, color: Option<[u8; 3]>) {
    imp::tint_title_bar(window, color);
}

#[cfg(not(target_os = "windows"))]
pub fn tint_title_bar(_window: &tauri::WebviewWindow, _color: Option<[u8; 3]>) {}

/// 一覧の開閉と向き。Windows だけで使う
#[derive(Clone, Copy)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub struct Fold {
    pub open: bool,
    pub timer_at_bottom: bool,
    /// 一覧の高さ（論理ピクセル）
    pub list: f64,
}

/// ウィンドウの位置と大きさを変える。`outer` は枠を含む大きさ、`inner` は中身の大きさで、同じものを指す。
/// Windows では、途中の姿が見えないように 1 回で変える
#[cfg(target_os = "windows")]
pub fn set_bounds(
    window: &tauri::WebviewWindow,
    position: PhysicalPosition<i32>,
    outer: PhysicalSize<u32>,
    _inner: LogicalSize<f64>,
    fold: Fold,
) {
    imp::set_bounds(window, position, outer, fold);
}

/// 一覧の開閉でちらつかないように、ページの大きさを、いつも一覧を開いたときの大きさにしておく
#[cfg(target_os = "windows")]
pub fn keep_page_size(window: &tauri::WebviewWindow, fold: Fold) {
    imp::keep_page_size(window, fold);
}

#[cfg(not(target_os = "windows"))]
pub fn keep_page_size(_window: &tauri::WebviewWindow, _fold: Fold) {}

#[cfg(not(target_os = "windows"))]
pub fn set_bounds(
    window: &tauri::WebviewWindow,
    position: PhysicalPosition<i32>,
    _outer: PhysicalSize<u32>,
    inner: LogicalSize<f64>,
    _fold: Fold,
) {
    // 大きさを変えたときに上端が動くことがあるので、位置はあとで決める
    let _ = window.set_size(inner);
    let _ = window.set_position(position);
}

/// アプリに入っている WAV を、いちばん大きな音量で鳴らす
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn play_wav(data: &'static [u8], repeat: bool) {
    imp::play_wav(data, repeat);
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn play_wav(_data: &'static [u8], _repeat: bool) {}

/// 音声ファイルを、いちばん大きな音量で鳴らす。鳴らせなければ `failed` を呼ぶ（別のスレッドのこともある）
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn play_file(path: &Path, repeat: bool, failed: impl FnOnce() + Send + 'static) {
    imp::play_file(path, repeat, failed);
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn play_file(_path: &Path, _repeat: bool, _failed: impl FnOnce() + Send + 'static) {}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn stop_sound() {
    imp::stop_sound();
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn stop_sound() {}
