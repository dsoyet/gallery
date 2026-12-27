struct Vertex {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
    @location(1) @interpolate(flat) projection: vec2f,
    @location(2) @interpolate(flat) luma: vec2f,
}
@vertex fn vs(@location(0) pos: vec2f, @location(1) uv: vec2f, @location(2) projection: vec2f, @location(3) luma: vec2f) -> Vertex {
    return Vertex(vec4f(pos, 0, 1), uv, projection, luma);
}
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@fragment fn fs(v: Vertex) -> @location(0) vec4f {
    var uv = v.uv;
    if v.projection.x > 0.0 {
        // Front-facing 16:9 camera. The uploaded texture covers the visible part of one hemisphere.
        let ray = (2.0 * uv - 1.0) * vec2f(16.0 / 9.0, 1.0) * tan(1.465 / 2.0);
        let longitude = atan2(ray.x, 1.0);
        let latitude = atan2(ray.y, sqrt(1.0 + ray.x * ray.x));
        uv = vec2f(0.5) + v.projection * vec2f(longitude, latitude) / 3.14159265;
    }
    if v.luma.x > 0.0 {
        // Y occupies the top two thirds, U and V share the bottom row.
        let chroma = vec2f((uv.x + 0.5 / f32(textureDimensions(tex).x)) * 0.5, (uv.y + 2.0) / 3.0);
        let y = (textureSampleLevel(tex, linear_sampler, uv * vec2f(1, 2.0/3.0), 0.0).r * 255.0 - 16.0) / 219.0;
        let u = (textureSampleLevel(tex, linear_sampler, chroma, 0.0).r * 255.0 - 128.0) / 224.0;
        let vdiff = (textureSampleLevel(tex, linear_sampler, chroma + vec2f(0.5, 0), 0.0).r * 255.0 - 128.0) / 224.0;
        let rb = y + 2.0 * (1.0 - v.luma) * vec2f(vdiff, u);
        let g = (y - dot(v.luma, rb)) / (1.0 - v.luma.x - v.luma.y);
        return vec4f(rb.x, g, rb.y, 1);
    }
    return vec4f(textureSampleLevel(tex, linear_sampler, uv, 0.0).rgb, 1);
}
