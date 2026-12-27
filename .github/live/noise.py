"""Two programs' sounds: noise that repeats every 65536 frames, one seed each."""
import sys
import wave

import numpy as np

PERIOD = 65536


def noise(seed):
    rng = np.random.default_rng(seed)
    bins = np.fft.rfft(rng.standard_normal(PERIOD))
    hz = np.fft.rfftfreq(PERIOD, 1 / 48000)
    bins[(hz < 100) | (hz > 9000)] = 0
    one = np.fft.irfft(bins, PERIOD)
    return 0.06 * one / one.std()


APP, OTHER = noise(1), noise(2)

if __name__ == "__main__":
    for name, one in (("app", APP), ("other", OTHER)):
        with wave.open(f"{sys.argv[1]}/{name}.wav", "wb") as f:
            f.setnchannels(2)
            f.setsampwidth(2)
            f.setframerate(48000)
            samples = np.round(np.tile(one, 80) * 32767).astype("<i2")
            f.writeframes(np.repeat(samples, 2).tobytes())
