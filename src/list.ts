// 作業名の行と、TODO の一覧
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { lang, text } from "./i18n";
import { type Cell, renderPages, startPages } from "./pages";
import { dropIndex, formatSpent, heat, moved } from "./order";
import {
  renderReview,
  renderWave,
  type Review,
  startReview,
  type Wave,
  WAVE_DAYS,
} from "./review";

/** 一覧の 1 行。TODO か、工程 */
type Item = { id: number; title: string; doneAt: number | null; seconds: number };
type Step = Item & { perPage: boolean };
type Task = Item & {
  /** 続きからやる工程の名前。全部終わっていたら null */
  step: string | null;
  /** 並び順に、それぞれの工程が終わっているか。工程がなければ空 */
  steps: boolean[];
};
type Template = { id: number; title: string; steps: string[] };
type Steps = {
  task: Task;
  steps: Step[];
  /** ページ数。ページを使っていなければ null */
  pages: number | null;
  cells: Cell[];
  templates: Template[];
};
type Board = {
  active: Task[];
  recent: Task[];
  older: number;
  current: Task | null;
  currentStep: Item | null;
  currentPage: number | null;
  unnamed: boolean;
  failed: boolean;
  listOpen: boolean;
  timerAtBottom: boolean;
  /** 離席として除いた秒数。作業に含めるか聞いている間だけ */
  excluded: number | null;
  /** 今日の作業時間（秒） */
  today: number;
  overLimit: boolean;
  /** 1 日の上限（秒）。0 ならなし */
  dailyLimit: number;
  /** これより前に完了したものは折りたたむ（UNIX 時間のミリ秒） */
  recentSince: number;
};

type Row = {
  task: Item;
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
  back: "M14.5 6l-6 6 6 6",
  next: "M9.5 6l6 6-6 6",
  chart: "M6 19v-6M12 19V5M18 19v-9",
};

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const workTitle = $<HTMLButtonElement>("work-title");
const workText = $("work-text");
const workName = $<HTMLInputElement>("work-name");
const workRelease = $<HTMLButtonElement>("work-release");
const workSpent = $("work-spent");
const workToday = $<HTMLButtonElement>("work-today");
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
const stepsTitle = $<HTMLButtonElement>("steps-title");
const saveTemplate = $<HTMLButtonElement>("save-template");
const pageCount = $<HTMLButtonElement>("page-count");
const pageCountEdit = $<HTMLInputElement>("page-count-edit");
const templateName = $<HTMLInputElement>("template-name");

/** 工程の画面でも、行の見た目と動きは TODO と同じで、呼ぶ命令だけが違う */
const COMMANDS = {
  task: {
    start: "start_task",
    done: "set_task_done",
    rename: "rename_task",
    reorder: "reorder_tasks",
    remove: "delete_task",
  },
  step: {
    start: "start_step",
    done: "set_step_done",
    rename: "rename_step",
    reorder: "reorder_steps",
    remove: "delete_step",
  },
} as const;

const rows = new Map<number, Row>();
let board: Board | null = null;
/** 工程を開いている TODO の id */
let opened: number | null = null;
/** 開いている工程。一覧を出しているときは null */
let steps: Steps | null = null;
/** 工程を開いているときに、どれを出すか */
let tab: "steps" | "pages" | "review" = "steps";
let review: Review | null = null;
/** 日ごとの記録を開いているか */
let waveOpen = false;
/** 一覧を開くところ。まだウィンドウは広がっていない */
let opening = false;
let wave: Wave | null = null;
/** 出している最後の日。null なら今日 */
let waveEnd: string | null = null;
let running = false;
let resting = false;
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
  original: Item[];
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

const commands = () => (steps ? COMMANDS.step : COMMANDS.task);

/** 並べ替えられる行 */
const items = (): Item[] => steps?.steps ?? board?.active ?? [];

function setItems(next: Item[]) {
  if (steps) steps.steps = next as Step[];
  else if (board) board.active = next as Task[];
}

