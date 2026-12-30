#!/usr/bin/env python3
"""最初から入っている音（src-tauri/sounds/*.wav）を作る。標準ライブラリだけで動く。

    python3 scripts/make-sounds.py

ここで作るのは 1 回分で、アプリが何回かつなげて鳴らす。つなげられるように、終わりは無音にしてある。音量は、割れない範囲でいちばん大きくする。
"""

import array
import math
import wave
from pathlib import Path

RATE = 44100
# 大きいほど、響きの部分まで大きく聞こえる。大きすぎると、つぶれて割れた音になる
DRIVE = 1.5
# 倍音の（高さの比、大きさ、減る速さ）。鐘と木琴の間くらいの音色
PARTIALS = [(1, 1.0, 1.0), (2, 0.55, 1.5), (3, 0.28, 2.2), (4.2, 0.16, 3.5), (6.3, 0.08, 6)]

A5, C6, D6, E6, G6, C7 = 880.0, 1046.5, 1174.7, 1318.5, 1568.0, 2093.0


def tone(out: list[float], start: float, pitch: float, length: float):
    """1 つの音を足す。`length` は、ほとんど聞こえなくなるまでの秒数"""
    first = int(start * RATE)
    count = min(int(length * RATE), len(out) - first)
    for i in range(count):
        t = i / RATE
        attack = min(1, t / 0.003)
        release = min(1, (count - i) / (0.02 * RATE))
        value = sum(
            size * math.exp(-3.2 * decay * t / length) * math.sin(2 * math.pi * pitch * ratio * t)
            for ratio, size, decay in PARTIALS
        )
        out[first + i] += attack * release * value


def chirp(out: list[float], start: float, length: float, low: float, high: float):
    """下から上へ駆け上がる「ピュイッ」を足す"""
    first = int(start * RATE)
    count = int(length * RATE)
    phase = 0.0
    for i in range(count):
        phase += 2 * math.pi * low * (high / low) ** (i / (count - 1)) / RATE
        attack = min(1, i / (0.004 * RATE))
        release = min(1, (count - 1 - i) / (0.03 * RATE)) ** 1.5
        value = math.sin(phase) + 0.35 * math.sin(2 * phase) + 0.12 * math.sin(3 * phase)
        out[first + i] += attack * release * value


def save(name: str, out: list[float], peak: float):
    # 音の頭だけが飛び出ないようにならして、全体を大きくする
    top = max(map(abs, out))
    out = [math.tanh(DRIVE * value / top) for value in out]
    scale = peak * 32767 / max(map(abs, out))
    data = array.array("h", (round(value * scale) for value in out))
    path = Path(__file__).parent.parent / "src-tauri" / "sounds" / name
    path.parent.mkdir(exist_ok=True)
    with wave.open(str(path), "wb") as file:
        file.setnchannels(1)
        file.setsampwidth(2)
        file.setframerate(RATE)
        file.writeframes(data.tobytes())
    print(path)


# 時間が来たとき: 作業中に流している音楽に埋もれない音。耳がいちばん敏感な 2〜4 kHz を、
# 高さを動かしながら、拍に乗らない間隔で鳴らす。耳に痛い高さなので、音量は少し抑える
time_up = [0.0] * int(2.6 * RATE)
for start in (0, 0.23, 0.83, 1.06):
    chirp(time_up, start, 0.16, 1900, 3900)
chirp(time_up, 1.29, 0.3, 1900, 4100)
save("time-up.wav", time_up, 0.7)

# 休憩が終わったとき: 下から上へ登る、明るい音
rest_over = [0.0] * int(3.0 * RATE)
for start, pitch, length in [
    (0, C6, 0.6),
    (0.18, E6, 0.6),
    (0.36, G6, 0.6),
    (0.54, C7, 1.1),
    (1.2, A5, 0.6),
    (1.38, D6, 0.6),
    (1.56, G6, 0.6),
    (1.74, C7, 1.1),
]:
    tone(rest_over, start, pitch, length)
save("rest-over.wav", rest_over, 0.93)
