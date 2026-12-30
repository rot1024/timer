//! タイマーと TODO の記録をつなぐ。タイマーが動いている間だけ、選んでいる TODO に時間がたまる。
//!
//! 記録に失敗しても、タイマーは止めない。

use std::time::{Duration, SystemTime};

use crate::countdown::{Session, Tick, TimerState};
use crate::tracker::{EndedBy, Tracker, SLEEP_GAP};

/// 戻ってから、離席を作業に含めるか聞いておく時間
const ASK_FOR: Duration = Duration::from_secs(5 * 60);

/// 離席とみなして止めている
struct Away {
    task: i64,
    entry: i64,
    from: SystemTime,
    /// 離席だと気づいた時刻。これよりあとに操作があれば、戻ってきたとみなす
    noticed: SystemTime,
}

/// 離席から戻った。その間は記録から除いてある
struct Returned {
    task: i64,
    entry: i64,
    from: SystemTime,
    to: SystemTime,
}

pub struct Work {
    pub session: Session,
    /// 記録のファイルを開けなかったときは None。タイマーだけで動く
    tracker: Option<Tracker>,
    failed: bool,
    /// 無操作がこれだけ続いたら、離席とみなす。None なら止めない
    pub idle_limit: Option<Duration>,
    last_tick: Option<SystemTime>,
    away: Option<Away>,
    returned: Option<Returned>,
    dirty: bool,
}

impl Work {
    pub fn new(session: Session, tracker: Option<Tracker>) -> Self {
        Self {
            session,
            failed: tracker.is_none(),
            tracker,
            idle_limit: None,
            last_tick: None,
            away: None,
            returned: None,
            dirty: false,
        }
    }

    /// 記録のファイルを開けなかったか、最後の書き込みに失敗した
    pub fn failed(&self) -> bool {
        self.failed
    }

    pub fn tracker(&self) -> Option<&Tracker> {
        self.tracker.as_ref()
    }

    /// 前に呼んでから、TODO か記録が変わったか
    pub fn take_dirty(&mut self) -> bool {
        let dirty = std::mem::take(&mut self.dirty);
        self.tracker.as_mut().is_some_and(Tracker::take_dirty) || dirty
    }

    /// TODO や記録を変える
    pub fn edit(&mut self, f: impl FnOnce(&mut Tracker) -> rusqlite::Result<()>) {
        if let Some(tracker) = &mut self.tracker {
            self.failed = f(tracker).is_err();
        }
    }

    fn running(&self) -> bool {
        self.session.countdown.state() == TimerState::Running
    }

    /// `ended_by` は、タイマーが止まっているときに、記録中の区間に残す理由
    fn sync(&mut self, ended_by: EndedBy, now: SystemTime) {
        let stop = (!self.running()).then_some(ended_by);
        if let Some(tracker) = &mut self.tracker {
            if tracker.sync(stop, now).is_err() {
                self.failed = true;
            }
        }
    }

    fn current(&self) -> Option<i64> {
        self.tracker.as_ref().and_then(Tracker::current)
    }

    /// 開始 / 一時停止 / 再開
    pub fn toggle(&mut self, now: SystemTime) {
        let fresh = self.session.countdown.can_edit();
        // 新しく計り始めたら、前に名前を付けなかった時間とは混ぜない
        if fresh {
            self.edit(|tracker| {
                if tracker.current().is_none() {
                    tracker.close_unnamed()?;
                }
                tracker.begin_run()
            });
        }
        self.session.toggle(now);
        self.sync(EndedBy::Paused, now);
    }

    /// TODO を選んで始める。タイマーが動いていれば、残り時間はそのままで、記録する先だけ変わる。
    /// 選んでいる TODO なら、開始 / 一時停止 / 再開
    pub fn start_task(&mut self, id: i64, now: SystemTime) {
        if self.current() == Some(id) {
            self.toggle(now);
            return;
        }
        self.edit(|tracker| tracker.set_current(Some(id), EndedBy::Switched, now));
        if !self.running() {
            self.session.toggle(now);
        }
        self.sync(EndedBy::Paused, now);
    }

