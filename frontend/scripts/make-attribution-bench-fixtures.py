"""Build deterministic attribution fixtures from the bundled fictional speech."""

import argparse
import array
import json
import math
import random
import sys
from pathlib import Path

RATE = 16_000
SOURCE = Path(__file__).resolve().parents[1] / "src-tauri/src/audio/pc_test_samples"


def frame(milliseconds):
    return milliseconds * RATE // 1000


def at_level(samples, dbfs):
    rms = math.sqrt(sum(sample * sample for sample in samples) / len(samples))
    gain = 10 ** (dbfs / 20) / rms
    return [sample * gain for sample in samples]


def excerpt(language, start_ms, end_ms, dbfs):
    audio = array.array("h")
    audio.frombytes((SOURCE / f"{language}.s16le").read_bytes())
    if sys.byteorder != "little":
        audio.byteswap()
    return at_level(audio[frame(start_ms) : frame(end_ms)], dbfs)


def noise(duration_ms, dbfs, seed, low_hz=250, high_hz=4000, burst=False):
    rng = random.Random(seed)
    low, high = (1 - math.exp(-math.tau * hz / RATE) for hz in (low_hz, high_hz))
    dc = filtered = 0.0
    samples = []
    length = frame(duration_ms)
    for index in range(length):
        sample = rng.uniform(-1.0, 1.0)
        filtered += high * (sample - filtered)
        dc += low * (filtered - dc)
        envelope = math.sin(math.pi * index / length) if burst else 1.0
        samples.append((filtered - dc) * envelope)
    return at_level(samples, dbfs)


class Scene:
    def __init__(self, name, duration_ms):
        self.name = name
        self.tracks = {source: [0.0] * frame(duration_ms) for source in ("mic", "system")}
        self.speech = []

    def mix(self, source, start_ms, samples, *, speech=False):
        start = frame(start_ms)
        end = start + len(samples)
        track = self.tracks[source]
        if end > len(track):
            raise ValueError(f"{self.name}: {source} clip extends past the scene")
        for index, sample in enumerate(samples, start):
            track[index] += sample
        if speech:
            self.speech.append(
                {"source": source, "start_ms": start_ms, "end_ms": end * 1000 // RATE}
            )

    def write(self, directory):
        for source, samples in self.tracks.items():
            pcm = array.array("h", (round(sample * 32768) for sample in samples))
            if sys.byteorder != "little":
                pcm.byteswap()
            with (directory / f"{self.name}.{source}.s16le").open("xb") as output:
                pcm.tofile(output)
        return {"name": self.name, "speech": self.speech}


def scenes():
    # Crop at gaps in the bundled 16 kHz excerpts. The initial German greeting
    # is also used as the short quiet reply.
    participant = excerpt("en", 5000, 9100, -26)
    sentence = excerpt("en", 1180, 4590, -26)
    quiet_reply = excerpt("de", 0, 750, -42)

    # A quiet mic and an open call with a faint remote noise floor.
    scene = Scene("participant-with-breaths", 22_100)
    scene.mix("mic", 0, noise(22_100, -78, seed=1))
    scene.mix("system", 0, noise(22_100, -49, seed=2))
    scene.mix("system", 18_000, participant, speech=True)
    for start_ms, duration_ms, dbfs in [(510, 180, -30), (1730, 340, -27), (3080, 480, -25)]:
        scene.mix("mic", 18_000 + start_ms, noise(duration_ms, dbfs, seed=start_ms, burst=True))
    yield scene

    # A quieter downlink after an open-call lead-in, with a single loud breath
    # close to the microphone that straddles a mixer window boundary.
    scene = Scene("close-mic-breath-quiet-call", 28_100)
    scene.mix("mic", 0, noise(28_100, -86, seed=5))
    scene.mix("system", 0, noise(28_100, -42, seed=6))
    scene.mix("system", 24_000, at_level(participant, -32), speech=True)
    scene.mix("mic", 26_940, noise(250, -20, seed=7, burst=True))
    yield scene

    for attenuation in (15, 20, 25):
        scene = Scene(f"speaker-bleed-{attenuation}db", 8140)
        scene.mix("mic", 0, noise(8140, -75, seed=3))
        scene.mix("system", 4000, participant, speech=True)
        gain = 10 ** (-attenuation / 20)
        scene.mix("mic", 4035, [sample * gain for sample in participant])
        yield scene

    scene = Scene("quiet-reply", 2750)
    scene.mix("mic", 2000, quiet_reply, speech=True)
    yield scene

    scene = Scene("interruption", 6820)
    scene.mix("system", 2000, sentence, speech=True)
    scene.mix("mic", 4730, excerpt("de", 9250, 11_340, -33), speech=True)
    yield scene

    for gap_ms in (250, 550):
        reply_start = 5410 + gap_ms
        scene = Scene(f"quiet-follow-up-{gap_ms}ms", reply_start + 750)
        scene.mix("system", 2000, sentence, speech=True)
        scene.mix("mic", reply_start, quiet_reply, speech=True)
        yield scene

    scene = Scene("steady-system-noise", 14_340)
    scene.mix("system", 0, noise(14_340, -28, seed=4))
    scene.mix("mic", 12_000, excerpt("de", 5000, 6340, -41), speech=True)
    yield scene

    scene = Scene("participant-after-digital-silence", 124_100)
    scene.mix("system", 120_000, participant, speech=True)
    yield scene


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    manifest = [scene.write(args.output) for scene in scenes()]
    with (args.output / "attribution.json").open("x", encoding="utf-8") as output:
        json.dump(manifest, output, indent=2)
        output.write("\n")


if __name__ == "__main__":
    main()
