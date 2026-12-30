//! 振り返り。かけた時間のまとめと、残り時間の見込み、1 日ごとの波。
//!
//! 「1 日」は、`hour` 時から次の日の `hour` 時まで。夜をまたいで作業しても、同じ日に入るようにする。

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use rusqlite::{params, OptionalExtension, Result};
use serde::Serialize;

use super::{millis, Scope, Tracker, SPANS};

/// 自分の工程の記録がこれより少ないうちは、前の TODO の同じ名前の工程も目安に使う
const OWN_SAMPLES: usize = 3;
/// 前の TODO からは、新しいほうからこの数まで
const PAST_SAMPLES: usize = 50;
/// 最近のペースを測る日数
const PACE_DAYS: i64 = 14;
/// これより短い切れ目は、休まずに続けたとみなす
const STREAK_GAP: i64 = 5 * 60 * 1000;

/// 残り時間（秒）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Range {
    pub low: i64,
    pub mean: i64,
    pub high: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepReview {
    pub id: i64,
    pub title: String,
    pub seconds: i64,
    /// ページごとに進める工程か
    pub per_page: bool,
    pub done: i64,
    pub total: i64,
    /// 終わったページの 1 つあたり（秒）。ページごとの工程だけ
    pub average: Option<i64>,
    pub shortest: Option<i64>,
    pub longest: Option<i64>,
    /// 残りの見込み。終わっていれば 0、目安になる記録がなければ None
    pub remaining: Option<Range>,
    pub first: Option<String>,
    pub last: Option<String>,
}

