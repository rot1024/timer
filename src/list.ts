// 作業名の行と、TODO の一覧
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { lang, text } from "./i18n";
import { dropIndex, formatSpent, heat, moved, recentSince } from "./order";

type Task = { id: number; title: string; doneAt: number | null; seconds: number };
type Board = {
  active: Task[];
  recent: Task[];
  older: number;
  current: Task | null;
  unnamed: boolean;
  failed: boolean;
  listOpen: boolean;
  timerAtBottom: boolean;
  /** 離席として除いた秒数。作業に含めるか聞いている間だけ */
  excluded: number | null;
};

type Row = {
  task: Task;
  el: HTMLElement;
  title: HTMLElement;
  spent: HTMLElement;
  done: HTMLButtonElement;
  start: HTMLButtonElement;
  height: number;
};

const DRAG_THRESHOLD = 5;
const SETTLE_MS = 380;
const NOTICE_MS = 6000;
const OLDER_PAGE = 50;
/** 端からこの距離まで近づけたら、つかんだまま一覧が流れる */
const EDGE = 36;
/** 一覧の端より先へ、引っぱれる長さ */
const PULL = 14;

const ICONS = {
  check: "M5 12.5l4.5 4.5L19 7.5",
  play: "M8 5.5v13l10.5-6.5z",
  pause: "M8.5 6v12M15.5 6v12",
  close: "M7 7l10 10M17 7L7 17",
  chevron: "M6 9.5l6 6 6-6",
};

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const workTitle = $<HTMLButtonElement>("work-title");
const workText = $("work-text");
const workName = $<HTMLInputElement>("work-name");
const workRelease = $<HTMLButtonElement>("work-release");
const workSpent = $("work-spent");
const away = $("away");
const listToggle = $<HTMLButtonElement>("list-toggle");
const list = $("list");
const newTask = $<HTMLInputElement>("new-task");
const scroll = $("scroll");
const rowsEl = $("rows");
const olderToggle = $<HTMLButtonElement>("older-toggle");
const olderEl = $("older");
const olderMore = $<HTMLButtonElement>("older-more");
const notice = $("notice");

const rows = new Map<number, Row>();
let board: Board | null = null;
let running = false;
let olderOpen = false;
let olderLimit = OLDER_PAGE;
let request = 0;
let noticeTimer = 0;
/** 足したときの、終わっていない TODO の数。増えたら、足した行が見えるところまで流す */
let addedTo: number | null = null;
let drag: {
  row: Row;
  pointer: number;
  /** つかんだ位置。行の上端からの距離 */
  grab: number;
  startY: number;
  clientY: number;
  moved: boolean;
  original: Task[];
} | null = null;

function setIcon(button: HTMLElement, icon: keyof typeof ICONS) {
  if (button.dataset.icon === icon) return;
  button.dataset.icon = icon;
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", ICONS[icon]);
  svg.append(path);
  button.replaceChildren(svg);
}

function label(button: HTMLElement, value: string) {
  button.setAttribute("aria-label", value);
  button.title = value;
}

function iconButton(className: string, icon: keyof typeof ICONS, onClick: () => void) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = `icon ${className}`;
  setIcon(button, icon);
  button.addEventListener("click", onClick);
  return button;
}

function span(className: string) {
  const el = document.createElement("span");
  el.className = className;
  return el;
}

// ---- 一覧の行 ----

function createRow(task: Task): Row {
  const el = document.createElement("div");
  el.className = "row entering";
  el.tabIndex = 0;
  el.setAttribute("role", "group");
  const row: Row = {
    task,
    el,
    title: span("title"),
    spent: span("spent"),
    done: iconButton("check", "check", () => {
      void invoke("set_task_done", { id: row.task.id, done: row.task.doneAt === null });
    }),
    start: iconButton("start", "play", () => void invoke("start_task", { id: row.task.id })),
    height: 0,
  };
  el.append(row.done, row.title, row.spent, row.start);

  el.addEventListener("pointerdown", (event) => beginDrag(row, event));
  el.addEventListener("pointermove", (event) => {
    if (drag?.pointer !== event.pointerId) return;
    // 指は、並べ替えではなくスクロールに使う
    if (event.pointerType === "touch") {
      scroll.scrollTop -= event.clientY - drag.clientY;
      drag.moved ||= Math.abs(event.clientY - drag.startY) >= DRAG_THRESHOLD;
      drag.clientY = event.clientY;
      return;
    }
    drag.clientY = event.clientY;
    if (!drag.moved) {
      if (Math.abs(event.clientY - drag.startY) < DRAG_THRESHOLD) return;
      drag.moved = true;
      el.classList.add("lifted", "dragging");
      rowsEl.classList.add("sorting");
      requestAnimationFrame(autoScroll);
    }
    followPointer();
  });
  el.addEventListener("pointerup", (event) => endDrag(event, true));
  el.addEventListener("pointercancel", (event) => endDrag(event, false));
  el.addEventListener("keydown", (event) => onRowKey(row, event));
  return row;
}

