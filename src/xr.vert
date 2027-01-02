#version 450
layout(push_constant) uniform Params {
    mat4 transform;
    vec4 crop;
    vec2 margin;
    float aspect;
    int eye;
} pc;
layout(location=0) out vec3 ray;
void main() {
    vec2 uv = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    vec2 p = (uv - .5) * vec2(2., -2.);
    if (pc.eye < 0) {
        // Project a 4:3 spatial screen. Clip the oversized triangle in the fragment shader.
        vec2 fit = min(vec2(1.), vec2(pc.aspect * .75, 4./(3.*pc.aspect)));
        gl_Position = pc.transform * vec4(p * fit, 0., 1.);
        ray = vec3(uv, 1.);
    } else {
        // Inverse projection and rotation only, no eye translation for the distant hemisphere.
        gl_Position = vec4(p, 0., 1.);
        ray = (pc.transform * vec4(p, 1., 1.)).xyz;
    }
    gl_Position.y *= -1.;
}