/** 工程が付いた TODO か */
const isStepped = (item: Item): item is Task => "steps" in item && (item as Task).steps.length > 0;

// ---- 一覧の行 ----

function createRow(task: Item): Row {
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
      void invoke(commands().done, { id: row.task.id, done: row.task.doneAt === null });
    }),
    start: iconButton("start", "play", () => void invoke(commands().start, { id: row.task.id })),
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

/** 工程の数だけ区切った線。終わった工程を塗る */
function stepBar(done: boolean[]) {
  const bar = span("step-bar");
  bar.setAttribute("role", "img");
  bar.setAttribute("aria-label", text.stepsDone(done.filter(Boolean).length, done.length));
  bar.append(...done.map((finished) => span(finished ? "finished" : "")));
  return bar;
}

function layout() {
  if (!board) return;
  const active = items();
  const recent = steps ? [] : board.recent;
  const currentId = steps ? board.currentStep?.id : board.current?.id;
  // 完了した工程は、並びの中に残したまま色を抜く
  const color = (task: Item, i: number) => (task.doneAt === null ? heat(i, active.length) : null);
  const update = (task: Item, color: readonly [string, string] | null) => {
    let row = rows.get(task.id);
    if (!row) {
      row = createRow(task);
      rows.set(task.id, row);
      rowsEl.append(row.el);
    }
    row.task = task;
    const isCurrent = currentId === task.id;
    const { el } = row;
    el.classList.toggle("done", color === null);
    el.classList.toggle("current", isCurrent);
    el.style.backgroundColor = color?.[0] ?? "";
    el.style.color = color?.[1] ?? "";
    el.setAttribute("aria-label", task.title);
    row.title.textContent = task.title;
    if (isStepped(task)) {
      const step = span("step");
      step.textContent = `${task.step ?? text.allStepsDone} ›`;
      row.title.append(stepBar(task.steps), step);
    }
    const pages = steps?.pages;
    if (pages && task.doneAt === null) {
      const { perPage } = task as Step;
      const done = steps!.cells.filter((c) => c.step === task.id && c.done && c.page <= pages);
      const progress = span("step");
      progress.textContent = perPage ? text.pagesDone(done.length, pages) : text.wholeStep;
      if (perPage) {
        const bar = span("step-bar page-bar");
        const filled = span("finished");
        filled.style.width = `${(done.length / pages) * 100}%`;
        bar.append(filled);
        row.title.append(bar);
      }
      row.title.append(progress);
    }
    row.spent.textContent = formatSpent(task.seconds);
    row.start.hidden = color === null;
    label(row.done, color === null ? text.undone : text.done);
    setIcon(row.start, isCurrent && running ? "pause" : "play");
    label(row.start, isCurrent && running ? text.pause : text.start);
    return row;
  };
  const ordered = [
    ...active.map((task, i) => update(task, color(task, i))),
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
const activeHeights = () => items().map((task) => rows.get(task.id)?.height ?? 0);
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
    original: items(),
  };
  row.el.setPointerCapture(event.pointerId);
}

function followPointer() {
  if (!drag || !board) return;
  const { row } = drag;
  // 完了した TODO は、完了した順に並べたままにする
  if (!steps && row.task.doneAt !== null) return;
  const from = items().findIndex((task) => task.id === row.task.id);
  const others = activeHeights();
  others.splice(from, 1);
  const pointer = drag.clientY - rowsEl.getBoundingClientRect().top - drag.grab;
  // 端では、少しだけ引っぱれる
  const y = Math.max(-PULL, Math.min(sum(others) + PULL, pointer));
  row.el.style.transform = `translateY(${y}px) scale(1.03)`;

  const to = dropIndex(y, others);
  if (from !== to) {
    setItems(moved(items(), from, to));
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
    if (commit && row.title.contains(hitTest(event))) openRow(row);
    return;
  }
  if (event.pointerType === "touch") return void refresh();
  if (!commit) setItems(original);
  layout();
  if (commit) void saveOrder();
  else void refresh();
}