function layout() {
  if (!board) return;
  const { active, recent, current } = board;
  const update = (task: Task, color: readonly [string, string] | null) => {
    let row = rows.get(task.id);
    if (!row) {
      row = createRow(task);
      rows.set(task.id, row);
      rowsEl.append(row.el);
    }
    row.task = task;
    const isCurrent = current?.id === task.id;
    const { el } = row;
    el.classList.toggle("done", color === null);
    el.classList.toggle("current", isCurrent);
    el.style.backgroundColor = color?.[0] ?? "";
    el.style.color = color?.[1] ?? "";
    el.setAttribute("aria-label", task.title);
    row.title.textContent = task.title;
    row.spent.textContent = formatSpent(task.seconds);
    row.start.hidden = color === null;
    label(row.done, color === null ? text.undone : text.done);
    setIcon(row.start, isCurrent && running ? "pause" : "play");
    label(row.start, isCurrent && running ? text.pause : text.start);
    return row;
  };
  const ordered = [
    ...active.map((task, i) => update(task, heat(i, active.length))),
    ...recent.map((task) => update(task, null)),
  ];

  // 作業名の長さで高さが変わるので、全部の中身を入れてから測る
  for (const row of ordered) row.height = row.el.offsetHeight;
  let y = 0;
  for (const row of ordered) {
    if (!(drag?.moved && drag.row === row)) row.el.style.transform = `translateY(${y}px)`;
    y += row.height;
  }
  rowsEl.style.height = `${y}px`;

  // 新しい行は、置いた位置からふわっと出す
  const entering = ordered.filter((row) => row.el.classList.contains("entering"));
  if (entering.length > 0) rowsEl.getBoundingClientRect();
  for (const row of entering) row.el.classList.remove("entering");

  const shown = new Set(ordered);
  for (const [id, row] of rows) {
    if (shown.has(row)) continue;
    row.el.remove();
    rows.delete(id);
  }
}

/** 終わっていない TODO の行の高さ */
const activeHeights = () => (board?.active ?? []).map((task) => rows.get(task.id)?.height ?? 0);
const sum = (values: readonly number[]) => values.reduce((total, value) => total + value, 0);

// ---- 並べ替え ----

function beginDrag(row: Row, event: PointerEvent) {
  const target = event.target as Element;
  if (event.button !== 0 || drag || !board || target.closest("button, input")) return;
  drag = {
    row,
    pointer: event.pointerId,
    grab: event.clientY - row.el.getBoundingClientRect().top,
    startY: event.clientY,
    clientY: event.clientY,
    moved: false,
    original: board.active,
  };
  row.el.setPointerCapture(event.pointerId);
}

function followPointer() {
  if (!drag || !board) return;
  const { row } = drag;
  if (row.task.doneAt !== null) return;
  const from = board.active.findIndex((task) => task.id === row.task.id);
  const others = activeHeights();
  others.splice(from, 1);
  const pointer = drag.clientY - rowsEl.getBoundingClientRect().top - drag.grab;
  // 端では、少しだけ引っぱれる
  const y = Math.max(-PULL, Math.min(sum(others) + PULL, pointer));
  row.el.style.transform = `translateY(${y}px) scale(1.03)`;

  const to = dropIndex(y, others);
  if (from !== to) {
    board.active = moved(board.active, from, to);
    layout();
  }
}

function autoScroll() {
  if (!drag?.moved) return;
  const { top, bottom } = scroll.getBoundingClientRect();
  const over = Math.min(0, drag.clientY - top - EDGE) + Math.max(0, drag.clientY - bottom + EDGE);
  if (over !== 0) {
    scroll.scrollTop += Math.max(-12, Math.min(12, over / 3));
    followPointer();
  }
  requestAnimationFrame(autoScroll);
}

