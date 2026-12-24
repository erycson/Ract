"""Compares a Ract client capture with its reference image, pixel by pixel.

usage: python pixdiff.py <ract_client.png> <reference.png> <out_prefix>

Both are the client area: shot.ps1 captures only that (PrintWindow with PW_CLIENTONLY), so there is no window frame
to find. The size is the page's: 1280x800 at 100%, 1600x1000 at 125%. The sizes must be equal; check.ps1 checks that
before calling this and sends another size to its SIZE status instead. Writes:
  <out_prefix>-diff.png    the reference with every pixel that differs by more than 24 (of 255) painted red
Prints one line: mismatch=N.NN% changed=N
  mismatch: the share of pixels that differ by more than 24 (of 255), as above
  changed:  the number of pixels that differ at all, on any channel (exact, no threshold)
"""
import sys

from PIL import Image, ImageChops

THRESHOLD = 24

ract = Image.open(sys.argv[1]).convert("RGB")
ref = Image.open(sys.argv[2]).convert("RGB")
prefix = sys.argv[3]
if ract.size != ref.size:
    sys.exit(f"size mismatch: capture {ract.size} vs reference {ref.size}")
W, H = ref.size
diff = ImageChops.difference(ract, ref)
mask = diff.convert("L").point(lambda v: 255 if v > THRESHOLD else 0)
out = ref.copy()
out.paste(Image.new("RGB", ref.size, (255, 0, 0)), mask=mask)
out.save(prefix + "-diff.png")
share = sum(1 for v in mask.get_flattened_data() if v) / (W * H)
# The largest of the three channel differences per pixel: 0 only where the pixel is identical.
red, green, blue = diff.split()
any_channel = ImageChops.lighter(ImageChops.lighter(red, green), blue)
changed = W * H - any_channel.histogram()[0]
print(f"mismatch={share:.2%} changed={changed}")
