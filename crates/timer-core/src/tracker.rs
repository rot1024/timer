//! TODO と、それにかけた時間の記録（SQLite）。時刻は呼び出す側から渡す。
//!
//! 記録中の区間は、始めたときに書き込んで、[`WRITE_INTERVAL`] ごとに終わりの時刻を延ばす。
//! 途中でアプリが落ちても、それまでの時間は残る。

use std::path::Path;
use std::time::{Duration, SystemTime};

use rusqlite::{params, Connection, OptionalExtension, Result, Row};
use serde::Serialize;

pub mod review;

use review::Zone;

const MAX_PAGES: i64 = 999;

/// 記録中の区間を書き込む間隔
const WRITE_INTERVAL: Duration = Duration::from_secs(30);

/// 前回の [`Tracker::sync`] からこれより空いたら、スリープしていたとみなして、その間を記録に入れない
pub(crate) const SLEEP_GAP: Duration = Duration::from_secs(60);

const CURRENT_TASK: &str = "current_task";
/// 最初から入っているテンプレートを、もう入れたか
const TEMPLATES_ADDED: &str = "templates_added";
/// 選んでいる TODO に、今回の計測で最初に付いた区間の id。これより前の区間は、前の回のもの
const RUN_START: &str = "run_start";

/// 版を 1 つずつ上げる SQL。配ったあとは書き換えずに、後ろに足す
const MIGRATIONS: [&str; 6] = [
    "
CREATE TABLE tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  position INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  done_at INTEGER,
  deleted_at INTEGER
);
CREATE INDEX tasks_done ON tasks (done_at);
-- task_id が NULL の区間は、作業名を付けずに動かした時間。open が 1 の間は、あとから名前を付けられる
CREATE TABLE entries (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER REFERENCES tasks (id),
  started_at INTEGER NOT NULL,
  ended_at INTEGER NOT NULL,
  open INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX entries_task ON entries (task_id);
CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER);
",
    // 終わった理由（EndedBy）。NULL は、記録中か、途中で落ちたか、この列ができる前のもの
    "ALTER TABLE entries ADD COLUMN ended_by TEXT;",
    // rest が 1 の区間は休憩（task_id は NULL）
    "ALTER TABLE entries ADD COLUMN rest INTEGER NOT NULL DEFAULT 0;
     CREATE INDEX entries_ended ON entries (ended_at);",
    // 工程。tasks.step_id は、最後に選んだ工程。entries.step_id が NULL の区間は、工程を決めずに作業した時間
    "
CREATE TABLE steps (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER NOT NULL REFERENCES tasks (id),
  title TEXT NOT NULL,
  position INTEGER NOT NULL,
  done_at INTEGER,
  deleted_at INTEGER
);
CREATE INDEX steps_task ON steps (task_id);
ALTER TABLE tasks ADD COLUMN step_id INTEGER REFERENCES steps (id);
ALTER TABLE entries ADD COLUMN step_id INTEGER REFERENCES steps (id);
CREATE INDEX entries_step ON entries (step_id);
CREATE TABLE templates (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  deleted_at INTEGER
);
CREATE TABLE template_steps (
  template_id INTEGER NOT NULL REFERENCES templates (id),
  position INTEGER NOT NULL,
  title TEXT NOT NULL,
  PRIMARY KEY (template_id, position)
);
",
    // ページ。tasks.pages はページ数（NULL なら使わない）、steps.page は、その工程で最後に選んだページ。
    // steps.per_page が 0 の工程は、ページに分けずに全体で進める
    "
ALTER TABLE tasks ADD COLUMN pages INTEGER;
ALTER TABLE steps ADD COLUMN per_page INTEGER NOT NULL DEFAULT 1;
ALTER TABLE steps ADD COLUMN page INTEGER;
ALTER TABLE template_steps ADD COLUMN per_page INTEGER NOT NULL DEFAULT 1;
ALTER TABLE entries ADD COLUMN page INTEGER;
CREATE TABLE done_pages (
  step_id INTEGER NOT NULL REFERENCES steps (id),
  page INTEGER NOT NULL,
  done_at INTEGER NOT NULL,
  PRIMARY KEY (step_id, page)
);
UPDATE steps SET per_page = 0 WHERE title IN ('プロット', 'Plot', '表紙');
UPDATE template_steps SET per_page = 0 WHERE title IN ('プロット', 'Plot', '表紙');
",
    // 期限の日と、急ぎ始めた日（`YYYY-MM-DD`）
    "ALTER TABLE tasks ADD COLUMN due TEXT;
     ALTER TABLE tasks ADD COLUMN rushed_from TEXT;",
];

/// 記録の区間が終わった理由
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedBy {
    /// 時間切れ
    Finished,
    Paused,
    Reset,
    /// 別の TODO を始めた
    Switched,
    Done,
    Deleted,
    /// 作業を外した
    Released,
    /// アプリを終えた
    Closed,
    Slept,
    /// 無操作が続いた
    Idle,
    /// 休憩を始めた
    Break,
    /// 休憩をやめて、作業に戻った
    Resumed,
}

