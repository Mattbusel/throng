"""Assemble frames from e2e/gif.mjs into a small looping GIF.

    python e2e/gif.py <framesDir> <out.gif> [width=960] [fps=10]
"""
import glob
import os
import sys

from PIL import Image

frames_dir, out = sys.argv[1], sys.argv[2]
width = int(sys.argv[3]) if len(sys.argv) > 3 else 960
fps = int(sys.argv[4]) if len(sys.argv) > 4 else 10
paths = sorted(glob.glob(os.path.join(frames_dir, "f*.png")))
frames = []
for p in paths:
    im = Image.open(p).convert("RGB")
    h = round(im.height * width / im.width)
    frames.append(im.resize((width, h), Image.LANCZOS))
# One shared palette from the middle frame keeps colours steady and the file small.
pal = frames[len(frames) // 2].quantize(colors=128, method=Image.Quantize.MEDIANCUT)
q = [f.quantize(palette=pal, dither=Image.Dither.NONE) for f in frames]
q[0].save(out, save_all=True, append_images=q[1:], duration=int(1000 / fps), loop=0, optimize=True, disposal=1)
print(f"{out}: {len(q)} frames, {os.path.getsize(out) / 1e6:.2f} MB")