// ポインタを捕まえている間は、event.target がいつも行になる
const hitTest = (event: PointerEvent) => document.elementFromPoint(event.clientX, event.clientY);

const saveOrder = () => invoke(commands().reorder, { ids: items().map((task) => task.id) });

function onRowKey(row: Row, event: KeyboardEvent) {
  if (event.target !== row.el || !board) return;
  const direction = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
  if (event.key === "Delete") {
    void invoke(commands().remove, { id: row.task.id });
  } else if (event.key === "Enter" && (isStepped(row.task) || (!steps && row.task.doneAt !== null))) {
    openRow(row);
  } else if (event.key === "F2" && row.task.doneAt === null) {
    beginRename(row);
  } else if (direction && event.altKey) {
    const from = items().indexOf(row.task);
    const to = from + direction;
    if (from >= 0 && to >= 0 && to < items().length) {
      setItems(moved(items(), from, to));
      layout();
      void saveOrder();
    }
  } else if (direction) {
    const order = [...items(), ...(steps ? [] : board.recent)];
    const next = order[order.indexOf(row.task) + direction];
    if (next) rows.get(next.id)?.el.focus();
  } else {
    return;
  }
  event.preventDefault();
}

/** 日本語の変換を確定する Enter と区別する */
const isEnter = (event: KeyboardEvent) => event.key === "Enter" && !event.isComposing;

/** 工程が付いていれば工程を、完了した TODO なら振り返りを開き、そうでなければ名前を変える */
function openRow(row: Row) {
  if (!steps && (isStepped(row.task) || row.task.doneAt !== null)) void openSteps(row.task.id);
  else if (row.task.doneAt === null) beginRename(row);
}

