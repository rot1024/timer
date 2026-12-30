use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT,
    DWMWA_TEXT_COLOR,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, SetWindowPos, SIZE_MINIMIZED, SIZE_RESTORED, SWP_NOACTIVATE, SWP_NOCOPYBITS,
    SWP_NOZORDER, WM_DESTROY, WM_SIZE,
};

use super::Fold;

use std::ffi::c_void;
use std::path::Path;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Foundation::TypedEventHandler;
use windows::Media::Core::MediaSource;
use windows::Media::Playback::MediaPlayer;
use windows::Storage::StorageFile;
use windows::Win32::Media::Audio::{
    PlaySoundW, SND_ASYNC, SND_FLAGS, SND_LOOP, SND_MEMORY, SND_NODEFAULT,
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

/// 鳴っている音楽プレーヤーと、鳴らすか止めるたびに変わる番号
static PLAYER: Mutex<(u64, Option<MediaPlayer>)> = Mutex::new((0, None));

fn player() -> MutexGuard<'static, (u64, Option<MediaPlayer>)> {
    PLAYER.lock().unwrap_or_else(|e| e.into_inner())
}

/// 部品の入っていない Windows でも鳴るように、`PlaySound` を使う
pub fn play_wav(data: &'static [u8], repeat: bool) {
    let mut flags = SND_MEMORY | SND_ASYNC | SND_NODEFAULT;
    if repeat {
        flags |= SND_LOOP;
    }
    // SAFETY: `data` は WAV の中身で、鳴っている間もなくならない
    unsafe {
        let _ = PlaySoundW(PCWSTR(data.as_ptr().cast()), None, flags);
    }
}

/// ファイルを開くのに時間がかかることがあるので、別のスレッドで鳴らす
pub fn play_file(path: &Path, repeat: bool, failed: impl FnOnce() + Send + 'static) {
    let path = HSTRING::from(path);
    let failed = Arc::new(Mutex::new(Some(failed)));
    let fail = move || {
        let failed = failed.lock().ok().and_then(|mut failed| failed.take());
        if let Some(failed) = failed {
            failed();
        }
    };
    let turn = player().0;
    std::thread::spawn(move || {
        if start_player(&path, repeat, turn, fail.clone()).is_err() {
            fail();
        }
    });
}

fn start_player(
    path: &HSTRING,
    repeat: bool,
    turn: u64,
    fail: impl Fn() + Send + 'static,
) -> windows::core::Result<()> {
    let file = StorageFile::GetFileFromPathAsync(path)?.get()?;
    let new = MediaPlayer::new()?;
    // 音楽アプリとして扱われて、キーボードの再生ボタンで動かないようにする
    new.CommandManager()?.SetIsEnabled(false)?;
    new.SetIsLoopingEnabled(repeat)?;
    new.SetVolume(1.0)?;
    new.MediaFailed(&TypedEventHandler::new(move |_, _| {
        fail();
        Ok(())
    }))?;
    new.SetSource(&MediaSource::CreateFromStorageFile(&file)?)?;

    let mut player = player();
    // 開いている間に止められていたら、鳴らさない
    if player.0 == turn {
        new.Play()?;
        player.1 = Some(new);
    } else {
        let _ = new.Close();
    }
    Ok(())
}

pub fn stop_sound() {
    // SAFETY: NULL を渡すと、鳴っている音を止めるだけ
    unsafe {
        let _ = PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0));
    }
    let stopped = {
        let mut player = player();
        player.0 += 1;
        player.1.take()
    };
    if let Some(player) = stopped {
        let _ = player.Pause();
        let _ = player.Close();
    }
}

/// WebView の置き方。大きさを変えると、ページが描き直されるまでの間、後ろが透けたり、時計がずれて見えたりする。
/// そこで、ページはいつも一覧を開いたときの大きさにしておき、閉じている間は、一覧の分をウィンドウの外に隠す
struct Page {
    /// WebView を入れてある子ウィンドウ
    container: HWND,
    resize: Box<dyn Fn(i32, i32)>,
    size: Cell<(i32, i32)>,
    fold: Cell<Fold>,
    minimized: Cell<bool>,
}

thread_local! {
    /// メインのウィンドウのもの。ウィンドウと同じ、メインスレッドだけで使う
    static PAGE: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
}

fn page() -> Option<Rc<Page>> {
    PAGE.with_borrow(Clone::clone)
}

