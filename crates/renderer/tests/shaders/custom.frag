#version 450

layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec4 v_color;

layout(location = 0) out vec4 out_color;

void main() {
    // Visibly different from `basic.frag`: rotate the RGB channels.
    out_color = vec4(v_color.b, v_color.r, v_color.g, 1.0);
}
