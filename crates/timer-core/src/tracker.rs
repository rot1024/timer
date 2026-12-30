//! TODO と、それにかけた時間の記録（SQLite）。時刻は呼び出す側から渡す。
//!
//! 記録中の区間は、始めたときに書き込んで、[`WRITE_INTERVAL`] ごとに終わりの時刻を延ばす。
//! 途中でアプリが落ちても、それまでの時間は残る。

use std::path::Path;
use std::time::{Duration, SystemTime};

use rusqlite::{params, Connection, OptionalExtension, Result, Row};
use serde::Serialize;

/// 記録中の区間を書き込む間隔
const WRITE_INTERVAL: Duration = Duration::from_secs(30);

/// 前回の [`Tracker::sync`] からこれより空いたら、スリープしていたとみなして、その間を記録に入れない
pub(crate) const SLEEP_GAP: Duration = Duration::from_secs(60);

const CURRENT_TASK: &str = "current_task";
/// 選んでいる TODO に、今回の計測で最初に付いた区間の id。これより前の区間は、前の回のもの
const RUN_START: &str = "run_start";

/// 版を 1 つずつ上げる SQL。配ったあとは書き換えずに、後ろに足す
const MIGRATIONS: [&str; 2] = [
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
        }
    }
}

const TASK_COLUMNS: &str = "id, title, done_at, (
  SELECT COALESCE(SUM(ended_at - started_at), 0) FROM entries WHERE task_id = tasks.id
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
    /// 名前を付けていない時間がある
    pub unnamed: bool,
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
    entry: Option<Entry>,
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
    })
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
        Ok(Self {
            conn,
            current,
            entry: None,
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
                "INSERT INTO entries (task_id, started_at, ended_at, open) VALUES (?1, ?2, ?2, ?3)",
                params![self.current, millis(now), self.current.is_none()],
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
        self.store_current(task)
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
            "UPDATE entries SET task_id = NULL, open = 1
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
        let tx = self.conn.transaction()?;
        for (position, id) in ids.iter().enumerate() {
            tx.execute(
                "UPDATE tasks SET position = ?2 WHERE id = ?1",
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
                "SELECT {TASK_COLUMNS} FROM tasks WHERE {condition}"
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
}
