# /// script
# requires-python = "==3.13.*"
# dependencies = ["moderngl==5.13.0"]
# ///
"""Evaluate the production colour function on synthetic GPU vectors."""

import itertools
import json
import math
import struct
from pathlib import Path

import moderngl


def pq(nits):
    p = (nits / 10000) ** (2610 / 16384)
    return ((3424 / 4096 + 2413 / 128 * p) / (1 + 2392 / 128 * p)) ** (2523 / 32)


def hlg(nits):
    p = (nits / 1000) ** (1 / 1.2)
    if p <= 1 / 12:
        return (3 * p) ** 0.5
    return 0.17883277 * math.log(12 * p - 0.28466892) + 0.55991073


def srgb(x):
    return 12.92 * x if x <= 0.0031308 else 1.055 * x ** (1 / 2.4) - 0.055


ctx = moderngl.create_standalone_context(require=430)
out = {"device": ctx.info["GL_RENDERER"]}
source = Path("src/xr_color.glsl").read_text(encoding="utf8")
shader = ctx.compute_shader(
    "#version 430\n"
    + source
    + """
layout(local_size_x = 1) in;
layout(std430,binding=0) buffer Data { vec4 samples[]; };
void main() {
    uint i = gl_GlobalInvocationID.x;
    vec4 c = samples[i];
    samples[i] = vec4(displayRGB(c.rgb, int(c.a), int(c.a) == 3 ? 1 : 6, 1000.), 1.);
}"""
)

# The SDR control uses the same stimulus scale, normalized to [0, 1].
nits = [0, 1, 10, 50, 100, 203, 400, 600, 800, 1000]
bars = [
    (203, 0, 0),
    (0, 203, 0),
    (0, 0, 203),
    (0, 203, 203),
    (203, 0, 203),
    (203, 203, 0),
]
colors = [(x, x, x) for x in nits] + bars
for name, transfer, encode in [
    ("SDR", 3, lambda x: srgb(x / 1000)),
    ("PQ", 6, pq),
    ("HLG", 7, hlg),
]:
    buf = ctx.buffer(
        b"".join(struct.pack("4f", *map(encode, c), transfer) for c in colors)
    )
    buf.bind_to_storage_buffer(0)
    shader.run(group_x=len(colors))
    values = [v[:3] for v in struct.iter_unpack("4f", buf.read())]
    buf.release()
    assert all(-1e-4 <= v <= 1.0001 for rgb in values for v in rgb)
    neutrals = values[: len(nits)]
    expected = [x / 1000 if transfer == 3 else 1.1 * x / (100 + x) for x in nits]
    error = max(abs(v - y) for y, rgb in zip(expected, neutrals) for v in rgb)
    assert error < 0.0001, (name, error)
    assert all(x[0] < y[0] for x, y in itertools.pairwise(neutrals))
    samples = values[len(nits) :]
    for bar, rgb in zip(bars, samples):
        high = min(v for i, v in zip(bar, rgb) if i)
        low = max(v for i, v in zip(bar, rgb) if not i)
        assert high > low
    out[name] = {
        "max_abs_error": error,
        "nits": nits,
        "grey": [round(srgb(v[0]) * 255) for v in neutrals],
        "bars": [[round(srgb(v) * 255) for v in rgb] for rgb in samples],
    }
print(json.dumps(out))
Path("dist").mkdir(exist_ok=True)
Path("dist/hdr-gpu.json").write_text(json.dumps(out, indent=2) + "\n")
