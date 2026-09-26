"""Measures, in a screen recording of the demo's probe, how far a view marker is from the map in every frame.

The probe (the demo launched with `-probe`) puts an engine-drawn green dot and a view marker's blue ring at the same
point while the map pans by itself. Where both are on screen, their centres must match in every frame, moving or not:
a view drawn a frame apart from the map shows as an offset along the motion.

usage: marker-sync.py recording.mp4 [max_offset_px]
Needs numpy and opencv-python-headless. Exits non-zero if the two are ever further apart than max_offset_px (default
2, the two markers' pixel rounding and the video's compression), or if too few frames show them.
"""
import sys

import cv2
import numpy as np

RADIUS = 90

path = sys.argv[1]
limit = float(sys.argv[2]) if len(sys.argv) > 2 else 2.0
video = cv2.VideoCapture(path)
rows = []
while True:
    ok, frame = video.read()
    if not ok:
        break
    b, g, r = (frame[..., i].astype(int) for i in range(3))
    green = (g > 180) & (r < 90) & (b < 90)
    # Not the status bar (a green battery or signal icon).
    green[: frame.shape[0] // 12] = False
    if green.sum() < 20:
        continue
    gy, gx = np.nonzero(green)
    cx, cy = gx.mean(), gy.mean()
    y0, x0 = int(max(cy - RADIUS, 0)), int(max(cx - RADIUS, 0))
    window = frame[y0 : int(cy + RADIUS), x0 : int(cx + RADIUS)].astype(int)
    blue = (window[..., 0] > 150) & (window[..., 1] < 80) & (window[..., 2] < 80)
    if blue.sum() < 20:
        continue
    by, bx = np.nonzero(blue)
    rows.append((cx, cy, bx.mean() + x0, by.mean() + y0))

moving, still = [], []
prev = None
for gx, gy, bx, by in rows:
    motion = 0.0 if prev is None else float(np.hypot(gx - prev[0], gy - prev[1]))
    (moving if motion > 1 else still).append((bx - gx, by - gy))
    prev = (gx, gy)

worst = 0.0
for name, offsets in (("moving", moving), ("still", still)):
    if not offsets:
        print(f"{name}: no frames")
        continue
    d = np.array(offsets)
    distance = np.hypot(d[:, 0], d[:, 1])
    worst = max(worst, float(distance.max()))
    print(f"{name}: {len(offsets)} frames, offset median {np.median(distance):.2f} px, max {distance.max():.2f} px "
          f"(dx median {np.median(d[:, 0]):+.2f}, dy median {np.median(d[:, 1]):+.2f})")

if len(moving) < 30:
    sys.exit(f"only {len(moving)} frames show the probe moving: the recording or the probe failed")
if worst > limit:
    sys.exit(f"the view marker was {worst:.2f} px from the map (more than {limit} px)")
print(f"view markers move exactly with the map (within {limit} px)")
