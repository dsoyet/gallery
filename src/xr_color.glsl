// Vulkan's YCbCr sampler has already expanded range and applied the matrix.
// RGB is nonlinear here. Return linear light for a single sRGB store.
vec3 to709(vec3 rgb, int primaries) {
    // D65 chromaticities, column-major, in Android ColorAspects numbering.
    if (primaries == 6) // BT.2020
        return mat3(1.660491, -.124550, -.018151,
                   -.587641, 1.132900, -.100579,
                   -.072850, -.008350, 1.118730) * rgb;
    if (primaries == 3) // BT.601 625
        return mat3(1.044043, 0., 0.,
                   -.044043, 1., .011793,
                    0., 0., .988207) * rgb;
    if (primaries == 4) // BT.601 525
        return mat3(.939542, .017772, -.001622,
                    .050181, .965793, -.004369,
                    .010277, .016435, 1.005991) * rgb;
    return rgb;
}

vec3 displayRGB(vec3 sampleRGB, int transfer, int primaries, float peak) {
    vec3 rgb = clamp(sampleRGB, 0., 1.);
    const vec3 luma = vec3(.2126, .7152, .0722);
    if (transfer == 6) {
        // ST 2084 EOTF, absolute cd/m².
        vec3 p = pow(rgb, vec3(32. / 2523.));
        rgb = 10000. * pow(max(p - 3424./4096., 0.) / (2413./128. - 2392./128. * p),
                           vec3(16384. / 2610.));
        rgb = to709(rgb, primaries);
    } else if (transfer == 7) {
        // Inverse HLG OETF and BT.2100 reference 1000 nit OOTF, gamma 1.2.
        vec3 scene = mix((exp((rgb - .55991073) / .17883277) + .28466892) / 12.,
                         rgb * rgb / 3., lessThanEqual(rgb, vec3(.5)));
        scene = to709(scene, primaries);
        rgb = 1000. * scene * pow(max(dot(scene, luma), 0.), .2);
    } else {
        // Preserve the established SDR code values, including untagged video.
        if (transfer == 1) return rgb;
        return mix(pow((rgb + .055) / 1.055, vec3(2.4)), rgb / 12.92,
                   lessThanEqual(rgb, vec3(.04045)));
    }

    // Map peak to white with a smooth luminance shoulder. Reduce only the
    // chroma that would fall outside the SDR cube, preserving neutral greys.
    float y = max(dot(rgb, luma), 0.);
    float scale = (1. + 100. / peak) / (y + 100.);
    float grey = min(y * scale, 1.);
    vec3 chroma = (rgb - y) * scale;
    float low = min(chroma.x, min(chroma.y, chroma.z));
    float high = max(chroma.x, max(chroma.y, chroma.z));
    float gain = min(grey / max(-low, 1e-6), (1. - grey) / max(high, 1e-6));
    return grey + chroma * min(gain, 1.);
}
