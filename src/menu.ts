// Windows で出すメニュー。ディスプレイいっぱいの透明なウィンドウの中で、ポインタの位置に描く
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { lang } from "./i18n";

type Entry =
  | { kind: "item"; id: string; label: string; checked: boolean | null }
  | { kind: "submenu"; label: string; entries: Entry[] }
  | { kind: "separator" };
type Popup = { x: number; y: number; width: number; height: number; entries: Entry[] };

/** 開いているメニュー。後ろのものほど、内側のサブメニュー */
type Panel = {
  el: HTMLElement;
  opener: HTMLButtonElement | null;
  /** 元のメニューの左に開いたか */
  left: boolean;
};

/** 通りすぎただけのサブメニューは開かない */
const HOVER_MS = 150;
/** 画面の端との間 */
const MARGIN = 8;
/** サブメニューが、元のメニューに重なる幅 */
const OVERLAP = 4;

const ICONS = { check: "M3 8.5l3.2 3.2L13 5", arrow: "M6 3l5 5-5 5" };

let popup: Popup | null = null;
let panels: Panel[] = [];
let hoverTimer = 0;

document.documentElement.lang = lang;

function icon(name: keyof typeof ICONS, visible: boolean) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("class", name);
  if (visible) {
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", ICONS[name]);
    svg.append(path);
  }
  return svg;
}

const itemsOf = (panel: Panel) => [...panel.el.querySelectorAll<HTMLButtonElement>(".item")];

/** 深さ `depth` より内側のサブメニューを閉じる */
function closeAfter(depth: number) {
  clearTimeout(hoverTimer);
  for (const panel of panels.splice(depth + 1)) {
    panel.opener?.setAttribute("aria-expanded", "false");
    panel.el.remove();
  }
}

function createItem(entry: Exclude<Entry, { kind: "separator" }>, depth: number, checks: boolean) {
  const item = document.createElement("button");
  item.type = "button";
  item.className = "item";
  item.tabIndex = -1;
  const label = document.createElement("span");
  label.textContent = entry.label;
  // チェックの付く項目があるメニューでは、文字の左をそろえる
  if (checks) item.append(icon("check", entry.kind === "item" && !!entry.checked));
  item.append(label);

  if (entry.kind === "submenu") {
    item.setAttribute("role", "menuitem");
    item.setAttribute("aria-haspopup", "menu");
    item.setAttribute("aria-expanded", "false");
    item.append(icon("arrow", true));
    const open = () => openSubmenu(item, entry.entries, depth);
    item.addEventListener("click", open);
    item.addEventListener("submenu", () => {
      open();
      const panel = panels[depth + 1];
      if (panel) itemsOf(panel)[0]?.focus();
    });
  } else {
    item.setAttribute("role", entry.checked === null ? "menuitem" : "menuitemcheckbox");
    if (entry.checked !== null) item.setAttribute("aria-checked", String(entry.checked));
    item.addEventListener("click", () => void close(entry.id, true));
  }

  item.addEventListener("pointerenter", () => {
    item.focus();
    clearTimeout(hoverTimer);
    if (item.getAttribute("aria-expanded") === "true") return;
    hoverTimer = window.setTimeout(() => {
      if (entry.kind === "submenu") openSubmenu(item, entry.entries, depth);
      else closeAfter(depth);
    }, HOVER_MS);
  });
  return item;
}

function createPanel(entries: Entry[], depth: number, opener: HTMLButtonElement | null) {
  const el = document.createElement("div");
  el.className = "menu";
  el.tabIndex = -1;
  el.setAttribute("role", "menu");
  const checks = entries.some((entry) => entry.kind === "item" && entry.checked !== null);
  for (const entry of entries) {
    if (entry.kind === "separator") {
      const line = document.createElement("div");
      line.className = "separator";
      line.setAttribute("role", "separator");
      el.append(line);
    } else {
      el.append(createItem(entry, depth, checks));
    }
  }
  document.body.append(el);
  const panel: Panel = { el, opener, left: false };
  panels.push(panel);
  return panel;
}

