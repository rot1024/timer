//! タイマーと TODO の記録をつなぐ。タイマーが動いている間だけ、選んでいる TODO に時間がたまる。
//!
//! 休憩の長さ（`rest_length`）が決まっていれば、TODO を選んでいるときはポモドーロになる。
//! 時間が来ても、休憩を始めるまでは作業が続いているものとして記録する。
//!
//! 記録に失敗しても、タイマーは止めない。

use std::time::{Duration, SystemTime};

use crate::countdown::{Countdown, Session, Tick, TimerState};
use crate::tracker::{EndedBy, Tracker, SLEEP_GAP};

/// 戻ってから、離席を作業に含めるか聞いておく時間
const ASK_FOR: Duration = Duration::from_secs(5 * 60);

/// 離席とみなして止めている
struct Away {
    task: i64,
    entry: i64,
    from: SystemTime,
    /// 時間が来たあとだった
    overtime: bool,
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
    /// 休憩の長さ。None なら、時間が来たら終わる
    pub rest_length: Option<Duration>,
    /// 休憩中。休憩の時間が終わっても、作業に戻るまでは残る
    rest: Option<Countdown>,
    /// 時間が来たが、まだ休憩していない
    overtime: bool,
    /// 休まずに作業した時間
    streak: Duration,
    /// 作業していない状態になった時刻
    idle_since: Option<SystemTime>,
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
            rest_length: None,
            rest: None,
            overtime: false,
            streak: Duration::ZERO,
            idle_since: None,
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

    /// 作業の時間がたまっているか
    pub fn working(&self) -> bool {
        self.session.countdown.state() == TimerState::Running || self.overtime
    }

    /// 時間が来て、休憩するか続けるかを待っている（待っている間に離席したときも含む）
    pub fn waiting_for_break(&self) -> bool {
        self.overtime || self.away.as_ref().is_some_and(|away| away.overtime)
    }

    /// 休憩中なら、その残り時間
    pub fn rest(&self) -> Option<&Countdown> {
        self.rest.as_ref()
    }

    /// 休まずに作業した時間
    pub fn streak(&self) -> Duration {
        self.streak
    }

    /// 休んだとみなす長さか。少し早めに戻っても、休んだことにする
    fn rested(&self, elapsed: Duration) -> bool {
        self.rest_length.is_some_and(|rest| elapsed >= rest * 4 / 5)
    }

    /// `ended_by` は、タイマーが止まっているときに、記録中の区間に残す理由
    fn sync(&mut self, ended_by: EndedBy, now: SystemTime) {
        let resting = self
            .rest
            .as_ref()
            .is_some_and(|rest| rest.state() == TimerState::Running);
        let stop = (!self.working() && !resting).then_some(ended_by);
        if let Some(tracker) = &mut self.tracker {
            if tracker.sync(stop, now).is_err() {
                self.failed = true;
            }
        }
    }

    fn current(&self) -> Option<i64> {
        self.tracker.as_ref().and_then(Tracker::current)
    }

    /// 休憩を始める
    pub fn take_break(&mut self, now: SystemTime) {
        // 待っている間に、休憩しない設定に変わった
        let Some(length) = self.rest_length else {
            self.reset(now);
            return;
        };
        self.away = None;
        self.overtime = false;
        self.session.reset();
        let mut rest = Countdown::new(length);
        rest.start(now);
        self.rest = Some(rest);
        self.edit(|tracker| tracker.set_resting(true, EndedBy::Break, now));
        self.sync(EndedBy::Break, now);
    }

    fn end_rest(&mut self, ended_by: EndedBy, now: SystemTime) {
        if self.rest.take().is_some() {
            self.edit(|tracker| tracker.set_resting(false, ended_by, now));
        }
    }

    /// 時間が来たあと、もう少しだけ続ける
    pub fn extend(&mut self, duration: Duration, now: SystemTime) {
        if self.waiting_for_break() {
            // 離席のことは、次の `watch` で「除きました」と知らせるので残す
            if let Some(away) = &mut self.away {
                away.overtime = false;
            }
            self.overtime = false;
            self.session.extend(duration, now);
            self.sync(EndedBy::Paused, now);
        }
    }

