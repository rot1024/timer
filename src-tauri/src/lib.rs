//! アプリ本体。カウントダウンはこのプロセスのスレッドで回し、ページは表示するだけにする。
//! 裏に回ったウィンドウでは、WebView の中のタイマーが遅れることがあるため。

mod menu;
mod music;
mod overlay;
mod platform;
mod settings;
mod sound;

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use menu::Entry;
use serde::Serialize;
use tauri::window::{ProgressBarState, ProgressBarStatus};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, RunEvent, State,
    UserAttentionType, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use timer_core::countdown::{ceil_secs, Session};
use timer_core::export;
use timer_core::placement;
use timer_core::settings::{Chime, Sound};
use timer_core::tracker::review::{Review, Wave};
use timer_core::tracker::Scope;
use timer_core::tracker::{Board, Steps, Task};
use timer_core::{Countdown, Settings, TimerState, Work};

pub const MAIN: &str = "main";
const MENU_TOP_MOST: &str = "top-most";
const MENU_TIMER_AT_BOTTOM: &str = "timer-at-bottom";
const MENU_CLOSE_ON_START: &str = "close-list-on-start";
const MENU_POMODORO: &str = "pomodoro";
const MENU_PAUSE_MUSIC: &str = "pause-music";
/// 後ろに分が付く
const MENU_REST: &str = "rest:";
const REST_CHOICES: [u64; 4] = [3, 5, 10, 15];
/// 後ろに時間が付く
const MENU_LIMIT: &str = "limit:";
/// 1 日の上限の時間。0 はなし
const LIMIT_CHOICES: [u64; 6] = [0, 4, 6, 8, 10, 12];
/// 後ろに分が付く
const MENU_IDLE: &str = "idle:";
/// 無操作で止めるまでの分。0 は止めない
const IDLE_CHOICES: [u64; 6] = [0, 3, 5, 10, 15, 30];
const MENU_WAVE: &str = "wave";
/// CSV に書き出す。後ろに [`Export::menu_id`] の形で、種類と範囲が付く
const MENU_EXPORT: &str = "export:";
/// 後ろに時刻が付く
const MENU_DAY_START: &str = "day-start:";
/// 1 日の始まりの時刻
const DAY_START_CHOICES: [u32; 6] = [0, 3, 5, 8, 10, 12];
/// 後ろに、鳴らすときと、することが付く（`sound:time-up:choose`）
const MENU_SOUND: &str = "sound:";
const MENU_REPEAT_SOUND: &str = "repeat-sound";
const MENU_COVER_SCREEN: &str = "cover-screen";
const CHIMES: [(Chime, &str); 2] = [(Chime::TimeUp, "time-up"), (Chime::RestOver, "rest-over")];
const MENU_RELEASE_KEEP: &str = "release-keep";
const MENU_RELEASE_TIME: &str = "release-time";
/// 後ろに TODO の id が付く
const MENU_DELETE_TASK: &str = "delete-task:";
/// 後ろに TODO の id が付く
const MENU_STEPS: &str = "steps:";
/// 後ろに工程の id が付く
const MENU_DELETE_STEP: &str = "delete-step:";
/// 後ろに工程の id が付く
const MENU_PER_PAGE: &str = "per-page:";

/// WebView2 の起動オプション（Windows だけで効く）。全部のウィンドウで同じにする（違うと同じプロセスで動かせない）。
///
/// 前半は wry の既定。`--force-color-profile=srgb` は、Chromium がディスプレイの色プロファイルに合わせて
/// 色を変換しないようにする。変換されると、アクセントカラーが WinForms 版（GDI はそのまま出す）よりくすんで見える
pub const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --force-color-profile=srgb";

/// 1 秒ちょうどだと遅れで表示の秒が飛ぶので、細かく回す
const TICK_INTERVAL: Duration = Duration::from_millis(200);

/// 「あと 5 分だけ」の長さ
const EXTENSION: Duration = Duration::from_secs(5 * 60);

/// 光らせるときの、タイトルバーの色（赤、緑、青）。`src/main.css` の `--glow` と同じにする
const GLOW_WORK: [u8; 3] = [0xff, 0xb0, 0x20];
const GLOW_REST: [u8; 3] = [0x3d, 0xdc, 0x97];

/// 線を引いている途中に全画面の表示が割り込まないように、ペンやマウスがこれだけ離れるのを待つ
const POINTER_REST: Duration = Duration::from_millis(700);
/// 描き続けていても、これだけ待ったら出す
const POINTER_WAIT_LIMIT: Duration = Duration::from_secs(20);

/// ウィンドウの中身の大きさ（論理ピクセル）。WinForms 版の ClientSize（600x284、物理ピクセルのままだった）の半分に、
/// 作業名の行を足したもの（一覧の高さは `src/list.css` の `#list` と同じにする）。TODO の一覧を開くと、下か上に伸びる
const MAIN_WIDTH: f64 = 300.0;
const MAIN_HEIGHT: f64 = 142.0 + 18.0;
const LIST_HEIGHT: f64 = 400.0;

struct Inner {
    work: Work,
    settings: Settings,
    /// 最後にページへ送った表示。変わったときだけ送る
    shown: Option<(Mode, TimerState, u64, bool)>,
    /// 最後にページへ知らせた、記録に失敗しているかどうか
    shown_failed: bool,
    /// 一覧を開いたときの位置
    opened: Option<Opened>,
    /// 知らせているか、これから知らせること
    alert: Option<overlay::Alert>,
    /// `alert` を、全画面の表示の代わりに、メインのウィンドウを光らせて知らせているか
    glowing: bool,
}

struct Opened {
    position: PhysicalPosition<i32>,
    /// 閉じていたときの上端
    closed_top: i32,
}

struct AppData(Mutex<Inner>);

/// ページに渡す今の状態
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    mode: Mode,
    state: TimerState,
    /// 残りの秒数（切り上げ）
    remaining: u64,
    progress: f64,
    can_edit: bool,
    /// 知らせるために、ウィンドウを光らせるか
    glow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Work,
    /// 時間が来て、休憩するか続けるかを待っている
    Overtime,
    Rest,
}

impl Inner {
    /// 知らせていることが、今の状態に合っているか
    fn alert_is_current(&self, alert: overlay::Alert) -> bool {
        let work = &self.work;
        match alert {
            overlay::Alert::Time => work.session.countdown.state() == TimerState::Finished,
            overlay::Alert::Work => work.waiting_for_break(),
            overlay::Alert::Rest => work
                .rest()
                .is_some_and(|rest| rest.state() == TimerState::Finished),
        }
    }

    fn snapshot(&self, now: SystemTime) -> Snapshot {
        let countdown = self.work.rest().unwrap_or(&self.work.session.countdown);
        let mode = if self.work.rest().is_some() {
            Mode::Rest
        } else if self.work.waiting_for_break() {
            Mode::Overtime
        } else {
            Mode::Work
        };
        Snapshot {
            mode,
            state: countdown.state(),
            remaining: ceil_secs(countdown.remaining(now)),
            progress: countdown.progress(now),
            can_edit: mode == Mode::Work && countdown.can_edit(),
            glow: self.glowing && self.alert.is_some(),
        }
    }
}

