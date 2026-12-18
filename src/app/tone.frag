#version 100
precision highp float;
varying vec2 v_texcoord;
uniform sampler2D tex;
uniform float transfer;

vec3 pq(vec3 v) {
    vec3 p = pow(v, vec3(32.0 / 2523.0));
    return 10000.0 * pow(max(p - 3424.0/4096.0, 0.0) /
        (2413.0/128.0 - (2392.0/128.0)*p), vec3(16384.0/2610.0));
}

vec3 hlg(vec3 v) {
    vec3 scene = mix(v*v / 3.0, (exp((v - 0.55991073) / 0.17883277)
        + 0.28466892) / 12.0, step(vec3(0.5), v));
    return 1000.0 * scene * pow(dot(scene, vec3(0.2627, 0.6780, 0.0593)), 0.2);
}

void main() {
    vec4 pixel = texture2D(tex, v_texcoord);
    if (transfer < 0.5) {
        gl_FragColor = pixel;
        return;
    }
    vec3 light = transfer < 1.5 ? pq(pixel.rgb) : hlg(pixel.rgb);
    vec3 rgb = mat3(1.66049, -0.12455, -0.01815,
                    -0.58764, 1.13290, -0.10058,
                    -0.07285, -0.00835, 1.11873) * light;
    // Compress highlights by luminance to preserve hue.
    float y = dot(light, vec3(0.2627, 0.6780, 0.0593));
    vec3 linear = clamp(rgb / (y + 60.0), 0.0, 1.0);
    vec3 srgb = mix(12.92 * linear, 1.055 * pow(linear, vec3(1.0/2.4)) - 0.055,
                    step(vec3(0.0031308), linear));
    gl_FragColor = vec4(srgb, pixel.a);
}
