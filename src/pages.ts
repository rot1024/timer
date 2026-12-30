// 工程 × ページの表。ページを縦に、工程を横に並べる
import { invoke } from "@tauri-apps/api/core";
import { text } from "./i18n";
import { formatSpent } from "./order";

export type Cell = { step: number; page: number; seconds: number; done: boolean };
type Column = { id: number; title: string; doneAt: number | null };
export type PageTable = {
  columns: Column[];
  pages: number;
  cells: Cell[];
  /** 記録する先。`page` が 0 なら全体 */
  current: { step: number; page: number } | null;
  running: boolean;
  /** 工程の画面と同じ色にする */
  color: (step: number) => readonly [string, string];
};
/** `page` が 0 なら、番号を決めずに全体で進める */
type Pos = { step: number; page: number };

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const table = $("page-table");
const bar = $("page-bar");
const barText = $("page-bar-text");
const barDone = $<HTMLButtonElement>("page-done");
const barStart = $<HTMLButtonElement>("page-start");

const buttons = new Map<string, HTMLButtonElement>();
let data: PageTable | null = null;
let shape = "";
let selected: Pos | null = null;

const key = ({ step, page }: Pos) => `${step}:${page}`;
const nameOf = (page: number) => (page ? text.page(page) : text.whole);
const same = (a: Pos | null, b: Pos | null) => !!a && !!b && key(a) === key(b);

function stateOf(pos: Pos) {
  const cell = data?.cells.find((c) => same(c, pos));
  // 工程ごと終わっていれば、どのページも終わっている
  const done = !!cell?.done || data?.columns.find((c) => c.id === pos.step)?.doneAt != null;
  return { done, seconds: cell?.seconds ?? 0, current: same(data?.current ?? null, pos) };
}

function select(pos: Pos | null) {
  selected = pos;
  paint();
}

function toggleDone(pos: Pos) {
  const done = !stateOf(pos).done;
  if (pos.page) void invoke("set_page_done", { ...pos, done });
  else void invoke("set_step_done", { id: pos.step, done });
}

function build() {
  if (!data) return;
  const { columns, pages } = data;
  buttons.clear();
  table.style.gridTemplateColumns = `34px repeat(${columns.length}, minmax(0, 1fr))`;
  const head = ["", ...columns.map((column) => column.title)].map((title) => {
    const el = document.createElement("span");
    el.className = "head";
    el.textContent = el.title = title;
    return el;
  });
  const body: HTMLElement[] = [];
  for (let page = 0; page <= pages; page++) {
    const number = document.createElement("span");
    number.className = "number";
    number.textContent = page ? String(page) : text.whole;
    body.push(number);
    for (const { id: step } of columns) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "cell";
      button.addEventListener("click", () => select({ step, page }));
      button.addEventListener("dblclick", () => toggleDone({ step, page }));
      button.addEventListener("keydown", (event) => onKey({ step, page }, event));
      buttons.set(key({ step, page }), button);
      body.push(button);
    }
  }
  table.replaceChildren(...head, ...body);
}

function onKey(pos: Pos, event: KeyboardEvent) {
  if (!data) return;
  const column = data.columns.findIndex((c) => c.id === pos.step);
  const x = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
  const y = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
  if (!x && !y) return;
  event.preventDefault();
  const step = data.columns[column + x]?.id;
  const next = step === undefined ? null : { step, page: pos.page + y };
  const button = next && buttons.get(key(next));
  if (!next || !button) return;
  button.focus();
  select(next);
}

function paint() {
  if (!data) return;
  for (const { id: step, title } of data.columns) {
    const [back, fore] = data.color(step);
    for (let page = 0; page <= data.pages; page++) {
      const button = buttons.get(key({ step, page }))!;
      const { done, seconds, current } = stateOf({ step, page });
      const doing = !done && (seconds > 0 || current);
      button.style.setProperty("--cell", back);
      button.style.setProperty("--cell-fore", fore);
      button.classList.toggle("done", done);
      button.classList.toggle("doing", doing);
      button.classList.toggle("current", current);
      button.classList.toggle("selected", same(selected, { step, page }));
      button.textContent = done ? "✓" : current ? "▶" : doing ? "…" : "";
      const state = done ? text.done : doing ? text.inProgress : text.notStarted;
      button.setAttribute("aria-label", `${title} ${nameOf(page)} ${state}`);
      button.setAttribute("aria-pressed", String(same(selected, { step, page })));
    }
  }

  const column = data.columns.find((c) => c.id === selected?.step);
  barDone.hidden = barStart.hidden = !column;
  if (!selected || !column) {
    barText.textContent = data.columns.length > 0 ? text.choosePage : text.noPageSteps;
    return;
  }
  const { done, seconds, current } = stateOf(selected);
  const spent = formatSpent(seconds);
  barText.textContent = `${nameOf(selected.page)} ${column.title}${spent && ` ${spent}`}`;
  barDone.textContent = done ? text.undone : text.done;
  barStart.textContent = current && data.running ? text.pause : text.start;
}

/** null なら隠す */
export function renderPages(next: PageTable | null) {
  const opening = !data && next !== null;
  data = next;
  table.hidden = bar.hidden = !next;
  if (!next) {
    selected = null;
    return;
  }
  const nextShape = JSON.stringify([next.pages, next.columns.map((c) => [c.id, c.title])]);
  if (nextShape !== shape) build();
  shape = nextShape;
  if (opening) selected = next.current;
  if (selected && !buttons.has(key(selected))) selected = null;
  paint();
  if (opening && selected) buttons.get(key(selected))?.scrollIntoView({ block: "center" });
}

export function startPages() {
  barDone.addEventListener("click", () => selected && toggleDone(selected));
  barStart.addEventListener("click", () => {
    if (selected) void invoke("start_page", { step: selected.step, page: selected.page || null });
  });
}