impl Page {
    fn place(&self, window: HWND) {
        let mut client = RECT::default();
        // SAFETY: window と container は、いま開いている自分のウィンドウのもの
        unsafe {
            if GetClientRect(window, &mut client).is_err() {
                return;
            }
            let fold = self.fold.get();
            let list = (fold.list * f64::from(GetDpiForWindow(window)) / 96.0).round() as i32;
            let hidden = if fold.open { 0 } else { list };
            let top = if fold.timer_at_bottom { -hidden } else { 0 };
            let size = (client.right, client.bottom + hidden);
            let _ = SetWindowPos(
                self.container,
                None,
                0,
                top,
                size.0,
                size.1,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
            );
            if self.size.replace(size) != size {
                (self.resize)(size.0, size.1);
            }
        }
    }
}

const PAGE_SUBCLASS_ID: usize = 0x7469_6d72;

/// ウィンドウの大きさが変わったら、wry より先に受け取って、WebView を置き直す。
/// wry に渡すと、ページがウィンドウと同じ大きさにされてしまう
unsafe extern "system" fn page_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    let next = || unsafe { DefSubclassProc(window, message, wparam, lparam) };
    match message {
        WM_SIZE => {
            let Some(page) = page() else {
                return next();
            };
            let minimized = wparam.0 == SIZE_MINIMIZED as usize;
            // 最小化とその解除は、tao が状態を覚えるのに使う
            if page.minimized.replace(minimized) || wparam.0 != SIZE_RESTORED as usize {
                let result = next();
                page.size.set((0, 0));
                if !minimized {
                    page.place(window);
                }
                return result;
            }
            page.place(window);
            LRESULT(0)
        }
        WM_DESTROY => {
            PAGE.take();
            // SAFETY: 自分で付けたものを外す
            let _ = unsafe { RemoveWindowSubclass(window, Some(page_proc), PAGE_SUBCLASS_ID) };
            next()
        }
        _ => next(),
    }
}

pub fn tint_title_bar(window: &tauri::WebviewWindow, color: Option<[u8; 3]>) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // COLORREF は 0x00BBGGRR
    let (back, text) = match color {
        Some([r, g, b]) => (u32::from_le_bytes([r, g, b, 0]), 0),
        None => (DWMWA_COLOR_DEFAULT, DWMWA_COLOR_DEFAULT),
    };
    for (attribute, value) in [
        (DWMWA_CAPTION_COLOR, back),
        (DWMWA_BORDER_COLOR, back),
        (DWMWA_TEXT_COLOR, text),
    ] {
        // SAFETY: どれも COLORREF 1 つを受け取る。対応していない Windows では失敗するだけ
        unsafe {
            let _ = DwmSetWindowAttribute(
                HWND(hwnd.0),
                attribute,
                (&raw const value).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

pub fn keep_page_size(window: &tauri::WebviewWindow, fold: Fold) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = hwnd.0 as usize;
    let _ = window.with_webview(move |webview| {
        let window = HWND(hwnd as *mut _);
        let controller = webview.controller();
        // tauri が使っている windows クレートとは版が違うので、型は書かずに推論させる
        let mut container = Default::default();
        // SAFETY: メインスレッドで、開いているウィンドウの WebView に対して呼ぶ
        unsafe {
            if controller.ParentWindow(&mut container).is_err() {
                return;
            }
            let page = Rc::new(Page {
                container: HWND(container.0),
                resize: Box::new(move |width, height| {
                    let mut bounds = Default::default();
                    if controller.Bounds(&mut bounds).is_ok() {
                        (bounds.left, bounds.top) = (0, 0);
                        (bounds.right, bounds.bottom) = (width, height);
                        let _ = controller.SetBounds(bounds);
                    }
                }),
                size: Cell::default(),
                fold: Cell::new(fold),
                minimized: Cell::default(),
            });
            if SetWindowSubclass(window, Some(page_proc), PAGE_SUBCLASS_ID, 0).as_bool() {
                PAGE.set(Some(page.clone()));
                page.place(window);
            }
        }
    });
}

pub fn set_bounds(
    window: &tauri::WebviewWindow,
    position: tauri::PhysicalPosition<i32>,
    outer: tauri::PhysicalSize<u32>,
    fold: Fold,
) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = hwnd.0 as usize;
    // 隠す量とウィンドウの大きさを続けて変えられるように、ウィンドウのスレッドで動かす
    let _ = window.run_on_main_thread(move || {
        let window = HWND(hwnd as *mut _);
        let page = page();
        if let Some(page) = &page {
            page.fold.set(fold);
        }
        // SAFETY: hwnd は、いま開いている自分のウィンドウのもの
        let _ = unsafe {
            // ウィンドウと WebView は別々に動くので、画面の更新をまたぐと、ずれた姿が 1 コマ見える。
            // 更新された直後に始めて、次の更新までに両方を終える
            let _ = DwmFlush();
            SetWindowPos(
                window,
                None,
                position.x,
                position.y,
                outer.width as i32,
                outer.height as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
            )
        };
        // 大きさが変わらず、向きだけが変わったとき
        if let Some(page) = &page {
            page.place(window);
        }
    });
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