/// 状態を変えて、表示が変わっていたらメインのウィンドウとタスクバーの進み具合を更新する。
/// ウィンドウの操作は、ロックを放してからする（メインスレッドを待つ操作がロックを待って止まらないように）
fn update<T>(app: &AppHandle, f: impl FnOnce(&mut Work, SystemTime) -> T) -> (T, Snapshot) {
    let now = SystemTime::now();
    let (value, snapshot, changed, glow, board_changed, music, close_alert) =
        with_inner(app, |inner| {
            let was_resting = inner.work.rest().is_some();
            let value = f(&mut inner.work, now);
            let close_alert = inner
                .alert
                .is_some_and(|alert| !inner.alert_is_current(alert));
            if close_alert {
                inner.alert = None;
            }
            let snapshot = inner.snapshot(now);
            let key = (
                snapshot.mode,
                snapshot.state,
                snapshot.remaining,
                snapshot.glow,
            );
            let changed = inner.shown != Some(key);
            let glowed = inner.shown.is_some_and(|(.., glow)| glow);
            let glow = (glowed != snapshot.glow).then_some(snapshot.glow);
            inner.shown = Some(key);
            let failed = inner.work.failed();
            let board_changed = inner.work.take_dirty() || inner.shown_failed != failed;
            inner.shown_failed = failed;
            let music = match (was_resting, inner.work.rest().is_some()) {
                (false, true) => inner
                    .settings
                    .pause_music()
                    .then_some(music::Command::Pause),
                (true, false) if inner.work.working() => Some(music::Command::Resume),
                (true, false) => Some(music::Command::Forget),
                _ => None,
            };
            (
                value,
                snapshot,
                changed,
                glow,
                board_changed,
                music,
                close_alert,
            )
        });

    if let Some(command) = music {
        music::send(command);
    }
    if close_alert {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            overlay::close(&app2, overlay::Class::Alert);
            sound::stop();
        });
    }
    if changed {
        let _ = app.emit_to(MAIN, "timer", snapshot.clone());
        if let Some(window) = app.get_webview_window(MAIN) {
            let _ = window.set_progress_bar(progress_bar(&snapshot));
            if let Some(glow) = glow {
                // 裏に回っていても気づけるように、タスクバーのアイコンも点滅させる
                let attention = glow.then_some(UserAttentionType::Critical);
                let _ = window.request_user_attention(attention);
                let color = match snapshot.mode {
                    Mode::Rest => GLOW_REST,
                    Mode::Work | Mode::Overtime => GLOW_WORK,
                };
                platform::tint_title_bar(&window, glow.then_some(color));
            }
        }
    }
    if board_changed {
        // 中身はページが取りに来る（どこから先を折りたたむかは、ページの側の日付で決まるため）
        let _ = app.emit_to(MAIN, "board", ());
    }
    (value, snapshot)
}

fn progress_bar(snapshot: &Snapshot) -> ProgressBarState {
    let percent = (snapshot.progress * 100.0).round() as u64;
    let (status, progress) = match snapshot.state {
        TimerState::Running if snapshot.mode == Mode::Rest => {
            (ProgressBarStatus::Paused, Some(percent))
        }
        TimerState::Running => (ProgressBarStatus::Normal, Some(percent)),
        TimerState::Paused => (ProgressBarStatus::Paused, Some(percent)),
        TimerState::Finished => (ProgressBarStatus::Error, Some(100)),
        TimerState::Idle => (ProgressBarStatus::None, None),
    };
    ProgressBarState {
        status: Some(status),
        progress,
    }
}

fn with_inner<T>(app: &AppHandle, f: impl FnOnce(&mut Inner) -> T) -> T {
    let data = app.state::<AppData>();
    let mut inner = data.0.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut inner)
}

#[tauri::command]
fn snapshot(data: State<AppData>) -> Snapshot {
    let inner = data.0.lock().unwrap_or_else(|e| e.into_inner());
    inner.snapshot(SystemTime::now())
}

/// 開始 / 一時停止 / 再開
#[tauri::command]
fn toggle(app: AppHandle) -> Snapshot {
    update(&app, |work, now| work.toggle(now)).1
}

#[tauri::command]
fn reset(app: AppHandle) -> Snapshot {
    sound::stop();
    overlay::close(&app, overlay::Class::Alert);
    update(&app, |work, now| work.reset(now)).1
}

#[tauri::command]
fn set_duration(app: AppHandle, seconds: u64) -> Snapshot {
    update(&app, |work, _| {
        let busy = work.rest().is_some() || work.waiting_for_break();
        let countdown = &mut work.session.countdown;
        if seconds > 0 && !busy && countdown.can_edit() {
            countdown.set_duration(Duration::from_secs(seconds));
        }
    })
    .1
}

/// TODO の一覧と、記録に失敗しているかどうか
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BoardView {
    #[serde(flatten)]
    board: Board,
    failed: bool,
    list_open: bool,
    timer_at_bottom: bool,
    /// 離席として除いた時間（秒）。作業に含めるか聞いている間だけ
    excluded: Option<u64>,
    /// 今日の作業時間（秒）
    today: i64,
    over_limit: bool,
    /// これより前に完了したものは折りたたむ（昨日の始まり。UNIX 時間のミリ秒）
    recent_since: i64,
    /// 1 日の上限（秒）。0 ならなし
    daily_limit: u64,
}

#[tauri::command]
fn board(app: AppHandle) -> BoardView {
    with_inner(&app, |inner| {
        let recent_since = inner.day_start(1);
        let board = inner.work.tracker().map(|t| t.board(recent_since));
        let today = inner.today();
        BoardView {
            today,
            recent_since,
            daily_limit: inner.settings.daily_limit_hours * 3600,
            over_limit: inner.over_limit(today),
            failed: inner.work.failed() || !matches!(board, Some(Ok(_))),
            board: board.and_then(Result::ok).unwrap_or_default(),
            list_open: inner.settings.list_open,
            timer_at_bottom: inner.settings.timer_at_bottom,
            excluded: inner.work.excluded().map(|d| d.as_secs()),
        }
    })
}

impl Inner {
    /// 今日が始まった時刻の、`back` 日前（UNIX 時間のミリ秒）
    fn day_start(&self, back: u32) -> i64 {
        let hour = self.settings.day_start_hour();
        self.work
            .tracker()
            .and_then(|t| t.day_start(hour, back, SystemTime::now()).ok())
            .unwrap_or_default()
    }

    /// 今日の作業時間（秒）
    fn today(&self) -> i64 {
        self.work
            .tracker()
            .and_then(|t| t.worked_since(self.day_start(0)).ok())
            .unwrap_or_default()
    }

    fn over_limit(&self, today: i64) -> bool {
        let limit = self.settings.daily_limit_hours as i64 * 3600;
        limit > 0 && today >= limit
    }
}

/// 休憩の前後に見せるもの
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Effort {
    /// 選んでいる TODO
    title: Option<String>,
    /// 休まずに作業した時間（秒）
    streak: u64,
    today: i64,
    over_limit: bool,
}

#[tauri::command]
fn effort(app: AppHandle) -> Effort {
    with_inner(&app, |inner| {
        let today = inner.today();
        let board = inner.work.tracker().and_then(|t| t.board(i64::MAX).ok());
        Effort {
            title: board.and_then(|board| {
                let task = board.current?.title;
                Some(match board.current_step {
                    Some(step) => match board.current_page {
                        Some(page) => format!("{task} › {} #{page}", step.title),
                        None => format!("{task} › {}", step.title),
                    },
                    None => task,
                })
            }),
            streak: inner.work.streak().as_secs(),
            today,
            over_limit: inner.over_limit(today),
        }
    })
}