/// ページごとに進める工程のうち、残りがいちばん長いもの
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Usual {
    pub step: String,
    /// 1 つあたりの目安（秒）
    pub seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub title: String,
    pub seconds: i64,
    /// 工程を決めずに作業した時間
    pub other: i64,
    /// 作業した日（古い順）
    pub days: Vec<String>,
    pub steps: Vec<StepReview>,
    /// 残りの見込みの合計。残りがないか、目安になる記録が 1 つもなければ None
    pub remaining: Option<Range>,
    /// 見込みに入っていない工程
    pub unknown: Vec<String>,
    /// 期限に間に合わないときに、目安として出す工程
    pub usual: Option<Usual>,
    pub today: String,
    /// 期限の日
    pub due: Option<String>,
    /// 期限までの日数。過ぎていれば負
    pub days_left: Option<i64>,
    /// 最近の 1 日あたり（秒）
    pub pace: Option<i64>,
    /// 最近のペースで、期限の前の日までに使えそうな時間（秒）
    pub available: Option<i64>,
    /// この日からは急いだので、目安に使わない
    pub rushed_from: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaveTask {
    pub title: String,
    pub seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaveDay {
    pub date: String,
    pub seconds: i64,
    pub tasks: Vec<WaveTask>,
}

/// 休まずに続けた時間
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Streak {
    pub date: String,
    pub seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Wave {
    /// 古い順。作業しなかった日も入る
    pub days: Vec<WaveDay>,
    pub longest: Option<Streak>,
    /// 最初に作業した日
    pub first: Option<String>,
    pub today: String,
}

/// 1 日の範囲に分けた作業
struct Piece {
    task: i64,
    step: Option<i64>,
    page: Option<i64>,
    day: String,
    millis: i64,
}

struct StepRow {
    id: i64,
    task: i64,
    title: String,
    /// TODO のページ数
    count: Option<i64>,
    /// ページごとに進めるなら、その数
    pages: Option<i64>,
    done: bool,
}

/// 工程にかけた時間（ミリ秒）
#[derive(Default)]
struct Spent {
    /// ページを決めずに、全体で進めた時間
    whole: i64,
    pages: HashMap<i64, i64>,
}

impl Spent {
    /// 全体で進めた時間の、1 ページあたり
    fn share(&self, count: i64) -> i64 {
        self.whole / count.max(1)
    }
}

struct TaskRow {
    id: i64,
    title: String,
    due: Option<String>,
    rushed_from: Option<String>,
}

/// 目安にする、終わったもの 1 つ
struct Sample {
    task: i64,
    step: i64,
    title: String,
    /// 1 ページの時間か、工程全体の時間か
    paged: bool,
    millis: i64,
    last: String,
    rushed: bool,
}

/// 計算に使うものを、まとめて読んだもの
struct Book {
    today: String,
    tasks: Vec<TaskRow>,
    steps: Vec<StepRow>,
    done_pages: HashSet<(i64, i64)>,
    pieces: Vec<Piece>,
}

/// 目安の、短め、平均、長め（ミリ秒）
struct Estimate {
    low: f64,
    mean: f64,
    high: f64,
}

impl Estimate {
    fn new(mut values: Vec<i64>) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        values.sort_unstable();
        let mean = values.iter().sum::<i64>() as f64 / values.len() as f64;
        let quantile = |q: f64| {
            let at = q * (values.len() - 1) as f64;
            let (low, high) = (values[at.floor() as usize], values[at.ceil() as usize]);
            low as f64 + (high - low) as f64 * at.fract()
        };
        // 記録が少ないか、たまたまそろっているだけのこともあるので、幅を必ず持たせる
        let margin = if values.len() == 1 { 0.25 } else { 0.1 };
        Some(Self {
            low: quantile(0.25).min(mean * (1.0 - margin)),
            mean,
            high: quantile(0.75).max(mean * (1.0 + margin)),
        })
    }

    /// もう `spent` かけたものの残り
    fn left(&self, spent: i64) -> [f64; 3] {
        [self.low, self.mean, self.high].map(|v| (v - spent as f64).max(0.0))
    }
}

fn range(sum: [f64; 3]) -> Range {
    let [low, mean, high] = sum.map(|v| (v / 1000.0).round() as i64);
    Range { low, mean, high }
}

impl Book {
    fn samples(&self) -> Vec<Sample> {
        let rushed: HashMap<i64, &String> = self
            .tasks
            .iter()
            .filter_map(|task| Some((task.id, task.rushed_from.as_ref()?)))
            .collect();
        let mut samples = Vec::new();
        for step in &self.steps {
            let mut push = |paged: bool, (millis, last): (i64, &str)| {
                samples.push(Sample {
                    task: step.task,
                    step: step.id,
                    title: step.title.clone(),
                    paged,
                    millis,
                    last: last.into(),
                    rushed: rushed
                        .get(&step.task)
                        .is_some_and(|from| last >= from.as_str()),
                });
            };
            for time in self.page_times(step) {
                push(true, time);
            }
            let mine = || self.pieces.iter().filter(|p| p.step == Some(step.id));
            if let Some(last) = mine().map(|p| p.day.as_str()).max().filter(|_| step.done) {
                push(false, (mine().map(|p| p.millis).sum(), last));
            }
        }
        // 新しい順
        samples.sort_by(|a, b| b.last.cmp(&a.last));
        samples
    }

    /// 終わったページの、1 つあたりの時間と、最後の日。
    /// 全体でまとめて進めた時間は、どのページにも同じだけかかったものとして分ける
    fn page_times(&self, step: &StepRow) -> Vec<(i64, &str)> {
        let Some(count) = step.count else {
            return Vec::new();
        };
        let spent = self.spent(step);
        let share = spent.share(count);
        let last = |pick: &dyn Fn(Option<i64>) -> bool| {
            let mine = self.pieces.iter().filter(|p| p.step == Some(step.id));
            mine.filter(|p| pick(p.page)).map(|p| p.day.as_str()).max()
        };
        if spent.pages.is_empty() {
            // ページごとには計っていないので、いくつ終わっていても、目安としては 1 つ
            let day = last(&|_| true).filter(|_| step.done && share > 0);
            return day.map(|day| (share, day)).into_iter().collect();
        }
        (1..=count)
            .filter(|&page| self.page_done(step, page))
            .filter_map(|page| match spent.pages.get(&page) {
                Some(own) => Some((own + share, last(&|p| p == Some(page))?)),
                // まとめて進めた分だけで終わったページ
                None if step.done && share > 0 => Some((share, last(&|p| p.is_none())?)),
                None => None,
            })
            .collect()
    }

    fn spent(&self, step: &StepRow) -> Spent {
        let mut spent = Spent::default();
        for piece in self.pieces.iter().filter(|p| p.step == Some(step.id)) {
            match piece.page {
                Some(page) => *spent.pages.entry(page).or_default() += piece.millis,
                None => spent.whole += piece.millis,
            }
        }
        spent
    }

    fn page_done(&self, step: &StepRow, page: i64) -> bool {
        step.done || self.done_pages.contains(&(step.id, page))
    }

    /// 工程の顔ぶれが似ているか。少ないほうの工程の半分より多くが、もう一方にもあること。
    /// 「仕上げ」のような名前は、まったく違う作業でも同じになるので、名前だけでは比べない
    fn alike(&self, a: i64, b: i64) -> bool {
        let titles = |task: i64| -> HashSet<&str> {
            let steps = self.steps.iter().filter(|s| s.task == task);
            steps.map(|s| s.title.as_str()).collect()
        };
        let (a, b) = (titles(a), titles(b));
        a.intersection(&b).count() * 2 > a.len().min(b.len())
    }

    fn estimate(&self, step: &StepRow, samples: &[Sample]) -> Option<Estimate> {
        let alike: HashSet<i64> = self
            .tasks
            .iter()
            .map(|task| task.id)
            .filter(|&task| task != step.task && self.alike(task, step.task))
            .collect();
        let same = |s: &&Sample| s.title == step.title && s.paged == step.pages.is_some();
        let pick = |rushed: bool| {
            let mut values: Vec<i64> = samples
                .iter()
                .filter(|s| s.step == step.id && same(s) && (rushed || !s.rushed))
                .map(|s| s.millis)
                .collect();
            if values.len() < OWN_SAMPLES {
                values.extend(
                    samples
                        .iter()
                        .filter(same)
                        .filter(|s| alike.contains(&s.task) && (rushed || !s.rushed))
                        .take(PAST_SAMPLES)
                        .map(|s| s.millis),
                );
            }
            Estimate::new(values)
        };
        // 急いだ記録しかなければ、ないよりはよいので使う
        pick(false).or_else(|| pick(true))
    }

    fn step(&self, step: &StepRow, samples: &[Sample]) -> (StepReview, Option<Estimate>) {
        let mine = || self.pieces.iter().filter(|p| p.step == Some(step.id));
        let total: i64 = mine().map(|p| p.millis).sum();
        let estimate = self.estimate(step, samples);
        let mut left = [0.0; 3];
        let mut add = |spent: i64| {
            if let Some(estimate) = &estimate {
                for (sum, v) in left.iter_mut().zip(estimate.left(spent)) {
                    *sum += v;
                }
            }
        };
        let mut done = 0;
        let mut times = Vec::new();
        let mut average = None;
        match step.pages {
            Some(count) => {
                let spent = self.spent(step);
                for page in 1..=count {
                    let own = spent.pages.get(&page).copied().unwrap_or_default();
                    if self.page_done(step, page) {
                        done += 1;
                        if own > 0 {
                            times.push(own);
                        }
                    } else {
                        add(own + spent.share(count));
                    }
                }
                let each = self.page_times(step);
                if !each.is_empty() {
                    average = Some(each.iter().map(|t| t.0).sum::<i64>() / each.len() as i64);
                }
            }
            None if step.done => done = 1,
            None => add(total),
        }
        let count = step.pages.unwrap_or(1);
        let review = StepReview {
            id: step.id,
            title: step.title.clone(),
            seconds: total / 1000,
            per_page: step.pages.is_some(),
            done,
            total: count,
            average: average.map(|t| t / 1000),
            shortest: times.iter().min().map(|t| t / 1000),
            longest: times.iter().max().map(|t| t / 1000),
            remaining: (done == count || estimate.is_some()).then(|| range(left)),
            first: mine().map(|p| &p.day).min().cloned(),
            last: mine().map(|p| &p.day).max().cloned(),
        };
        (review, estimate)
    }

    fn review(&self, task: &TaskRow, samples: &[Sample], pace: Pace) -> Review {
        let mine = || self.pieces.iter().filter(|p| p.task == task.id);
        let mut days: Vec<String> = mine().map(|p| p.day.clone()).collect();
        days.sort_unstable();
        days.dedup();
        let seconds = mine().map(|p| p.millis).sum::<i64>() / 1000;

        let mut steps = Vec::new();
        let mut sum = Range::default();
        let mut unknown = Vec::new();
        let mut known = false;
        let mut usual: Option<(i64, Usual)> = None;
        for row in self.steps.iter().filter(|s| s.task == task.id) {
            let (step, estimate) = self.step(row, samples);
            let left = step.total - step.done;
            match (step.remaining, estimate) {
                (None, _) => unknown.push(step.title.clone()),
                (Some(remaining), Some(estimate)) if left > 0 => {
                    known = true;
                    sum.low += remaining.low;
                    sum.mean += remaining.mean;
                    sum.high += remaining.high;
                    let longest = usual.as_ref().map_or(0, |(mean, _)| *mean);
                    if step.per_page && remaining.mean > longest {
                        let each = Usual {
                            step: step.title.clone(),
                            seconds: (estimate.mean / 1000.0).round() as i64,
                        };
                        usual = Some((remaining.mean, each));
                    }
                }
                _ => {}
            }
            steps.push(step);
        }
        let in_steps: i64 = steps.iter().map(|s| s.seconds).sum();
        let available = pace
            .per_day
            .zip(pace.days_left)
            .map(|(per_day, days)| (per_day * days.max(1) - pace.today).max(0));
        Review {
            title: task.title.clone(),
            seconds,
            other: (seconds - in_steps).max(0),
            days,
            steps,
            remaining: known.then_some(sum),
            unknown,
            usual: usual.map(|(_, usual)| usual),
            today: self.today.clone(),
            due: task.due.clone(),
            days_left: pace.days_left,
            pace: pace.per_day,
            available: available.filter(|_| pace.days_left.is_some_and(|days| days >= 0)),
            rushed_from: task.rushed_from.clone(),
        }
    }
}

#[derive(Default)]
struct Pace {
    /// 1 日あたり（秒）
    per_day: Option<i64>,
    /// 今日、もうかけた時間（秒）
    today: i64,
    days_left: Option<i64>,
}

/// SQLite の日時の修飾子。テストでは、動かす場所によって結果が変わらないように UTC にする
#[derive(Clone, Copy)]
pub(super) struct Zone {
    pub to_local: &'static str,
    pub to_utc: &'static str,
}

pub(super) const LOCAL: Zone = Zone {
    to_local: "localtime",
    to_utc: "utc",
};

#[cfg(test)]
pub(super) const UTC: Zone = Zone {
    to_local: "+0 hours",
    to_utc: "+0 hours",
};

impl Tracker {
    /// 今日が始まった時刻の、`back` 日前（UNIX 時間のミリ秒）
    pub fn day_start(&self, hour: u32, back: u32, now: SystemTime) -> Result<i64> {
        self.day_start_in(LOCAL, hour, back, now)
    }

    fn day_start_in(&self, zone: Zone, hour: u32, back: u32, now: SystemTime) -> Result<i64> {
        self.conn.query_row(
            "SELECT unixepoch(
               date(?1 / 1000, 'unixepoch', ?2, ?3, ?4), ?5, ?6
             ) * 1000",
            params![
                millis(now),
                zone.to_local,
                format!("-{hour} hours"),
                format!("-{back} days"),
                format!("+{hour} hours"),
                zone.to_utc
            ],
            |row| row.get(0),
        )
    }

    /// 今日の日付（`YYYY-MM-DD`）
    pub fn today(&self, hour: u32, now: SystemTime) -> Result<String> {
        self.today_in(LOCAL, hour, now)
    }

    fn today_in(&self, zone: Zone, hour: u32, now: SystemTime) -> Result<String> {
        self.conn.query_row(
            "SELECT date(?1 / 1000, 'unixepoch', ?2, ?3)",
            params![millis(now), zone.to_local, format!("-{hour} hours")],
            |row| row.get(0),
        )
    }

    /// 期限の日。None なら外す
    pub fn set_due(&mut self, task: i64, due: Option<&str>) -> Result<()> {
        self.set_day("due", task, due)
    }

    /// この日からの記録は、急いだものとして、目安に使わない
    pub fn set_rushed_from(&mut self, task: i64, day: Option<&str>) -> Result<()> {
        self.set_day("rushed_from", task, day)
    }

    fn set_day(&mut self, column: &str, task: i64, day: Option<&str>) -> Result<()> {
        // 日付でなければ NULL になる
        self.conn.execute(
            &format!("UPDATE tasks SET {column} = date(?2) WHERE id = ?1"),
            params![task, day],
        )?;
        self.dirty = true;
        Ok(())
    }

    pub fn review(&self, task: i64, hour: u32, now: SystemTime) -> Result<Option<Review>> {
        self.review_in(LOCAL, task, hour, now)
    }

    fn review_in(
        &self,
        zone: Zone,
        task: i64,
        hour: u32,
        now: SystemTime,
    ) -> Result<Option<Review>> {
        let book = self.book(zone, hour, now)?;
        let Some(row) = book.tasks.iter().find(|t| t.id == task) else {
            return Ok(None);
        };
        let pace = self.pace(&book, row)?;
        Ok(Some(book.review(row, &book.samples(), pace)))
    }

    /// 消していない TODO のまとめ（作った順）。範囲が工程なら、その工程だけ
    pub fn reviews(&self, scope: Scope, hour: u32, now: SystemTime) -> Result<Vec<Review>> {
        let book = self.book(LOCAL, hour, now)?;
        let samples = book.samples();
        let (task, step) = scope.ids();
        let task = task.or_else(|| Some(book.steps.iter().find(|s| Some(s.id) == step)?.task));
        let mut reviews: Vec<Review> = book
            .tasks
            .iter()
            .filter(|row| scope == Scope::All || Some(row.id) == task)
            .map(|task| book.review(task, &samples, Pace::default()))
            .collect();
        if step.is_some() {
            for review in &mut reviews {
                review.steps.retain(|s| Some(s.id) == step);
                review.other = 0;
            }
        }
        Ok(reviews)
    }

    fn pace(&self, book: &Book, task: &TaskRow) -> Result<Pace> {
        let days_left = self.conn.query_row(
            "SELECT CAST(julianday(?2) - julianday(?1) AS INTEGER)",
            params![book.today, task.due],
            |row| row.get(0),
        )?;
        let today = book
            .pieces
            .iter()
            .filter(|p| p.task == task.id && p.day == book.today)
            .map(|p| p.millis)
            .sum::<i64>();
        // 始めたばかりなら、ほかの TODO も合わせたペースで代える
        let per_day = match self.per_day(book, Some(task.id))? {
            None => self.per_day(book, None)?,
            own => own,
        };
        Ok(Pace {
            per_day,
            today: today / 1000,
            days_left,
        })
    }

    /// 最近の 1 日あたり（秒）。今日はまだ途中なので、昨日までで測る
    fn per_day(&self, book: &Book, task: Option<i64>) -> Result<Option<i64>> {
        let mine = || {
            let own = move |p: &&Piece| task.is_none_or(|task| p.task == task);
            book.pieces.iter().filter(own)
        };
        let Some(first) = mine().map(|p| &p.day).min() else {
            return Ok(None);
        };
        let (from, days): (String, i64) = self.conn.query_row(
            "SELECT day, CAST(julianday(?1) - julianday(day) AS INTEGER)
             FROM (SELECT MAX(?2, date(?1, ?3)) AS day)",
            params![book.today, first, format!("-{PACE_DAYS} days")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let worked: i64 = mine()
            .filter(|p| p.day >= from && p.day < book.today)
            .map(|p| p.millis)
            .sum();
        Ok(if days > 0 && worked > 0 {
            Some(worked / days / 1000)
        } else {
            None
        })
    }

    fn book(&self, zone: Zone, hour: u32, now: SystemTime) -> Result<Book> {
        let tasks = self
            .conn
            .prepare("SELECT id, title, due, rushed_from FROM tasks WHERE deleted_at IS NULL ORDER BY id")?
            .query_map([], |row| {
                Ok(TaskRow {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    due: row.get(2)?,
                    rushed_from: row.get(3)?,
                })
            })?
            .collect::<Result<_>>()?;
        let steps = self
            .conn
            .prepare(
                "SELECT steps.id, task_id, steps.title, pages, CASE WHEN per_page THEN pages END,
                   steps.done_at IS NOT NULL
                 FROM steps JOIN tasks ON tasks.id = task_id
                 WHERE steps.deleted_at IS NULL AND tasks.deleted_at IS NULL
                 ORDER BY task_id, steps.position, steps.id",
            )?
            .query_map([], |row| {
                Ok(StepRow {
                    id: row.get(0)?,
                    task: row.get(1)?,
                    title: row.get(2)?,
                    count: row.get(3)?,
                    pages: row.get(4)?,
                    done: row.get(5)?,
                })
            })?
            .collect::<Result<_>>()?;
        let done_pages = self
            .conn
            .prepare("SELECT step_id, page FROM done_pages")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_>>()?;
        Ok(Book {
            today: self.today_in(zone, hour, now)?,
            tasks,
            steps,
            done_pages,
            pieces: self.pieces(zone, hour)?,
        })
    }

    /// 名前のない時間と休憩を除いた作業を、1 日ごとに分けたもの
    fn pieces(&self, zone: Zone, hour: u32) -> Result<Vec<Piece>> {
        let open = self.open_span();
        let mut statement = self.conn.prepare(&format!(
            "WITH {SPANS}, dated AS (
               SELECT *, date(started_at / 1000, 'unixepoch', ?3, ?4) AS day FROM spans
               WHERE task_id IS NOT NULL AND until > started_at
             )
             SELECT task_id, step_id, page, started_at, until, day, date(day, '+1 day'),
               unixepoch(day, '+1 day', ?5, ?6) * 1000
             FROM dated ORDER BY started_at, id"
        ))?;
        let mut rows = statement.query(params![
            open.0,
            open.1,
            zone.to_local,
            format!("-{hour} hours"),
            format!("+{hour} hours"),
            zone.to_utc
        ])?;
        let mut pieces = Vec::new();
        while let Some(row) = rows.next()? {
            let (started, until, border): (i64, i64, i64) = (row.get(3)?, row.get(4)?, row.get(7)?);
            let split = until.min(border);
            for (day, millis) in [(5, split - started), (6, until - split)] {
                if millis > 0 {
                    pieces.push(Piece {
                        task: row.get(0)?,
                        step: row.get(1)?,
                        page: row.get(2)?,
                        day: row.get(day)?,
                        millis,
                    });
                }
            }
        }
        Ok(pieces)
    }

    /// `end`（なければ今日）までの `count` 日の波
    pub fn wave(&self, end: Option<&str>, count: u32, hour: u32, now: SystemTime) -> Result<Wave> {
        self.wave_in(LOCAL, end, count, hour, now)
    }

    fn wave_in(
        &self,
        zone: Zone,
        end: Option<&str>,
        count: u32,
        hour: u32,
        now: SystemTime,
    ) -> Result<Wave> {
        let today = self.today_in(zone, hour, now)?;
        let mut days: Vec<WaveDay> = self
            .conn
            .prepare(
                "WITH RECURSIVE back (n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM back WHERE n + 1 < ?2)
                 SELECT date(?1, '-' || n || ' days') FROM back ORDER BY n DESC",
            )?
            .query_map(params![end.unwrap_or(&today), count], |row| {
                Ok(WaveDay {
                    date: row.get(0)?,
                    seconds: 0,
                    tasks: Vec::new(),
                })
            })?
            .collect::<Result<_>>()?;

        let pieces = self.pieces(zone, hour)?;
        let titles: HashMap<i64, String> = self
            .conn
            .prepare("SELECT id, title FROM tasks")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_>>()?;
        for day in &mut days {
            let mut tasks: Vec<(i64, i64)> = Vec::new();
            for piece in pieces.iter().filter(|p| p.day == day.date) {
                match tasks.iter_mut().find(|(id, _)| *id == piece.task) {
                    Some((_, millis)) => *millis += piece.millis,
                    None => tasks.push((piece.task, piece.millis)),
                }
            }
            tasks.sort_by_key(|&(_, millis)| -millis);
            day.seconds = tasks.iter().map(|(_, millis)| millis).sum::<i64>() / 1000;
            day.tasks = tasks
                .into_iter()
                .map(|(id, millis)| WaveTask {
                    title: titles.get(&id).cloned().unwrap_or_default(),
                    seconds: millis / 1000,
                })
                .collect();
        }
        let shown: HashSet<&str> = days.iter().map(|day| day.date.as_str()).collect();
        let longest = self
            .streaks(zone, hour)?
            .into_iter()
            .filter(|streak| shown.contains(streak.date.as_str()))
            .max_by_key(|streak| streak.seconds);
        Ok(Wave {
            longest,
            first: pieces.iter().map(|p| &p.day).min().cloned(),
            today,
            days,
        })
    }

    fn streaks(&self, zone: Zone, hour: u32) -> Result<Vec<Streak>> {
        let open = self.open_span();
        let mut statement = self.conn.prepare(&format!(
            "WITH {SPANS}
             SELECT started_at, until, rest, date(started_at / 1000, 'unixepoch', ?3, ?4)
             FROM spans WHERE until > started_at AND (rest OR task_id IS NOT NULL)
             ORDER BY started_at, id"
        ))?;
        let mut rows = statement.query(params![
            open.0,
            open.1,
            zone.to_local,
            format!("-{hour} hours")
        ])?;
        let mut streaks: Vec<Streak> = Vec::new();
        // 続いている間の、最後の終わり
        let mut last: Option<i64> = None;
        let mut millis = 0;
        while let Some(row) = rows.next()? {
            let (started, until): (i64, i64) = (row.get(0)?, row.get(1)?);
            if row.get(2)? {
                last = None;
                continue;
            }
            match (last, streaks.last_mut()) {
                (Some(end), Some(streak)) if started - end < STREAK_GAP => {
                    millis += until - started;
                    streak.seconds = millis / 1000;
                }
                _ => {
                    millis = until - started;
                    streaks.push(Streak {
                        date: row.get(3)?,
                        seconds: millis / 1000,
                    });
                }
            }
            last = Some(until);
        }
        Ok(streaks)
    }

    pub fn is_done(&self, task: i64) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT done_at IS NOT NULL FROM tasks WHERE id = ?1",
                [task],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const HOUR: i64 = 3_600_000;
    const MINUTE: i64 = 60_000;
    /// 2026-12-01 00:00 UTC
    const DAY_1: i64 = 1_796_083_200_000;

    /// 12 月 `day` 日の `hour` 時
    fn at(day: i64, hour: i64) -> i64 {
        DAY_1 + ((day - 1) * 24 + hour) * HOUR
    }

    fn time(millis: i64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(millis as u64)
    }

    /// 24 ページのうち `pages` ページの TODO に、「下書き」と、全体で進める「表紙」を付ける
    fn tracker(pages: i64) -> Tracker {
        let t = Tracker::in_memory().unwrap();
        add_task(&t, 1, pages);
        t
    }

    fn add_task(t: &Tracker, id: i64, pages: i64) {
        t.conn
            .execute_batch(&format!(
                "INSERT INTO tasks (id, title, position, created_at, pages) VALUES ({id}, 't{id}', 0, 0, {pages});
                 INSERT INTO steps (id, task_id, title, position, per_page)
                 VALUES ({id}0, {id}, '下書き', 0, 1), ({id}1, {id}, '表紙', 1, 0);"
            ))
            .unwrap();
    }

    fn work(t: &Tracker, step: i64, page: Option<i64>, from: i64, minutes: i64) {
        t.conn
            .execute(
                "INSERT INTO entries (task_id, step_id, page, started_at, ended_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![step / 10, step, page, from, from + minutes * MINUTE],
            )
            .unwrap();
    }

    fn finish(t: &Tracker, step: i64, page: i64) {
        t.conn
            .execute("INSERT INTO done_pages VALUES (?1, ?2, 0)", [step, page])
            .unwrap();
    }

    fn done(t: &Tracker, step: i64, page: i64, from: i64, minutes: i64) {
        work(t, step, Some(page), from, minutes);
        finish(t, step, page);
    }

    fn review(t: &Tracker, task: i64, now: i64) -> Review {
        t.review_in(UTC, task, 0, time(now)).unwrap().unwrap()
    }

    #[test]
    fn a_day_runs_until_its_hour() {
        let t = tracker(2);
        // 12/2 の 23 時から 12 時間。10 時で区切ると、9 時までは 12/2
        work(&t, 10, None, at(2, 23), 12 * 60);
        let days = |hour| -> Vec<_> {
            let pieces = t.pieces(UTC, hour).unwrap();
            pieces
                .iter()
                .map(|p| (p.day.clone(), p.millis / HOUR))
                .collect()
        };
        assert_eq!(
            days(10),
            [("2026-12-02".into(), 11), ("2026-12-03".into(), 1)]
        );
        assert_eq!(
            days(0),
            [("2026-12-02".into(), 1), ("2026-12-03".into(), 11)]
        );
        let now = time(at(3, 9));
        assert_eq!(t.today_in(UTC, 10, now).unwrap(), "2026-12-02");
        assert_eq!(t.day_start_in(UTC, 10, 0, now).unwrap(), at(2, 10));
        assert_eq!(t.day_start_in(UTC, 10, 1, now).unwrap(), at(1, 10));
        assert_eq!(t.day_start_in(UTC, 0, 0, now).unwrap(), at(3, 0));
    }

    #[test]
    fn estimates_from_the_first_finished_page() {
        let t = tracker(3);
        assert_eq!(review(&t, 1, at(2, 0)).remaining, None);
        done(&t, 10, 1, at(1, 0), 60);
        let r = review(&t, 1, at(2, 0));
        let remaining = r.steps[0].remaining.unwrap();
        assert_eq!(
            (remaining.low, remaining.mean, remaining.high),
            (5400, 7200, 9000)
        );
        assert_eq!((r.steps[0].done, r.steps[0].total), (1, 3));
        assert_eq!(r.steps[0].average, Some(3600));
        let usual = r.usual.as_ref().unwrap();
        assert_eq!((usual.step.as_str(), usual.seconds), ("下書き", 3600));
        // 表紙は、目安になる記録がない
        assert_eq!(r.unknown, ["表紙"]);
        assert_eq!(r.steps[1].remaining, None);
        assert_eq!(r.remaining, Some(remaining));
    }

    #[test]
    fn subtracts_the_time_already_spent() {
        let t = tracker(3);
        done(&t, 10, 1, at(1, 0), 60);
        work(&t, 10, Some(2), at(1, 2), 20);
        // 目安より長くかかっているページは、0 より小さくならない
        work(&t, 10, Some(3), at(1, 4), 100);
        let remaining = review(&t, 1, at(2, 0)).remaining.unwrap();
        assert_eq!(
            (remaining.low, remaining.mean, remaining.high),
            (1500, 2400, 3300)
        );
    }

    #[test]
    fn uses_past_tasks_with_the_same_step() {
        let t = tracker(2);
        done(&t, 10, 1, at(1, 0), 60);
        done(&t, 10, 2, at(1, 1), 60);
        work(&t, 11, None, at(1, 4), 120);
        t.conn
            .execute_batch("UPDATE steps SET done_at = 1 WHERE id = 11;")
            .unwrap();
        add_task(&t, 2, 4);
        let r = review(&t, 2, at(2, 0));
        assert_eq!(r.steps[0].remaining.unwrap().mean, 4 * 3600);
        assert_eq!(r.steps[1].remaining.unwrap().mean, 2 * 3600);
        assert!(r.unknown.is_empty());
        // 自分の記録がたまったら、そちらだけを使う
        for page in 1..=3 {
            done(&t, 20, page, at(2, page), 30);
        }
        assert_eq!(
            review(&t, 2, at(3, 0)).steps[0].remaining.unwrap().mean,
            1800
        );
    }

    fn finish_step(t: &Tracker, step: i64) {
        t.conn
            .execute("UPDATE steps SET done_at = 1 WHERE id = ?1", [step])
            .unwrap();
    }

    #[test]
    fn ignores_the_same_name_in_a_different_kind_of_work() {
        let t = tracker(1);
        let steps = |from: i64, task: i64, titles: &[&str]| {
            for (id, title) in (from..).zip(titles) {
                t.conn
                    .execute(
                        "INSERT INTO steps (id, task_id, title, position, per_page) VALUES (?1, ?2, ?3, 9, 0)",
                        params![id, task, title],
                    )
                    .unwrap();
            }
        };
        steps(12, 1, &["ペン入れ", "仕上げ"]);
        work(&t, 13, None, at(1, 0), 20);
        finish_step(&t, 13);
        t.conn
            .execute_batch(
                "INSERT INTO tasks (id, title, position, created_at) VALUES (2, 'イラスト', 0, 0), (3, 'マンガ', 0, 0);",
            )
            .unwrap();
        steps(20, 2, &["ラフ", "線画", "塗り", "仕上げ"]);
        steps(30, 3, &["プロット", "下書き", "ペン入れ", "仕上げ"]);
        let r = review(&t, 2, at(2, 0));
        assert_eq!(r.remaining, None);
        assert_eq!(r.unknown, ["ラフ", "線画", "塗り", "仕上げ"]);
        assert_eq!(review(&t, 3, at(2, 0)).remaining.unwrap().mean, 20 * 60);
    }

    #[test]
    fn whole_and_page_records_estimate_each_other() {
        // 4 ページを、全体でまとめて 2 時間
        let t = tracker(4);
        work(&t, 10, None, at(1, 0), 120);
        finish_step(&t, 10);
        assert_eq!(review(&t, 1, at(2, 0)).steps[0].average, Some(1800));
        // ページ数が変われば、見込みも変わる。もう全体でかけた分は引く
        add_task(&t, 2, 6);
        let left = |task| review(&t, task, at(3, 0)).steps[0].remaining.unwrap();
        let first = left(2);
        assert_eq!((first.low, first.mean, first.high), (8100, 10800, 13500));
        work(&t, 20, None, at(2, 0), 60);
        assert_eq!(left(2).mean, 10800 - 3600);
        // 全体で進める工程の記録も、ページごとの目安になり、その逆もできる
        t.conn
            .execute_batch("UPDATE steps SET per_page = 0 WHERE id = 10")
            .unwrap();
        assert_eq!(left(2).mean, 10800 - 3600);
        t.conn
            .execute_batch(
                "UPDATE steps SET per_page = 1 WHERE id = 10;
                 UPDATE steps SET per_page = 0 WHERE id = 20;",
            )
            .unwrap();
        assert_eq!(left(2).mean, 7200 - 3600);
    }

    #[test]
    fn adds_the_whole_time_to_each_page() {
        // 全体で 40 分のあと、2 ページだけ 20 分と 40 分
        let t = tracker(4);
        work(&t, 10, None, at(1, 0), 40);
        done(&t, 10, 1, at(1, 1), 20);
        done(&t, 10, 2, at(1, 2), 40);
        let step = review(&t, 1, at(2, 0)).steps.remove(0);
        assert_eq!(step.average, Some(40 * 60));
        // 残りの 2 ページには、全体の分はもうかけてある
        assert_eq!(step.remaining.unwrap().mean, 2 * 30 * 60);
        assert_eq!((step.shortest, step.longest), (Some(1200), Some(2400)));
        // 残りを個別に計らずに終えたら、合計をページ数で割ったもの
        finish_step(&t, 10);
        let step = review(&t, 1, at(2, 0)).steps.remove(0);
        assert_eq!(step.average, Some(25 * 60));
    }

    #[test]
    fn leaves_out_the_rushed_days() {
        let mut t = tracker(5);
        for page in 1..=2 {
            done(&t, 10, page, at(1, page), 60);
        }
        for page in 3..=4 {
            done(&t, 10, page, at(3, page), 20);
        }
        let mean = |t: &Tracker| review(t, 1, at(4, 0)).steps[0].remaining.unwrap().mean;
        assert_eq!(mean(&t), 2400);
        t.set_rushed_from(1, Some("2026-12-03")).unwrap();
        assert_eq!(mean(&t), 3600);
        // まとめの平均には、全部入れる
        assert_eq!(review(&t, 1, at(4, 0)).steps[0].average, Some(2400));
        // 急いだ記録しかなければ、それを使う
        t.set_rushed_from(1, Some("2026-12-01")).unwrap();
        assert_eq!(mean(&t), 2400);
        t.set_rushed_from(1, Some("でたらめ")).unwrap();
        assert_eq!(review(&t, 1, at(4, 0)).rushed_from, None);
    }

    #[test]
    fn compares_the_pace_with_the_deadline() {
        let mut t = tracker(5);
        done(&t, 10, 1, at(1, 0), 60);
        done(&t, 10, 2, at(2, 0), 180);
        let r = review(&t, 1, at(5, 0));
        // 12/1 から 12/4 までの 4 日で 4 時間
        assert_eq!((r.pace, r.available, r.days_left), (Some(3600), None, None));
        t.set_due(1, Some("2026-12-08")).unwrap();
        let r = review(&t, 1, at(5, 0));
        assert_eq!((r.days_left, r.available), (Some(3), Some(3 * 3600)));
        // 今日もう作業した分は引く
        work(&t, 10, Some(3), at(5, 0), 30);
        assert_eq!(review(&t, 1, at(5, 2)).available, Some(3 * 3600 - 1800));
        let late = review(&t, 1, at(10, 0));
        assert_eq!((late.days_left, late.available), (Some(-2), None));
    }

    #[test]
    fn exports_only_what_is_in_the_scope() {
        let t = tracker(2);
        add_task(&t, 2, 2);
        work(&t, 10, Some(1), at(1, 0), 60);
        work(&t, 11, None, at(1, 2), 30);
        work(&t, 20, Some(1), at(1, 3), 10);
        t.conn
            .execute_batch(
                "INSERT INTO entries (task_id, started_at, ended_at) VALUES (1, 0, 60000);
                 INSERT INTO entries (started_at, ended_at, rest) VALUES (60000, 120000, 1);",
            )
            .unwrap();
        let count = |scope| t.records_in(UTC, scope, 0).unwrap().len();
        assert_eq!(count(Scope::All), 5);
        assert_eq!(count(Scope::Task(1)), 3);
        assert_eq!(count(Scope::Step(11)), 1);
        let summary = |scope| -> Vec<_> {
            let reviews = t.reviews(scope, 0, time(at(2, 0))).unwrap();
            let steps = |r: Review| r.steps.into_iter().map(|s| s.id).collect::<Vec<_>>();
            reviews.into_iter().map(|r| (r.other, steps(r))).collect()
        };
        assert_eq!(summary(Scope::All), [(60, vec![10, 11]), (0, vec![20, 21])]);
        assert_eq!(summary(Scope::Task(1)), [(60, vec![10, 11])]);
        assert_eq!(summary(Scope::Step(11)), [(0, vec![11])]);
        assert_eq!(t.scope_names(Scope::All).unwrap(), [""; 0]);
        assert_eq!(t.scope_names(Scope::Task(2)).unwrap(), ["t2"]);
        assert_eq!(t.scope_names(Scope::Step(11)).unwrap(), ["t1", "表紙"]);
    }

    #[test]
    fn a_new_task_borrows_the_pace_of_the_others() {
        let mut t = tracker(1);
        done(&t, 10, 1, at(1, 0), 120);
        add_task(&t, 2, 3);
        t.set_due(2, Some("2026-12-04")).unwrap();
        let r = review(&t, 2, at(2, 0));
        assert_eq!((r.pace, r.available), (Some(7200), Some(2 * 7200)));
        // 自分の記録ができたら、そちらを使う
        work(&t, 20, Some(1), at(2, 1), 60);
        assert_eq!(review(&t, 2, at(3, 0)).pace, Some(3600));
    }

    #[test]
    fn finished_steps_leave_nothing() {
        let t = tracker(2);
        done(&t, 10, 1, at(1, 0), 60);
        t.conn
            .execute_batch("UPDATE steps SET done_at = 1;")
            .unwrap();
        let r = review(&t, 1, at(2, 0));
        assert_eq!(r.remaining, None);
        assert_eq!((r.steps[0].done, r.steps[1].done), (2, 1));
        assert_eq!(r.steps[1].remaining, Some(Range::default()));
        assert_eq!(r.days, ["2026-12-01"]);
        assert_eq!(t.reviews(Scope::All, 0, time(at(2, 0))).unwrap().len(), 1);
    }

    #[test]
    fn a_wave_has_every_day() {
        let t = tracker(5);
        add_task(&t, 2, 1);
        work(&t, 10, None, at(2, 1), 60);
        work(&t, 20, None, at(2, 2), 90);
        // 4 分空いても続いている。休憩をはさんだら切れる
        work(&t, 10, None, at(4, 0), 50);
        work(&t, 10, None, at(4, 0) + 54 * MINUTE, 60);
        t.conn
            .execute(
                "INSERT INTO entries (started_at, ended_at, rest) VALUES (?1, ?2, 1)",
                [at(4, 0) + 114 * MINUTE, at(4, 0) + 117 * MINUTE],
            )
            .unwrap();
        work(&t, 10, None, at(4, 0) + 117 * MINUTE, 90);
        let wave = t.wave_in(UTC, None, 3, 0, time(at(4, 10))).unwrap();
        let days: Vec<_> = wave
            .days
            .iter()
            .map(|d| (d.date.as_str(), d.seconds / 60))
            .collect();
        assert_eq!(
            days,
            [("2026-12-02", 150), ("2026-12-03", 0), ("2026-12-04", 200)]
        );
        assert_eq!(wave.days[0].tasks[0].title, "t2");
        let longest = wave.longest.unwrap();
        assert_eq!(
            (longest.date.as_str(), longest.seconds / 60),
            ("2026-12-02", 150)
        );
        assert_eq!(wave.first.as_deref(), Some("2026-12-02"));
        let before = t
            .wave_in(UTC, Some("2026-12-01"), 2, 0, time(at(4, 10)))
            .unwrap();
        assert_eq!(before.longest, None);
        assert_eq!(before.days[1].date, "2026-12-01");
    }
}
