import { invoke } from "@tauri-apps/api/core";
import { lang, text } from "./i18n";

// アプリがウィンドウを作るときに入れておく
type Overlay = { kind: "warning"; minutes: number } | { kind: "alert"; alert: "time" | "work" | "rest" };
type Effort = { title: string | null; streak: number; today: number; overLimit: boolean };
declare global {
  interface Window {
    __OVERLAY__?: Overlay;
  }
}

const FADE_MS = 180;
// 「あと N 分」を出しておく時間
const WARNING_MS = 2000;
// 出た直後は、描いていた続きのペンやキーで押してしまわないように、ボタンを効かせない
const GUARD_MS = 600;

const overlay: Overlay = window.__OVERLAY__ ?? { kind: "alert", alert: "time" };
const message = document.getElementById("message") as HTMLParagraphElement;
const detail = document.getElementById("detail") as HTMLParagraphElement;
const buttons = document.getElementById("buttons") as HTMLDivElement;
const ok = document.getElementById("ok") as HTMLButtonElement;
const other = document.getElementById("other") as HTMLButtonElement;

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

async function fadeOut() {
  document.body.classList.remove("shown");
  await wait(FADE_MS);
}

let markShown = () => {};

document.documentElement.lang = lang;

if (overlay.kind === "warning") {
  message.textContent = text.minutesLeft(overlay.minutes);
  document.body.style.setProperty("--backdrop-opacity", "0.55");
} else {
  document.body.classList.add("alert");
  document.body.style.setProperty("--backdrop-opacity", "0.7");
  buttons.hidden = false;

  let shownAt = Infinity;
  let chosen = false;
  const choose = async (command: string) => {
    if (chosen || performance.now() - shownAt < GUARD_MS || shownAt === Infinity) return;
    chosen = true;
    await fadeOut();
    await invoke(command);
  };
  markShown = () => (shownAt = performance.now());

  // Esc は、何も失わないほうを選ぶ
  const [title, okLabel, okCommand, otherLabel, escCommand] = {
    time: [text.timeUp, text.ok, "dismiss_alert", null, "dismiss_alert"],
    work: [text.takeBreakTitle, text.takeBreak, "take_break", text.extend, "extend_work"],
    rest: [text.restOver, text.resumeWork, "resume_work", text.restMore, "dismiss_alert"],
  }[overlay.alert] as [string, string, string, string | null, string];
  message.textContent = title;
  ok.textContent = okLabel;
  ok.addEventListener("click", () => void choose(okCommand));
  if (otherLabel) {
    other.textContent = otherLabel;
    other.hidden = false;
    other.addEventListener("click", () => void choose(escCommand));
  }
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") void choose(escCommand);
  });

  const effort = await invoke<Effort>("effort");
  if (overlay.alert === "rest" && effort.title) {
    detail.textContent = text.nextTask(effort.title);
    detail.hidden = false;
  }
  if (overlay.alert === "work") {
    if (effort.overLimit) message.textContent = text.enoughToday;
    detail.textContent = text.effort(
      text.minutes(Math.floor(effort.streak / 60)),
      text.minutes(Math.floor(effort.today / 60)),
    );
    detail.hidden = false;
  }
}

document.addEventListener("contextmenu", (event) => event.preventDefault());

// 描き終わってからウィンドウを出してもらい、出てからフェードインする
requestAnimationFrame(async () => {
  await invoke("page_ready");
  document.body.classList.add("shown");
  markShown();

  if (overlay.kind === "warning") {
    await wait(FADE_MS + WARNING_MS);
    await fadeOut();
    await invoke("overlay_done");
  } else {
    ok.focus();
  }
});
