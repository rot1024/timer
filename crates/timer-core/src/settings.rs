use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::countdown::{ceil_secs, Countdown, TimerState};

pub const DEFAULT_DURATION: Duration = Duration::from_secs(60 * 60);

const DEFAULT_IDLE_MINUTES: u64 = 5;
const DEFAULT_REST_MINUTES: u64 = 5;

/// `settings.json` の中身。項目名は WinForms 版（System.Text.Json の既定の PascalCase）と同じにしてあるので、
/// 前の版の設定ファイルをそのまま読める。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    pub reset_duration_seconds: u64,
    pub remaining_seconds: u64,
    pub running: bool,
    pub top_most: bool,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    /// TODO の一覧を開いているか
    pub list_open: bool,
    /// 時計を一覧の下に置き、一覧を上に開くか
    pub timer_at_bottom: bool,
    /// 作業中に無操作がこの分だけ続いたら、離席とみなして止める。0 なら止めない。未設定なら既定の長さ
    pub idle_minutes: Option<u64>,
    /// 作業のあとに休憩するか。未設定ならする
    pub pomodoro: Option<bool>,
    pub rest_minutes: Option<u64>,
    /// 1 日の作業時間の上限。0 ならなし
    pub daily_limit_hours: u64,
    /// 休憩中は音楽を止めるか。未設定なら止める
    pub pause_music: Option<bool>,
    /// 一覧から作業を始めたら、一覧を閉じるか。未設定なら閉じる
    pub close_list_on_start: Option<bool>,
    /// 1 日の始まりの時刻。夜をまたいで作業しても、同じ日に数えられるように
    pub day_start_hour: u32,
    /// 時間が来たときに鳴らすファイル。未設定なら最初から入っている音で、空なら鳴らさない
    pub time_up_sound: Option<String>,
    /// 休憩が終わったときに鳴らすファイル。未設定なら最初から入っている音で、空なら鳴らさない
    pub rest_over_sound: Option<String>,
    /// 音を、止めるまで繰り返すか。未設定なら繰り返さない（席を外している間、鳴り続けないように）
    pub repeat_sound: Option<bool>,
    /// 時間が来たことなどを、画面いっぱいに知らせるか。しないなら、メインのウィンドウを光らせる。未設定ならする
    pub cover_screen: Option<bool>,
}

/// 音を鳴らすとき
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chime {
    TimeUp,
    RestOver,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sound {
    BuiltIn,
    File(String),
    Silent,
}

impl Settings {
    pub fn sound(&self, chime: Chime) -> Sound {
        let file = match chime {
            Chime::TimeUp => &self.time_up_sound,
            Chime::RestOver => &self.rest_over_sound,
        };
        match file {
            None => Sound::BuiltIn,
            Some(file) if file.is_empty() => Sound::Silent,
            Some(file) => Sound::File(file.clone()),
        }
    }

    pub fn set_sound(&mut self, chime: Chime, sound: Sound) {
        let file = match sound {
            Sound::BuiltIn => None,
            Sound::File(file) => Some(file),
            Sound::Silent => Some(String::new()),
        };
        match chime {
            Chime::TimeUp => self.time_up_sound = file,
            Chime::RestOver => self.rest_over_sound = file,
        }
    }

    pub fn cover_screen(&self) -> bool {
        self.cover_screen.unwrap_or(true)
    }

    pub fn repeat_sound(&self) -> bool {
        self.repeat_sound.unwrap_or(false)
    }

    pub fn pomodoro(&self) -> bool {
        self.pomodoro.unwrap_or(true)
    }

    pub fn rest_minutes(&self) -> u64 {
        self.rest_minutes.unwrap_or(DEFAULT_REST_MINUTES).max(1)
    }

    pub fn rest_length(&self) -> Option<Duration> {
        self.pomodoro()
            .then(|| Duration::from_secs(self.rest_minutes() * 60))
    }

    pub fn close_list_on_start(&self) -> bool {
        self.close_list_on_start.unwrap_or(true)
    }

    pub fn pause_music(&self) -> bool {
        self.pause_music.unwrap_or(true)
    }

    pub fn day_start_hour(&self) -> u32 {
        self.day_start_hour.min(23)
    }

    pub fn idle_minutes(&self) -> u64 {
        self.idle_minutes.unwrap_or(DEFAULT_IDLE_MINUTES)
    }

    pub fn idle_limit(&self) -> Option<Duration> {
        let minutes = self.idle_minutes();
        (minutes > 0).then(|| Duration::from_secs(minutes * 60))
    }

    /// 保存しておいた状態からカウントダウンを作る。動いていた場合は一時停止の状態にする
    pub fn countdown(&self) -> Countdown {
        let reset = Duration::from_secs(self.reset_duration_seconds.max(1));
        // 時間切れのまま閉じた場合は、リセットしたときの時間から始める
        let remaining = if self.remaining_seconds > 0 {
            Duration::from_secs(self.remaining_seconds)
        } else {
            reset
        };
        let mut countdown = Countdown::new(reset);
        countdown.restore(reset, remaining, self.running);
        countdown
    }

    /// カウントダウンの今の状態を書き込む（ウィンドウの位置と最前面はそのまま）
    pub fn record(&mut self, countdown: &Countdown, now: std::time::SystemTime) {
        self.reset_duration_seconds = countdown.reset_duration().as_secs().max(1);
        self.remaining_seconds = ceil_secs(countdown.remaining(now));
        self.running = matches!(countdown.state(), TimerState::Running | TimerState::Paused);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_winforms_settings() {
        let json = r#"{
  "ResetDurationSeconds": 1500,
  "RemainingSeconds": 600,
  "Running": true,
  "TopMost": true,
  "WindowX": -1200,
  "WindowY": null
}"#;
        let settings: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.reset_duration_seconds, 1500);
        assert_eq!(settings.window_x, Some(-1200));
        assert_eq!(settings.window_y, None);

        let countdown = settings.countdown();
        assert_eq!(countdown.state(), TimerState::Paused);
        assert_eq!(
            countdown.remaining(std::time::SystemTime::now()),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn missing_fields_fall_back() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        let countdown = settings.countdown();
        assert_eq!(countdown.state(), TimerState::Idle);
        assert_eq!(countdown.reset_duration(), Duration::from_secs(1));
        assert_eq!(settings.sound(Chime::TimeUp), Sound::BuiltIn);
        assert!(!settings.repeat_sound());
        assert!(settings.cover_screen());
    }

    #[test]
    fn keeps_a_sound_for_each_chime() {
        let mut settings = Settings::default();
        let file = Sound::File("/a/b.mp3".into());
        settings.set_sound(Chime::TimeUp, Sound::Silent);
        settings.set_sound(Chime::RestOver, file.clone());
        let json = serde_json::to_string(&settings).unwrap();
        let mut settings: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(settings.sound(Chime::TimeUp), Sound::Silent);
        assert_eq!(settings.sound(Chime::RestOver), file);
        settings.set_sound(Chime::RestOver, Sound::BuiltIn);
        assert_eq!(settings.sound(Chime::RestOver), Sound::BuiltIn);
    }

    #[test]
    fn finished_restores_reset_duration() {
        let settings = Settings {
            reset_duration_seconds: 300,
            remaining_seconds: 0,
            ..Settings::default()
        };
        assert_eq!(
            settings.countdown().remaining(std::time::SystemTime::now()),
            Duration::from_secs(300)
        );
    }
}
