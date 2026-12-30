// 振り返り。1 つの TODO の見込みとまとめと、日ごとの記録
import { invoke } from "@tauri-apps/api/core";
import { text } from "./i18n";
import { formatHours, formatRange, formatSpent } from "./order";
import type { Cell } from "./pages";

type Range = { low: number; mean: number; high: number };
type StepReview = {
  id: number;
  title: string;
  seconds: number;
  perPage: boolean;
  done: number;
  total: number;
  average: number | null;
  shortest: number | null;
  longest: number | null;
  /** 残りの見込み。目安になる記録がなければ null */
  remaining: Range | null;
};
export type Review = {
  seconds: number;
  other: number;
  /** 作業した日（`YYYY-MM-DD`、古い順） */
  days: string[];
  steps: StepReview[];
  remaining: Range | null;
  /** 見込みに入っていない工程 */
  unknown: string[];
  /** 番号ごとの工程のうち、残りがいちばん長いもの */
  usual: { step: string; seconds: number } | null;
  today: string;
  due: string | null;
  daysLeft: number | null;
  pace: number | null;
  available: number | null;
  rushedFrom: string | null;
};
export type Wave = {
  days: { date: string; seconds: number; tasks: { title: string; seconds: number }[] }[];
  longest: { date: string; seconds: number } | null;
  first: string | null;
  today: string;
};
export type ReviewView = {
  task: number;
  done: boolean;
  review: Review;
  cells: Cell[];
  /** 工程の画面と同じ色にする */
  color: (step: number) => string;
};

/** 1 度に出す日数 */
export const WAVE_DAYS = 14;
/** 番号ごとの重さの、1 行の数 */
const STRIP_COLUMNS = 24;

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const reviewEl = $("review");
const forecast = $("forecast");
const due = $<HTMLInputElement>("due");
const rushed = $<HTMLSelectElement>("rushed");
const waveEl = $("wave");
const bars = $("wave-bars");

let view: ReviewView | null = null;
/** 選んでいる日 */
let selected: string | null = null;

function el(tag: string, className = "", content = "") {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = content;
  return node;
}

/** 左に見出し、右に値 */
function pair(name: string, value: string) {
  const row = el("div", "pair");
  row.append(el("span", "", name), el("span", "value", value));
  return row;
}

/** `2026-12-05` を `12/5` にする */
const shortDay = (day: string) => day.split("-").slice(1).map(Number).join("/");

// ---- 1 つの TODO ----

/** 期限に間に合いそうか */
function verdict({ remaining, available, usual, daysLeft }: Review): [string, string] | null {
  if (daysLeft !== null && daysLeft < 0) return ["late", text.overdue(-daysLeft)];
  if (!remaining || available === null) return null;
  if (available >= remaining.high) return ["ok", text.fits];
  const tight = available >= remaining.low;
  const short = formatRange(Math.max(0, remaining.low - available), remaining.high - available);
  const lines = [tight ? text.tight : text.short(short)];
  // 残り全体を同じ割合で縮めたときの、1 つあたり
  if (usual !== null && available > 0 && available < remaining.mean) {
    const each = Math.floor((usual.seconds * available) / remaining.mean / 60);
    if (each > 0) lines.push(text.fitEach(usual.step, each, Math.round(usual.seconds / 60)));
  }
  return [tight ? "tight" : "late", lines.join("\n")];
}

function renderForecast({ review }: ReviewView) {
  const { remaining, pace, unknown } = review;
  const nodes: HTMLElement[] = [];
  if (remaining) {
    nodes.push(el("p", "label", text.remaining));
    nodes.push(el("p", "big", formatRange(remaining.low, remaining.high)));
    if (pace) {
      const days = [remaining.low, remaining.high].map((v) => Math.max(1, Math.ceil(v / pace)));
      nodes.push(el("p", "label", text.pace(formatHours(pace), days[0]!, days[1]!)));
    }
  } else if (unknown.length > 0) {
    nodes.push(el("p", "label", text.noForecast));
  }
  if (remaining && unknown.length > 0) {
    nodes.push(el("p", "label", text.notInForecast(unknown.join(text.comma))));
  }
  forecast.replaceChildren(...nodes);

  const result = verdict(review);
  $("verdict").hidden = !result;
  $("verdict").className = result?.[0] ?? "";
  $("verdict").textContent = result?.[1] ?? "";
}