function beginRename(row: Row) {
  const input = document.createElement("input");
  input.value = row.task.title;
  input.maxLength = 200;
  input.setAttribute("aria-label", steps ? text.stepName : text.taskName);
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
      void invoke(commands().rename, { id: row.task.id, title });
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
  if (steps) {
    for (const el of [olderToggle, olderEl, olderMore]) el.hidden = true;
    return;
  }
  olderToggle.hidden = count === 0;
  olderToggle.textContent = text.older(count);
  olderToggle.setAttribute("aria-expanded", String(olderOpen));
  olderEl.hidden = !olderOpen;
  olderMore.hidden = !olderOpen || count <= olderLimit;
  if (!olderOpen) {
    olderEl.replaceChildren();
    return;
  }

  const before = board?.recentSince ?? 0;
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
    title.addEventListener("click", () => void openSteps(task.id));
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

// ---- 工程 ----

async function openSteps(task: number | null) {
  opened = task;
  waveOpen = false;
  await refresh();
}

function renderSteps() {
  renderProgress();
  $("steps-head").hidden = !steps;
  $("steps-foot").hidden = !steps;
  rowsEl.classList.toggle("steps", steps !== null);
  const placeholder = steps ? text.addStep : text.newTask;
  newTask.placeholder = placeholder;
  newTask.setAttribute("aria-label", placeholder);
  const finished = !!steps?.task.doneAt;
  $("steps-tabs").hidden = !finished && !steps?.steps.length && pageCountEdit.hidden;
  const showPages = tab === "pages" && !!steps?.pages;
  const showReview = tab === "review" && !!review;
  list.classList.toggle("pages-open", showPages || showReview);
  renderPages(showPages && steps ? pageTable(steps) : null);
  renderReview(
    showReview && steps && review
      ? {
          task: steps.task.id,
          done: finished,
          review,
          cells: steps.cells,
          color: (id) => stepColor(steps!.steps, id)[0],
        }
      : null,
  );
  list.classList.toggle("wave-open", waveOpen);
  $("wave-head").hidden = !waveOpen;
  $("wave-open").hidden = steps !== null;
  renderWave(waveOpen ? wave : null, board?.dailyLimit ?? 0);
  if (!steps) return;

  const { task, steps: all, pages, templates } = steps;
  $("tab-steps").setAttribute("aria-pressed", String(!showPages && !showReview));
  $("tab-review").setAttribute("aria-pressed", String(showReview));
  $("tab-pages").setAttribute("aria-pressed", String(showPages));
  $("tab-steps").hidden = finished;
  $("tab-pages").hidden = finished || !pages;
  pageCount.hidden = finished || !pages || !pageCountEdit.hidden;
  pageCount.textContent = text.pageTotal(pages ?? 0);
  $("use-pages").hidden = all.length === 0 || pages !== null || !pageCountEdit.hidden;
  stepsTitle.textContent = task.title;
  const total = formatSpent(task.seconds);
  $("steps-total").textContent = total && text.total(total);

  const other = formatSpent(task.seconds - sum(all.map((step) => step.seconds)));
  $("other-time").hidden = !other || all.length === 0;
  $("other-time").textContent = `${text.otherTime} ${other}`;

  const empty = all.length === 0;
  $("templates-head").hidden = !empty || templates.length === 0;
  $("templates").hidden = !empty;
  $("templates").replaceChildren(
    ...templates.map((template) => {
      const el = document.createElement("div");
      el.className = "template";
      const apply = document.createElement("button");
      apply.type = "button";
      const name = span("name");
      name.textContent = template.title;
      const preview = span("preview");
      preview.textContent = template.steps.join(" → ");
      apply.append(name, preview);
      apply.addEventListener("click", () => {
        void invoke("apply_template", { task: task.id, template: template.id });
      });
      const remove = iconButton("remove", "close", () => {
        void invoke("set_template_deleted", { id: template.id, deleted: true });
        showNotice(text.deleted, () => {
          void invoke("set_template_deleted", { id: template.id, deleted: false });
        });
      });
      label(remove, `${text.deleteTemplate}: ${template.title}`);
      el.append(apply, remove);
      return el;
    }),
  );
  saveTemplate.hidden = empty || !templateName.hidden;
  if (empty) templateName.hidden = true;
}

/** 工程ごとに区切った線。番号ごとの工程は、終わった数だけ塗る */
function renderProgress() {
  const bar = $("steps-progress");
  const all = steps?.steps ?? [];
  bar.hidden = all.length === 0 || !!steps?.task.doneAt;
  if (!steps || bar.hidden) return;
  const { pages, cells } = steps;
  bar.replaceChildren(
    ...all.map((step) => {
      const done = cells.filter((c) => c.step === step.id && c.done && c.page <= (pages ?? 0));
      const part = step.perPage && pages ? done.length / pages : 0;
      const el = span("");
      const filled = span("");
      filled.style.width = `${(step.doneAt !== null ? 1 : part) * 100}%`;
      el.style.color = stepColor(all, step.id)[0];
      el.title = step.title;
      el.append(filled);
      return el;
    }),
  );
  const finished = all.filter((step) => step.doneAt !== null).length;
  bar.setAttribute("aria-label", text.stepsDone(finished, all.length));
}

function pageTable({ steps: all, pages, cells }: Steps) {
  const step = board?.currentStep?.id;
  const page = board?.currentPage ?? 0;
  return {
    columns: all.filter((s) => s.perPage),
    pages: pages ?? 0,
    cells,
    current: step ? { step, page } : null,
    running,
    color: (id: number) => stepColor(all, id),
  };
}

const stepColor = (all: Step[], id: number) => heat(all.findIndex((s) => s.id === id), all.length);

function editPageCount() {
  pageCountEdit.value = String(steps?.pages ?? "");
  pageCountEdit.hidden = false;
  renderSteps();
  pageCountEdit.focus();
  pageCountEdit.select();
}

function endPageCount(apply: boolean) {
  if (pageCountEdit.hidden) return;
  const pages = pageCountEdit.valueAsNumber;
  pageCountEdit.hidden = true;
  if (apply && steps && Number.isInteger(pages) && pages >= 0 && pages !== steps.pages) {
    if (steps.pages === null && pages > 0) tab = "pages";
    void invoke("set_pages", { task: steps.task.id, pages });
  }
  renderSteps();
}

$("use-pages").addEventListener("click", editPageCount);
pageCount.addEventListener("click", editPageCount);
pageCountEdit.addEventListener("blur", () => endPageCount(true));
pageCountEdit.addEventListener("keydown", (event) => {
  if (isEnter(event)) endPageCount(true);
  else if (event.key === "Escape") endPageCount(false);
});

async function showTab(next: typeof tab) {
  tab = next;
  scroll.scrollTop = 0;
  await refresh();
}
$("tab-steps").addEventListener("click", () => void showTab("steps"));
$("tab-pages").addEventListener("click", () => void showTab("pages"));
$("tab-review").addEventListener("click", () => void showTab("review"));
$("export").addEventListener("click", () => {
  if (steps) void invoke("show_export_menu", { task: steps.task.id });
});

function endTemplateName(apply: boolean) {
  if (templateName.hidden) return;
  const title = templateName.value.trim();
  templateName.hidden = true;
  saveTemplate.hidden = false;
  if (!apply || !title || !steps) return;
  void invoke("save_template", { task: steps.task.id, title });
  showNotice(text.savedTemplate, null);
}

saveTemplate.addEventListener("click", () => {
  saveTemplate.hidden = true;
  templateName.hidden = false;
  templateName.value = "";
  templateName.focus();
});
templateName.addEventListener("keydown", (event) => {
  if (isEnter(event)) endTemplateName(true);
  else if (event.key === "Escape" && !event.isComposing) endTemplateName(false);
});
templateName.addEventListener("blur", () => endTemplateName(false));

$("steps-back").addEventListener("click", () => void openSteps(null));

stepsTitle.addEventListener("click", () => {
  if (!steps) return;
  const { id, title } = steps.task;
  const input = document.createElement("input");
  input.value = title;
  input.maxLength = 200;
  input.setAttribute("aria-label", text.taskName);
  stepsTitle.hidden = true;
  stepsTitle.after(input);
  input.focus();
  input.select();
  let finished = false;
  const finish = (apply: boolean) => {
    if (finished) return;
    finished = true;
    const next = input.value.trim();
    input.remove();
    stepsTitle.hidden = false;
    if (apply && next && next !== title) {
      stepsTitle.textContent = next;
      void invoke("rename_task", { id, title: next });
    }
  };
  input.addEventListener("blur", () => finish(true));
  input.addEventListener("keydown", (event) => {
    if (isEnter(event)) finish(true);
    else if (event.key === "Escape" && !event.isComposing) finish(false);
  });
});

// ---- 日ごとの記録 ----

async function openWave() {
  waveOpen = true;
  waveEnd = null;
  scroll.scrollTop = 0;
  await setListOpen(true);
}

/** `days` 日だけずらす */
function moveWave(days: number) {
  const last = wave?.days.at(-1)?.date;
  if (!wave || !last) return;
  const next = new Date(`${last}T00:00:00Z`);
  next.setUTCDate(next.getUTCDate() + days);
  const date = next.toISOString().slice(0, 10);
  waveEnd = date >= wave.today ? null : date;
  void refresh();
}

workToday.addEventListener("click", () => void openWave());
$("wave-open").addEventListener("click", () => void openWave());
$("wave-back").addEventListener("click", () => {
  waveOpen = false;
  void refresh();
});
$("wave-prev").addEventListener("click", () => moveWave(-WAVE_DAYS));
$("wave-next").addEventListener("click", () => moveWave(WAVE_DAYS));

// ---- 作業名の行 ----

function workLabel(current: Task | null): string {
  return current?.title ?? (resting ? text.resting : text.chooseTask);
}

function renderWork() {
  if (!board) return;
  const { current, unnamed } = board;
  const canName = !current && unnamed && !board.failed && !resting;
  workName.hidden = !canName;
  workTitle.hidden = canName;
  // 一覧を閉じていても気づけるように、いつも見えているこの行に出す
  workText.textContent = board.failed ? text.recordFailed : workLabel(current);
  workTitle.classList.toggle("failed", board.failed);
  // 工程があるときは、上の行に作業名、下の行に工程を出す
  const step = board.failed ? null : board.currentStep;
  $("work-step").hidden = !step;
  const page = board.currentPage;
  const stepTitle = step && [step.title, page && text.page(page)].filter(Boolean).join(" ");
  $("work-step").textContent = stepTitle ? `› ${stepTitle}` : "";
  workTitle.classList.toggle("stepped", step !== null);
  workTitle.title = [current?.title, stepTitle].filter(Boolean).join(" › ");
  workTitle.classList.toggle("empty", !current);
  // 作業がないときは何も出さず、ポインタを乗せたときだけ、できることを見せる
  workTitle.classList.toggle("hint", !current && !resting && !board.failed);
  workRelease.hidden = !current || board.failed || resting;
  // 休憩中も、作業名は同じ場所に出したままにして、時間の代わりに休憩中だと示す
  workSpent.textContent = !current ? "" : resting ? text.resting : formatSpent(current.seconds);
  workSpent.classList.toggle("resting", resting);
  const today = formatSpent(board.today);
  workToday.textContent = today && text.today(today);
  workToday.title = text.wave;
  workToday.classList.toggle("over", board.overLimit);
  away.hidden = board.excluded === null;
  if (board.excluded !== null) {
    $("away-text").textContent = text.away(text.minutes(Math.max(1, Math.floor(board.excluded / 60))));
  }
  listToggle.setAttribute("aria-expanded", String(board.listOpen));
  label(listToggle, board.listOpen ? text.closeList : text.openList);
  list.hidden = !board.listOpen && !opening;
  document.body.classList.toggle("timer-at-bottom", board.timerAtBottom);
}

/** 描いたものが画面に出るまで、数コマ待つ。隠れていて描かれないときは、待ちすぎない */
function painted(): Promise<void> {
  return new Promise((done) => {
    setTimeout(done, 120);
    let frames = 4;
    const count = () => (--frames > 0 ? requestAnimationFrame(count) : done());
    requestAnimationFrame(count);
  });
}

/** 開くときは、中身を描いてからウィンドウを広げる。閉じるときは、縮めてから隠す */
async function setListOpen(open: boolean) {
  if (open && !board?.listOpen) {
    opening = true;
    list.classList.add("opening");
    try {
      await refresh();
      await painted();
      await invoke("set_list_open", { open });
    } finally {
      opening = false;
      list.classList.remove("opening");
    }
  } else {
    await invoke("set_list_open", { open });
  }
  await refresh();
}

listToggle.addEventListener("click", () => void setListOpen(!board?.listOpen));
workRelease.addEventListener("click", () => void invoke("show_release_menu"));
$("away-include").addEventListener("click", () => void invoke("answer_away", { include: true }));
$("away-close").addEventListener("click", () => void invoke("answer_away", { include: false }));
workTitle.addEventListener("click", () => {
  if (board?.current?.steps.length) opened = board.current.id;
  waveOpen = false;
  void setListOpen(true);
});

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
  addedTo = items().length;
  if (steps) void invoke("add_step", { task: steps.task.id, title });
  else void invoke("add_task", { title });
});

