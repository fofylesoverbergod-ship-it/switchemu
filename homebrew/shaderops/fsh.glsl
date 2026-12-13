#version 460
layout (location = 0) out vec4 outColor;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    int checker = ((p.x >> 5) ^ (p.y >> 5)) & 1;
    int n = (p.x % 7) + 3;
    int steps = 0;
    while (n != 1 && steps < 50) {
        n = (n % 2 == 0) ? n / 2 : 3 * n + 1;
        steps++;
    }
    float r = checker == 1 ? 1.0 : 0.0;
    float g = float(steps) / 20.0;
    float b = p.y < 360 ? clamp(abs(sin(float(p.x) * 0.01)), 0.0, 1.0) : smoothstep(0.0, 1280.0, float(p.x));
    outColor = vec4(r, g, b, 1.0);
}
