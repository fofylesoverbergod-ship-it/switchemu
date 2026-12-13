#version 460
layout (location = 0) in vec3 inPos;
layout (location = 1) in vec4 inColor;
layout (location = 0) out vec4 outColor;
layout (std140, binding = 0) uniform Transform { mat4 mvp; } u;
void main() {
    gl_Position = u.mvp * vec4(inPos, 1.0);
    outColor = inColor;
}
