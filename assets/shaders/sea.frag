#version 450

// Animated foamy-sea wallpaper built from two layers of a Voronoi diagram.
// The engine passes one frame-global push constant block to every batch:
// time in seconds, then the physical target size. `v_uv` covers the full
// desktop quad, so the shader is resolution-independent.

layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec4 v_color;

layout(location = 0) out vec4 out_color;

layout(push_constant) uniform Frame {
    float time;
    float width;
    float height;
    float padding;
} frame;

float hash21(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

vec2 hash22(vec2 p) {
    float n = hash21(p);
    return vec2(n, hash21(p + 19.19));
}

// Returns (distance to nearest feature, distance to second nearest, cell hash).
vec3 voronoi(vec2 p, float phase) {
    vec2 cell = floor(p);
    vec2 local = fract(p);
    float nearest = 8.0;
    float second = 8.0;
    vec2 nearest_id = cell;

    for (int y = -1; y <= 1; ++y) {
        for (int x = -1; x <= 1; ++x) {
            vec2 offset = vec2(float(x), float(y));
            vec2 site = hash22(cell + offset);
            site = 0.5 + 0.5 * sin(phase + 6.2831853 * site);
            vec2 delta = offset + site - local;
            float distance_sq = dot(delta, delta);
            if (distance_sq < nearest) {
                second = nearest;
                nearest = distance_sq;
                nearest_id = cell + offset;
            } else if (distance_sq < second) {
                second = distance_sq;
            }
        }
    }

    return vec3(sqrt(nearest), sqrt(second), hash21(nearest_id));
}

void main() {
    float aspect = frame.width / max(frame.height, 1.0);
    vec2 p = (v_uv - 0.5) * vec2(aspect, 1.0);
    float t = frame.time;

    // Two counter-moving swells warp the sampling domain, so the static
    // Voronoi cells read as flowing water rather than a fixed mosaic.
    vec2 warp = vec2(
        sin(p.y * 4.2 + t * 0.60) + 0.55 * sin(p.x * 3.1 - t * 0.42),
        cos(p.x * 3.7 - t * 0.51) + 0.55 * cos(p.y * 2.4 + t * 0.33)
    );

    vec2 q1 = p * 3.1 + warp * 0.62;
    vec2 q2 = p * 7.8 + vec2(-t * 0.11, t * 0.09) + warp * 1.15;
    vec3 cells1 = voronoi(q1, t * 0.37);
    vec3 cells2 = voronoi(q2, t * 0.52 + 3.1);

    // Voronoi F2 - F1 is zero on cell borders: those borders become the
    // foam crests. The second layer adds smaller, faster foam detail.
    float edge1 = cells1.y - cells1.x;
    float edge2 = cells2.y - cells2.x;
    float foam = smoothstep(0.24, 0.0, edge1) * 0.95;
    foam += smoothstep(0.17, 0.0, edge2) * 0.45;
    foam *= 0.58 + 0.42 * sin(q1.x * 2.2 + q1.y * 3.1 + t * 0.85);
    foam = clamp(foam + smoothstep(0.94, 1.0, cells2.z) * 0.18, 0.0, 1.0);

    float swell = 0.5 + 0.5 * sin(p.x * 2.1 + p.y * 1.6 + t * 0.23);
    float depth = smoothstep(0.10, 0.92, v_uv.y + 0.16 * sin(q1.x * 0.7 + t * 0.2));

    vec3 abyss = vec3(0.006, 0.030, 0.070);
    vec3 deep = vec3(0.014, 0.115, 0.180);
    vec3 crest = vec3(0.060, 0.480, 0.520);
    vec3 color = mix(abyss, deep, depth);
    color = mix(color, crest, smoothstep(0.62, 1.0, swell) * 0.62);
    color += vec3(0.020, 0.070, 0.085) * foam;

    // Pale, slightly cool foam with a few sun glints on the crests.
    float glint = pow(max(0.0, 1.0 - abs(sin(q2.x * 7.0 + t * 1.7) * sin(q2.y * 7.0 - t * 1.3))), 18.0);
    color += vec3(0.22, 0.34, 0.38) * glint * 0.22;
    color = mix(color, vec3(0.78, 0.94, 0.97), foam * 0.92);

    vec2 vignette = (v_uv - 0.5) * vec2(1.0, 0.82);
    float edge_fade = smoothstep(0.88, 0.16, length(vignette));
    color *= mix(0.52, 1.0, edge_fade);

    out_color = vec4(color, 1.0);
}
