use std::ffi::{c_void, CString};
use std::path::Path;
use std::sync::Mutex;

use objc2::class;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};

/// `NSScreenSaverWindowLevel`。全画面のアプリは `NSMainMenuWindowLevel`（24）以下にいるので、
/// これで上に出る（hatto と同じ）
const NS_SCREEN_SAVER_WINDOW_LEVEL: isize = 1000;

pub fn raise_above_fullscreen(window: &tauri::WebviewWindow) -> Result<(), String> {
    let ns_window = window.ns_window().map_err(|e| e.to_string())? as *mut AnyObject;
    if ns_window.is_null() {
        return Err("window has no NSWindow yet".into());
    }
    // SAFETY: `ns_window()` はこのウィンドウの生きている NSWindow を返す。`setLevel:` は NSInteger を 1 つ取る
    unsafe {
        let _: () = msg_send![ns_window, setLevel: NS_SCREEN_SAVER_WINDOW_LEVEL];
    }
    Ok(())
}

/// 鳴っている NSSound。止めるときまで持っておく
struct Sound(Retained<AnyObject>);

// SAFETY: NSSound はどのスレッドから再生・停止してもよい
unsafe impl Send for Sound {}

static SOUND: Mutex<Option<Sound>> = Mutex::new(None);

pub fn play_wav(data: &'static [u8], repeat: bool) {
    // SAFETY: `data` をコピーした NSData から NSSound を作る。読めなければ nil を返す
    let sound: Option<Retained<AnyObject>> = unsafe {
        let ns_data: *mut AnyObject = msg_send![
            class!(NSData),
            dataWithBytes: data.as_ptr().cast::<c_void>(),
            length: data.len()
        ];
        msg_send![msg_send![class!(NSSound), alloc], initWithData: ns_data]
    };
    play(sound, repeat);
}

pub fn play_file(path: &Path, repeat: bool, failed: impl FnOnce() + Send + 'static) {
    let path = path.to_str().and_then(|p| CString::new(p).ok());
    // SAFETY: NSString と NSSound を作るだけ。
    // `initWithContentsOfFile:byReference:` は読めないファイルなら nil を返す
    let sound: Option<Retained<AnyObject>> = path.and_then(|path| unsafe {
        let ns_path: *mut AnyObject =
            msg_send![class!(NSString), stringWithUTF8String: path.as_ptr()];
        msg_send![
            msg_send![class!(NSSound), alloc],
            initWithContentsOfFile: ns_path,
            byReference: Bool::YES
        ]
    });
    if !play(sound, repeat) {
        failed();
    }
}

fn play(sound: Option<Retained<AnyObject>>, repeat: bool) -> bool {
    let Some(sound) = sound else {
        return false;
    };
    // SAFETY: 生きている NSSound に、繰り返しと音量を指定して鳴らす
    let started: Bool = unsafe {
        let _: () = msg_send![&sound, setLoops: Bool::new(repeat)];
        let _: () = msg_send![&sound, setVolume: 1.0f32];
        msg_send![&sound, play]
    };
    if let Ok(mut slot) = SOUND.lock() {
        *slot = Some(Sound(sound));
    }
    started.as_bool()
}

pub fn stop_sound() {
    let Some(Sound(sound)) = SOUND.lock().ok().and_then(|mut slot| slot.take()) else {
        return;
    };
    // SAFETY: 鳴らしている NSSound を止める
    unsafe {
        let _: Bool = msg_send![&sound, stop];
    }
}

pub fn idle() -> Option<std::time::Duration> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    }
    const COMBINED_SESSION_STATE: i32 = 0;
    const ANY_INPUT_EVENT: u32 = u32::MAX;

    // SAFETY: 引数は値だけで、どのスレッドからでも呼べる
    let seconds =
        unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT) };
    std::time::Duration::try_from_secs_f64(seconds).ok()
}

pub fn pointer_down() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    }
    const COMBINED_SESSION_STATE: i32 = 0;

    // SAFETY: 引数は値だけで、どのスレッドからでも呼べる。0 は左、1 は右のボタン
    (0..2).any(|button| unsafe { CGEventSourceButtonState(COMBINED_SESSION_STATE, button) })
}
