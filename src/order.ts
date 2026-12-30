// 一覧の色と並び順、時間の書き方
import { text } from "./i18n";

type Vec3 = readonly [number, number, number];

// 色は OKLCH（明るさ、鮮やかさ、色相）で計算する。色相を回すので、黄と青の間もくすまずに緑を通る
const RED: Vec3 = [0.58, 0.21, 22];
const YELLOW: Vec3 = [0.87, 0.17, 90];
const BLUE: Vec3 = [0.52, 0.17, 262];
/** 青に届く行（0 から数える）。これより少ないうちは、途中の色で終わる */
const BLUE_ROW = 9;

const mix = (a: Vec3, b: Vec3, t: number) => a.map((v, i) => v + (b[i]! - v) * t) as unknown as Vec3;

/** OKLCH から、線形の sRGB（0 から 1）にする */
function toLinearRgb([lightness, chroma, hue]: Vec3): Vec3 {
  const a = chroma * Math.cos((hue * Math.PI) / 180);
  const b = chroma * Math.sin((hue * Math.PI) / 180);
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ].map((v) => Math.min(1, Math.max(0, v))) as unknown as Vec3;
}

/** 行の背景と文字の色。上から赤 → 黄 → 青と、1 行ごとに少しずつ進む */
export function heat(index: number, count: number): readonly [string, string] {
  // 行が増えて青に届いたら、そこからは全体に広げる
  const t = index / Math.max(BLUE_ROW, count - 1);
  const linear = toLinearRgb(t < 0.5 ? mix(RED, YELLOW, t * 2) : mix(YELLOW, BLUE, t * 2 - 1));
  const rgb = linear.map((v) =>
    Math.round(255 * (v <= 0.0031308 ? v * 12.92 : 1.055 * v ** (1 / 2.4) - 0.055)),
  );
  // 白で読める濃さなら白、そうでなければ黒（このとき黒との差は、必ず 4.6 倍を超える）
  const luminance = 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2];
  const readable = 1.05 / (luminance + 0.05) >= 4.5;
  return [`rgb(${rgb.join(" ")})`, readable ? "#fff" : "#000"];
}

export function moved<T>(items: readonly T[], from: number, to: number): T[] {
  const result = [...items];
  result.splice(to, 0, ...result.splice(from, 1));
  return result;
}

/**
 * つかんでいる行を入れる位置。`y` はつかんでいる行の上端、`heights` はそれ以外の行の高さ。
 * 高さが違う行どうしでも行ったり来たりしないように、つかんでいる行を抜いて詰めた並びで比べる
 */
export function dropIndex(y: number, heights: readonly number[]): number {
  let top = 0;
  let index = 0;
  for (const height of heights) {
    if (y <= top + height / 2) break;
    top += height;
    index++;
  }
  return index;
}

/** 1 分に満たないときは空。`1:05` は 1 時間 5 分 */
export function formatSpent(seconds: number): string {
  if (seconds < 60) return "";
  const minutes = Math.floor(seconds / 60);
  return `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, "0")}`;
}

/** `45分`、`3.8時間`、`16時間` */
export function formatHours(seconds: number): string {
  if (seconds < 3600) return text.minutes(Math.round(seconds / 60));
  const hours = seconds / 3600;
  return text.hours(String(hours < 9.95 ? Number(hours.toFixed(1)) : Math.round(hours)));
}

/** `16〜19時間`。1 時間より短い側があれば、分で出す */
export function formatRange(low: number, high: number): string {
  if (high < 3600) {
    const [from, to] = [Math.floor(low / 60), Math.ceil(high / 60)];
    return from === to ? text.minutes(to) : text.minutesRange(from, to);
  }
  const digits = high < 9.95 * 3600 ? 1 : 0;
  const [from, to] = [low, high].map((v) => String(Number((v / 3600).toFixed(digits))));
  return from === to ? text.hours(to!) : text.hoursRange(from!, to!);
}