impl EndedBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Paused => "paused",
            Self::Reset => "reset",
            Self::Switched => "switched",
            Self::Done => "done",
            Self::Deleted => "deleted",
            Self::Released => "released",
            Self::Closed => "closed",
            Self::Slept => "slept",
            Self::Idle => "idle",
            Self::Break => "break",
            Self::Resumed => "resumed",
        }
    }
}

const TASK_COLUMNS: &str = "id, title, done_at, (
  SELECT COALESCE(SUM(ended_at - started_at), 0) FROM entries WHERE task_id = tasks.id
), (
  SELECT title FROM steps WHERE id = (SELECT id FROM next_steps WHERE task_id = tasks.id)
), (
  SELECT GROUP_CONCAT(done_at IS NOT NULL, '' ORDER BY position, id) FROM steps
  WHERE task_id = tasks.id AND deleted_at IS NULL
)";

/// 記録中の区間は、まだ書き込んでいない分も `until` に入れる。?1 と ?2 は [`Tracker::open_span`]
const SPANS: &str = "spans AS (
  SELECT *, CASE WHEN id = ?1 THEN MAX(ended_at, ?2) ELSE ended_at END AS until FROM entries
)";

/// 続きからやる工程。最後に選んだものか、終わっていない最初のもの
const NEXT_STEPS: &str = "WITH next_steps AS (
  SELECT tasks.id AS task_id, COALESCE((
    SELECT steps.id FROM steps
    WHERE steps.id = tasks.step_id AND steps.done_at IS NULL AND steps.deleted_at IS NULL
  ), (
    SELECT steps.id FROM steps
    WHERE steps.task_id = tasks.id AND steps.done_at IS NULL AND steps.deleted_at IS NULL
    ORDER BY steps.position, steps.id LIMIT 1
  )) AS id FROM tasks
)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: i64,
    pub title: String,
    /// 完了した時刻（UNIX 時間のミリ秒）
    pub done_at: Option<i64>,
    /// かけた時間の合計
    pub seconds: i64,
    /// 続きからやる工程の名前。全部終わっていたら None
    pub step: Option<String>,
    /// 並び順に、それぞれの工程が終わっているか。工程がなければ空
    pub steps: Vec<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub id: i64,
    pub title: String,
    pub done_at: Option<i64>,
    pub seconds: i64,
    /// ページごとに進めるか
    pub per_page: bool,
}

/// 作業したか、終わったページ。`page` が 0 なら、全体で進めた時間
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cell {
    pub step: i64,
    pub page: i64,
    pub seconds: i64,
    pub done: bool,
}

/// 工程の並びのひな形
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Template {
    pub id: i64,
    pub title: String,
    pub steps: Vec<String>,
}

/// 1 つの TODO の工程
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Steps {
    pub task: Task,
    pub steps: Vec<Step>,
    /// ページ数。ページを使っていなければ None
    pub pages: Option<i64>,
    pub cells: Vec<Cell>,
    pub templates: Vec<Template>,
}

/// ページに渡す一覧
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    /// 終わっていないもの（並び順）
    pub active: Vec<Task>,
    /// 最近完了したもの（新しい順）
    pub recent: Vec<Task>,
    /// それより前に完了したものの数
    pub older: i64,
    pub current: Option<Task>,
    /// 今の工程
    pub current_step: Option<Step>,
    /// 今のページ
    pub current_page: Option<i64>,
    /// 名前を付けていない時間がある
    pub unnamed: bool,
}

/// 書き出す範囲
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    Task(i64),
    Step(i64),
}

impl Scope {
    fn ids(self) -> (Option<i64>, Option<i64>) {
        match self {
            Self::All => (None, None),
            Self::Task(id) => (Some(id), None),
            Self::Step(id) => (None, Some(id)),
        }
    }
}

/// 書き出す 1 つの区間。時刻は、この PC の時間帯の `YYYY-MM-DD HH:MM:SS`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// 始まった日
    pub date: String,
    pub started: String,
    pub ended: String,
    pub millis: i64,
    pub rest: bool,
    pub task: Option<String>,
    pub step: Option<String>,
    pub page: Option<i64>,
    /// 終わった理由。記録中か、途中で落ちたなら None
    pub ended_by: Option<String>,
}

struct Entry {
    id: i64,
    started: SystemTime,
    last_seen: SystemTime,
    last_written: SystemTime,
}

pub struct Tracker {
    conn: Connection,
    current: Option<i64>,
    /// 記録する先の工程
    step: Option<i64>,
    /// 記録する先のページ
    page: Option<i64>,
    entry: Option<Entry>,
    /// これから始まる区間は休憩
    resting: bool,
    dirty: bool,
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn read_task(row: &Row) -> Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        done_at: row.get(2)?,
        seconds: row.get::<_, i64>(3)? / 1000,
        step: row.get(4)?,
        steps: row
            .get::<_, Option<String>>(5)?
            .map_or_else(Vec::new, |flags| flags.chars().map(|c| c == '1').collect()),
    })
}

fn insert_template<'a>(
    conn: &Connection,
    title: &str,
    steps: impl Iterator<Item = (&'a str, bool)>,
) -> Result<()> {
    conn.execute("INSERT INTO templates (title) VALUES (?1)", [title])?;
    let id = conn.last_insert_rowid();
    for (position, (step, per_page)) in steps.enumerate() {
        conn.execute(
            "INSERT INTO template_steps (template_id, position, title, per_page)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, position as i64, step, per_page],
        )?;
    }
    Ok(())
}

