import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { lang, text } from "./i18n";
import { rowAt, setMode, startList } from "./list";
import { adjustTime, formatTime, parseTime } from "./time";

type Snapshot = {
  /** overtime は、時間が来て、休憩するか続けるかを待っている */
  mode: "work" | "overtime" | "rest";
  state: "idle" | "running" | "paused" | "finished";
  remaining: number;
  progress: number;
  canEdit: boolean;
  /** 時間が来たことを、画面を覆わずに、このウィンドウを光らせて知らせる */
  glow: boolean;
};

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const remain = $<HTMLButtonElement>("remain");
const edit = $<HTMLInputElement>("edit");
const progress = $<HTMLDivElement>("progress-value");
const toggle = $<HTMLButtonElement>("toggle");
const reset = $<HTMLButtonElement>("reset");

let current: Snapshot | null = null;
let editing = false;

document.documentElement.lang = lang;
if (/Mac/.test(navigator.userAgent)) document.documentElement.dataset.platform = "mac";

function render(snapshot: Snapshot) {
  current = snapshot;
  setMode(
    snapshot.mode === "overtime" || (snapshot.mode === "work" && snapshot.state === "running"),
    snapshot.mode === "rest",
  );
  remain.textContent = formatTime(snapshot.remaining);
  remain.classList.toggle("editable", snapshot.canEdit);
  progress.style.width = `${snapshot.progress * 100}%`;
  toggle.textContent = toggleLabel(snapshot);
  reset.textContent = resetLabel(snapshot.mode);
  document.body.classList.toggle("glow", snapshot.glow);
  document.body.classList.toggle("resting", snapshot.mode === "rest");
}

function resetLabel(mode: Snapshot["mode"]): string {
  if (mode === "rest") return text.endRest;
  // 休憩するか、もう少し続けるかを選ぶ。全画面の表示と同じ
  return mode === "overtime" ? text.extend : text.reset;
}

function toggleLabel({ mode, state }: Snapshot): string {
  if (mode === "rest") return text.resumeWork;
  if (mode === "overtime") return text.takeBreak;
  if (state === "running") return text.pause;
  return state === "paused" ? text.resume : text.start;
}

function beginEdit() {
  if (!current?.canEdit || editing) return;
  editing = true;
  edit.value = remain.textContent ?? "";
  remain.hidden = true;
  edit.hidden = false;
  edit.focus();
  edit.select();
}

async function endEdit(apply: boolean) {
  if (!editing) return;
  editing = false;
  const seconds = apply ? parseTime(edit.value) : null;
  edit.hidden = true;
  remain.hidden = false;
  if (seconds !== null && seconds > 0) {
    render(await invoke<Snapshot>("set_duration", { seconds }));
  }
}

remain.addEventListener("click", beginEdit);
edit.addEventListener("blur", () => void endEdit(true));
edit.addEventListener("keydown", (event) => {
  switch (event.key) {
    case "Enter":
      void endEdit(true);
      break;
    case "Escape":
      void endEdit(false);
      break;
    case "ArrowUp":
    case "ArrowDown": {
      const caret = edit.selectionStart ?? 0;
      const updated = adjustTime(edit.value, caret, event.key === "ArrowUp" ? 1 : -1);
      if (updated !== null) {
        edit.value = updated;
        const position = Math.min(caret, updated.length);
        edit.setSelectionRange(position, position);
      }
      break;
    }
    default:
      return;
  }
  event.preventDefault();
});

// 休憩するか続けるかを選んだあとの表示は、"timer" のイベントで届く
toggle.addEventListener("click", async () => {
  if (current?.mode === "overtime") await invoke("take_break");
  else render(await invoke<Snapshot>("toggle"));
});
reset.addEventListener("click", async () => {
  if (current?.mode === "overtime") await invoke("extend_work");
  else render(await invoke<Snapshot>("reset"));
});

// 光っているときは、どこかを押せば止まる。休憩するかどうかだけは、選ぶまで光らせておく
document.addEventListener("click", (event) => {
  if (!current?.glow || current.mode === "overtime") return;
  if (!toggle.contains(event.target as Node) && !reset.contains(event.target as Node)) {
    void invoke("dismiss_alert");
  }
});

// WebView の右クリックメニューの代わりに、設定のメニューを出す。TODO や工程の行の上では、その行のメニューにする
document.addEventListener("contextmenu", (event) => {
  if (event.target instanceof HTMLInputElement) return;
  event.preventDefault();
  void invoke("show_menu", rowAt(event.target));
});

// Windows のアクセントカラーはアプリから読む。設定を変えたあとに戻ってきたら読み直す
async function applyAccent() {
  const accent = await invoke<string | null>("accent_color");
  if (accent) document.documentElement.style.setProperty("--accent", accent);
}
window.addEventListener("focus", () => void applyAccent());

await listen<Snapshot>("timer", (event) => render(event.payload));
await applyAccent();
render(await invoke<Snapshot>("snapshot"));
await startList();

// 描き終わってから、ウィンドウを出してもらう
requestAnimationFrame(() => void invoke("page_ready"));