    pub fn reset(&mut self, now: SystemTime) {
        self.session.reset();
        self.sync(EndedBy::Reset, now);
    }

    /// 選んでいる TODO を外す。タイマーはそのまま続けて、ここからは名前のない時間にする
    pub fn release(&mut self, keep_time: bool, now: SystemTime) {
        self.edit(|tracker| tracker.release(keep_time, now));
        self.sync(EndedBy::Paused, now);
    }

    pub fn set_done(&mut self, id: i64, done: bool, now: SystemTime) {
        if done {
            self.leave(id, EndedBy::Done, now);
        }
        self.edit(|tracker| tracker.set_done(id, done, now));
    }

    pub fn delete(&mut self, id: i64, now: SystemTime) {
        self.leave(id, EndedBy::Deleted, now);
        self.edit(|tracker| tracker.set_deleted(id, true, now));
    }

    /// 選んでいる TODO だったら、タイマーを一時停止して選択を外す。次を始めると、残り時間の続きから動く
    fn leave(&mut self, id: i64, ended_by: EndedBy, now: SystemTime) {
        if self.current() != Some(id) {
            return;
        }
        self.session.countdown.pause(now);
        self.edit(|tracker| tracker.set_current(None, ended_by, now));
    }

    /// `idle` は、最後にキーボードやマウス、ペンを操作してからの時間
    pub fn tick(&mut self, now: SystemTime, idle: Duration) -> Tick {
        self.watch(now, idle);
        let tick = self.session.tick(now);
        self.sync(EndedBy::Finished, now);
        tick
    }

    /// 離席したら、最後に操作した時刻で止める。戻ったら再開する
    fn watch(&mut self, now: SystemTime, idle: Duration) {
        let last_tick = self.last_tick.replace(now);
        let current = self.current();

        if let Some(away) = self.away.take() {
            if current != Some(away.task) {
                return;
            }
            let back = idle < now.duration_since(away.noticed).unwrap_or_default();
            match self.session.countdown.state() {
                TimerState::Paused if back => self.toggle(now),
                TimerState::Paused => {
                    self.away = Some(away);
                    return;
                }
                // 操作に気づくより先に、再開のボタンが押された
                TimerState::Running => {}
                _ => return,
            }
            self.returned = Some(Returned {
                task: away.task,
                entry: away.entry,
                from: away.from,
                to: now,
            });
            self.dirty = true;
            return;
        }

        if self.returned.as_ref().is_some_and(|returned| {
            current != Some(returned.task)
                || now.duration_since(returned.to).unwrap_or_default() > ASK_FOR
        }) {
            self.dismiss_away();
        }

        // 作業を選んでいないときは、ただのタイマーなので止めない
        let (Some(limit), Some(task), true) = (self.idle_limit, current, self.running()) else {
            return;
        };
        let slept = last_tick.filter(|&last| {
            now.duration_since(last)
                .is_ok_and(|elapsed| elapsed > SLEEP_GAP)
        });
        let untouched = (idle >= limit).then(|| now - idle);
        let (from, ended_by) = match (slept, untouched) {
            (Some(slept), Some(untouched)) if untouched < slept => (untouched, EndedBy::Idle),
            (Some(slept), _) => (slept, EndedBy::Slept),
            (None, Some(untouched)) => (untouched, EndedBy::Idle),
            (None, None) => return,
        };
        let Some(started) = self.tracker.as_ref().and_then(Tracker::started) else {
            return;
        };
        let from = from.max(started);

        self.session.countdown.pause(from);
        self.returned = None;
        let mut entry = None;
        self.edit(|tracker| {
            entry = tracker.stop_at(from, ended_by)?;
            Ok(())
        });
        self.away = entry.map(|entry| Away {
            task,
            entry,
            from,
            noticed: now,
        });
    }