    /// 開始 / 一時停止 / 再開。時間が来たあとなら休憩を始め、休憩中なら作業に戻る
    pub fn toggle(&mut self, now: SystemTime) {
        if self.overtime {
            self.take_break(now);
            return;
        }
        self.end_rest(EndedBy::Resumed, now);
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
        if !self.working() {
            self.edit(Tracker::pick_step);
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
        self.end_rest(EndedBy::Resumed, now);
        self.edit(|tracker| tracker.set_current(Some(id), EndedBy::Switched, now));
        if !self.working() {
            self.session.toggle(now);
        }
        self.sync(EndedBy::Paused, now);
    }

    /// 工程を選んで始める。選んでいる工程なら、開始 / 一時停止 / 再開
    pub fn start_step(&mut self, id: i64, now: SystemTime) {
        if self.tracker.as_ref().and_then(Tracker::current_step) == Some(id) {
            self.toggle(now);
            return;
        }
        self.end_rest(EndedBy::Resumed, now);
        self.edit(|tracker| tracker.set_step(id, EndedBy::Switched, now));
        if !self.working() {
            self.toggle(now);
        }
        self.sync(EndedBy::Paused, now);
    }

    /// 工程のページ（None なら全体）を選んで始める。選んでいるページなら、開始 / 一時停止 / 再開
    pub fn start_page(&mut self, step: i64, page: Option<i64>, now: SystemTime) {
        let current = self
            .tracker
            .as_ref()
            .map(|t| (t.current_step(), t.current_page()));
        if current == Some((Some(step), page)) {
            self.toggle(now);
            return;
        }
        self.end_rest(EndedBy::Resumed, now);
        self.edit(|tracker| tracker.set_page(step, page, EndedBy::Switched, now));
        if !self.working() {
            self.toggle(now);
        }
        self.sync(EndedBy::Paused, now);
    }

    /// 選んでいるページを終えても、タイマーは止めない。次のページを選ぶまでは、工程の時間になる
    pub fn set_page_done(&mut self, step: i64, page: i64, done: bool, now: SystemTime) {
        self.edit(|tracker| tracker.set_page_done(step, page, done, now));
        self.sync(EndedBy::Paused, now);
    }

    /// 選んでいる工程を終えたら、一時停止して、次の工程を選んでおく
    pub fn set_step_done(&mut self, id: i64, done: bool, now: SystemTime) {
        if done {
            self.stop_step(id, EndedBy::Done, now);
        }
        self.edit(|tracker| tracker.set_step_done(id, done, now));
        self.sync(EndedBy::Done, now);
    }

    pub fn delete_step(&mut self, id: i64, now: SystemTime) {
        self.stop_step(id, EndedBy::Deleted, now);
        self.edit(|tracker| tracker.set_step_deleted(id, true, now));
        self.sync(EndedBy::Deleted, now);
    }

    fn stop_step(&mut self, id: i64, ended_by: EndedBy, now: SystemTime) {
        if self.tracker.as_ref().and_then(Tracker::current_step) != Some(id) {
            return;
        }
        // 休憩中なら、休憩はそのまま続ける
        if self.rest.is_none() {
            self.away = None;
            self.overtime = false;
            self.session.countdown.pause(now);
            self.edit(|tracker| tracker.sync(Some(ended_by), now));
        }
    }

    pub fn reset(&mut self, now: SystemTime) {
        self.end_rest(EndedBy::Reset, now);
        self.overtime = false;
        self.session.reset();
        self.sync(EndedBy::Reset, now);
    }

    /// 選んでいる TODO を外す。タイマーはそのまま続けて、ここからは名前のない時間にする
    pub fn release(&mut self, keep_time: bool, now: SystemTime) {
        self.overtime = false;
        self.edit(|tracker| tracker.release(keep_time, now));
        self.sync(EndedBy::Paused, now);
    }

    pub fn set_done(&mut self, id: i64, done: bool, now: SystemTime) {
        if done {
            self.leave(id, EndedBy::Done, now);
        }
        self.edit(|tracker| tracker.set_done(id, done, now));
        self.sync(EndedBy::Done, now);
    }

    pub fn delete(&mut self, id: i64, now: SystemTime) {
        self.leave(id, EndedBy::Deleted, now);
        self.edit(|tracker| tracker.set_deleted(id, true, now));
        self.sync(EndedBy::Deleted, now);
    }

    /// 選んでいる TODO だったら、タイマーを一時停止して選択を外す。次を始めると、残り時間の続きから動く
    fn leave(&mut self, id: i64, ended_by: EndedBy, now: SystemTime) {
        if self.current() != Some(id) {
            return;
        }
        self.session.countdown.pause(now);
        self.overtime = false;
        self.edit(|tracker| tracker.set_current(None, ended_by, now));
    }

    /// `idle` は、最後にキーボードやマウス、ペンを操作してからの時間
    pub fn tick(&mut self, now: SystemTime, idle: Duration) -> Tick {
        self.watch(now, idle);
        if let Some(rest) = &mut self.rest {
            let finished = rest.check_finished(now);
            self.sync(EndedBy::Finished, now);
            return Tick {
                warning: None,
                finished,
            };
        }
        let tick = self.session.tick(now);
        if tick.finished && self.rest_length.is_some() && self.current().is_some() {
            self.overtime = true;
        }
        self.sync(EndedBy::Finished, now);
        tick
    }

    /// 離席したら、最後に操作した時刻で止める。戻ったら再開する
    fn watch(&mut self, now: SystemTime, idle: Duration) {
        let last_tick = self.last_tick.replace(now);
        let current = self.current();
        self.count_streak(last_tick, now);

        if let Some(away) = self.away.take() {
            if current != Some(away.task) {
                return;
            }
            let back = idle < now.duration_since(away.noticed).unwrap_or_default();
            let waiting = if away.overtime {
                TimerState::Finished
            } else {
                TimerState::Paused
            };
            match self.session.countdown.state() {
                state if state == waiting && !back => {
                    self.away = Some(away);
                    return;
                }
                state if state == waiting => {
                    // 休憩と同じくらい離れていたら、休んだことにして、作業時間を計り直す
                    if self.rested(now.duration_since(away.from).unwrap_or_default()) {
                        self.session.reset();
                        self.toggle(now);
                    } else if away.overtime {
                        self.overtime = true;
                    } else {
                        self.toggle(now);
                    }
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
        let (Some(limit), Some(task), true) = (self.idle_limit, current, self.working()) else {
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

        let overtime = std::mem::take(&mut self.overtime);
        self.session.countdown.pause(from);
        self.streak = self
            .streak
            .saturating_sub(now.duration_since(from).unwrap_or_default());
        self.idle_since = Some(from);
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
            overtime,
            noticed: now,
        });
    }

    fn count_streak(&mut self, last_tick: Option<SystemTime>, now: SystemTime) {
        if !self.working() {
            self.idle_since.get_or_insert(now);
            return;
        }
        if let Some(since) = self.idle_since.take() {
            if self.rested(now.duration_since(since).unwrap_or_default()) {
                self.streak = Duration::ZERO;
            }
        } else if let Some(elapsed) = last_tick.and_then(|last| now.duration_since(last).ok()) {
            self.streak += elapsed;
        }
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

    const fn mins(m: u64) -> u64 {
        m * 60
    }

    /// 作業 10 分、休憩 5 分
    fn pomodoro(titles: &[&str]) -> Work {
        let mut w = watched(titles);
        w.rest_length = Some(Duration::from_secs(mins(5)));
        w
    }

    #[test]
    fn keeps_recording_until_the_break_starts() {
        let mut w = pomodoro(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 630);
        assert!(w.overtime);
        assert_eq!(w.streak().as_secs(), 629);
        w.take_break(at(630));
        assert_eq!(seconds(&w, "a"), 630);
        assert_eq!(
            w.rest().unwrap().remaining(at(690)),
            Duration::from_secs(240)
        );
        // 休憩の時間は作業に入らず、休憩として残る。終わったあとは、どちらにも入らない
        let ticks: Vec<_> = (631..=1000)
            .filter(|&s| w.tick(at(s), Duration::ZERO).finished)
            .collect();
        assert_eq!(ticks, [930]);
        assert!(w.rest().is_some());
        w.toggle(at(1000));
        assert!(w.rest().is_none());
        assert_eq!(
            w.session.countdown.remaining(at(1000)),
            Duration::from_secs(600)
        );
        run(&mut w, 1000, 1010);
        w.toggle(at(1010));
        assert_eq!(seconds(&w, "a"), 640);
        assert_eq!(w.tracker().unwrap().rests(), [300]);
        assert_eq!(w.tracker().unwrap().worked_since(0).unwrap(), 640);
        assert!(w.streak().as_secs() <= 10);
    }

    #[test]
    fn extending_keeps_the_streak_and_the_usual_length() {
        let mut w = pomodoro(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 605);
        w.extend(Duration::from_secs(mins(5)), at(605));
        assert!(!w.overtime);
        run(&mut w, 605, 910);
        assert!(w.overtime);
        assert!(w.streak().as_secs() > 900);
        w.toggle(at(910)); // 時間が来たあとのボタンは、休憩を始める
        assert!(w.rest().is_some());
        assert_eq!(
            w.session.countdown.reset_duration(),
            Duration::from_secs(600)
        );
        assert_eq!(seconds(&w, "a"), 910);
    }

    #[test]
    fn a_short_break_does_not_clear_the_streak() {
        let mut w = pomodoro(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 601);
        w.take_break(at(601));
        run(&mut w, 601, 620);
        w.toggle(at(620));
        run(&mut w, 620, 630);
        assert!(w.streak().as_secs() > 600);
        assert_eq!(w.tracker().unwrap().rests(), [19]);
    }

    #[test]
    fn a_plain_timer_has_no_break() {
        let mut w = pomodoro(&[]);
        w.toggle(at(0));
        run(&mut w, 0, 700);
        assert!(!w.overtime);
        assert_eq!(w.session.countdown.state(), TimerState::Finished);
    }

    #[test]
    fn a_long_absence_counts_as_a_break() {
        let mut w = pomodoro(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 200);
        idle(&mut w, 200, 900);
        run(&mut w, 900, 901);
        assert_eq!(
            w.session.countdown.remaining(at(901)),
            Duration::from_secs(600)
        );
        assert_eq!(seconds(&w, "a"), 200);
        run(&mut w, 901, 905);
        assert!(w.streak().as_secs() < 10);
    }

    #[test]
    fn leaving_after_time_is_up() {
        // 短い離席なら、時間が来たあとの続き
        let mut w = pomodoro(&["a"]);
        let a = ids(&w)[0];
        w.start_task(a, at(0));
        run(&mut w, 0, 610);
        idle(&mut w, 610, 740);
        assert!(!w.overtime);
        assert_eq!(seconds(&w, "a"), 610);
        run(&mut w, 740, 741);
        assert!(w.overtime);

        // 長い離席なら、計り直す
        idle(&mut w, 741, 1500);
        run(&mut w, 1500, 1501);
        assert_eq!(w.session.countdown.state(), TimerState::Running);
        assert_eq!(
            w.session.countdown.remaining(at(1501)),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn extending_right_after_coming_back() {
        // 戻ったことに気づく前に「あと 5 分だけ」を押した
        let mut w = pomodoro(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 610);
        idle(&mut w, 610, 740);
        assert!(w.waiting_for_break() && !w.working());
        w.extend(Duration::from_secs(mins(5)), at(740));
        assert!(w.working() && !w.waiting_for_break());
        run(&mut w, 740, 750);
        assert_eq!(w.excluded(), Some(Duration::from_secs(131)));
        w.toggle(at(750));
        assert_eq!(seconds(&w, "a"), 620);
    }

    #[test]
    fn finishing_the_task_after_time_is_up_stops_recording() {
        let mut w = pomodoro(&["a", "b"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        run(&mut w, 0, 610);
        w.set_done(ids[0], true, at(610));
        run(&mut w, 610, 700);
        assert!(!w.working());
        assert_eq!(seconds(&w, "a"), 610);
        w.start_task(ids[1], at(700));
        assert_eq!(
            w.session.countdown.remaining(at(700)),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn editing_tasks_during_a_break_does_not_end_it() {
        let mut w = pomodoro(&["a", "b"]);
        let ids = ids(&w);
        w.start_task(ids[0], at(0));
        run(&mut w, 0, 601);
        w.take_break(at(601));
        run(&mut w, 601, 650);
        w.set_done(ids[0], true, at(650));
        run(&mut w, 650, 700);
        assert!(w.rest().is_some());
        w.start_task(ids[1], at(700));
        run(&mut w, 700, 710);
        w.reset(at(710));
        assert_eq!((seconds(&w, "a"), seconds(&w, "b")), (601, 10));
        assert_eq!(w.tracker().unwrap().rests().iter().sum::<i64>(), 99);
        assert!(!board(&w).unnamed);
    }

    /// "a" に工程 x、y、z を付ける
    fn stepped() -> (Work, i64, Vec<i64>) {
        let mut w = pomodoro(&["a", "b"]);
        let a = ids(&w)[0];
        for title in ["x", "y", "z"] {
            w.edit(|t| t.add_step(a, title));
        }
        let steps = steps(&w, a).iter().map(|s| s.0).collect();
        (w, a, steps)
    }

    /// 工程の id、終わったか、秒数
    fn steps(w: &Work, task: i64) -> Vec<(i64, bool, i64)> {
        let steps = w.tracker().unwrap().steps(task).unwrap().unwrap().steps;
        steps
            .iter()
            .map(|s| (s.id, s.done_at.is_some(), s.seconds))
            .collect()
    }

    fn step(w: &Work) -> Option<String> {
        board(w).current_step.map(|s| s.title)
    }

    #[test]
    fn steps_split_the_time_of_a_task() {
        let (mut w, a, s) = stepped();
        w.start_task(a, at(0)); // 最初の工程から
        run(&mut w, 0, 10);
        w.start_step(s[2], at(10)); // 順番どおりでなくてもよい
        run(&mut w, 10, 40);
        w.start_task(ids(&w)[1], at(40));
        run(&mut w, 40, 50);
        w.start_task(a, at(50)); // 最後にやっていた工程の続き
        run(&mut w, 50, 55);
        assert_eq!(step(&w).unwrap(), "z");
        w.start_step(s[2], at(55)); // 一時停止
        run(&mut w, 55, 90);
        assert_eq!(
            steps(&w, a).iter().map(|s| s.2).collect::<Vec<_>>(),
            [10, 0, 35]
        );
        assert_eq!((seconds(&w, "a"), seconds(&w, "b")), (45, 10));
        assert!(!w.failed());
    }

    #[test]
    fn finishing_a_step_moves_on_to_the_next() {
        let (mut w, a, s) = stepped();
        w.start_step(s[1], at(0));
        run(&mut w, 0, 10);
        w.set_step_done(s[1], true, at(10));
        assert_eq!(w.session.countdown.state(), TimerState::Paused);
        assert_eq!(board(&w).current.unwrap().steps, [false, true, false]);
        assert_eq!(step(&w).unwrap(), "z"); // 前に残っていても、まず後ろへ
        run(&mut w, 10, 20);
        w.toggle(at(20));
        run(&mut w, 20, 25);
        w.set_step_done(s[2], true, at(25));
        assert_eq!(step(&w).unwrap(), "x");
        w.set_step_done(s[0], true, at(25));
        assert_eq!(step(&w), None);
        assert_eq!(board(&w).current.unwrap().steps, [true; 3]);
        w.toggle(at(30)); // 全部終わったあとは、工程を決めない時間になる
        run(&mut w, 30, 37);
        w.toggle(at(37));
        assert_eq!(
            steps(&w, a).iter().map(|s| s.2).collect::<Vec<_>>(),
            [0, 10, 5]
        );
        assert_eq!(seconds(&w, "a"), 22);

        // 終わった工程をまた始めると、終わっていないことになる
        w.start_step(s[1], at(40));
        assert_eq!(step(&w).unwrap(), "y");
        assert!(!steps(&w, a)[1].1);
    }

    #[test]
    fn adding_steps_later_keeps_the_time_before() {
        let mut w = pomodoro(&["a"]);
        let a = ids(&w)[0];
        w.start_task(a, at(0));
        run(&mut w, 0, 10);
        w.edit(|t| t.add_step(a, "x"));
        run(&mut w, 10, 20); // 動いている間は、そのまま
        assert_eq!(step(&w), None);
        w.toggle(at(20));
        w.toggle(at(30)); // 次に始めるときから、工程に入る
        run(&mut w, 30, 35);
        w.toggle(at(35));
        assert_eq!(steps(&w, a)[0].2, 5);
        assert_eq!(seconds(&w, "a"), 25);
    }

    #[test]
    fn deleting_a_step_keeps_its_time_in_the_task() {
        let (mut w, a, s) = stepped();
        w.start_step(s[0], at(0));
        run(&mut w, 0, 10);
        w.delete_step(s[0], at(10));
        assert!(!w.working());
        assert_eq!(step(&w).unwrap(), "y");
        assert_eq!(steps(&w, a).len(), 2);
        assert_eq!(seconds(&w, "a"), 10);
        w.edit(|t| t.set_step_deleted(s[0], false, at(11)));
        assert_eq!(steps(&w, a)[0], (s[0], false, 10));
    }

    #[test]
    fn finishing_a_step_during_a_break_keeps_the_break() {
        let (mut w, _, s) = stepped();
        w.start_step(s[0], at(0));
        run(&mut w, 0, 601);
        w.take_break(at(601));
        run(&mut w, 601, 650);
        w.set_step_done(s[0], true, at(650));
        run(&mut w, 650, 700);
        assert!(w.rest().is_some());
        w.toggle(at(700));
        run(&mut w, 700, 710);
        assert_eq!(step(&w).unwrap(), "y");
        assert_eq!(w.tracker().unwrap().rests(), [99]);
    }

    #[test]
    fn taking_the_time_back_also_clears_the_step() {
        let (mut w, a, s) = stepped();
        w.start_step(s[0], at(0));
        run(&mut w, 0, 10);
        w.release(false, at(10));
        assert_eq!(steps(&w, a)[0].2, 0);
        w.edit(|t| t.name_unnamed("b", at(10)));
        assert_eq!((seconds(&w, "a"), seconds(&w, "b")), (0, 10));
        assert_eq!(step(&w), None);
    }

    /// (工程, ページ, 秒数, 終わったか)
    fn cells(w: &Work, task: i64) -> Vec<(i64, i64, i64, bool)> {
        let steps = w.tracker().unwrap().steps(task).unwrap().unwrap();
        let cells = steps.cells.iter();
        cells.map(|c| (c.step, c.page, c.seconds, c.done)).collect()
    }

    fn page(w: &Work) -> Option<i64> {
        board(w).current_page
    }

    #[test]
    fn pages_can_be_worked_on_in_any_order() {
        let (mut w, a, s) = stepped();
        w.edit(|t| t.set_pages(a, Some(8), at(0)));
        w.start_step(s[1], at(0)); // ページを決めなくても始められる
        run(&mut w, 0, 5);
        w.start_page(s[1], Some(5), at(5));
        run(&mut w, 5, 25);
        w.start_page(s[1], Some(2), at(25));
        run(&mut w, 25, 35);
        w.set_page_done(s[1], 2, true, at(35));
        assert!(w.working()); // 止まらずに、工程の時間になる
        assert_eq!(page(&w), None);
        run(&mut w, 35, 38);
        w.start_page(s[0], Some(5), at(38));
        run(&mut w, 38, 40);
        w.start_page(s[0], Some(5), at(40)); // 一時停止
        assert!(!w.working());
        assert_eq!(
            cells(&w, a),
            [
                (s[0], 5, 2, false),
                (s[1], 0, 8, false),
                (s[1], 2, 10, true),
                (s[1], 5, 20, false)
            ]
        );
        assert_eq!(
            steps(&w, a).iter().map(|s| s.2).collect::<Vec<_>>(),
            [2, 38, 0]
        );
        assert_eq!(seconds(&w, "a"), 40);

        // 工程を始め直すと、途中のページの続きから。終わったページには戻らない
        w.start_step(s[0], at(50));
        assert_eq!(page(&w), Some(5));
        w.start_step(s[1], at(50));
        assert_eq!(page(&w), None);
        // 途中のページがあっても、全体に切り替えられる
        w.start_page(s[1], Some(5), at(50));
        w.start_page(s[1], None, at(50));
        assert!(w.working());
        assert_eq!(page(&w), None);
        w.start_page(s[1], None, at(50)); // 一時停止
        assert!(!w.working());
        w.start_step(s[1], at(50));
        assert_eq!(page(&w), None);
        assert!(!w.failed());
    }

    #[test]
    fn reopening_a_page_of_a_finished_step_keeps_the_others_done() {
        let (mut w, a, s) = stepped();
        w.edit(|t| t.set_pages(a, Some(3), at(0)));
        w.set_step_done(s[0], true, at(0));
        w.start_page(s[0], Some(2), at(10));
        assert!(!steps(&w, a)[0].1);
        run(&mut w, 10, 14);
        w.toggle(at(14));
        assert_eq!(
            cells(&w, a),
            [(s[0], 1, 0, true), (s[0], 2, 4, false), (s[0], 3, 0, true)]
        );
    }

    #[test]
    fn removing_pages_keeps_the_time() {
        let (mut w, a, s) = stepped();
        w.edit(|t| t.set_pages(a, Some(8), at(0)));
        w.start_page(s[0], Some(8), at(0));
        run(&mut w, 0, 10);
        w.edit(|t| t.set_pages(a, Some(4), at(10)));
        assert_eq!(page(&w), None);
        run(&mut w, 10, 12);
        assert!(w.working());
        w.start_page(s[0], Some(4), at(12));
        w.edit(|t| t.toggle_per_page(s[0], at(12)));
        assert_eq!(page(&w), None);
        w.toggle(at(12));
        assert_eq!(steps(&w, a)[0].2, 12);
        assert!(cells(&w, a).contains(&(s[0], 8, 10, false)));
        let tracker = w.tracker().unwrap();
        assert_eq!(tracker.per_page(s[0]).unwrap(), Some(false));
        w.edit(|t| t.set_pages(a, Some(0), at(12)));
        assert_eq!(w.tracker().unwrap().per_page(s[0]).unwrap(), None);
    }

    #[test]
    fn a_break_does_not_belong_to_a_page() {
        let (mut w, a, s) = stepped();
        w.edit(|t| t.set_pages(a, Some(8), at(0)));
        w.start_page(s[0], Some(3), at(0));
        run(&mut w, 0, 601);
        w.take_break(at(601));
        run(&mut w, 601, 700);
        w.toggle(at(700)); // 同じページの続きに戻る
        assert_eq!(page(&w), Some(3));
        run(&mut w, 700, 705);
        w.toggle(at(705));
        assert_eq!(cells(&w, a), [(s[0], 3, 606, false)]);
    }

    #[test]
    fn worked_since_cuts_at_the_boundary() {
        let mut w = work(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 100);
        w.toggle(at(100));
        let tracker = w.tracker().unwrap();
        assert_eq!(tracker.worked_since(millis(40)).unwrap(), 60);
        assert_eq!(tracker.worked_since(millis(100)).unwrap(), 0);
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

    #[test]
    fn exports_every_record_in_order() {
        let (mut w, a, steps) = stepped();
        w.edit(|t| t.set_pages(a, Some(5), at(0)));
        w.start_page(steps[0], Some(3), at(0));
        run(&mut w, 0, 601);
        w.take_break(at(601));
        run(&mut w, 601, 650);
        w.start_task(a, at(650));
        // 書き込む間隔より短くても、記録中の分まで入る
        run(&mut w, 650, 660);
        w.edit(|t| t.set_deleted(a, true, at(660)));

        let records = w.tracker().unwrap().utc_records();
        let rows: Vec<_> = records
            .iter()
            .map(|r| {
                let names = (r.task.as_deref(), r.step.as_deref(), r.page);
                (r.millis / 1000, r.rest, names, r.ended_by.as_deref())
            })
            .collect();
        let work = (Some("a"), Some("x"), Some(3));
        assert_eq!(
            rows[..2],
            [
                (601, false, work, Some("break")),
                (49, true, (None, None, None), Some("resumed")),
            ]
        );
        assert_eq!((rows[2].0, rows[2].2), (10, work));
        // at(0) は 1970-01-12 13:46:40
        assert_eq!(records[0].date, "1970-01-12");
        assert_eq!(records[0].started, "1970-01-12 13:46:40");
        assert_eq!(records[0].ended, "1970-01-12 13:56:41");
        assert_eq!(
            w.tracker()
                .unwrap()
                .records(crate::tracker::Scope::All, 0)
                .unwrap()
                .len(),
            records.len()
        );
    }

    #[test]
    fn exports_the_time_not_written_yet() {
        let mut w = work(&["a"]);
        w.start_task(ids(&w)[0], at(0));
        run(&mut w, 0, 10);
        let records = w.tracker().unwrap().utc_records();
        assert_eq!(records.len(), 1);
        assert_eq!((records[0].millis, &records[0].ended_by), (10_000, &None));
    }
}
