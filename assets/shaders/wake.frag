#version 450

// Moving-object wake for the desktop wallpaper. The configuration feeds the
// previous and current window centre in UV space plus a decaying energy value;
// the shader draws expanding rings along the travelled segment.

layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec4 v_color;

layout(location = 0) out vec4 out_color;

layout(push_constant) uniform Frame {
    float time;
    float width;
    float height;
    float padding;
    // x: previous x, y: previous y, z: current x, w: current y (all UV 0..1)
    vec4 params0;
    // x: energy, y: frequency, z: thickness, w: reserved
    vec4 params1;
};

float segment_distance(vec2 p, vec2 a, vec2 b) {
    vec2 ba = b - a;
    float h = clamp(dot(p - a, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    return length(p - a - ba * h);
}

void main() {
    if (params1.x <= 0.001) {
        discard;
    }
    float aspect = width / max(height, 1.0);
    vec2 p = vec2(v_uv.x * aspect, v_uv.y);
    vec2 a = vec2(params0.x * aspect, params0.y);
    vec2 b = vec2(params0.z * aspect, params0.w);
    float distance_to_wake = segment_distance(p, a, b);

    float phase = distance_to_wake * max(params1.y, 1.0) - time * 7.0;
    float ring = smoothstep(0.35, 1.0, sin(phase));
    float fade = exp(-distance_to_wake * 4.2) * params1.x;
    float alpha = ring * fade * clamp(params1.z, 0.0, 1.0) * 0.55;

    vec3 tint = mix(vec3(0.48, 0.78, 0.96), vec3(0.92, 0.98, 1.0), ring);
    out_color = vec4(tint, alpha);
}