    /// 記録から除いた離席の長さ。戻ってからしばらくの間だけ
    pub fn excluded(&self) -> Option<Duration> {
        let returned = self.returned.as_ref()?;
        returned.to.duration_since(returned.from).ok()
    }

    /// 離席していた時間も、作業に含める
    pub fn include_away(&mut self) {
        if let Some(returned) = self.returned.take() {
            self.edit(|tracker| tracker.include_until(returned.entry, returned.to));
            self.dirty = true;
        }
    }

    /// 離席は除いたままにして、聞くのをやめる
    pub fn dismiss_away(&mut self) {
        self.returned = None;
        self.dirty = true;
    }

    /// アプリを終えるとき。タイマーの状態は変えずに、記録だけ閉じる
    pub fn close(&mut self, now: SystemTime) {
        self.edit(|tracker| tracker.sync(Some(EndedBy::Closed), now));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::countdown::Countdown;
    use crate::tracker::Board;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)
    }

    fn millis(secs: u64) -> i64 {
        (1_000_000 + secs as i64) * 1000
    }

    fn session() -> Session {
        Session::new(Countdown::new(Duration::from_secs(600)))
    }

    fn work(titles: &[&str]) -> Work {
        let mut work = Work::new(session(), Some(Tracker::in_memory().unwrap()));
        for title in titles {
            work.edit(|t| t.add(title, at(0)));
        }
        work
    }

    fn board(work: &Work) -> Board {
        work.tracker().unwrap().board(0).unwrap()
    }

    fn ids(work: &Work) -> Vec<i64> {
        board(work).active.iter().map(|t| t.id).collect()
    }

    fn titles(work: &Work) -> Vec<String> {
        board(work).active.into_iter().map(|t| t.title).collect()
    }

    fn seconds(work: &Work, title: &str) -> i64 {
        let board = board(work);
        let mut all = board.active.iter().chain(&board.recent);
        all.find(|t| t.title == title).unwrap().seconds
    }

    /// 本物と同じように細かく tick する
    fn run(work: &mut Work, from: u64, to: u64) {
        for s in from + 1..=to {
            work.tick(at(s), Duration::ZERO);
        }
    }

    #[test]
    fn records_only_while_running() {
        let mut w = work(&["a"]);
        let a = ids(&w)[0];
        w.start_task(a, at(0));
        run(&mut w, 0, 100);
        w.start_task(a, at(100)); // 一時停止
        run(&mut w, 100, 200);
        w.toggle(at(200));
        run(&mut w, 200, 250);
        w.reset(at(250));
        run(&mut w, 250, 300);
        assert_eq!(seconds(&w, "a"), 150);
    }

    #[test]
    fn stops_recording_when_time_is_up() {
        let mut w = work(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 700);
        assert_eq!(w.session.countdown.state(), TimerState::Finished);
        assert_eq!(seconds(&w, "a"), 600);
    }

    #[test]
    fn switching_keeps_the_countdown() {
        let mut w = work(&["a", "b"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        run(&mut w, 0, 60);
        w.start_task(ids[1], at(60));
        run(&mut w, 60, 90);
        w.toggle(at(90));
        assert_eq!((seconds(&w, "a"), seconds(&w, "b")), (60, 30));
        assert_eq!(
            w.session.countdown.remaining(at(90)),
            Duration::from_secs(510)
        );
    }

    #[test]
    fn completing_pauses_and_next_task_continues() {
        let mut w = work(&["a", "b"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        run(&mut w, 0, 60);
        w.set_done(ids[0], true, at(60));
        assert_eq!(w.session.countdown.state(), TimerState::Paused);
        assert_eq!(board(&w).current, None);
        w.start_task(ids[1], at(100));
        assert_eq!(
            w.session.countdown.remaining(at(100)),
            Duration::from_secs(540)
        );
        assert_eq!(seconds(&w, "a"), 60);
    }

    #[test]
    fn completing_another_task_does_not_stop() {
        let mut w = work(&["a", "b"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        w.set_done(ids[1], true, at(10));
        assert_eq!(w.session.countdown.state(), TimerState::Running);
        assert_eq!(board(&w).current.unwrap().id, ids[0]);
    }

    #[test]
    fn naming_later_creates_a_task_with_the_time_so_far() {
        let mut w = work(&["a"]);
        w.toggle(at(0));
        run(&mut w, 0, 40);
        w.toggle(at(40)); // 一時停止をはさんでも、まとめて名前が付く
        w.toggle(at(100));
        run(&mut w, 100, 120);
        assert!(board(&w).unnamed);
        w.edit(|t| t.name_unnamed(" rough ", at(120)));
        run(&mut w, 120, 130);
        w.toggle(at(130));
        assert_eq!(titles(&w), ["a", "rough"]);
        assert_eq!(seconds(&w, "rough"), 70);
        assert!(!board(&w).unnamed);
    }

    #[test]
    fn naming_after_time_is_up() {
        let mut w = work(&[]);
        w.toggle(at(0));
        run(&mut w, 0, 600);
        w.reset(at(610));
        w.edit(|t| t.name_unnamed("rough", at(620)));
        assert_eq!(seconds(&w, "rough"), 600);
    }

    #[test]
    fn naming_reuses_an_unfinished_task() {
        let mut w = work(&["a"]);
        w.toggle(at(0));
        run(&mut w, 0, 30);
        w.edit(|t| t.name_unnamed("a", at(30)));
        w.toggle(at(30));
        assert_eq!(titles(&w), ["a"]);
        assert_eq!(seconds(&w, "a"), 30);
    }

    #[test]
    fn a_new_run_is_not_mixed_with_the_previous_unnamed_time() {
        let mut w = work(&[]);
        w.toggle(at(0));
        run(&mut w, 0, 30);
        w.reset(at(30));
        w.toggle(at(100));
        run(&mut w, 100, 110);
        w.edit(|t| t.name_unnamed("b", at(110)));
        w.toggle(at(110));
        assert_eq!(seconds(&w, "b"), 10);
    }

    #[test]
    fn releasing_keeps_the_time_and_the_countdown() {
        let mut w = work(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 60);
        w.release(true, at(60));
        run(&mut w, 60, 90);
        assert_eq!(w.session.countdown.state(), TimerState::Running);
        assert_eq!(board(&w).current, None);
        w.edit(|t| t.name_unnamed("b", at(90)));
        w.toggle(at(90));
        assert_eq!((seconds(&w, "a"), seconds(&w, "b")), (60, 30));
    }

    #[test]
    fn releasing_with_time_takes_only_this_run() {
        let mut w = work(&["a"]);
        let a = ids(&w)[0];
        w.start_task(a, at(0));
        run(&mut w, 0, 100);
        w.reset(at(100));
        w.start_task(a, at(200)); // 計り直したので、前の 100 秒は外さない
        run(&mut w, 200, 220);
        w.toggle(at(220)); // 一時停止をはさんでも、同じ回
        w.toggle(at(300));
        run(&mut w, 300, 310);
        w.release(false, at(310));
        run(&mut w, 310, 315);
        assert_eq!(seconds(&w, "a"), 100);
        w.edit(|t| t.name_unnamed("b", at(315)));
        w.toggle(at(315));
        assert_eq!(seconds(&w, "b"), 35);
    }

    #[test]
    fn a_name_given_later_can_be_taken_back() {
        let mut w = work(&[]);
        w.toggle(at(0));
        run(&mut w, 0, 30);
        w.edit(|t| t.name_unnamed("a", at(30)));
        w.release(false, at(30));
        assert_eq!(seconds(&w, "a"), 0);
        w.edit(|t| t.name_unnamed("b", at(30)));
        w.toggle(at(30));
        assert_eq!(seconds(&w, "b"), 30);
    }

    #[test]
    fn remembers_why_each_stretch_ended() {
        let mut w = work(&["a", "b", "c", "d"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        w.start_task(ids[1], at(10));
        w.toggle(at(20)); // 一時停止
        w.toggle(at(30));
        w.set_done(ids[1], true, at(40));
        w.start_task(ids[2], at(50));
        w.release(true, at(60));
        w.release(true, at(61)); // もう外れているので、何も起きない
        w.tick(at(200), Duration::ZERO); // スリープ
        w.reset(at(210));
        w.start_task(ids[3], at(300));
        w.delete(ids[3], at(310));
        w.start_task(ids[2], at(320));
        run(&mut w, 320, 1000); // 時間切れ
        w.toggle(at(1100));
        w.close(at(1110));
        let reasons = w.tracker().unwrap().ended_by();
        let reasons: Vec<_> = reasons.iter().map(|r| r.as_deref().unwrap()).collect();
        assert_eq!(
            reasons,
            [
                "switched", "paused", "done", "released", "slept", "reset", "deleted", "finished",
                "closed"
            ]
        );
    }

    /// `from` を最後に、操作をやめる
    fn idle(work: &mut Work, from: u64, to: u64) {
        for s in from + 1..=to {
            work.tick(at(s), Duration::from_secs(s - from));
        }
    }

    fn watched(titles: &[&str]) -> Work {
        let mut w = work(titles);
        w.idle_limit = Some(Duration::from_secs(120));
        w
    }

    #[test]
    fn idling_stops_at_the_last_input_and_resumes() {
        let mut w = watched(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 60);
        idle(&mut w, 60, 179);
        assert_eq!(w.session.countdown.state(), TimerState::Running);
        idle(&mut w, 60, 400);
        assert_eq!(w.session.countdown.state(), TimerState::Paused);
        assert_eq!(seconds(&w, "a"), 60);
        assert_eq!(
            w.session.countdown.remaining(at(400)),
            Duration::from_secs(540)
        );
        assert_eq!(w.excluded(), None);

        run(&mut w, 400, 431); // 401 で操作が戻る
        assert_eq!(w.session.countdown.state(), TimerState::Running);
        assert_eq!(seconds(&w, "a"), 90);
        assert_eq!(w.excluded(), Some(Duration::from_secs(341)));
        assert_eq!(
            w.tracker().unwrap().ended_by(),
            [Some("idle".to_string()), None]
        );
    }

    #[test]
    fn time_away_can_be_included() {
        let mut w = watched(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        idle(&mut w, 0, 200);
        run(&mut w, 200, 210);
        w.include_away();
        w.include_away(); // 2 回押しても、増えない
        w.toggle(at(210));
        assert_eq!(seconds(&w, "a"), 210);
        assert_eq!(w.excluded(), None);
    }

    #[test]
    fn asks_about_time_away_only_for_a_while() {
        let mut w = watched(&["a", "b"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        idle(&mut w, 0, 200);
        run(&mut w, 200, 500);
        assert!(w.excluded().is_some());
        run(&mut w, 500, 502);
        assert!(w.excluded().is_none());

        w.reset(at(502));
        w.start_task(ids[0], at(502));
        idle(&mut w, 502, 700);
        run(&mut w, 700, 701);
        w.start_task(ids[1], at(701));
        run(&mut w, 701, 702);
        assert!(w.excluded().is_none());
    }

    #[test]
    fn a_plain_timer_never_stops_for_idling() {
        let mut w = watched(&[]);
        w.toggle(at(0));
        idle(&mut w, 0, 500);
        assert_eq!(w.session.countdown.state(), TimerState::Running);
    }

    #[test]
    fn does_not_resume_what_the_user_stopped() {
        let mut w = watched(&["a", "b"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        run(&mut w, 0, 10);
        w.toggle(at(10));
        idle(&mut w, 10, 300);
        run(&mut w, 300, 310);
        assert_eq!(w.session.countdown.state(), TimerState::Paused);

        // 止まっている間に完了にしたら、戻っても動かさない
        w.toggle(at(310));
        idle(&mut w, 310, 500);
        w.set_done(ids[0], true, at(500));
        run(&mut w, 500, 510);
        assert_eq!(w.session.countdown.state(), TimerState::Paused);
        assert!(w.excluded().is_none());
    }

    #[test]
    fn sleep_counts_as_being_away() {
        let mut w = watched(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 100);
        w.tick(at(5000), Duration::ZERO); // 起きた
        assert_eq!(w.session.countdown.state(), TimerState::Paused);
        run(&mut w, 5000, 5010);
        assert_eq!(w.excluded(), Some(Duration::from_secs(4901)));
        w.toggle(at(5010));
        assert_eq!(seconds(&w, "a"), 109);
        assert_eq!(
            w.session.countdown.remaining(at(5010)),
            Duration::from_secs(491)
        );
    }

    #[test]
    fn idling_before_the_start_is_ignored() {
        let mut w = watched(&["a"]);
        w.start_task(ids(&w)[0], at(1000));
        w.tick(at(1001), Duration::from_secs(900));
        assert_eq!(seconds(&w, "a"), 0);
        assert_eq!(
            w.session.countdown.remaining(at(1001)),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn a_crash_leaves_no_reason() {
        let mut w = work(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 40);
        assert_eq!(w.tracker().unwrap().ended_by(), [None]);
    }

    #[test]
    fn does_not_count_sleep() {
        let mut w = work(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 50);
        run(&mut w, 400, 420); // 401 秒まで tick が来なかった
        w.toggle(at(420));
        assert_eq!(seconds(&w, "a"), 50 + 19);
    }

    #[test]
    fn reorder_done_and_undone() {
        let mut w = work(&["a", "b", "c"]);
        let ids = ids(&w);
        w.edit(|t| t.reorder(&[ids[2], ids[0], ids[1]]));
        assert_eq!(titles(&w), ["c", "a", "b"]);
        w.set_done(ids[0], true, at(5));
        assert_eq!(titles(&w), ["c", "b"]);
        w.set_done(ids[0], false, at(6));
        assert_eq!(titles(&w), ["a", "c", "b"]);
    }

    #[test]
    fn older_done_tasks_are_only_counted() {
        let mut w = work(&["a", "b"]);
        let ids = ids(&w);
        w.set_done(ids[0], true, at(10));
        w.set_done(ids[1], true, at(100));
        let tracker = w.tracker().unwrap();
        let board = tracker.board(millis(50)).unwrap();
        assert_eq!(board.recent.len(), 1);
        assert_eq!(board.older, 1);
        assert_eq!(tracker.done_before(millis(50), 10).unwrap()[0].title, "a");
    }

    #[test]
    fn deleting_can_be_undone_with_its_time() {
        let mut w = work(&["a"]);
        let a = ids(&w)[0];
        w.start_task(a, at(0));
        run(&mut w, 0, 20);
        w.delete(a, at(20));
        assert_eq!(w.session.countdown.state(), TimerState::Paused);
        assert!(titles(&w).is_empty());
        w.edit(|t| t.set_deleted(a, false, at(21)));
        assert_eq!(seconds(&w, "a"), 20);
    }

    #[test]
    fn survives_a_crash_and_remembers_the_current_task() {
        let dir = std::env::temp_dir().join(format!("timer-core-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timer.db");
        let mut w = Work::new(session(), Some(Tracker::open(&path).unwrap()));
        w.edit(|t| t.add("a", at(0)));
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 100);
        drop(w); // close を呼ばずに終わる

        let w = Work::new(session(), Some(Tracker::open(&path).unwrap()));
        assert_eq!(seconds(&w, "a"), 90);
        assert_eq!(board(&w).current.unwrap().title, "a");
        drop(w);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn timer_works_without_a_tracker() {
        let mut w = Work::new(session(), None);
        w.toggle(at(0));
        run(&mut w, 0, 10);
        assert!(w.failed());
        assert_eq!(
            w.session.countdown.remaining(at(10)),
            Duration::from_secs(590)
        );
    }
}
