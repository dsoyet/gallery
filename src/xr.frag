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
        float inset = 2. * ((pc.rotation == 90 || pc.rotation == 270) ? pc.margin.y : pc.margin.x);
        uv.x = (float(pc.eye) + clamp(uv.x, inset, 1.-inset)) * .5;
    } else if (any(greaterThan(uv, vec2(1.)))) discard;
    if (pc.rotation == 90) uv = vec2(uv.y, 1. - uv.x);
    else if (pc.rotation == 180) uv = 1. - uv;
    else if (pc.rotation == 270) uv = vec2(1. - uv.y, uv.x);
    uv = pc.crop.xy + clamp(uv, pc.margin, 1. - pc.margin) * pc.crop.zw;
    vec3 rgb = textureLod(movie, uv, 0.).rgb;
    color = vec4(displayRGB(rgb, pc.transfer, pc.primaries, pc.peak), 1.);
    // A linear UNORM Surface lacks the automatic sRGB attachment encoding.
    if (pc.unorm != 0)
        color.rgb = mix(1.055 * pow(max(vec3(0.), color.rgb), vec3(1./2.4)) - .055,
                        12.92 * color.rgb, lessThanEqual(color.rgb, vec3(.0031308)));
}