/// 時間が来たあとの「休憩する」
#[tauri::command]
fn take_break(app: AppHandle) {
    update(&app, |work, now| {
        if work.waiting_for_break() {
            work.take_break(now);
        }
    });
}

/// 時間が来たあとの「あと 5 分だけ」
#[tauri::command]
fn extend_work(app: AppHandle) {
    update(&app, |work, now| work.extend(EXTENSION, now));
}

/// 休憩が終わったあとの「作業を再開」
#[tauri::command]
fn resume_work(app: AppHandle) {
    update(&app, |work, now| {
        if work.rest().is_some() {
            work.toggle(now);
        }
    });
}

#[tauri::command]
fn done_before(app: AppHandle, before: i64, limit: i64) -> Vec<Task> {
    with_inner(&app, |inner| {
        inner
            .work
            .tracker()
            .and_then(|t| t.done_before(before, limit).ok())
            .unwrap_or_default()
    })
}

#[tauri::command]
fn add_task(app: AppHandle, title: String) {
    update(&app, |work, now| work.edit(|t| t.add(&title, now)));
}

#[tauri::command]
fn rename_task(app: AppHandle, id: i64, title: String) {
    update(&app, |work, _| work.edit(|t| t.rename(id, &title)));
}

#[tauri::command]
fn reorder_tasks(app: AppHandle, ids: Vec<i64>) {
    update(&app, |work, _| work.edit(|t| t.reorder(&ids)));
}

#[tauri::command]
fn start_task(app: AppHandle, id: i64) {
    start(&app, |work, now| work.start_task(id, now));
}

#[tauri::command]
fn start_step(app: AppHandle, id: i64) {
    start(&app, |work, now| work.start_step(id, now));
}

#[tauri::command]
fn start_page(app: AppHandle, step: i64, page: Option<i64>) {
    start(&app, |work, now| work.start_page(step, page, now));
}

#[tauri::command]
fn set_page_done(app: AppHandle, step: i64, page: i64, done: bool) {
    update(&app, |work, now| work.set_page_done(step, page, done, now));
}

/// ページ数を変える。0 ならページを使わない
#[tauri::command]
fn set_pages(app: AppHandle, task: i64, pages: i64) {
    update(&app, |work, now| {
        work.edit(|t| t.set_pages(task, Some(pages), now))
    });
}

/// 一覧から始める（一時停止する）
fn start(app: &AppHandle, f: impl FnOnce(&mut Work, SystemTime)) {
    let (started, _) = update(app, |work, now| {
        f(work, now);
        work.working()
    });
    // 一時停止したときは、続けて一覧を使うかもしれないので閉じない
    let close = with_inner(app, |inner| {
        started && inner.settings.list_open && inner.settings.close_list_on_start()
    });
    if close {
        arrange(app, |settings| settings.list_open = false);
        let _ = app.emit_to(MAIN, "board", ());
    }
}

/// TODO の工程とテンプレート。終わったか、消した TODO なら null
#[tauri::command]
fn task_steps(app: AppHandle, task: i64) -> Option<Steps> {
    with_inner(&app, |inner| inner.work.tracker()?.steps(task).ok()?)
}

#[tauri::command]
fn task_review(app: AppHandle, task: i64) -> Option<Review> {
    with_inner(&app, |inner| {
        let hour = inner.settings.day_start_hour();
        let tracker = inner.work.tracker()?;
        tracker.review(task, hour, SystemTime::now()).ok()?
    })
}

/// `end`（`YYYY-MM-DD`。null なら今日）までの `count` 日
#[tauri::command]
fn wave(app: AppHandle, end: Option<String>, count: u32) -> Option<Wave> {
    with_inner(&app, |inner| {
        let hour = inner.settings.day_start_hour();
        let tracker = inner.work.tracker()?;
        let count = count.clamp(1, 366);
        tracker
            .wave(end.as_deref(), count, hour, SystemTime::now())
            .ok()
    })
}

#[tauri::command]
fn set_due(app: AppHandle, task: i64, day: Option<String>) {
    update(&app, |work, _| {
        work.edit(|t| t.set_due(task, day.as_deref()))
    });
}

#[tauri::command]
fn set_rushed_from(app: AppHandle, task: i64, day: Option<String>) {
    update(&app, |work, _| {
        work.edit(|t| t.set_rushed_from(task, day.as_deref()))
    });
}

#[tauri::command]
fn add_step(app: AppHandle, task: i64, title: String) {
    update(&app, |work, _| work.edit(|t| t.add_step(task, &title)));
}

#[tauri::command]
fn rename_step(app: AppHandle, id: i64, title: String) {
    update(&app, |work, _| work.edit(|t| t.rename_step(id, &title)));
}

#[tauri::command]
fn reorder_steps(app: AppHandle, ids: Vec<i64>) {
    update(&app, |work, _| work.edit(|t| t.reorder_steps(&ids)));
}

#[tauri::command]
fn set_step_done(app: AppHandle, id: i64, done: bool) {
    update(&app, |work, now| work.set_step_done(id, done, now));
}

#[tauri::command]
fn delete_step(app: AppHandle, id: i64) {
    update(&app, |work, now| work.delete_step(id, now));
    let _ = app.emit_to(MAIN, "step-deleted", id);
}

#[tauri::command]
fn restore_step(app: AppHandle, id: i64) {
    update(&app, |work, now| {
        work.edit(|t| t.set_step_deleted(id, false, now))
    });
}

#[tauri::command]
fn apply_template(app: AppHandle, task: i64, template: i64) {
    update(&app, |work, _| {
        work.edit(|t| t.apply_template(task, template))
    });
}

#[tauri::command]
fn save_template(app: AppHandle, task: i64, title: String) {
    update(&app, |work, now| {
        work.edit(|t| t.save_template(task, &title, now))
    });
}

#[tauri::command]
fn set_template_deleted(app: AppHandle, id: i64, deleted: bool) {
    update(&app, |work, now| {
        work.edit(|t| t.set_template_deleted(id, deleted, now))
    });
}

#[tauri::command]
fn set_task_done(app: AppHandle, id: i64, done: bool) {
    update(&app, |work, now| work.set_done(id, done, now));
}

#[tauri::command]
fn delete_task(app: AppHandle, id: i64) {
    update(&app, |work, now| work.delete(id, now));
    // メニューから消したときも、ページで「元に戻す」を出す
    let _ = app.emit_to(MAIN, "task-deleted", id);
}

#[tauri::command]
fn restore_task(app: AppHandle, id: i64) {
    update(&app, |work, now| {
        work.edit(|t| t.set_deleted(id, false, now))
    });
}

/// 名前を付けずに動かしている（動かした）時間に、名前を付ける
#[tauri::command]
fn name_work(app: AppHandle, title: String) {
    update(&app, |work, now| work.edit(|t| t.name_unnamed(&title, now)));
}

/// 離席として除いた時間を、作業に含めるか、除いたままにするか
#[tauri::command]
fn answer_away(app: AppHandle, include: bool) {
    update(&app, |work, _| {
        if include {
            work.include_away();
        } else {
            work.dismiss_away();
        }
    });
}

fn main_height(list_open: bool) -> f64 {
    MAIN_HEIGHT + if list_open { LIST_HEIGHT } else { 0.0 }
}