function endDrag(event: PointerEvent, commit: boolean) {
  if (!drag || !board || drag.pointer !== event.pointerId) return;
  const { row, moved: wasMoved, original } = drag;
  drag = null;
  rowsEl.classList.remove("sorting");
  row.el.classList.remove("dragging");
  setTimeout(() => {
    if (drag?.row !== row) row.el.classList.remove("lifted");
  }, SETTLE_MS);

  if (!wasMoved) {
    if (commit && row.task.doneAt === null && row.title.contains(hitTest(event))) beginRename(row);
    return;
  }
  if (event.pointerType === "touch") return void refresh();
  if (!commit) board.active = original;
  layout();
  if (commit) void saveOrder();
  else void refresh();
}

// ポインタを捕まえている間は、event.target がいつも行になる
const hitTest = (event: PointerEvent) => document.elementFromPoint(event.clientX, event.clientY);

const saveOrder = () => invoke("reorder_tasks", { ids: board?.active.map((task) => task.id) });

function onRowKey(row: Row, event: KeyboardEvent) {
  if (event.target !== row.el || !board) return;
  const direction = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
  if (event.key === "Delete") {
    void invoke("delete_task", { id: row.task.id });
  } else if (event.key === "F2" && row.task.doneAt === null) {
    beginRename(row);
  } else if (direction && event.altKey) {
    const from = board.active.indexOf(row.task);
    const to = from + direction;
    if (from >= 0 && to >= 0 && to < board.active.length) {
      board.active = moved(board.active, from, to);
      layout();
      void saveOrder();
    }
  } else if (direction) {
    const order = [...board.active, ...board.recent];
    const next = order[order.indexOf(row.task) + direction];
    if (next) rows.get(next.id)?.el.focus();
  } else {
    return;
  }
  event.preventDefault();
}

/** 日本語の変換を確定する Enter と区別する */
const isEnter = (event: KeyboardEvent) => event.key === "Enter" && !event.isComposing;

function beginRename(row: Row) {
  const input = document.createElement("input");
  input.value = row.task.title;
  input.maxLength = 200;
  input.setAttribute("aria-label", text.taskName);
  // 1 行の入力欄に替わっても、行が縮まないようにする
  row.el.style.minHeight = `${row.height}px`;
  row.title.hidden = true;
  row.title.after(input);
  input.focus();
  input.select();

  let finished = false;
  const finish = (apply: boolean, refocus: boolean) => {
    if (finished) return;
    finished = true;
    const title = input.value.trim();
    input.remove();
    row.title.hidden = false;
    row.el.style.minHeight = "";
    if (refocus) row.el.focus();
    if (apply && title && title !== row.task.title) {
      row.title.textContent = title;
      void invoke("rename_task", { id: row.task.id, title });
    }
  };
  input.addEventListener("blur", () => finish(true, false));
  input.addEventListener("keydown", (event) => {
    if (isEnter(event)) finish(true, true);
    else if (event.key === "Escape" && !event.isComposing) finish(false, true);
  });
}

// ---- 以前に完了したもの ----

async function renderOlder(count: number, mine: number) {
  olderToggle.hidden = count === 0;
  olderToggle.textContent = text.older(count);
  olderToggle.setAttribute("aria-expanded", String(olderOpen));
  olderEl.hidden = !olderOpen;
  olderMore.hidden = !olderOpen || count <= olderLimit;
  if (!olderOpen) {
    olderEl.replaceChildren();
    return;
  }

  const before = recentSince(new Date());
  const tasks = await invoke<Task[]>("done_before", { before, limit: olderLimit });
  if (mine !== request) return;
  const month = new Intl.DateTimeFormat(lang, { year: "numeric", month: "long" });
  let heading = "";
  const items: HTMLElement[] = [];
  for (const task of tasks) {
    const name = month.format(new Date(task.doneAt ?? 0));
    if (name !== heading) {
      heading = name;
      const h2 = document.createElement("h2");
      h2.textContent = name;
      items.push(h2);
    }
    const el = document.createElement("div");
    el.className = "row done";
    el.dataset.task = String(task.id);
    const undone = iconButton("check", "check", () => {
      void invoke("set_task_done", { id: task.id, done: false });
    });
    label(undone, text.undone);
    const title = span("title");
    title.textContent = task.title;
    const spent = span("spent");
    spent.textContent = formatSpent(task.seconds);
    el.append(undone, title, spent);
    items.push(el);
  }
  olderEl.replaceChildren(...items);
}

olderToggle.addEventListener("click", () => {
  olderOpen = !olderOpen;
  olderLimit = OLDER_PAGE;
  void refresh();
});
olderMore.addEventListener("click", () => {
  olderLimit += OLDER_PAGE;
  void refresh();
});

