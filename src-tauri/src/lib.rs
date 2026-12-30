//! アプリ本体。カウントダウンはこのプロセスのスレッドで回し、ページは表示するだけにする。
//! 裏に回ったウィンドウでは、WebView の中のタイマーが遅れることがあるため。

mod overlay;
mod platform;
mod settings;
mod sound;

use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::window::{ProgressBarState, ProgressBarStatus};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, RunEvent, State,
    WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use timer_core::countdown::{ceil_secs, Session};
use timer_core::placement;
use timer_core::tracker::{Board, Task};
use timer_core::{Countdown, Settings, TimerState, Work};

pub const MAIN: &str = "main";
const MENU_TOP_MOST: &str = "top-most";
const MENU_TIMER_AT_BOTTOM: &str = "timer-at-bottom";
/// 後ろに分が付く
const MENU_IDLE: &str = "idle:";
/// 無操作で止めるまでの分。0 は止めない
const IDLE_CHOICES: [u64; 6] = [0, 3, 5, 10, 15, 30];
const MENU_RELEASE_KEEP: &str = "release-keep";
const MENU_RELEASE_TIME: &str = "release-time";
/// 後ろに TODO の id が付く
const MENU_DELETE_TASK: &str = "delete-task:";

/// WebView2 の起動オプション（Windows だけで効く）。全部のウィンドウで同じにする（違うと同じプロセスで動かせない）。
///
/// 前半は wry の既定。`--force-color-profile=srgb` は、Chromium がディスプレイの色プロファイルに合わせて
/// 色を変換しないようにする。変換されると、アクセントカラーが WinForms 版（GDI はそのまま出す）よりくすんで見える
pub const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --force-color-profile=srgb";

/// 1 秒ちょうどだと遅れで表示の秒が飛ぶので、細かく回す
const TICK_INTERVAL: Duration = Duration::from_millis(200);

/// ウィンドウの中身の大きさ（論理ピクセル）。WinForms 版の ClientSize（600x284、物理ピクセルのままだった）の半分に、
/// 作業名の行を足したもの（一覧の高さは `src/list.css` の `#list` と同じにする）。TODO の一覧を開くと、下か上に伸びる
const MAIN_WIDTH: f64 = 300.0;
const MAIN_HEIGHT: f64 = 142.0 + 18.0;
const LIST_HEIGHT: f64 = 400.0;

struct Inner {
    work: Work,
    settings: Settings,
    /// 最後にページへ送った表示。変わったときだけ送る
    shown: Option<(TimerState, u64)>,
    /// 最後にページへ知らせた、記録に失敗しているかどうか
    shown_failed: bool,
    /// 一覧を開いたときの位置
    opened: Option<Opened>,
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
    state: TimerState,
    /// 残りの秒数（切り上げ）
    remaining: u64,
    progress: f64,
    can_edit: bool,
}

impl Inner {
    fn snapshot(&self, now: SystemTime) -> Snapshot {
        let countdown = &self.work.session.countdown;
        Snapshot {
            state: countdown.state(),
            remaining: ceil_secs(countdown.remaining(now)),
            progress: countdown.progress(now),
            can_edit: countdown.can_edit(),
        }
    }
}