function stepRow(step: StepReview, longest: number, color: string, finished: boolean) {
  const row = el("div", "step-review");
  const bar = el("div", "bar");
  bar.style.width = `${(step.seconds / longest) * 100}%`;
  bar.style.backgroundColor = color;
  const detail = [];
  if (step.average !== null) detail.push(text.average(Math.round(step.average / 60)));
  if (!finished && step.remaining && step.done < step.total) {
    const { low, high } = step.remaining;
    detail.push(text.left(step.perPage ? step.total - step.done : null, formatRange(low, high)));
  }
  row.append(pair(step.title, formatSpent(step.seconds) || "–"), bar);
  if (detail.length > 0) row.append(el("p", "label", detail.join(text.separator)));
  if (step.shortest !== null && step.longest !== null) {
    row.title = text.spread(Math.round(step.shortest / 60), Math.round(step.longest / 60));
  }
  return row;
}

/** 番号ごとの重さ。濃いほど長い */
function strip(step: StepReview, cells: Cell[], color: string) {
  const own = new Map(cells.filter((c) => c.step === step.id).map((c) => [c.page, c.seconds]));
  const values = Array.from({ length: step.total }, (_, i) => own.get(i + 1) ?? 0);
  const longest = Math.max(...values);
  if (longest < 60) return null;
  const row = el("div", "strip");
  const grid = el("div", "strip-cells");
  grid.style.gridTemplateColumns = `repeat(${Math.min(step.total, STRIP_COLUMNS)}, minmax(0, 1fr))`;
  for (const [i, seconds] of values.entries()) {
    const cell = el("span");
    if (seconds > 0) {
      const strength = Math.round(15 + (85 * seconds) / longest);
      cell.style.backgroundColor = `color-mix(in srgb, ${color} ${strength}%, var(--back))`;
    }
    cell.title = `${text.page(i + 1)} ${formatSpent(seconds) || "–"}`;
    grid.append(cell);
  }
  const heaviest = `${text.page(values.indexOf(longest) + 1)} ${formatSpent(longest)}`;
  row.append(pair(step.title, text.heaviest(heaviest)), grid);
  return row;
}

/** null なら隠す */
export function renderReview(next: ReviewView | null) {
  view = next;
  reviewEl.hidden = !next;
  if (!next) return;
  const { review, cells, color, done } = next;
  const { days, steps } = review;

  forecast.hidden = $("due-row").hidden = done;
  $("verdict").hidden = true;
  if (!done) renderForecast(next);
  // 書いている途中の日付を消さない
  if (document.activeElement !== due) due.value = review.due ?? "";
  $("due-clear").hidden = !review.due;

  $("review-total").textContent = formatSpent(review.seconds) || "–";
  const [first, last] = [days[0], days.at(-1)];
  $("review-period").textContent =
    first && last ? text.period(shortDay(first), shortDay(last), days.length) : "";

  const longest = Math.max(1, ...steps.map((step) => step.seconds));
  $("review-steps").replaceChildren(...steps.map((s) => stepRow(s, longest, color(s.id), done)));
  if (steps.length > 0 && review.other >= 60) {
    $("review-steps").append(pair(text.otherTime, formatSpent(review.other)));
  }

  const strips = steps.filter((s) => s.perPage).map((s) => strip(s, cells, color(s.id)));
  const shown = strips.filter((s) => s !== null);
  $("strips-head").hidden = shown.length === 0;
  $("strips").replaceChildren(...shown);

  $("rushed-row").hidden = !steps.some((s) => s.done > 0) || days.length < 2;
  const none = new Option(text.notRushed, "");
  rushed.replaceChildren(none, ...days.map((d) => new Option(text.rushedFrom(shortDay(d)), d)));
  // 記録が消えて、その日の作業がなくなっていることもある
  if (review.rushedFrom && !days.includes(review.rushedFrom)) {
    rushed.append(new Option(text.rushedFrom(shortDay(review.rushedFrom)), review.rushedFrom));
  }
  rushed.value = review.rushedFrom ?? "";
}