fn fold(settings: &Settings) -> platform::Fold {
    platform::Fold {
        open: settings.list_open,
        timer_at_bottom: settings.timer_at_bottom,
        list: LIST_HEIGHT,
    }
}

/// TODO の一覧を開閉する
#[tauri::command]
fn set_list_open(app: AppHandle, open: bool) {
    arrange(&app, |settings| settings.list_open = open);
}

/// 一覧の開閉か向きを変えて、時計が同じ場所に残るように、ウィンドウの位置と大きさを直す。
/// 画面の端でずらして開いたときは、動かされていなければ、閉じたときに元の場所へ戻す
fn arrange(app: &AppHandle, change: impl FnOnce(&mut Settings)) {
    let (before, after, opened) = with_inner(app, |inner| {
        let before = inner.settings.clone();
        change(&mut inner.settings);
        (before, inner.settings.clone(), inner.opened.take())
    });
    let Some(window) = app.get_webview_window(MAIN) else {
        return;
    };
    let (Ok(position), Ok(size), Ok(scale), Ok(Some(monitor))) = (
        window.outer_position(),
        window.outer_size(),
        window.scale_factor(),
        window.current_monitor(),
    ) else {
        return;
    };

    let list = (LIST_HEIGHT * scale).round() as i32;
    let height = size.height as i32;
    let (closed, closed_height) = match opened {
        _ if !before.list_open => (position.y, height),
        Some(opened) if opened.position == position => (opened.closed_top, height - list),
        _ => (
            placement::closed_top(position.y, before.timer_at_bottom, list),
            height - list,
        ),
    };

    let (top, height) = if after.list_open {
        let area = monitor.work_area();
        let area = area.position.y..area.position.y + area.size.height as i32;
        let top = placement::open_top(closed, after.timer_at_bottom, closed_height, list, area);
        with_inner(app, |inner| {
            inner.opened = Some(Opened {
                position: PhysicalPosition::new(position.x, top),
                closed_top: closed,
            });
        });
        (top, closed_height + list)
    } else {
        (closed, closed_height)
    };
    platform::set_bounds(
        &window,
        PhysicalPosition::new(position.x, top),
        PhysicalSize::new(size.width, height as u32),
        LogicalSize::new(MAIN_WIDTH, main_height(after.list_open)),
        fold(&after),
    );
}

/// 右クリックのメニュー。WinForms 版ではタイトルバーのメニューにあった「常に最前面」。
/// TODO や工程の上では、その行のメニューにする
#[tauri::command]
fn show_menu(
    app: AppHandle,
    window: tauri::Window,
    task: Option<i64>,
    step: Option<i64>,
) -> Result<(), String> {
    let entries = match (task, step) {
        (Some(id), _) => task_menu(&app, id),
        (_, Some(id)) => step_menu(&app, id),
        _ => settings_menu(&app),
    };
    menu::popup(&app, &window, entries).map_err(|e| e.to_string())
}

fn task_menu(app: &AppHandle, id: i64) -> Vec<Entry> {
    let done = with_inner(app, |inner| inner.work.tracker()?.is_done(id).ok());
    // 完了した TODO では、同じ画面に振り返りだけが出る
    let open = if done == Some(true) {
        text::review()
    } else {
        text::steps()
    };
    vec![
        Entry::item(format!("{MENU_STEPS}{id}"), open),
        Entry::submenu(text::export(), export_menu(Scope::Task(id))),
        Entry::Separator,
        Entry::item(format!("{MENU_DELETE_TASK}{id}"), text::delete_task()),
    ]
}

fn step_menu(app: &AppHandle, id: i64) -> Vec<Entry> {
    let mut entries = Vec::new();
    // ページを使っていなければ None
    let per_page = with_inner(app, |inner| inner.work.tracker()?.per_page(id).ok()?);
    if let Some(per_page) = per_page {
        entries.push(Entry::check(
            format!("{MENU_PER_PAGE}{id}"),
            text::per_page(),
            per_page,
        ));
    }
    entries.extend([
        Entry::submenu(text::export(), export_menu(Scope::Step(id))),
        Entry::Separator,
        Entry::item(format!("{MENU_DELETE_STEP}{id}"), text::delete_task()),
    ]);
    entries
}

fn export_menu(scope: Scope) -> Vec<Entry> {
    let item = |kind, text| Entry::item(Export { kind, scope }.menu_id(), text);
    vec![
        item(ExportKind::Records, text::export_records()),
        item(ExportKind::Summary, text::export_summary()),
    ]
}

/// 工程の画面のボタンから、その TODO を書き出すときのメニュー
#[tauri::command]
fn show_export_menu(app: AppHandle, window: tauri::Window, task: i64) -> tauri::Result<()> {
    menu::popup(&app, &window, export_menu(Scope::Task(task)))
}

fn settings_menu(app: &AppHandle) -> Vec<Entry> {
    let settings = with_inner(app, |inner| inner.settings.clone());
    let day_start = DAY_START_CHOICES.map(|hour| {
        Entry::check(
            format!("{MENU_DAY_START}{hour}"),
            format!("{hour}:00"),
            settings.day_start_hour() == hour,
        )
    });
    let idle = IDLE_CHOICES.map(|minutes| {
        Entry::check(
            format!("{MENU_IDLE}{minutes}"),
            text::idle_minutes(minutes),
            settings.idle_minutes() == minutes,
        )
    });
    let mut entries = vec![
        Entry::check(MENU_TOP_MOST, text::top_most(), settings.top_most),
        Entry::check(
            MENU_TIMER_AT_BOTTOM,
            text::timer_at_bottom(),
            settings.timer_at_bottom,
        ),
        Entry::check(
            MENU_CLOSE_ON_START,
            text::close_list_on_start(),
            settings.close_list_on_start(),
        ),
        Entry::Separator,
        pomodoro_menu(&settings),
        Entry::check(
            MENU_COVER_SCREEN,
            text::cover_screen(),
            settings.cover_screen(),
        ),
        sound_menu(&settings),
        Entry::submenu(text::idle(), idle.into()),
        Entry::submenu(text::day_start(), day_start.into()),
    ];
    if with_inner(app, |inner| inner.work.tracker().is_some()) {
        entries.push(Entry::Separator);
        entries.push(Entry::item(MENU_WAVE, text::wave()));
        entries.push(Entry::submenu(text::export(), export_menu(Scope::All)));
    }
    entries
}

/// ページが描き終わったら呼ぶ。ウィンドウは描き終わるまで隠しておく（白く光らないように）
#[tauri::command]
fn page_ready(window: tauri::WebviewWindow) {
    overlay::reveal(&window);
}

/// 「あと N 分」がフェードアウトし終わったら呼ぶ
#[tauri::command]
fn overlay_done(window: tauri::WebviewWindow) {
    let _ = window.close();
}

/// 「時間です」の OK。全部のディスプレイの表示を閉じるか、光るのをやめて、音を止める
#[tauri::command]
fn dismiss_alert(app: AppHandle) {
    with_inner(&app, |inner| inner.alert = None);
    overlay::close(&app, overlay::Class::Alert);
    sound::stop();
    update(&app, |_, _| ());
}

/// OS のアクセントカラー（`#rrggbb`）。取れない OS では null で、ページの既定の色を使う
#[tauri::command]
fn accent_color() -> Option<String> {
    platform::accent_color()
}

