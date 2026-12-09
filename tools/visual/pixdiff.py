"""Compares a Ract window capture with a reference image of the same page, pixel by pixel.

usage: python pixdiff.py <ract_window.png> <reference.png> <out_prefix>

The reference is the client area only (a browser capture, or a Ract baseline saved as <prefix>-client.png). The
window capture still has its frame: the client is at (9,38) for a standard 1618x1047 window, otherwise its offset is
searched. Writes:
  <out_prefix>-client.png  the Ract client area, aligned to the reference
  <out_prefix>-diff.png    the reference with every pixel that differs by more than 24 (of 255) painted red
Prints one line: offset=(dx,dy) mismatch=N.NN%   (the share of pixels that differ)
"""
import sys

from PIL import Image, ImageChops

THRESHOLD = 24

ract_win = Image.open(sys.argv[1]).convert("RGB")
ref = Image.open(sys.argv[2]).convert("RGB")
prefix = sys.argv[3]
W, H = ref.size

# The frame is a few px on the sides and a title bar on top; the probe is the middle of the page, downsampled.
probe = (W // 8, H // 8, W - W // 8, H - H // 8)
small = lambda im: im.resize((im.width // 4, im.height // 4))
ref_probe = small(ref.crop(probe))


def mean_diff(dx, dy):
    a = small(ract_win.crop((dx + probe[0], dy + probe[1], dx + probe[2], dy + probe[3])))
    d = ImageChops.difference(a, ref_probe).convert("L")
    return sum(d.get_flattened_data()) / (d.width * d.height)


# A standard window frame puts the client at (9,38); a fixed origin scores a page that sits a few px off as off,
# where a search would hide it by following the content. Other sizes fall back to the search.
if ract_win.size == (W + 18, H + 47):
    dx, dy = 9, 38
else:
    _, dx, dy = min((mean_diff(dx, dy), dx, dy) for dx in range(0, 16) for dy in range(16, 48))
ract = ract_win.crop((dx, dy, dx + W, dy + H))
ract.save(prefix + "-client.png")
mask = ImageChops.difference(ract, ref).convert("L").point(lambda v: 255 if v > THRESHOLD else 0)
out = ref.copy()
out.paste(Image.new("RGB", ref.size, (255, 0, 0)), mask=mask)
out.save(prefix + "-diff.png")
share = sum(1 for v in mask.get_flattened_data() if v) / (W * H)
print(f"offset=({dx},{dy}) mismatch={share:.2%}")
