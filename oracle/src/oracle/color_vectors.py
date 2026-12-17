"""Write test vectors for Marge's colour maths by running the oracle's own code.

Run with the oracle's Python, which has Home Assistant installed:

    oracle/.cache/ha-<version>/venv/bin/python -I oracle/src/oracle/color_vectors.py OUT.json

Every input is a value Home Assistant's light code can pass to the function.
Outputs are what the pinned release returns, or null where it raises.
"""

import colorsys
import json
import math
import random
import sys

from homeassistant.util import color as cu
from homeassistant.util.scaling import scale_to_ranged_value

rng = random.Random(4)


def call(f, *args):
    try:
        out = f(*args)
    except ZeroDivisionError:
        return None
    return list(out) if isinstance(out, tuple) else out


def floats(lo, hi, n):
    return [rng.uniform(lo, hi) for _ in range(n)]


channels = sorted({0, 1, 2, 3, 127, 128, 254, 255, *rng.sample(range(256), 12)})
rgb = [(r, g, b) for r in channels[::3] for g in channels[::2] for b in channels]
rgb += [tuple(rng.randrange(256) for _ in range(3)) for _ in range(300)]
odd_rgb = [(300, -5, 0), (12, 3, 1), (256, 256, 256), (-1, -1, -1)]
xy = [(x / 50, y / 50) for x in range(51) for y in range(51)] + list(zip(floats(0, 1, 300), floats(0, 1, 300)))
xy += [(0.1, 0.1858), (0.3, 0.4), (0.6915, 0.3083), (0.25, 0.25)]
hs = [(h, s) for h in [0, 0.5, 30, 59.9, 60, 120, 180, 239.99, 240, 300, 359.999, 360] for s in [0, 0.1, 50, 99.9, 100]]
hs += list(zip(floats(0, 360, 400), floats(0, 100, 400))) + [(400, 150), (-30, 50.12345), (12.3456, 78.9), (720, 10)]
kelvins = [0, 1, 999, 1000, 1500, 2000, 2702, 2950.5, 3000, 3333, 4000, 6500, 6535, 6600, 6601, 10000, 39999, 40000, 50000]
kelvins += floats(800, 42000, 300) + list(range(1000, 12000, 97))
ranges = [(2000, 6535), (2700, 6500), (2500, 6000), (2000, 2000), (153, 500)]
rgbw = [tuple(rng.randrange(256) for _ in range(4)) for _ in range(300)] + [(0, 0, 0, 0), (255, 0, 0, 100), (1, 2, 3, 4)]
rgbww = [tuple(rng.randrange(256) for _ in range(5)) for _ in range(300)] + [(0, 0, 0, 0, 0), (255, 0, 0, 10, 100)]
rounding = floats(-400, 400, 2000) + [0.0625, 0.0005, 0.0015, 2.675, 1.0005, -0.0005, 116.6665, 0.0004999999, 1e-7, -1e-9]

v = {
    "rgb_to_xy": [[list(c), call(cu.color_RGB_to_xy, *c)] for c in rgb + odd_rgb],
    "rgb_to_hs": [[list(c), call(cu.color_RGB_to_hs, *c)] for c in rgb + odd_rgb],
    "xy_to_rgb": [[list(c), call(cu.color_xy_to_RGB, *c)] for c in xy],
    "xy_to_hs": [[list(c), call(cu.color_xy_to_hs, *c)] for c in xy],
    "hs_to_rgb": [[list(c), call(cu.color_hs_to_RGB, *c)] for c in hs],
    "hs_to_xy": [[list(c), call(cu.color_hs_to_xy, *c)] for c in hs],
    "rgb_to_rgbw": [[list(c), call(cu.color_rgb_to_rgbw, *c)] for c in rgb],
    "rgbw_to_rgb": [[list(c), call(cu.color_rgbw_to_rgb, *c)] for c in rgbw],
    "rgb_to_rgbww": [[[*c, *k], call(cu.color_rgb_to_rgbww, *c, *k)] for c in rgb[::4] for k in ranges[:3]],
    "rgbww_to_rgb": [[[*c, *k], call(cu.color_rgbww_to_rgb, *c, *k)] for c in rgbww for k in ranges[:3]],
    "temperature_to_rgb": [[k, call(cu.color_temperature_to_rgb, k)] for k in kelvins],
    "temperature_to_hs": [[k, call(cu.color_temperature_to_hs, k)] for k in kelvins],
    "temperature_to_rgbww": [[[t, b, *k], call(cu.color_temperature_to_rgbww, t, b, *k)]
                             for t in [1000, 2000, 2700, 3000, 4000, 5000, 6500, 9000] for b in [1, 100, 128, 255]
                             for k in ranges[:4]],
    "xy_to_temperature": [[list(c), call(cu.color_xy_to_temperature, *c)] for c in xy],
    "mired_to_kelvin": [[m, call(cu.color_temperature_mired_to_kelvin, m)] for m in [1, 100, 153, 250, 300, 333.3, 370, 500, 1000, 0.5]],
    "kelvin_to_mired": [[k, call(cu.color_temperature_kelvin_to_mired, k)] for k in [1, 1000, 2000, 2500, 2700, 4000, 6535, 10000, 0.5]],
    "round3": [[x, round(x, 3)] for x in rounding],
    "round6": [[x, round(x, 6)] for x in rounding + floats(0, 1, 500)],
    "hsv_from_colorsys": [[[r, g, b], list(colorsys.rgb_to_hsv(r, g, b))] for r, g, b in zip(floats(-0.5, 1.5, 300), floats(-0.5, 1.5, 300), floats(-0.5, 1.5, 300))],
    "device_to_brightness": [[[s, x], min(255, max(1, round(scale_to_ranged_value((1, s), (1, 255), x))))]
                             for s in [1, 100, 254, 255, 1000] for x in [*range(1, 300, 3), 0.4, 0.6, 2.5, -1]],
    "brightness_to_device": [[[s, b], max(round(cu.brightness_to_value((1, s), b)), 1)] for s in [1, 100, 254, 255, 1000] for b in range(1, 256)],
}
with open(sys.argv[1], "w") as f:
    json.dump({"home_assistant": __import__("homeassistant.const").const.__version__, **v}, f)
print({k: len(x) for k, x in v.items() if isinstance(x, list)})