/// その工程で最後に選んだページ。終わっているか、ページごとの工程でなければ None
fn last_page(conn: &Connection, step: i64) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT page FROM steps JOIN tasks ON tasks.id = steps.task_id
         WHERE steps.id = ?1 AND per_page AND page <= pages AND NOT EXISTS (
           SELECT 1 FROM done_pages WHERE step_id = steps.id AND done_pages.page = steps.page
         )",
        [step],
        |row| row.get(0),
    )
    .optional()
}

fn next_step(conn: &Connection, task: i64) -> Result<Option<i64>> {
    conn.query_row(
        &format!("{NEXT_STEPS} SELECT id FROM next_steps WHERE task_id = ?1"),
        [task],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
}

impl Tracker {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::new(conn)
    }

    pub fn in_memory() -> Result<Self> {
        Self::new(Connection::open_in_memory()?)
    }

    fn new(mut conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(1))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let version: usize = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        // 新しい版が作ったファイルは、壊さないように触らない
        let Some(migrations) = MIGRATIONS.get(version..) else {
            return Err(rusqlite::Error::InvalidQuery);
        };
        if !migrations.is_empty() {
            let tx = conn.transaction()?;
            for sql in migrations {
                tx.execute_batch(sql)?;
            }
            tx.pragma_update(None, "user_version", MIGRATIONS.len())?;
            tx.commit()?;
        }
        conn.execute(
            "INSERT OR IGNORE INTO meta (key, value)
             VALUES (?1, (SELECT COALESCE(MAX(id), 0) + 1 FROM entries))",
            [RUN_START],
        )?;
        let current = conn
            .query_row(
                "SELECT tasks.id FROM meta JOIN tasks ON tasks.id = meta.value
                 WHERE meta.key = ?1 AND done_at IS NULL AND deleted_at IS NULL",
                [CURRENT_TASK],
                |row| row.get(0),
            )
            .optional()?;
        let step = match current {
            Some(task) => next_step(&conn, task)?,
            None => None,
        };
        Ok(Self {
            page: match step {
                Some(step) => last_page(&conn, step)?,
                None => None,
            },
            conn,
            current,
            step,
            entry: None,
            resting: false,
            dirty: true,
        })
    }

    pub fn current(&self) -> Option<i64> {
        self.current
    }

    /// 前に呼んでから一覧が変わったか
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// タイマーの状態に記録を合わせる。動いていれば `stop` は None、止まっていれば、その理由
    pub fn sync(&mut self, stop: Option<EndedBy>, now: SystemTime) -> Result<()> {
        if let Some(entry) = &mut self.entry {
            let gap = now.duration_since(entry.last_seen).unwrap_or_default();
            let ended_by = if gap > SLEEP_GAP {
                Some(EndedBy::Slept)
            } else {
                entry.last_seen = now;
                stop
            };
            let unsaved = entry
                .last_seen
                .duration_since(entry.last_written)
                .unwrap_or_default();
            if ended_by.is_some() || unsaved >= WRITE_INTERVAL {
                self.conn.execute(
                    "UPDATE entries SET ended_at = MAX(started_at, ?2), ended_by = ?3 WHERE id = ?1",
                    params![
                        entry.id,
                        millis(entry.last_seen),
                        ended_by.map(EndedBy::as_str)
                    ],
                )?;
                entry.last_written = entry.last_seen;
                self.dirty = true;
            }
            if ended_by.is_some() {
                self.entry = None;
            }
        }
        if stop.is_none() && self.entry.is_none() {
            self.conn.execute(
                "INSERT INTO entries (task_id, started_at, ended_at, open, rest, step_id, page)
                 VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6)",
                params![
                    self.current.filter(|_| !self.resting),
                    millis(now),
                    self.current.is_none() && !self.resting,
                    self.resting,
                    self.step.filter(|_| !self.resting),
                    self.page.filter(|_| !self.resting)
                ],
            )?;
            self.entry = Some(Entry {
                id: self.conn.last_insert_rowid(),
                started: now,
                last_seen: now,
                last_written: now,
            });
            self.dirty = true;
        }
        Ok(())
    }

    /// 記録中の区間を終わらせて、ここからを休憩にする（作業に戻す）
    pub fn set_resting(&mut self, resting: bool, ended_by: EndedBy, now: SystemTime) -> Result<()> {
        self.resting = resting;
        self.sync(Some(ended_by), now)
    }

    /// `since`（UNIX 時間のミリ秒）からの、作業した時間（秒）。名前のない時間と休憩は入れない
    pub fn worked_since(&self, since: i64) -> Result<i64> {
        self.conn.query_row(
            "SELECT COALESCE(SUM(ended_at - MAX(started_at, ?1)), 0) / 1000 FROM entries
             WHERE ended_at > ?1 AND task_id IS NOT NULL",
            [since],
            |row| row.get(0),
        )
    }

    /// 記録中の区間が始まった時刻
    pub fn started(&self) -> Option<SystemTime> {
        self.entry.as_ref().map(|entry| entry.started)
    }

    /// 記録中の区間を、過去の時刻で終わらせる。終わらせた区間の id を返す
    pub fn stop_at(&mut self, at: SystemTime, ended_by: EndedBy) -> Result<Option<i64>> {
        let Some(entry) = self.entry.take() else {
            return Ok(None);
        };
        self.dirty = true;
        self.conn.execute(
            "UPDATE entries SET ended_at = MAX(started_at, ?2), ended_by = ?3 WHERE id = ?1",
            params![entry.id, millis(at), ended_by.as_str()],
        )?;
        Ok(Some(entry.id))
    }

    /// 離席として除いた時間を、その前の区間に含める
    pub fn include_until(&mut self, entry: i64, until: SystemTime) -> Result<()> {
        self.conn.execute(
            "UPDATE entries SET ended_at = MAX(ended_at, ?2), ended_by = 'included' WHERE id = ?1",
            params![entry, millis(until)],
        )?;
        self.dirty = true;
        Ok(())
    }

    /// 記録する先を変える。動いている区間は、ここで区切る（続きは次の [`Self::sync`] で始まる）
    pub fn set_current(
        &mut self,
        task: Option<i64>,
        ended_by: EndedBy,
        now: SystemTime,
    ) -> Result<()> {
        self.sync(Some(ended_by), now)?;
        self.close_unnamed()?;
        self.begin_run()?;
        self.store_current(task)?;
        self.pick_step()
    }

    pub fn current_step(&self) -> Option<i64> {
        self.step
    }

    /// 工程が決まっていなければ、続きからやる工程にする
    pub fn pick_step(&mut self) -> Result<()> {
        if let (Some(task), None) = (self.current, self.step) {
            self.step = next_step(&self.conn, task)?;
            self.page = match self.step {
                Some(step) => last_page(&self.conn, step)?,
                None => None,
            };
            self.dirty = true;
        }
        Ok(())
    }

    /// 工程を選ぶ。その TODO を選んでいなければ、TODO も選ぶ
    pub fn set_step(&mut self, step: i64, ended_by: EndedBy, now: SystemTime) -> Result<()> {
        let task: i64 =
            self.conn
                .query_row("SELECT task_id FROM steps WHERE id = ?1", [step], |row| {
                    row.get(0)
                })?;
        // 終わった工程をまた始めたら、終わっていないことにする
        self.conn
            .execute("UPDATE steps SET done_at = NULL WHERE id = ?1", [step])?;
        self.conn.execute(
            "UPDATE tasks SET step_id = ?2 WHERE id = ?1",
            params![task, step],
        )?;
        if self.current == Some(task) {
            self.sync(Some(ended_by), now)?;
        } else {
            self.set_current(Some(task), ended_by, now)?;
        }
        self.step = Some(step);
        self.page = last_page(&self.conn, step)?;
        self.dirty = true;
        Ok(())
    }

    pub fn current_page(&self) -> Option<i64> {
        self.page
    }

    /// 工程とページを選ぶ。終わったページをまた始めたら、終わっていないことにする。
    /// None なら、ページを決めずに全体で進める
    pub fn set_page(
        &mut self,
        step: i64,
        page: Option<i64>,
        ended_by: EndedBy,
        now: SystemTime,
    ) -> Result<()> {
        if let Some(page) = page {
            self.set_page_done(step, page, false, now)?;
        }
        self.conn
            .execute("UPDATE steps SET page = ?2 WHERE id = ?1", (step, page))?;
        self.set_step(step, ended_by, now)
    }

    /// 選んでいるページを終えたら、続きは、ページを決めない時間になる
    pub fn set_page_done(
        &mut self,
        step: i64,
        page: i64,
        done: bool,
        now: SystemTime,
    ) -> Result<()> {
        if done {
            self.conn.execute(
                "INSERT OR IGNORE INTO done_pages (step_id, page, done_at) VALUES (?1, ?2, ?3)",
                params![step, page, millis(now)],
            )?;
            self.conn.execute(
                "UPDATE steps SET page = NULL WHERE id = ?1 AND page = ?2",
                (step, page),
            )?;
            if (self.step, self.page) == (Some(step), Some(page)) {
                self.sync(Some(EndedBy::Done), now)?;
                self.page = None;
            }
        } else {
            // 工程ごと終わっていたら、ほかのページは終わったままにして、工程を開け直す
            let tx = self.conn.transaction()?;
            tx.execute(
                "WITH RECURSIVE numbers (page) AS (
                   SELECT 1 UNION ALL SELECT page + 1 FROM numbers
                   WHERE page < (SELECT pages FROM tasks JOIN steps ON steps.task_id = tasks.id
                                 WHERE steps.id = ?1)
                 )
                 INSERT OR IGNORE INTO done_pages (step_id, page, done_at)
                 SELECT steps.id, numbers.page, done_at FROM steps, numbers
                 WHERE steps.id = ?1 AND done_at IS NOT NULL",
                [step],
            )?;
            tx.execute("UPDATE steps SET done_at = NULL WHERE id = ?1", [step])?;
            tx.execute(
                "DELETE FROM done_pages WHERE step_id = ?1 AND page = ?2",
                (step, page),
            )?;
            tx.commit()?;
        }
        self.dirty = true;
        Ok(())
    }

    /// ページ数を変える。減らしても、はみ出したページの記録は残る
    pub fn set_pages(&mut self, task: i64, pages: Option<i64>, now: SystemTime) -> Result<()> {
        let pages = pages
            .filter(|&pages| pages > 0)
            .map(|pages| pages.min(MAX_PAGES));
        self.conn
            .execute("UPDATE tasks SET pages = ?2 WHERE id = ?1", (task, pages))?;
        self.recheck_page(now)
    }

    /// ページごとに進めるか、全体で進めるか
    pub fn toggle_per_page(&mut self, step: i64, now: SystemTime) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET per_page = NOT per_page WHERE id = ?1",
            [step],
        )?;
        self.recheck_page(now)
    }

    /// 選んでいるページがなくなっていたら、外す
    fn recheck_page(&mut self, now: SystemTime) -> Result<()> {
        self.dirty = true;
        if let (Some(step), Some(_)) = (self.step, self.page) {
            if last_page(&self.conn, step)?.is_none() {
                let recording = self.entry.is_some();
                self.sync(Some(EndedBy::Switched), now)?;
                self.page = None;
                if recording {
                    self.sync(None, now)?;
                }
            }
        }
        Ok(())
    }

    /// 工程がページごとに進めるものか。その TODO がページを使っていなければ None
    pub fn per_page(&self, step: i64) -> Result<Option<bool>> {
        self.conn
            .query_row(
                "SELECT per_page FROM steps JOIN tasks ON tasks.id = task_id
                 WHERE steps.id = ?1 AND pages IS NOT NULL",
                [step],
                |row| row.get(0),
            )
            .optional()
    }

    fn cells(&self, task: i64) -> Result<Vec<Cell>> {
        self.conn
            .prepare_cached(
                "SELECT step_id, page, SUM(time) / 1000, MAX(done) FROM (
                   SELECT step_id, COALESCE(page, 0) AS page, ended_at - started_at AS time, 0 AS done FROM entries
                   WHERE task_id = ?1 AND step_id IS NOT NULL
                   UNION ALL
                   SELECT step_id, done_pages.page, 0, 1 FROM done_pages
                   JOIN steps ON steps.id = step_id WHERE task_id = ?1
                 ) GROUP BY step_id, page",
            )?
            .query_map([task], |row| {
                Ok(Cell {
                    step: row.get(0)?,
                    page: row.get(1)?,
                    seconds: row.get(2)?,
                    done: row.get(3)?,
                })
            })?
            .collect()
    }

    pub fn add_step(&mut self, task: i64, title: &str) -> Result<()> {
        let title = title.trim();
        if !title.is_empty() {
            self.conn.execute(
                "INSERT INTO steps (task_id, title, position) VALUES (
                   ?1, ?2, (SELECT COALESCE(MAX(position), 0) + 1 FROM steps WHERE task_id = ?1)
                 )",
                params![task, title],
            )?;
            self.dirty = true;
        }
        Ok(())
    }

    pub fn rename_step(&mut self, id: i64, title: &str) -> Result<()> {
        let title = title.trim();
        if !title.is_empty() {
            self.conn
                .execute("UPDATE steps SET title = ?2 WHERE id = ?1", (id, title))?;
            self.dirty = true;
        }
        Ok(())
    }

    pub fn reorder_steps(&mut self, ids: &[i64]) -> Result<()> {
        self.store_order("steps", ids)
    }

    pub fn set_step_done(&mut self, id: i64, done: bool, now: SystemTime) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET done_at = ?2 WHERE id = ?1",
            params![id, done.then(|| millis(now))],
        )?;
        self.dirty = true;
        self.leave_step(id, done)
    }

    /// 消した工程の時間は、TODO の時間としては残る
    pub fn set_step_deleted(&mut self, id: i64, deleted: bool, now: SystemTime) -> Result<()> {
        self.conn.execute(
            "UPDATE steps SET deleted_at = ?2 WHERE id = ?1",
            params![id, deleted.then(|| millis(now))],
        )?;
        self.dirty = true;
        self.leave_step(id, deleted)
    }

    /// 続きからやるはずだった工程が終わったら、その次の工程に進める。後ろに残っていなければ、最初に戻って探す
    fn leave_step(&mut self, id: i64, left: bool) -> Result<()> {
        if !left {
            return Ok(());
        }
        self.conn.execute(
            "UPDATE tasks SET step_id = (
               SELECT s.id FROM steps s JOIN steps old ON old.id = ?1
               WHERE s.task_id = old.task_id AND s.done_at IS NULL AND s.deleted_at IS NULL
               ORDER BY (s.position, s.id) < (old.position, old.id), s.position, s.id LIMIT 1
             ) WHERE step_id = ?1",
            [id],
        )?;
        if self.step == Some(id) {
            self.step = None;
            self.page = None;
            self.pick_step()?;
        }
        Ok(())
    }

    /// テンプレートの工程を、後ろに足す
    pub fn apply_template(&mut self, task: i64, template: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO steps (task_id, title, position, per_page)
             SELECT ?1, title, position + (
               SELECT COALESCE(MAX(position), 0) + 1 FROM steps WHERE task_id = ?1
             ), per_page FROM template_steps WHERE template_id = ?2 ORDER BY position",
            params![task, template],
        )?;
        self.dirty = true;
        Ok(())
    }

    /// TODO の工程の並びを、テンプレートにする。同じ名前のものがあれば、置き換える
    pub fn save_template(&mut self, task: i64, title: &str, now: SystemTime) -> Result<()> {
        let title = title.trim();
        let steps = self.steps_of(task)?;
        if title.is_empty() || steps.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE templates SET deleted_at = ?2 WHERE title = ?1 AND deleted_at IS NULL",
            params![title, millis(now)],
        )?;
        insert_template(
            &tx,
            title,
            steps.iter().map(|s| (s.title.as_str(), s.per_page)),
        )?;
        tx.commit()?;
        self.dirty = true;
        Ok(())
    }

    pub fn set_template_deleted(&mut self, id: i64, deleted: bool, now: SystemTime) -> Result<()> {
        self.conn.execute(
            "UPDATE templates SET deleted_at = ?2 WHERE id = ?1",
            params![id, deleted.then(|| millis(now))],
        )?;
        self.dirty = true;
        Ok(())
    }

    /// 最初から入れておくテンプレート。一度入れたら、消されても入れ直さない
    pub fn add_default_templates(&mut self, templates: &[(&str, &[(&str, bool)])]) -> Result<()> {
        let tx = self.conn.transaction()?;
        let added = tx.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, 1)",
            [TEMPLATES_ADDED],
        )?;
        if added > 0 {
            for (title, steps) in templates {
                insert_template(&tx, title, steps.iter().copied())?;
            }
        }
        tx.commit()
    }

    fn templates(&self) -> Result<Vec<Template>> {
        let mut steps = self.conn.prepare_cached(
            "SELECT title FROM template_steps WHERE template_id = ?1 ORDER BY position",
        )?;
        self.conn
            .prepare_cached("SELECT id, title FROM templates WHERE deleted_at IS NULL ORDER BY id")?
            .query_map([], |row| {
                let id = row.get(0)?;
                Ok(Template {
                    id,
                    title: row.get(1)?,
                    steps: steps
                        .query_map([id], |row| row.get(0))?
                        .collect::<Result<_>>()?,
                })
            })?
            .collect()
    }

    fn read_steps(&self, condition: &str, id: i64) -> Result<Vec<Step>> {
        self.conn
            .prepare_cached(&format!(
                "SELECT id, title, done_at, (
                   SELECT COALESCE(SUM(ended_at - started_at), 0) FROM entries
                   WHERE step_id = steps.id
                 ), per_page FROM steps WHERE {condition} AND deleted_at IS NULL ORDER BY position, id"
            ))?
            .query_map([id], |row| {
                Ok(Step {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    done_at: row.get(2)?,
                    seconds: row.get::<_, i64>(3)? / 1000,
                    per_page: row.get(4)?,
                })
            })?
            .collect()
    }

    fn steps_of(&self, task: i64) -> Result<Vec<Step>> {
        self.read_steps("task_id = ?1", task)
    }

    /// 消した TODO なら None
    pub fn steps(&self, task: i64) -> Result<Option<Steps>> {
        let task = self.tasks("id = ?1 AND deleted_at IS NULL", [task])?;
        let Some(task) = task.into_iter().next() else {
            return Ok(None);
        };
        Ok(Some(Steps {
            steps: self.steps_of(task.id)?,
            pages: self.conn.query_row(
                "SELECT pages FROM tasks WHERE id = ?1",
                [task.id],
                |row| row.get(0),
            )?,
            cells: self.cells(task.id)?,
            templates: self.templates()?,
            task,
        }))
    }

    /// ここからを、今回の計測とする
    pub fn begin_run(&mut self) -> Result<()> {
        self.conn.execute(
            "UPDATE meta SET value = (SELECT COALESCE(MAX(id), 0) + 1 FROM entries) WHERE key = ?1",
            [RUN_START],
        )?;
        Ok(())
    }

    /// 選んでいる TODO を外す。`keep_time` でなければ、今回の計測の時間も外して、名前のない時間に戻す
    pub fn release(&mut self, keep_time: bool, now: SystemTime) -> Result<()> {
        let Some(id) = self.current else {
            return Ok(());
        };
        if keep_time {
            return self.set_current(None, EndedBy::Released, now);
        }
        self.sync(Some(EndedBy::Released), now)?;
        self.conn.execute(
            "UPDATE entries SET task_id = NULL, step_id = NULL, page = NULL, open = 1
             WHERE task_id = ?1 AND id >= (SELECT value FROM meta WHERE key = ?2)",
            params![id, RUN_START],
        )?;
        self.store_current(None)
    }

    fn store_current(&mut self, task: Option<i64>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![CURRENT_TASK, task],
        )?;
        self.current = task;
        self.step = None;
        self.page = None;
        self.dirty = true;
        Ok(())
    }

    /// 名前を付けていない時間に、もう名前を付けられないようにする
    pub fn close_unnamed(&mut self) -> Result<()> {
        self.conn
            .execute("UPDATE entries SET open = 0 WHERE open = 1", [])?;
        self.dirty = true;
        Ok(())
    }

    /// 名前を付けずに動かした時間に、名前を付ける。同じ名前の終わっていない TODO があれば、それに足す
    pub fn name_unnamed(&mut self, title: &str, now: SystemTime) -> Result<()> {
        let title = title.trim();
        if title.is_empty() || self.current.is_some() {
            return Ok(());
        }
        let existing = self
            .conn
            .query_row(
                "SELECT id FROM tasks WHERE title = ?1 AND done_at IS NULL AND deleted_at IS NULL
                 ORDER BY position, id LIMIT 1",
                [title],
                |row| row.get(0),
            )
            .optional()?;
        let id = match existing {
            Some(id) => id,
            None => self.insert(title, now)?,
        };
        self.conn.execute(
            "UPDATE meta SET value = COALESCE((SELECT MIN(id) FROM entries WHERE open = 1), value)
             WHERE key = ?1",
            [RUN_START],
        )?;
        self.conn.execute(
            "UPDATE entries SET task_id = ?1, open = 0 WHERE open = 1",
            [id],
        )?;
        self.store_current(Some(id))
    }

    /// 一番下に足す
    pub fn add(&mut self, title: &str, now: SystemTime) -> Result<()> {
        let title = title.trim();
        if !title.is_empty() {
            self.insert(title, now)?;
        }
        Ok(())
    }

    fn insert(&mut self, title: &str, now: SystemTime) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO tasks (title, position, created_at)
             VALUES (?1, (SELECT COALESCE(MAX(position), 0) + 1 FROM tasks), ?2)",
            params![title, millis(now)],
        )?;
        self.dirty = true;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename(&mut self, id: i64, title: &str) -> Result<()> {
        let title = title.trim();
        if !title.is_empty() {
            self.conn
                .execute("UPDATE tasks SET title = ?2 WHERE id = ?1", (id, title))?;
            self.dirty = true;
        }
        Ok(())
    }

    /// 完了にする。未完了に戻したものは、一番上に置く
    pub fn set_done(&mut self, id: i64, done: bool, now: SystemTime) -> Result<()> {
        if done {
            self.conn.execute(
                "UPDATE tasks SET done_at = ?2 WHERE id = ?1 AND done_at IS NULL",
                params![id, millis(now)],
            )?;
        } else {
            self.conn.execute(
                "UPDATE tasks SET done_at = NULL,
                   position = (SELECT MIN(position) - 1 FROM tasks)
                 WHERE id = ?1 AND done_at IS NOT NULL",
                [id],
            )?;
        }
        self.dirty = true;
        Ok(())
    }

    /// 一覧から消す。かけた時間の記録は残す
    pub fn set_deleted(&mut self, id: i64, deleted: bool, now: SystemTime) -> Result<()> {
        self.conn.execute(
            "UPDATE tasks SET deleted_at = ?2 WHERE id = ?1",
            params![id, deleted.then(|| millis(now))],
        )?;
        self.dirty = true;
        Ok(())
    }

    /// 渡した順に並べる
    pub fn reorder(&mut self, ids: &[i64]) -> Result<()> {
        self.store_order("tasks", ids)
    }

    fn store_order(&mut self, table: &str, ids: &[i64]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (position, id) in ids.iter().enumerate() {
            tx.execute(
                &format!("UPDATE {table} SET position = ?2 WHERE id = ?1"),
                params![id, position as i64],
            )?;
        }
        tx.commit()?;
        self.dirty = true;
        Ok(())
    }

    /// `recent_since`（UNIX 時間のミリ秒）より前に完了したものは、数だけ返す
    pub fn board(&self, recent_since: i64) -> Result<Board> {
        let current = match self.current {
            Some(id) => self.tasks("id = ?1", [id])?.into_iter().next(),
            None => None,
        };
        Ok(Board {
            active: self.tasks(
                "done_at IS NULL AND deleted_at IS NULL ORDER BY position, id",
                [],
            )?,
            recent: self.tasks(
                "done_at >= ?1 AND deleted_at IS NULL ORDER BY done_at DESC, id DESC",
                [recent_since],
            )?,
            older: self.conn.query_row(
                "SELECT COUNT(*) FROM tasks WHERE done_at < ?1 AND deleted_at IS NULL",
                [recent_since],
                |row| row.get(0),
            )?,
            current,
            current_step: match self.step {
                Some(id) => self.read_steps("id = ?1", id)?.into_iter().next(),
                None => None,
            },
            current_page: self.page,
            unnamed: self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM entries WHERE open = 1)",
                [],
                |row| row.get(0),
            )?,
        })
    }

    /// `before` より前に完了したもの（新しい順）
    pub fn done_before(&self, before: i64, limit: i64) -> Result<Vec<Task>> {
        self.tasks(
            "done_at < ?1 AND deleted_at IS NULL ORDER BY done_at DESC, id DESC LIMIT ?2",
            [before, limit],
        )
    }

    /// 全部の区間を、古い順に。削除した TODO や工程の時間も入る
    /// 日付は、`hour` 時を 1 日の始まりとして数える
    pub fn records(&self, scope: Scope, hour: u32) -> Result<Vec<Record>> {
        self.records_in(review::LOCAL, scope, hour)
    }

    /// 範囲の名前。TODO、工程の順
    pub fn scope_names(&self, scope: Scope) -> Result<Vec<String>> {
        let (task, step) = scope.ids();
        self.conn
            .prepare(
                "SELECT title FROM tasks
                 WHERE id = COALESCE(?1, (SELECT task_id FROM steps WHERE id = ?2))
                 UNION ALL SELECT title FROM steps WHERE id = ?2",
            )?
            .query_map([task, step], |row| row.get(0))?
            .collect()
    }

    /// 記録中の区間の id と、記録した最後の時刻
    fn open_span(&self) -> (Option<i64>, Option<i64>) {
        let open = self.entry.as_ref();
        (open.map(|e| e.id), open.map(|e| millis(e.last_seen)))
    }

    fn records_in(&self, zone: Zone, scope: Scope, hour: u32) -> Result<Vec<Record>> {
        let (task, step) = scope.ids();
        let open = self.open_span();
        let mut statement = self.conn.prepare(&format!(
            "WITH {SPANS}
             SELECT date(started_at / 1000, 'unixepoch', ?3, ?4),
               datetime(started_at / 1000, 'unixepoch', ?3),
               datetime(until / 1000, 'unixepoch', ?3),
               until - started_at, rest, tasks.title, steps.title, spans.page, ended_by
             FROM spans
             LEFT JOIN tasks ON tasks.id = spans.task_id
             LEFT JOIN steps ON steps.id = spans.step_id
             WHERE until > started_at AND (?5 IS NULL OR spans.task_id = ?5)
               AND (?6 IS NULL OR spans.step_id = ?6)
             ORDER BY started_at, spans.id"
        ))?;
        let rows = statement.query_map(
            params![
                open.0,
                open.1,
                zone.to_local,
                format!("-{hour} hours"),
                task,
                step
            ],
            |row| {
                Ok(Record {
                    date: row.get(0)?,
                    started: row.get(1)?,
                    ended: row.get(2)?,
                    millis: row.get(3)?,
                    rest: row.get(4)?,
                    task: row.get(5)?,
                    step: row.get(6)?,
                    page: row.get(7)?,
                    ended_by: row.get(8)?,
                })
            },
        )?;
        rows.collect()
    }

    #[cfg(test)]
    pub(crate) fn utc_records(&self) -> Vec<Record> {
        self.records_in(review::UTC, Scope::All, 0).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn rests(&self) -> Vec<i64> {
        self.conn
            .prepare("SELECT (ended_at - started_at) / 1000 FROM entries WHERE rest = 1")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_>>()
            .unwrap()
    }

    /// 全部の区間の、終わった理由
    #[cfg(test)]
    pub(crate) fn ended_by(&self) -> Vec<Option<String>> {
        self.conn
            .prepare("SELECT ended_by FROM entries ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_>>()
            .unwrap()
    }

    fn tasks(&self, condition: &str, params: impl rusqlite::Params) -> Result<Vec<Task>> {
        self.conn
            .prepare_cached(&format!(
                "{NEXT_STEPS} SELECT {TASK_COLUMNS} FROM tasks WHERE {condition}"
            ))?
            .query_map(params, read_task)?
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_a_version_1_file() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch(
            "INSERT INTO tasks (title, position, created_at) VALUES ('a', 0, 0);
             INSERT INTO entries (task_id, started_at, ended_at) VALUES (1, 0, 5000);
             INSERT INTO meta VALUES ('current_task', 1);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        let tracker = Tracker::new(conn).unwrap();
        let board = tracker.board(0).unwrap();
        assert_eq!(board.active[0].seconds, 5);
        assert_eq!(board.current.unwrap().title, "a");
        assert_eq!(tracker.ended_by(), [None]);

        // もう一度開いても、そのまま使える
        let tracker = Tracker::new(tracker.conn).unwrap();
        assert_eq!(tracker.board(0).unwrap().active.len(), 1);
    }

    #[test]
    fn refuses_a_newer_file() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        assert!(Tracker::new(conn).is_err());
    }

    #[test]
    fn default_templates_are_added_once() {
        let mut t = Tracker::in_memory().unwrap();
        let defaults: &[(&str, &[(&str, bool)])] = &[("絵", &[("ラフ", false), ("塗り", true)])];
        t.add_default_templates(defaults).unwrap();
        t.add("a", SystemTime::now()).unwrap();
        let templates = |t: &Tracker| t.steps(1).unwrap().unwrap().templates;
        let id = templates(&t)[0].id;
        t.set_template_deleted(id, true, SystemTime::now()).unwrap();
        t.add_default_templates(defaults).unwrap();
        assert!(templates(&t).is_empty());
        t.set_template_deleted(id, false, SystemTime::now())
            .unwrap();
        assert_eq!(templates(&t)[0].steps, ["ラフ", "塗り"]);

        // 足してから保存すると、同じ名前のものは置き換わる
        t.apply_template(1, id).unwrap();
        let steps = t.steps(1).unwrap().unwrap().steps;
        assert!(!steps[0].per_page && steps[1].per_page);
        t.add_step(1, "表紙").unwrap();
        t.save_template(1, "絵", SystemTime::now()).unwrap();
        assert_eq!(templates(&t).len(), 1);
        assert_eq!(templates(&t)[0].steps, ["ラフ", "塗り", "表紙"]);
    }
}
