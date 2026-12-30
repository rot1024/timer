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
PEAK = 0.93
# 大きいほど、響きの部分まで大きく聞こえる。大きすぎると、つぶれて割れた音になる
DRIVE = 1.5
# 倍音の（高さの比、大きさ、減る速さ）。鐘と木琴の間くらいの音色
PARTIALS = [(1, 1.0, 1.0), (2, 0.55, 1.5), (3, 0.28, 2.2), (4.2, 0.16, 3.5), (6.3, 0.08, 6)]

A5, C6, D6, E6, G6, A6, C7 = 880.0, 1046.5, 1174.7, 1318.5, 1568.0, 1760.0, 2093.0


def tone(out: list[float], start: float, pitch: float, length: float, level: float = 1.0):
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
        out[first + i] += level * attack * release * value


def save(name: str, seconds: float, notes: list[tuple[float, float, float]]):
    out = [0.0] * int(seconds * RATE)
    for start, pitch, length in notes:
        tone(out, start, pitch, length)
    # 音の頭だけが飛び出ないようにならして、全体を大きくする
    top = max(map(abs, out))
    out = [math.tanh(DRIVE * value / top) for value in out]
    scale = PEAK * 32767 / max(map(abs, out))
    data = array.array("h", (round(value * scale) for value in out))
    path = Path(__file__).parent.parent / "src-tauri" / "sounds" / name
    path.parent.mkdir(exist_ok=True)
    with wave.open(str(path), "wb") as file:
        file.setnchannels(1)
        file.setsampwidth(2)
        file.setframerate(RATE)
        file.writeframes(data.tobytes())
    print(path)


# 時間が来たとき: 高い音から下りる「タタタ、ターン」を 2 回。気づかせる音
call = [(0, A6, 0.3), (0.13, A6, 0.3), (0.26, A6, 0.3), (0.42, E6, 0.75)]
save(
    "time-up.wav",
    2.6,
    [*call, *((start + 1.1, pitch, length) for start, pitch, length in call)],
)

# 休憩が終わったとき: 下から上へ登る、明るい音
save(
    "rest-over.wav",
    3.0,
    [
        (0, C6, 0.6),
        (0.18, E6, 0.6),
        (0.36, G6, 0.6),
        (0.54, C7, 1.1),
        (1.2, A5, 0.6),
        (1.38, D6, 0.6),
        (1.56, G6, 0.6),
        (1.74, C7, 1.1),
    ],
)