fn pomodoro_menu(settings: &Settings) -> Entry {
    let mut entries = vec![Entry::check(
        MENU_POMODORO,
        text::pomodoro_enabled(),
        settings.pomodoro(),
    )];
    if platform::CAN_PAUSE_MUSIC {
        entries.push(Entry::check(
            MENU_PAUSE_MUSIC,
            text::pause_music(),
            settings.pause_music(),
        ));
    }
    let rest = REST_CHOICES.map(|minutes| {
        Entry::check(
            format!("{MENU_REST}{minutes}"),
            text::minutes(minutes),
            settings.rest_minutes() == minutes,
        )
    });
    let limit = LIMIT_CHOICES.map(|hours| {
        Entry::check(
            format!("{MENU_LIMIT}{hours}"),
            text::limit_hours(hours),
            settings.daily_limit_hours == hours,
        )
    });
    entries.extend([
        Entry::Separator,
        Entry::submenu(text::rest_length(), rest.into()),
        Entry::submenu(text::daily_limit(), limit.into()),
    ]);
    Entry::submenu(text::pomodoro(), entries)
}

fn sound_menu(settings: &Settings) -> Entry {
    let mut entries: Vec<_> = CHIMES
        .iter()
        .map(|&(chime, name)| {
            let id = |action| format!("{MENU_SOUND}{name}:{action}");
            let sound = settings.sound(chime);
            let mut entries = vec![Entry::check(
                id("default"),
                text::default_sound(),
                sound == Sound::BuiltIn,
            )];
            if let Sound::File(file) = &sound {
                let name = Path::new(file).file_name().unwrap_or_default();
                entries.push(Entry::check(id("keep"), name.to_string_lossy(), true));
            }
            entries.extend([
                Entry::check(id("silent"), text::no_sound(), sound == Sound::Silent),
                Entry::Separator,
                Entry::item(id("choose"), text::choose_sound()),
            ]);
            if sound != Sound::Silent {
                entries.push(Entry::item(id("preview"), text::preview_sound()));
            }
            Entry::submenu(text::chime(chime), entries)
        })
        .collect();
    entries.extend([
        Entry::Separator,
        Entry::check(
            MENU_REPEAT_SOUND,
            text::repeat_sound(),
            settings.repeat_sound(),
        ),
    ]);
    Entry::submenu(text::sound(), entries)
}

/// 音のメニューの項目を選んだ。`id` は `time-up:choose` など
fn on_sound_menu(app: &AppHandle, id: &str) {
    let Some((name, action)) = id.split_once(':') else {
        return;
    };
    let Some(&(chime, _)) = CHIMES.iter().find(|(_, chime)| *chime == name) else {
        return;
    };
    match action {
        "default" => configure(app, |s| s.set_sound(chime, Sound::BuiltIn)),
        "silent" => {
            configure(app, |s| s.set_sound(chime, Sound::Silent));
            // 試しに鳴らしているところだったら、止める
            sound::stop();
        }
        "choose" => choose_sound(app, chime),
        "preview" => preview_sound(app, chime),
        _ => {}
    }
}

fn preview_sound(app: &AppHandle, chime: Chime) {
    let sound = with_inner(app, |inner| inner.settings.sound(chime));
    sound::preview(app, chime, &sound, |app| {
        show_error(app, text::sound_failed());
    });
}

/// 音声ファイルを選んでもらって、鳴らしてみる。鳴らせないファイルなら、前の音に戻す。メインスレッドで呼ぶ
fn choose_sound(app: &AppHandle, chime: Chime) {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(text::chime(chime))
        .add_filter(text::audio_files(), &sound::EXTENSIONS);
    let before = with_inner(app, |inner| inner.settings.sound(chime));
    if let Sound::File(file) = &before {
        if let Some(dir) = Path::new(file).parent() {
            dialog = dialog.set_directory(dir);
        }
    }
    if let Some(window) = app.get_webview_window(MAIN) {
        dialog = dialog.set_parent(&window);
    }
    let file = dialog.pick_file();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(file) = file.await else {
            return;
        };
        let sound = Sound::File(file.path().to_string_lossy().into_owned());
        let _ = app.clone().run_on_main_thread(move || {
            // 選んでいる間に時間が来ていたら、その音を止めない
            let alerting = with_inner(&app, |inner| {
                inner.settings.set_sound(chime, sound.clone());
                inner.alert.is_some()
            });
            if alerting {
                return;
            }
            sound::preview(&app, chime, &sound.clone(), move |app| {
                with_inner(app, |inner| {
                    if inner.settings.sound(chime) == sound {
                        inner.settings.set_sound(chime, before);
                    }
                });
                show_error(app, text::sound_failed());
            });
        });
    });
}

/// 設定を変えて、動いているタイマーにも効かせる
fn configure(app: &AppHandle, change: impl FnOnce(&mut Settings)) {
    with_inner(app, |inner| {
        change(&mut inner.settings);
        inner.work.idle_limit = inner.settings.idle_limit();
        inner.work.rest_length = inner.settings.rest_length();
    });
    let _ = app.emit_to(MAIN, "board", ());
}

/// 選んでいる TODO を外すときのメニュー。ここまでの時間を、その TODO に残すかどうかを選ぶ
#[tauri::command]
fn show_release_menu(app: AppHandle, window: tauri::Window) -> tauri::Result<()> {
    let entries = vec![
        Entry::item(MENU_RELEASE_KEEP, text::release_keep()),
        Entry::item(MENU_RELEASE_TIME, text::release_time()),
    ];
    menu::popup(&app, &window, entries)
}

fn toggle_top_most(app: &AppHandle) {
    let top_most = with_inner(app, |inner| {
        inner.settings.top_most = !inner.settings.top_most;
        inner.settings.top_most
    });
    if let Some(window) = app.get_webview_window(MAIN) {
        let _ = window.set_always_on_top(top_most);
    }
}

fn spawn_ticker(app: AppHandle) {
    std::thread::spawn(move || {
        // 時間が来てから、全画面の表示を出すまで
        let mut waiting_since: Option<Instant> = None;
        let mut pointer_used = Instant::now();
        loop {
            std::thread::sleep(TICK_INTERVAL);

            let idle = platform::idle();
            sound::stop_when_used(&app, idle);
            let (tick, _) = update(&app, |work, now| work.tick(now, idle));

            if tick.finished {
                with_inner(&app, |inner| {
                    inner.glowing = false;
                    inner.alert = Some(if inner.work.rest().is_some() {
                        overlay::Alert::Rest
                    } else if inner.work.waiting_for_break() {
                        overlay::Alert::Work
                    } else {
                        overlay::Alert::Time
                    });
                });
                waiting_since = Some(Instant::now());
            } else if let Some(minutes) = tick.warning {
                let app2 = app.clone();
                if with_inner(&app, |inner| inner.settings.cover_screen()) {
                    let _ = app.run_on_main_thread(move || {
                        overlay::show(&app2, overlay::Kind::Warning { minutes });
                    });
                }
            }

            if platform::pointer_down() {
                pointer_used = Instant::now();
            }
            if waiting_since.is_some_and(|since| {
                pointer_used.elapsed() >= POINTER_REST || since.elapsed() >= POINTER_WAIT_LIMIT
            }) {
                waiting_since = None;
                show_alert(&app);
            }
        }
    });
}

