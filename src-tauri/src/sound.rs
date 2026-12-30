//! 時間が来たときと、休憩が終わったときの音。最初から入っている音か、選んだファイルを鳴らす。
//! 鳴らすのも止めるのも、メインスレッドでする（止めたあとで鳴り出さないように）。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use tauri::AppHandle;
use timer_core::settings::{Chime, Sound};

use crate::platform;

/// 試しに鳴らす長さ。長い曲を選んでも、ここで止める
const PREVIEW: Duration = Duration::from_secs(8);

/// 最初から入っている音を、続けて鳴らす回数。気づくには十分で、席を外していてもうるさくないように
const BUILT_IN_TIMES: usize = 4;

/// 描いている途中でも聞こえるように、操作していても、これだけは鳴らす
const HEARD: Duration = Duration::from_secs(2);

/// ファイルを選ぶときに出す拡張子。鳴らせるかどうかは OS による
pub const EXTENSIONS: [&str; 9] = [
    "wav", "mp3", "m4a", "aac", "flac", "wma", "ogg", "aiff", "aif",
];

/// 鳴らすか止めるたびに変わる。遅れて届いた知らせが、今の音のものかを見分ける
static PLAYING: AtomicU64 = AtomicU64::new(0);

/// 時間が来たことを知らせる音が鳴り始めた時刻。試しに鳴らしているだけなら None
static ALERTED: Mutex<Option<Instant>> = Mutex::new(None);

fn alerted() -> MutexGuard<'static, Option<Instant>> {
    ALERTED.lock().unwrap_or_else(|e| e.into_inner())
}

/// 最初から入っている音。`scripts/make-sounds.py` で作った 1 回分を、続けて鳴らす回数だけつなげる。
/// 鳴っている間は捨てられないので、作ったら持っておく
fn built_in(chime: Chime) -> &'static [u8] {
    static TIME_UP: OnceLock<Vec<u8>> = OnceLock::new();
    static REST_OVER: OnceLock<Vec<u8>> = OnceLock::new();
    match chime {
        Chime::TimeUp => {
            TIME_UP.get_or_init(|| repeat_wav(include_bytes!("../sounds/time-up.wav")))
        }
        Chime::RestOver => {
            REST_OVER.get_or_init(|| repeat_wav(include_bytes!("../sounds/rest-over.wav")))
        }
    }
}

/// 44 バイトの見出しのあとに、音だけが続く WAV を、[`BUILT_IN_TIMES`] 回つなげる
fn repeat_wav(wav: &[u8]) -> Vec<u8> {
    let (header, samples) = wav.split_at(44);
    let samples = samples.repeat(BUILT_IN_TIMES);
    let size = samples.len() as u32;
    let mut repeated = header.to_vec();
    repeated[4..8].copy_from_slice(&(size + 36).to_le_bytes());
    repeated[40..44].copy_from_slice(&size.to_le_bytes());
    repeated.extend(samples);
    repeated
}

/// 鳴らす。ファイルが鳴らせなければ、最初から入っている音にする
pub fn start(app: &AppHandle, chime: Chime, sound: &Sound, repeat: bool) {
    play(app, chime, sound, repeat, move |app| {
        start(app, chime, &Sound::BuiltIn, repeat);
    });
    *alerted() = Some(Instant::now());
}

/// 知らせる音が鳴っている間に、何か操作したら止める。`idle` は、最後に操作してからの時間
pub fn stop_when_used(app: &AppHandle, idle: Duration) {
    let since = *alerted();
    if since.is_some_and(|since| since.elapsed() > idle + HEARD) {
        let _ = app.run_on_main_thread(move || {
            // 待っている間に、次の音が鳴り始めたかもしれない
            if *alerted() == since {
                stop();
            }
        });
    }
}

/// 試しに少しだけ鳴らす。ファイルが鳴らせなければ `failed` を呼ぶ
pub fn preview(
    app: &AppHandle,
    chime: Chime,
    sound: &Sound,
    failed: impl FnOnce(&AppHandle) + Send + 'static,
) {
    let playing = play(app, chime, sound, false, failed);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(PREVIEW);
        let _ = app.run_on_main_thread(move || {
            if PLAYING.load(Ordering::Relaxed) == playing {
                stop();
            }
        });
    });
}

fn play(
    app: &AppHandle,
    chime: Chime,
    sound: &Sound,
    repeat: bool,
    failed: impl FnOnce(&AppHandle) + Send + 'static,
) -> u64 {
    stop();
    let playing = PLAYING.load(Ordering::Relaxed);
    let file = match sound {
        Sound::File(file) => file,
        Sound::BuiltIn => {
            platform::play_wav(built_in(chime), repeat);
            return playing;
        }
        Sound::Silent => return playing,
    };
    let app = app.clone();
    platform::play_file(Path::new(file), repeat, move || {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            if PLAYING.load(Ordering::Relaxed) == playing {
                stop();
                failed(&app2);
            }
        });
    });
    playing
}

pub fn stop() {
    *alerted() = None;
    PLAYING.fetch_add(1, Ordering::Relaxed);
    platform::stop_sound();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_sounds_are_valid_when_repeated() {
        for chime in [Chime::TimeUp, Chime::RestOver] {
            let wav = built_in(chime);
            let size = |at: usize| u32::from_le_bytes(wav[at..at + 4].try_into().unwrap());
            assert_eq!(&wav[36..40], b"data");
            assert_eq!(size(4) as usize, wav.len() - 8);
            assert_eq!(size(40) as usize, wav.len() - 44);
        }
    }
}