// ---- 作業名の行 ----

function renderWork() {
  if (!board) return;
  const { current, unnamed } = board;
  const canName = !current && unnamed && !board.failed;
  workName.hidden = !canName;
  workTitle.hidden = canName;
  // 一覧を閉じていても気づけるように、いつも見えているこの行に出す
  workText.textContent = board.failed ? text.recordFailed : (current?.title ?? text.chooseTask);
  workTitle.classList.toggle("failed", board.failed);
  workTitle.title = current?.title ?? "";
  workTitle.classList.toggle("empty", !current);
  workRelease.hidden = !current || board.failed;
  workSpent.textContent = current ? formatSpent(current.seconds) : "";
  away.hidden = board.excluded === null;
  if (board.excluded !== null) {
    $("away-text").textContent = text.away(text.minutes(Math.max(1, Math.floor(board.excluded / 60))));
  }
  listToggle.setAttribute("aria-expanded", String(board.listOpen));
  label(listToggle, board.listOpen ? text.closeList : text.openList);
  list.hidden = !board.listOpen;
  document.body.classList.toggle("timer-at-bottom", board.timerAtBottom);
}

async function setListOpen(open: boolean) {
  await invoke("set_list_open", { open });
  await refresh();
}

listToggle.addEventListener("click", () => void setListOpen(!board?.listOpen));
workRelease.addEventListener("click", () => void invoke("show_release_menu"));
$("away-include").addEventListener("click", () => void invoke("answer_away", { include: true }));
$("away-close").addEventListener("click", () => void invoke("answer_away", { include: false }));
workTitle.addEventListener("click", () => void setListOpen(true));

workName.addEventListener("keydown", (event) => {
  if (!isEnter(event)) return;
  const title = workName.value.trim();
  if (!title) return;
  workName.value = "";
  void invoke("name_work", { title });
});

newTask.addEventListener("keydown", (event) => {
  if (!isEnter(event)) return;
  const title = newTask.value.trim();
  if (!title) return;
  newTask.value = "";
  addedTo = board?.active.length ?? 0;
  void invoke("add_task", { title });
});

// ---- 更新 ----

async function refresh() {
  const mine = ++request;
  const next = await invoke<Board>("board", { recentSince: recentSince(new Date()) });
  // 並べ替えている間に来たものは捨てる。離したあとで取り直す
  if (mine !== request || drag) return;
  board = next;
  renderWork();
  layout();
  if (addedTo !== null && next.active.length > addedTo) {
    addedTo = null;
    const behavior = matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth";
    const bottom = sum(activeHeights());
    if (bottom > scroll.scrollTop + scroll.clientHeight) {
      scroll.scrollTo({ top: bottom - scroll.clientHeight, behavior });
    }
  }
  await renderOlder(next.older, mine);
}

/** タイマーが動いているかどうか（main.ts から） */
export function setRunning(value: boolean) {
  if (running === value) return;
  running = value;
  if (!drag) layout();
}

/** 右クリックした TODO の id */
export function taskAt(target: EventTarget | null): number | null {
  const el = (target as Element | null)?.closest<HTMLElement>(".row");
  if (!el) return null;
  if (el.dataset.task) return Number(el.dataset.task);
  return [...rows.values()].find((row) => row.el === el)?.task.id ?? null;
}

function showDeleted(id: number) {
  clearTimeout(noticeTimer);
  notice.hidden = false;
  noticeTimer = window.setTimeout(() => (notice.hidden = true), NOTICE_MS);
  $("undo").onclick = () => {
    notice.hidden = true;
    void invoke("restore_task", { id });
  };
}

export async function startList() {
  setIcon(listToggle, "chevron");
  setIcon(workRelease, "close");
  label(workRelease, text.release);
  setIcon($("away-close"), "close");
  label($("away-close"), text.dismissAway);
  $("away-include").textContent = text.includeAway;
  workName.placeholder = text.nameWork;
  workName.setAttribute("aria-label", text.taskName);
  newTask.placeholder = text.newTask;
  newTask.setAttribute("aria-label", text.newTask);
  olderMore.textContent = text.more;
  $("notice-text").textContent = text.deleted;
  $("undo").textContent = text.undo;

  await listen("board", () => void refresh());
  await listen<number>("task-deleted", (event) => showDeleted(event.payload));
  // 日付が変わったあとに戻ってきたら、折りたたむ範囲を直す
  window.addEventListener("focus", () => void refresh());
  await refresh();
}
