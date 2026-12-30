use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Media::Audio::{
    PlaySoundW, SND_ASYNC, SND_FILENAME, SND_FLAGS, SND_LOOP, SND_NODEFAULT,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

/// WinForms 版と同じく、DWM の `ColorizationColor`（0xAARRGGBB）を読む
pub fn accent_color() -> Option<String> {
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `value` は DWORD 1 つ分の書き込み先で、その大きさを `size` で渡している
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\DWM"),
            w!("ColorizationColor"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    if result.is_err() {
        return None;
    }
    Some(format!("#{:06x}", value & 0x00ff_ffff))
}

/// `SoundPlayer.PlayLooping` と同じ `PlaySound` を使う。止めるまで鳴り続ける
pub fn play_looping(path: &Path) {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` は NUL で終わるパスで、SND_ASYNC でも PlaySound が呼び出しの間にファイルを開く
    unsafe {
        let _ = PlaySoundW(
            PCWSTR(wide.as_ptr()),
            None,
            SND_FILENAME | SND_ASYNC | SND_LOOP | SND_NODEFAULT,
        );
    }
}

pub fn stop_sound() {
    // SAFETY: NULL を渡すと、鳴っている音を止めるだけ
    unsafe {
        let _ = PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0));
    }
}

pub fn set_bounds(
    window: &tauri::WebviewWindow,
    position: tauri::PhysicalPosition<i32>,
    outer: tauri::PhysicalSize<u32>,
) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // SAFETY: hwnd は、いま開いている自分のウィンドウのもの
    let _ = unsafe {
        SetWindowPos(
            // tauri が使っている windows クレートとは版が違うので、包み直す
            HWND(hwnd.0),
            None,
            position.x,
            position.y,
            outer.width as i32,
            outer.height as i32,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

pub fn idle() -> Option<std::time::Duration> {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: info は正しい大きさを入れた、書き込める領域
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return None;
    }
    // どちらも起動してからのミリ秒で、約 50 日で 0 に戻る
    let millis = unsafe { GetTickCount() }.wrapping_sub(info.dwTime);
    // 読んでいる間に操作されると、わずかに負になる
    let millis = if millis > u32::MAX / 2 { 0 } else { millis };
    Some(std::time::Duration::from_millis(millis.into()))
}

pub fn pointer_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};

    // 押されていると、最上位のビットが立って負になる
    [VK_LBUTTON, VK_RBUTTON]
        .iter()
        .any(|key| unsafe { GetAsyncKeyState(key.0.into()) } < 0)
}

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as MediaSession,
    GlobalSystemMediaTransportControlsSessionManager as MediaSessions,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};

/// Apple Music のうち、`status` の状態のもの。ほかのアプリの動画などは触らない
fn apple_music(status: PlaybackStatus) -> windows::core::Result<Vec<MediaSession>> {
    let mut found = Vec::new();
    for session in MediaSessions::RequestAsync()?.get()?.GetSessions()? {
        let id = session.SourceAppUserModelId()?.to_string();
        if id.starts_with("AppleInc.AppleMusic")
            && session.GetPlaybackInfo()?.PlaybackStatus()? == status
        {
            found.push(session);
        }
    }
    Ok(found)
}

pub fn pause_music() -> windows::core::Result<bool> {
    let mut paused = false;
    for session in apple_music(PlaybackStatus::Playing)? {
        paused |= session.TryPauseAsync()?.get()?;
    }
    Ok(paused)
}

pub fn resume_music() -> windows::core::Result<()> {
    for session in apple_music(PlaybackStatus::Paused)? {
        session.TryPlayAsync()?.get()?;
    }
    Ok(())
}