// ---- 更新 ----

async function refresh() {
  const mine = ++request;
  const task = opened;
  const [next, found, nextWave] = await Promise.all([
    invoke<Board>("board"),
    task === null ? null : invoke<Steps | null>("task_steps", { task }),
    waveOpen ? invoke<Wave | null>("wave", { end: waveEnd, count: WAVE_DAYS }) : null,
  ]);
  // 開いている間に完了したら、一覧に戻る
  const closed = steps?.task.id === task && !steps?.task.doneAt && !!found?.task.doneAt;
  const nextSteps = closed ? null : found;
  const switched = steps?.task.id !== nextSteps?.task.id;
  if (mine !== request || drag) return;
  if (switched) tab = nextSteps?.task.doneAt ? "review" : nextSteps?.pages ? "pages" : "steps";
  const nextReview =
    nextSteps && tab === "review" ? await invoke<Review | null>("task_review", { task }) : null;
  // 並べ替えている間に来たものは捨てる。離したあとで取り直す
  if (mine !== request || drag) return;
  board = next;
  wave = nextWave;
  review = nextReview;
  if (switched) {
    // 一覧と工程では行が別のものなので、作り直す
    for (const row of rows.values()) row.el.remove();
    rows.clear();
    scroll.scrollTop = 0;
    addedTo = null;
  }
  steps = nextSteps;
  // 消した TODO なら、一覧に戻る
  if (!steps) opened = null;
  renderWork();
  renderSteps();
  layout();
  if (addedTo !== null && items().length > addedTo) {
    addedTo = null;
    const behavior = matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth";
    const bottom = sum(activeHeights());
    if (bottom > scroll.scrollTop + scroll.clientHeight) {
      scroll.scrollTo({ top: bottom - scroll.clientHeight, behavior });
    }
  }
  await renderOlder(next.older, mine);
}

