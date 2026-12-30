// 表示の言語は、OS が日本語なら日本語、それ以外なら英語にする

const ja = {
  start: "開始",
  resume: "再開",
  pause: "一時停止",
  reset: "リセット",
  timeUp: "時間です",
  ok: "OK",
  minutesLeft: (minutes: number) => `あと${minutes}分`,
  chooseTask: "作業を選ぶ",
  nameWork: "作業名をつける",
  taskName: "作業名",
  release: "作業を外す",
  away: (duration: string) => `離席 ${duration}`,
  minutes: (minutes: number) =>
    minutes < 60 ? `${minutes}分` : `${Math.floor(minutes / 60)}時間${minutes % 60}分`,
  includeAway: "作業に含める",
  dismissAway: "除いたままにする",
  newTask: "思いついたことを書く",
  done: "完了",
  undone: "未完了に戻す",
  openList: "一覧を開く",
  closeList: "一覧を閉じる",
  older: (count: number) => `以前の完了 ${count}件`,
  more: "もっと見る",
  deleted: "削除しました",
  undo: "元に戻す",
  recordFailed: "作業の記録を保存できません",
};

const en: typeof ja = {
  start: "Start",
  resume: "Resume",
  pause: "Pause",
  reset: "Reset",
  timeUp: "Time's up",
  ok: "OK",
  minutesLeft: (minutes: number) => `${minutes} min left`,
  chooseTask: "Choose a task",
  nameWork: "Name this work",
  taskName: "Task name",
  release: "Unlink task",
  away: (duration: string) => `Away ${duration}`,
  minutes: (minutes: number) =>
    minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h ${minutes % 60} min`,
  includeAway: "Include",
  dismissAway: "Leave out",
  newTask: "What's on your mind?",
  done: "Done",
  undone: "Mark as not done",
  openList: "Open list",
  closeList: "Close list",
  older: (count: number) => `Older done (${count})`,
  more: "Show more",
  deleted: "Deleted",
  undo: "Undo",
  recordFailed: "Can't save your work records",
};

export const text = navigator.language.toLowerCase().startsWith("ja") ? ja : en;
export const lang = text === ja ? "ja" : "en";
