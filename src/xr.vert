#version 450
#include "xr_params.glsl"
layout(location=0) out vec3 ray;
void main() {
    vec2 uv = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    vec2 p = (uv - .5) * vec2(2., -2.);
    if (pc.eye < 0) {
        // Project a 4:3 spatial screen. Clip the oversized triangle in the fragment shader.
        vec2 fit = min(vec2(1.), vec2(pc.aspect * .75, 4./(3.*pc.aspect)));
        if (pc.radians > 0.) {
            // Each instance covers one of 48 equal arcs. Bend only after
            // fitting, so pillarboxing occupies the same physical span.
            const vec2 corners[6] = vec2[6](vec2(0,0), vec2(1,0), vec2(0,1),
                                            vec2(0,1), vec2(1,0), vec2(1,1));
            uv = corners[gl_VertexIndex];
            uv.x = (float(gl_InstanceIndex) + uv.x) / 48.;
            p = (uv - .5) * vec2(2., -2.) * fit;
            float halfArc = pc.radians * .5;
            float angle = p.x * halfArc;
            gl_Position = pc.transform * vec4(sin(angle) / halfArc, p.y,
                                               (1. - cos(angle)) / halfArc, 1.);
        } else {
            gl_Position = pc.transform * vec4(p * fit, 0., 1.);
        }
        ray = vec3(uv, 1.);
    } else {
        // Inverse projection and rotation only, no eye translation for the distant hemisphere.
        gl_Position = vec4(p, 0., 1.);
        ray = (pc.transform * vec4(p, 1., 1.)).xyz;
    }
    gl_Position.y *= -1.;
}