const clamp = (value: number, size: number, limit: number) =>
  Math.max(MARGIN, Math.min(value, limit - size - MARGIN));

function place(el: HTMLElement, x: number, y: number) {
  el.style.left = `${Math.round(x)}px`;
  el.style.top = `${Math.round(y)}px`;
}

function openSubmenu(opener: HTMLButtonElement, entries: Entry[], depth: number) {
  if (!popup || opener.getAttribute("aria-expanded") === "true") return;
  closeAfter(depth);
  const { el: parent, left: goesLeft } = panels[depth]!;
  const panel = createPanel(entries, depth + 1, opener);
  const { el } = panel;
  opener.setAttribute("aria-expanded", "true");
  const right = parent.offsetLeft + parent.offsetWidth - OVERLAP;
  const left = parent.offsetLeft - el.offsetWidth + OVERLAP;
  const fitsRight = right + el.offsetWidth + MARGIN <= popup.width;
  // 元が左に開いていたら、続けて左に開く。戻ると、その前のメニューに重なるので
  panel.left = !fitsRight || (goesLeft && left >= MARGIN);
  // 項目の高さをそろえる。5 は、内側の余白と枠の分
  const y = parent.offsetTop + opener.offsetTop - 5;
  place(
    el,
    panel.left ? clamp(left, el.offsetWidth, popup.width) : right,
    clamp(y, el.offsetHeight, popup.height),
  );
}

function open(next: Popup) {
  clear();
  popup = next;
  const { el } = createPanel(next.entries, 0, null);
  // 入りきらなければ、ポインタの反対側に開く
  const flipX = next.x + el.offsetWidth + MARGIN > next.width;
  const flipY = next.y + el.offsetHeight + MARGIN > next.height;
  place(
    el,
    clamp(flipX ? next.x - el.offsetWidth : next.x, el.offsetWidth, next.width),
    clamp(flipY ? next.y - el.offsetHeight : next.y, el.offsetHeight, next.height),
  );
  el.focus();
}

function clear() {
  clearTimeout(hoverTimer);
  popup = null;
  panels = [];
  document.body.replaceChildren();
}

async function close(id: string | null, refocus: boolean) {
  if (!popup) return;
  clear();
  // 消えたところを描いてから隠す。次に出したときに、前のメニューが一瞬見えないように
  await Promise.race([
    new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    new Promise((resolve) => setTimeout(resolve, 60)),
  ]);
  // 待っている間に、次のメニューが開いた
  if (popup && id === null) return;
  await invoke("menu_closed", { id, refocus });
}

document.addEventListener("pointerdown", (event) => {
  if (!(event.target as Element).closest(".menu")) void close(null, true);
});
document.addEventListener("contextmenu", (event) => event.preventDefault());

document.addEventListener("keydown", (event) => {
  const depth = panels.length - 1;
  const panel = panels[depth];
  if (!panel) return;
  const items = itemsOf(panel);
  const index = items.indexOf(document.activeElement as HTMLButtonElement);
  const focused = items[index];
  switch (event.key) {
    case "ArrowDown":
      items[(index + 1) % items.length]?.focus();
      break;
    case "ArrowUp":
      items[(Math.max(index, 0) - 1 + items.length) % items.length]?.focus();
      break;
    case "ArrowRight":
    case "Enter":
    case " ":
      if (focused?.hasAttribute("aria-haspopup")) focused.dispatchEvent(new Event("submenu"));
      else if (event.key !== "ArrowRight") focused?.click();
      break;
    case "ArrowLeft":
    case "Escape":
      if (depth > 0) {
        closeAfter(depth - 1);
        panel.opener?.focus();
      } else if (event.key === "Escape") {
        void close(null, true);
      }
      break;
    default:
      return;
  }
  event.preventDefault();
});

await listen<Popup>("menu", ({ payload }) => {
  open(payload);
  void invoke("menu_shown");
});
// ほかのウィンドウに移ったら閉じる
await listen("menu-blur", () => void close(null, false));
await invoke("menu_ready");