/// 時間が来たことを、全画面の表示か、メインのウィンドウを光らせて知らせる。待っている間に状態が変わっていたら出さない
fn show_alert(app: &AppHandle) {
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(alert) = with_inner(&app2, |inner| inner.alert) {
            overlay::close(&app2, overlay::Class::Warning);
            let chime = match alert {
                overlay::Alert::Time | overlay::Alert::Work => Chime::TimeUp,
                overlay::Alert::Rest => Chime::RestOver,
            };
            let settings = with_inner(&app2, |inner| inner.settings.clone());
            sound::start(
                &app2,
                chime,
                &settings.sound(chime),
                settings.repeat_sound(),
            );
            let cover = settings.cover_screen();
            with_inner(&app2, |inner| inner.glowing = !cover);
            if cover {
                overlay::show(&app2, overlay::Kind::Alert(alert));
            } else {
                update(&app2, |_, _| ());
            }
        }
    });
}

fn build_main_window(app: &AppHandle, settings: &Settings) -> tauri::Result<()> {
    let window = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
        .title(text::app_title())
        .additional_browser_args(BROWSER_ARGS)
        .inner_size(MAIN_WIDTH, main_height(settings.list_open))
        .resizable(false)
        .maximizable(false)
        .always_on_top(settings.top_most)
        .center()
        .visible(false)
        .build()?;

    if let (Some(x), Some(y)) = (settings.window_x, settings.window_y) {
        let position = PhysicalPosition::new(x, y);
        if is_on_screen(app, position) {
            window.set_position(position)?;
        }
    }

    platform::keep_page_size(&window, fold(settings));
    overlay::reveal_later(&window, true);
    Ok(())
}

/// 前回の位置が、今つながっているディスプレイの作業領域にかかっているか。
/// ディスプレイを外したあとで、見えないところに出てしまわないようにする
fn is_on_screen(app: &AppHandle, position: PhysicalPosition<i32>) -> bool {
    let Ok(monitors) = app.available_monitors() else {
        return false;
    };
    monitors.iter().any(|monitor| {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let (left, top) = (position.x, position.y);
        let right = left + (MAIN_WIDTH * scale) as i32;
        let bottom = top + (MAIN_HEIGHT * scale) as i32;
        let area_right = area.position.x + area.size.width as i32;
        let area_bottom = area.position.y + area.size.height as i32;
        left < area_right
            && right > area.position.x
            && top < area_bottom
            && bottom > area.position.y
    })
}

#[derive(Clone, Copy)]
enum ExportKind {
    /// 1 つの区間を 1 行に
    Records,
    /// 1 つの工程を 1 行に
    Summary,
}

#[derive(Clone, Copy)]
struct Export {
    kind: ExportKind,
    scope: Scope,
}

impl Export {
    /// `export:records:task:5` のような形
    fn menu_id(self) -> String {
        let kind = match self.kind {
            ExportKind::Records => "records",
            ExportKind::Summary => "summary",
        };
        let scope = match self.scope {
            Scope::All => "all".into(),
            Scope::Task(id) => format!("task:{id}"),
            Scope::Step(id) => format!("step:{id}"),
        };
        format!("{MENU_EXPORT}{kind}:{scope}")
    }

    fn from_menu_id(id: &str) -> Option<Self> {
        let (kind, scope) = id.strip_prefix(MENU_EXPORT)?.split_once(':')?;
        let kind = match kind {
            "records" => ExportKind::Records,
            "summary" => ExportKind::Summary,
            _ => return None,
        };
        let scope = match scope.split_once(':') {
            None => Scope::All,
            Some(("task", id)) => Scope::Task(id.parse().ok()?),
            Some(("step", id)) => Scope::Step(id.parse().ok()?),
            Some(_) => return None,
        };
        Some(Self { kind, scope })
    }
}

/// 名前を、ファイル名に使える形にする
fn file_name_part(name: &str) -> String {
    let safe = |c: char| match c {
        '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
        c if c.is_control() => '_',
        c => c,
    };
    name.chars().take(40).map(safe).collect()
}

/// 保存する場所を選んでもらって、CSV に書き出す。メインスレッドで呼ぶ（macOS では、そこでしか画面を作れない）
fn export(app: &AppHandle, what: Export) {
    let (names, today) = with_inner(app, |inner| {
        let hour = inner.settings.day_start_hour();
        let tracker = inner.work.tracker()?;
        let today = tracker.today(hour, SystemTime::now()).ok()?;
        Some((tracker.scope_names(what.scope).ok()?, today))
    })
    .unwrap_or_default();
    let mut name = match what.kind {
        ExportKind::Records => "timer",
        ExportKind::Summary => text::summary_file(),
    }
    .to_string();
    for part in names.iter().chain([&today]) {
        name.push('-');
        name.push_str(&file_name_part(part));
    }
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(text::export_title())
        .add_filter("CSV", &["csv"])
        .set_file_name(format!("{name}.csv"));
    // 親を決めないと、最前面のメインのウィンドウの裏に隠れる
    if let Some(window) = app.get_webview_window(MAIN) {
        dialog = dialog.set_parent(&window);
    }
    let file = dialog.save_file();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(file) = file.await else {
            return;
        };
        if let Err(error) = write_csv(&app, what, file.path()) {
            let _ = app.clone().run_on_main_thread(move || {
                show_error(&app, &format!("{}\n\n{error}", text::export_failed()))
            });
        }
    });
}

fn write_csv(app: &AppHandle, what: Export, path: &Path) -> Result<(), String> {
    let csv = with_inner(app, |inner| {
        let hour = inner.settings.day_start_hour();
        let tracker = inner.work.tracker()?;
        Some(match what.kind {
            ExportKind::Records => tracker
                .records(what.scope, hour)
                .map(|records| export::csv(&records, &text::csv_labels())),
            ExportKind::Summary => tracker
                .reviews(what.scope, hour, SystemTime::now())
                .map(|reviews| export::summary_csv(&reviews, &text::summary_header())),
        })
    });
    let csv = csv
        .unwrap_or(Ok(String::new()))
        .map_err(|e| e.to_string())?;
    std::fs::write(path, csv).map_err(|e| e.to_string())
}

fn show_error(app: &AppHandle, error: &str) {
    let mut dialog = rfd::AsyncMessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(text::app_title())
        .set_description(error);
    if let Some(window) = app.get_webview_window(MAIN) {
        dialog = dialog.set_parent(&window);
    }
    let shown = dialog.show();
    tauri::async_runtime::spawn(async move {
        shown.await;
    });
}

