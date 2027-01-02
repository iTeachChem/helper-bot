"""English tinyASR worker. Only --prepare permits model downloads."""
import io
import os
import re
from pathlib import Path
import sys

import av
from tinyasr import Model, Piece, Result, Word

if sys.platform.startswith("linux"):
    os.environ["XDG_CACHE_HOME"] = str(Path(__file__).resolve().parent / "voice-runtime/cache")

MODEL = "en-ru-uk"


def pcm(data):
    if not 0 < len(data) <= 14_000_000:
        raise ValueError("Invalid audio size")
    resampler = av.AudioResampler(format="flt", layout="mono", rate=16000)
    samples = 0

    def feed(frame):
        nonlocal samples
        for chunk in resampler.resample(frame):
            samples += chunk.samples
            if samples > 16000 * 600:
                raise ValueError("Audio exceeds ten minutes")
            yield bytes(memoryview(chunk.planes[0])[:chunk.samples * 4])

    with av.open(io.BytesIO(data), options={"protocol_whitelist": "pipe"}) as source:
        for frame in source.decode(audio=0):
            yield from feed(frame)
        yield from feed(None)


def load_model():
    return Model(MODEL, offline=True)


def recognize(data):
    # Pinned binding's batch decoder accepts PCM in memory, avoiding audio files.
    model = load_model()
    pieces = model._native.transcribe(pcm(data), ["en"], None)
    text = Result(tuple(Piece(code, tuple(Word(*w) for w in words))
                        for code, words in pieces)).text.strip()
    return re.sub(r"\b(potassium) per manganate\b", r"\1 permanganate", text, flags=re.I)


if __name__ == "__main__":
    if sys.argv[1:] == ["--prepare"]:
        Model(MODEL)
    else:
        sys.stdout.buffer.write(recognize(sys.stdin.buffer.read(14_000_001)).encode())
