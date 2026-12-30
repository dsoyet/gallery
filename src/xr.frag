#version 450
#include "xr_params.glsl"
#include "xr_color.glsl"
layout(binding=0) uniform sampler2D movie;
layout(location=0) in vec3 ray;
layout(location=0) out vec4 color;
void main() {
    vec2 uv = ray.xy;
    if (pc.eye >= 0) {
        if (ray.z >= 0.) discard;
        uv = .5 + vec2(atan(ray.x, -ray.z), atan(-ray.y, length(ray.xz))) / 3.14159265;
        // Keep the chroma footprint inside the selected half as in video.hlsl.
        uv.x = (float(pc.eye) + clamp(uv.x, 2.*pc.margin.x, 1.-2.*pc.margin.x)) * .5;
    } else if (any(greaterThan(uv, vec2(1.)))) discard;
    uv = pc.crop.xy + clamp(uv, pc.margin, 1. - pc.margin) * pc.crop.zw;
    vec3 rgb = textureLod(movie, uv, 0.).rgb;
    color = vec4(displayRGB(rgb, pc.transfer, pc.primaries, pc.peak), 1.);
}