/// 状態を変えて、表示が変わっていたらメインのウィンドウとタスクバーの進み具合を更新する。
/// ウィンドウの操作は、ロックを放してからする（メインスレッドを待つ操作がロックを待って止まらないように）
fn update<T>(app: &AppHandle, f: impl FnOnce(&mut Work, SystemTime) -> T) -> (T, Snapshot) {
    let now = SystemTime::now();
    let (value, snapshot, changed, board_changed) = with_inner(app, |inner| {
        let value = f(&mut inner.work, now);
        let snapshot = inner.snapshot(now);
        let key = (snapshot.state, snapshot.remaining);
        let changed = inner.shown != Some(key);
        inner.shown = Some(key);
        let failed = inner.work.failed();
        let board_changed = inner.work.take_dirty() || inner.shown_failed != failed;
        inner.shown_failed = failed;
        (value, snapshot, changed, board_changed)
    });

    if changed {
        let _ = app.emit_to(MAIN, "timer", snapshot.clone());
        if let Some(window) = app.get_webview_window(MAIN) {
            let _ = window.set_progress_bar(progress_bar(&snapshot));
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
        let countdown = &mut work.session.countdown;
        if seconds > 0 && countdown.can_edit() {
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
}

#[tauri::command]
fn board(app: AppHandle, recent_since: i64) -> BoardView {
    with_inner(&app, |inner| {
        let board = inner.work.tracker().map(|t| t.board(recent_since));
        BoardView {
            failed: inner.work.failed() || !matches!(board, Some(Ok(_))),
            board: board.and_then(Result::ok).unwrap_or_default(),
            list_open: inner.settings.list_open,
            timer_at_bottom: inner.settings.timer_at_bottom,
            excluded: inner.work.excluded().map(|d| d.as_secs()),
        }
    })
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
    update(&app, |work, now| work.start_task(id, now));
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
    );
}

/// 右クリックのメニュー。WinForms 版ではタイトルバーのメニューにあった「常に最前面」。
/// TODO の上では「削除」も出す
#[tauri::command]
fn show_menu(app: AppHandle, window: tauri::Window, task: Option<i64>) -> Result<(), String> {
    let settings = with_inner(&app, |inner| inner.settings.clone());
    let item = CheckMenuItem::with_id(
        &app,
        MENU_TOP_MOST,
        text::top_most(),
        true,
        settings.top_most,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let at_bottom = CheckMenuItem::with_id(
        &app,
        MENU_TIMER_AT_BOTTOM,
        text::timer_at_bottom(),
        true,
        settings.timer_at_bottom,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let menu = Menu::new(&app).map_err(|e| e.to_string())?;
    if let Some(id) = task {
        let delete = MenuItem::with_id(
            &app,
            format!("{MENU_DELETE_TASK}{id}"),
            text::delete_task(),
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        let separator = PredefinedMenuItem::separator(&app).map_err(|e| e.to_string())?;
        menu.append_items(&[&delete, &separator])
            .map_err(|e| e.to_string())?;
    }
    let idle = Submenu::new(&app, text::idle(), true).map_err(|e| e.to_string())?;
    for minutes in IDLE_CHOICES {
        let choice = CheckMenuItem::with_id(
            &app,
            format!("{MENU_IDLE}{minutes}"),
            text::idle_minutes(minutes),
            true,
            settings.idle_minutes() == minutes,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        idle.append(&choice).map_err(|e| e.to_string())?;
    }
    menu.append_items(&[&item, &at_bottom, &idle])
        .map_err(|e| e.to_string())?;
    window.popup_menu(&menu).map_err(|e| e.to_string())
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

/// 「時間です」の OK。全部のディスプレイの表示を閉じて、音を止める
#[tauri::command]
fn dismiss_alert(app: AppHandle) {
    overlay::close(&app, overlay::Class::Alert);
    sound::stop();
}

/// OS のアクセントカラー（`#rrggbb`）。取れない OS では null で、ページの既定の色を使う
#[tauri::command]
fn accent_color() -> Option<String> {
    platform::accent_color()
}

/// 選んでいる TODO を外すときのメニュー。ここまでの時間を、その TODO に残すかどうかを選ぶ
#[tauri::command]
fn show_release_menu(app: AppHandle, window: tauri::Window) -> tauri::Result<()> {
    let item = |id, label| MenuItem::with_id(&app, id, label, true, None::<&str>);
    let menu = Menu::with_items(
        &app,
        &[
            &item(MENU_RELEASE_KEEP, text::release_keep())?,
            &item(MENU_RELEASE_TIME, text::release_time())?,
        ],
    )?;
    window.popup_menu(&menu)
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
    std::thread::spawn(move || loop {
        std::thread::sleep(TICK_INTERVAL);

        let (tick, _) = {
            let idle = platform::idle();
            update(&app, |work, now| work.tick(now, idle))
        };

        if tick.finished {
            let app2 = app.clone();
            let _ = app.run_on_main_thread(move || {
                overlay::close(&app2, overlay::Class::Warning);
                sound::start(&app2);
                overlay::show(&app2, overlay::Kind::Alert);
            });
        } else if let Some(minutes) = tick.warning {
            let app2 = app.clone();
            let _ = app.run_on_main_thread(move || {
                overlay::show(&app2, overlay::Kind::Warning { minutes });
            });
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
            name_work,
            answer_away,
            set_list_open,
            show_menu,
            show_release_menu,
            page_ready,
            overlay_done,
            dismiss_alert,
            accent_color,
        ])
        .on_menu_event(|app, event| {
            let id = event.id().as_ref();
            if id == MENU_TOP_MOST {
                toggle_top_most(app);
            } else if id == MENU_TIMER_AT_BOTTOM {
                arrange(app, |s| s.timer_at_bottom = !s.timer_at_bottom);
                let _ = app.emit_to(MAIN, "board", ());
            } else if let Some(minutes) = id.strip_prefix(MENU_IDLE) {
                if let Ok(minutes) = minutes.parse() {
                    with_inner(app, |inner| {
                        inner.settings.idle_minutes = Some(minutes);
                        inner.work.idle_limit = inner.settings.idle_limit();
                    });
                }
            } else if id == MENU_RELEASE_KEEP || id == MENU_RELEASE_TIME {
                let keep_time = id == MENU_RELEASE_KEEP;
                update(app, |work, now| work.release(keep_time, now));
            } else if let Some(task) = id.strip_prefix(MENU_DELETE_TASK) {
                if let Ok(task) = task.parse() {
                    delete_task(app.clone(), task);
                }
            }
        })
        .on_window_event(|window, event| {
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

            // ウィンドウのイベントが状態を読むので、ウィンドウより先に置く
            app.manage(AppData(Mutex::new(Inner {
                work,
                settings: settings.clone(),
                shown: None,
                shown_failed: false,
                opened: None,
            })));
            build_main_window(handle, &settings)?;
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
            (true, _) => format!("{minutes}分"),
            (false, 0) => "Never".into(),
            (false, _) => format!("{minutes} min"),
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

    pub fn top_most() -> &'static str {
        if is_japanese() {
            "常に最前面"
        } else {
            "Always on top"
        }
    }
}