/// メニューの項目を選んだ
fn on_menu(app: &AppHandle, id: &str) {
    if id == MENU_WAVE {
        let _ = app.emit_to(MAIN, "open-wave", ());
    } else if id.starts_with(MENU_EXPORT) {
        if let Some(what) = Export::from_menu_id(id) {
            export(app, what);
        }
    } else if let Some(id) = id.strip_prefix(MENU_SOUND) {
        on_sound_menu(app, id);
    } else if id == MENU_COVER_SCREEN {
        configure(app, |s| s.cover_screen = Some(!s.cover_screen()));
    } else if id == MENU_REPEAT_SOUND {
        configure(app, |s| s.repeat_sound = Some(!s.repeat_sound()));
    } else if id == MENU_TOP_MOST {
        toggle_top_most(app);
    } else if id == MENU_TIMER_AT_BOTTOM {
        arrange(app, |s| s.timer_at_bottom = !s.timer_at_bottom);
        let _ = app.emit_to(MAIN, "board", ());
    } else if let Some(id) = id.strip_prefix(MENU_STEPS) {
        let _ = app.emit_to(MAIN, "open-steps", id.parse::<i64>().ok());
    } else if let Some(id) = id.strip_prefix(MENU_PER_PAGE) {
        if let Ok(id) = id.parse() {
            update(app, |work, now| work.edit(|t| t.toggle_per_page(id, now)));
        }
    } else if let Some(id) = id.strip_prefix(MENU_DELETE_STEP) {
        if let Ok(id) = id.parse() {
            delete_step(app.clone(), id);
        }
    } else if id == MENU_CLOSE_ON_START {
        configure(app, |s| {
            s.close_list_on_start = Some(!s.close_list_on_start())
        });
    } else if let Some(hour) = id.strip_prefix(MENU_DAY_START) {
        if let Ok(hour) = hour.parse() {
            configure(app, |s| s.day_start_hour = hour);
        }
    } else if let Some(minutes) = id.strip_prefix(MENU_IDLE) {
        if let Ok(minutes) = minutes.parse() {
            configure(app, |s| s.idle_minutes = Some(minutes));
        }
    } else if let Some(minutes) = id.strip_prefix(MENU_REST) {
        if let Ok(minutes) = minutes.parse() {
            configure(app, |s| s.rest_minutes = Some(minutes));
        }
    } else if let Some(hours) = id.strip_prefix(MENU_LIMIT) {
        if let Ok(hours) = hours.parse() {
            configure(app, |s| s.daily_limit_hours = hours);
        }
    } else if id == MENU_POMODORO {
        configure(app, |s| s.pomodoro = Some(!s.pomodoro()));
    } else if id == MENU_PAUSE_MUSIC {
        configure(app, |s| s.pause_music = Some(!s.pause_music()));
    } else if id == MENU_RELEASE_KEEP || id == MENU_RELEASE_TIME {
        let keep_time = id == MENU_RELEASE_KEEP;
        update(app, |work, now| work.release(keep_time, now));
    } else if let Some(task) = id.strip_prefix(MENU_DELETE_TASK) {
        if let Ok(task) = task.parse() {
            delete_task(app.clone(), task);
        }
    }
}

pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            snapshot,
            toggle,
            reset,
            set_duration,
            board,
            done_before,
            add_task,
            rename_task,
            reorder_tasks,
            start_task,
            set_task_done,
            delete_task,
            restore_task,
            start_step,
            start_page,
            set_page_done,
            set_pages,
            task_steps,
            task_review,
            wave,
            set_due,
            set_rushed_from,
            add_step,
            rename_step,
            reorder_steps,
            set_step_done,
            delete_step,
            restore_step,
            apply_template,
            save_template,
            set_template_deleted,
            name_work,
            answer_away,
            effort,
            take_break,
            extend_work,
            resume_work,
            set_list_open,
            show_menu,
            show_release_menu,
            show_export_menu,
            page_ready,
            overlay_done,
            dismiss_alert,
            accent_color,
            menu::menu_ready,
            menu::menu_shown,
            menu::menu_closed,
        ])
        .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
        .on_window_event(|window, event| {
            if window.label() == menu::LABEL {
                if let WindowEvent::Focused(false) = event {
                    let _ = window.emit_to(menu::LABEL, "menu-blur", ());
                }
            }
            if window.label() != MAIN {
                return;
            }
            match event {
                // 最小化したときにも動いたことになる（Windows では -32000 に動く）ので、それは覚えない
                WindowEvent::Moved(position) if !window.is_minimized().unwrap_or(false) => {
                    with_inner(window.app_handle(), |inner| {
                        inner.settings.window_x = Some(position.x);
                        inner.settings.window_y = Some(position.y);
                    });
                }
                // 全画面の表示が残っていても、メインのウィンドウを閉じたら終わる
                WindowEvent::Destroyed => window.app_handle().exit(0),
                _ => {}
            }
        })
        .setup(|app| {
            let handle = app.handle();
            let settings = settings::load(handle);
            let countdown = match &settings {
                Some(settings) => settings.countdown(),
                None => Countdown::new(timer_core::settings::DEFAULT_DURATION),
            };
            let settings = settings.unwrap_or_default();

            let mut work = Work::new(Session::new(countdown), settings::open_tracker(handle));
            work.idle_limit = settings.idle_limit();
            work.rest_length = settings.rest_length();

            // ウィンドウのイベントが状態を読むので、ウィンドウより先に置く
            app.manage(AppData(Mutex::new(Inner {
                work,
                settings: settings.clone(),
                shown: None,
                shown_failed: false,
                opened: None,
                alert: None,
                glowing: false,
            })));
            build_main_window(handle, &settings)?;
            // 作れなければ、標準のメニューを出す
            let _ = menu::prepare(handle);
            spawn_ticker(handle.clone());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build the app")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                let settings = with_inner(app, |inner| {
                    let now = SystemTime::now();
                    inner.settings.record(&inner.work.session.countdown, now);
                    inner.work.close(now);
                    inner.settings.clone()
                });
                settings::save(app, &settings);
                sound::stop();
            }
        });
}

/// Rust 側で出す文字。ページの文字は `src/i18n.ts`
mod text {
    fn is_japanese() -> bool {
        sys_locale::get_locale().is_some_and(|locale| locale.starts_with("ja"))
    }