function saveDue(day: string | null) {
  if (view && day !== view.review.due) void invoke("set_due", { task: view.task, day });
}

// ---- 日ごとの記録 ----

export function renderWave(wave: Wave | null, limit: number) {
  waveEl.hidden = !wave;
  if (!wave) {
    selected = null;
    return;
  }
  const { days, longest, first, today } = wave;
  if (!days.some((d) => d.date === selected)) selected = null;
  $("wave-range").textContent = `${shortDay(days[0]!.date)} – ${shortDay(days.at(-1)!.date)}`;
  $<HTMLButtonElement>("wave-next").disabled = days.at(-1)!.date >= today;
  $<HTMLButtonElement>("wave-prev").disabled = !first || days[0]!.date <= first;

  const top = Math.max(3600, limit, ...days.map((d) => d.seconds));
  const columns = days.map((day) => {
    const column = document.createElement("button");
    column.type = "button";
    column.setAttribute("aria-pressed", String(day.date === selected));
    column.title = `${shortDay(day.date)} ${formatSpent(day.seconds) || "–"}`;
    column.setAttribute("aria-label", column.title);
    const plot = el("span", "plot");
    const bar = el("span", "bar");
    bar.style.height = `${(day.seconds / top) * 100}%`;
    plot.append(bar);
    column.append(plot, el("span", "day", String(Number(day.date.slice(8)))));
    column.addEventListener("click", () => {
      selected = selected === day.date ? null : day.date;
      renderWave(wave, limit);
      const index = days.indexOf(day);
      (bars.querySelectorAll("button")[index] as HTMLButtonElement | undefined)?.focus();
    });
    return column;
  });
  bars.replaceChildren(...columns);
  const line = $("wave-limit");
  line.hidden = limit === 0;
  line.style.setProperty("--at", String(limit / top));
  $("wave-limit-text").textContent = text.limit(formatHours(limit));

  const day = days.find((d) => d.date === selected);
  const details: HTMLElement[] = [];
  if (day) {
    details.push(pair(shortDay(day.date), formatSpent(day.seconds) || text.noWork));
    details.push(...day.tasks.map((t) => pair(t.title, formatSpent(t.seconds) || "–")));
    details[0]!.classList.add("strong");
  } else {
    const total = days.reduce((sum, d) => sum + d.seconds, 0);
    const most = days.reduce((a, b) => (b.seconds > a.seconds ? b : a));
    // 記録を始める前と、まだ終わっていない今日は数えない
    const off = days.filter((d) => first && d.date > first && d.date < today && !d.seconds);
    details.push(pair(text.totalTime, formatSpent(total) || "–"));
    details[0]!.classList.add("strong");
    if (most.seconds >= 60) {
      details.push(pair(text.longestDay(shortDay(most.date)), formatSpent(most.seconds)));
    }
    if (longest && longest.seconds >= 60) {
      details.push(pair(text.longestRun(shortDay(longest.date)), formatSpent(longest.seconds)));
    }
    details.push(pair(text.daysOff, text.days(off.length)));
  }
  $("wave-detail").replaceChildren(...details);
}

export function startReview() {
  $("due-label").textContent = text.due;
  due.setAttribute("aria-label", text.due);
  $("due-clear").textContent = text.clear;
  $("strips-head").textContent = text.weights;
  $("rushed-label").textContent = text.rushed;
  rushed.setAttribute("aria-label", text.rushed);
  $("rushed-note").textContent = text.rushedNote;
  // 年を打っている途中の `0002-01-01` などは保存しない
  due.addEventListener("change", () => {
    if (due.value >= "2000") saveDue(due.value);
  });
  due.addEventListener("blur", () => {
    if (view && !due.value) due.value = view.review.due ?? "";
  });
  $("due-clear").addEventListener("click", () => saveDue(null));
  rushed.addEventListener("change", () => {
    if (view) void invoke("set_rushed_from", { task: view.task, day: rushed.value || null });
  });
}