/** 作業の時間がたまっているかと、休憩中か（main.ts から） */
export function setMode(nextRunning: boolean, nextResting: boolean) {
  if (running === nextRunning && resting === nextResting) return;
  running = nextRunning;
  resting = nextResting;
  renderWork();
  if (steps && tab === "pages") renderSteps();
  if (!drag) layout();
}

/** 右クリックした TODO か工程の id */
export function rowAt(target: EventTarget | null): { task: number | null; step: number | null } {
  const el = (target as Element | null)?.closest<HTMLElement>(".row");
  if (el?.dataset.task) return { task: Number(el.dataset.task), step: null };
  const id = [...rows.values()].find((row) => row.el === el)?.task.id ?? null;
  return steps ? { task: null, step: id } : { task: id, step: null };
}

/** `undo` が null なら、「元に戻す」は出さない */
function showNotice(message: string, undo: (() => void) | null) {
  clearTimeout(noticeTimer);
  $("notice-text").textContent = message;
  notice.hidden = false;
  noticeTimer = window.setTimeout(() => (notice.hidden = true), NOTICE_MS);
  $("undo").hidden = !undo;
  $("undo").onclick = () => {
    notice.hidden = true;
    undo?.();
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
  startPages();
  startReview();
  $("tab-review").textContent = text.review;
  label($("export"), text.export);
  setIcon($("wave-open"), "chart");
  label($("wave-open"), text.wave);
  $("wave-title").textContent = text.wave;
  setIcon($("wave-back"), "back");
  label($("wave-back"), text.back);
  setIcon($("wave-prev"), "back");
  label($("wave-prev"), text.earlier);
  setIcon($("wave-next"), "next");
  label($("wave-next"), text.later);
  $("tab-steps").textContent = text.steps;
  $("tab-pages").textContent = text.progress;
  $("use-pages").textContent = text.usePages;
  pageCount.title = text.pageCount;
  pageCountEdit.placeholder = text.pageCount;
  pageCountEdit.setAttribute("aria-label", text.pageCount);
  setIcon($("steps-back"), "back");
  label($("steps-back"), text.back);
  $("templates-head").textContent = text.templates;
  saveTemplate.textContent = text.saveTemplate;
  templateName.placeholder = text.templateName;
  templateName.setAttribute("aria-label", text.templateName);
  olderMore.textContent = text.more;
  $("undo").textContent = text.undo;

  await listen("board", () => void refresh());
  await listen<number>("task-deleted", ({ payload: id }) =>
    showNotice(text.deleted, () => void invoke("restore_task", { id })),
  );
  await listen<number>("step-deleted", ({ payload: id }) =>
    showNotice(text.deleted, () => void invoke("restore_step", { id })),
  );
  await listen<number>("open-steps", ({ payload: id }) => void openSteps(id));
  // 日付が変わったあとに戻ってきたら、折りたたむ範囲を直す
  window.addEventListener("focus", () => void refresh());
  await refresh();
}