    pub fn app_title() -> &'static str {
        "Timer"
    }

    pub fn delete_task() -> &'static str {
        if is_japanese() {
            "削除"
        } else {
            "Delete"
        }
    }

    pub fn idle() -> &'static str {
        if is_japanese() {
            "作業中に操作がなければ止める"
        } else {
            "Pause a task when idle"
        }
    }

    pub fn idle_minutes(minutes: u64) -> String {
        match (is_japanese(), minutes) {
            (true, 0) => "止めない".into(),
            (false, 0) => "Never".into(),
            _ => self::minutes(minutes),
        }
    }

    pub fn minutes(minutes: u64) -> String {
        if is_japanese() {
            format!("{minutes}分")
        } else {
            format!("{minutes} min")
        }
    }

    pub fn limit_hours(hours: u64) -> String {
        match (is_japanese(), hours) {
            (true, 0) => "なし".into(),
            (true, _) => format!("{hours}時間"),
            (false, 0) => "None".into(),
            (false, _) => format!("{hours} hours"),
        }
    }

    pub fn pomodoro() -> &'static str {
        if is_japanese() {
            "休憩"
        } else {
            "Breaks"
        }
    }

    pub fn pomodoro_enabled() -> &'static str {
        if is_japanese() {
            "作業の時間が来たら休憩する"
        } else {
            "Take a break when time is up"
        }
    }

    pub fn pause_music() -> &'static str {
        if is_japanese() {
            "休憩中は Apple Music を止める"
        } else {
            "Pause Apple Music during breaks"
        }
    }

    pub fn sound() -> &'static str {
        if is_japanese() {
            "音"
        } else {
            "Sound"
        }
    }

    pub fn default_sound() -> &'static str {
        if is_japanese() {
            "最初から入っている音"
        } else {
            "Built-in sound"
        }
    }

    pub fn cover_screen() -> &'static str {
        if is_japanese() {
            "画面いっぱいに知らせる"
        } else {
            "Cover the screen for alerts"
        }
    }

    pub fn no_sound() -> &'static str {
        if is_japanese() {
            "鳴らさない"
        } else {
            "No sound"
        }
    }

    pub fn choose_sound() -> &'static str {
        if is_japanese() {
            "音声ファイルを選ぶ…"
        } else {
            "Choose an audio file…"
        }
    }

    pub fn preview_sound() -> &'static str {
        if is_japanese() {
            "試しに鳴らす"
        } else {
            "Preview"
        }
    }

    pub fn repeat_sound() -> &'static str {
        if is_japanese() {
            "操作するまで繰り返す"
        } else {
            "Repeat until you use the computer"
        }
    }

    pub fn audio_files() -> &'static str {
        if is_japanese() {
            "音声ファイル"
        } else {
            "Audio files"
        }
    }

    pub fn sound_failed() -> &'static str {
        if is_japanese() {
            "この音声ファイルは鳴らせませんでした。ファイルが移動していないか、対応している形式かを確かめてください。"
        } else {
            "Couldn't play this audio file. Check that it hasn't been moved and that its format is supported."
        }
    }

    pub fn chime(chime: timer_core::settings::Chime) -> &'static str {
        use timer_core::settings::Chime;
        match (chime, is_japanese()) {
            (Chime::TimeUp, true) => "時間が来たとき",
            (Chime::TimeUp, false) => "When time is up",
            (Chime::RestOver, true) => "休憩が終わったとき",
            (Chime::RestOver, false) => "When the break is over",
        }
    }

    pub fn rest_length() -> &'static str {
        if is_japanese() {
            "休憩の長さ"
        } else {
            "Break length"
        }
    }

    pub fn daily_limit() -> &'static str {
        if is_japanese() {
            "1日の作業時間の上限"
        } else {
            "Daily limit"
        }
    }

    pub fn export() -> &'static str {
        if is_japanese() {
            "CSVに書き出す"
        } else {
            "Export to CSV"
        }
    }

    pub fn export_records() -> &'static str {
        if is_japanese() {
            "記録…"
        } else {
            "Records…"
        }
    }

    pub fn export_summary() -> &'static str {
        if is_japanese() {
            "工程ごとの集計…"
        } else {
            "Summary by step…"
        }
    }

    /// 集計のファイル名の、日付の前
    pub fn summary_file() -> &'static str {
        if is_japanese() {
            "timer-集計"
        } else {
            "timer-summary"
        }
    }

    pub fn summary_header() -> [&'static str; 12] {
        if is_japanese() {
            [
                "タスク",
                "工程",
                "時間（分）",
                "完了した数",
                "全部の数",
                "1つあたりの平均（分）",
                "最短（分）",
                "最長（分）",
                "残りの見込み・下限（分）",
                "残りの見込み・上限（分）",
                "最初の日",
                "最後の日",
            ]
        } else {
            [
                "Task",
                "Step",
                "Minutes",
                "Done",
                "Total",
                "Average minutes",
                "Shortest minutes",
                "Longest minutes",
                "Minutes left (low)",
                "Minutes left (high)",
                "First day",
                "Last day",
            ]
        }
    }

    pub fn review() -> &'static str {
        if is_japanese() {
            "振り返り"
        } else {
            "Review"
        }
    }

    pub fn wave() -> &'static str {
        if is_japanese() {
            "日ごとの記録"
        } else {
            "Day by day"
        }
    }

    pub fn day_start() -> &'static str {
        if is_japanese() {
            "1日の始まり"
        } else {
            "Day starts at"
        }
    }

    pub fn export_title() -> &'static str {
        if is_japanese() {
            "CSVに書き出す"
        } else {
            "Export to CSV"
        }
    }

    pub fn export_failed() -> &'static str {
        if is_japanese() {
            "書き出せませんでした。同じファイルをほかのアプリで開いていたら、閉じてからもう一度試してください。"
        } else {
            "Couldn't export the records. If the file is open in another app, close it and try again."
        }
    }

    pub fn csv_labels() -> timer_core::export::Labels {
        if is_japanese() {
            timer_core::export::Labels {
                header: [
                    "日付",
                    "開始",
                    "終了",
                    "時間（分）",
                    "種類",
                    "タスク",
                    "工程",
                    "番号",
                    "終わり方",
                ],
                work: "作業",
                rest: "休憩",
                ended_by: |reason| match reason {
                    "finished" => "時間切れ",
                    "paused" => "一時停止",
                    "reset" => "リセット",
                    "switched" => "切り替え",
                    "done" => "完了",
                    "deleted" => "削除",
                    "released" => "作業を外した",
                    "closed" => "アプリを終了",
                    "slept" => "スリープ",
                    "idle" => "離席",
                    "break" => "休憩を開始",
                    "resumed" => "作業を再開",
                    other => other,
                },
            }
        } else {
            timer_core::export::Labels {
                header: [
                    "Date", "Start", "End", "Minutes", "Type", "Task", "Step", "Number", "Ended by",
                ],
                work: "Work",
                rest: "Break",
                ended_by: |reason| reason,
            }
        }
    }

    pub fn release_keep() -> &'static str {
        if is_japanese() {
            "作業を外す（ここまでの時間は残す）"
        } else {
            "Unlink task (keep the time so far)"
        }
    }

    pub fn release_time() -> &'static str {
        if is_japanese() {
            "今回の時間ごと外す"
        } else {
            "Unlink task and this run's time"
        }
    }

    pub fn timer_at_bottom() -> &'static str {
        if is_japanese() {
            "タイマーを一覧の下に置く"
        } else {
            "Timer below the list"
        }
    }

    /// メニューの、工程の画面を開く項目
    pub fn steps() -> &'static str {
        if is_japanese() {
            "工程"
        } else {
            "Steps"
        }
    }

    /// ページ、コマ、枚数など、何を数えるときにも使えるように「番号」と呼ぶ
    pub fn per_page() -> &'static str {
        if is_japanese() {
            "番号ごとに進める"
        } else {
            "Track by number"
        }
    }

    /// 最初から入れておく、工程のテンプレート
    /// 名前の後ろは、ページごとに進める工程かどうか
    pub fn default_templates() -> [(&'static str, &'static [(&'static str, bool)]); 2] {
        if is_japanese() {
            [
                (
                    "イラスト",
                    &[
                        ("ラフ", true),
                        ("線画", true),
                        ("塗り", true),
                        ("仕上げ", true),
                    ],
                ),
                (
                    "マンガ",
                    &[
                        ("プロット", false),
                        ("ネーム", true),
                        ("下書き", true),
                        ("ペン入れ", true),
                        ("仕上げ", true),
                    ],
                ),
            ]
        } else {
            [
                (
                    "Illustration",
                    &[
                        ("Rough", true),
                        ("Line art", true),
                        ("Color", true),
                        ("Finish", true),
                    ],
                ),
                (
                    "Comic",
                    &[
                        ("Plot", false),
                        ("Storyboard", true),
                        ("Pencils", true),
                        ("Inks", true),
                        ("Finish", true),
                    ],
                ),
            ]
        }
    }

    pub fn close_list_on_start() -> &'static str {
        if is_japanese() {
            "作業を始めたら一覧を閉じる"
        } else {
            "Close the list when starting a task"
        }
    }

    pub fn top_most() -> &'static str {
        if is_japanese() {
            "常に最前面"
        } else {
            "Always on top"
        }
    }
}
