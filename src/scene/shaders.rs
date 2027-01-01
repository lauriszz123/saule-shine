//! The shaders a scene is drawn with: OpenGL ES 3.0 and desktop 3.3 take
//! the same ones under different first lines.

use glow::HasContext;

/// The most points and spots one view is lit by, the most spots of them
/// with a shadow, and the most maps the sun's shadow is spread over.
pub(crate) const MOST_LIGHTS: usize = 8;
pub(crate) const MOST_SPOT_SHADOWS: usize = 4;
pub(crate) const MOST_SUN_MAPS: usize = 3;

/// Where the attributes are: a corner's three, then a copy's four (the
/// three rows of its matrix, and its tint).
pub(crate) const PLACE: u32 = 0;
pub(crate) const FACING: u32 = 1;
pub(crate) const UV: u32 = 2;
pub(crate) const ROWS: u32 = 3;
pub(crate) const TINT: u32 = 6;

/// Which texture unit each picture is on.
pub(crate) const UNITS: [(&str, i32); 6] = [
    ("baseMap", 0),
    ("normalMap", 1),
    ("roughMetalMap", 2),
    ("glowMap", 3),
    ("sunMap", 4),
    ("spotMap", 5),
];

/// What a surface's shader has in it, chosen as it is compiled.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub(crate) struct Key {
    pub(crate) base: bool,
    pub(crate) normal: bool,
    pub(crate) rough_metal: bool,
    pub(crate) glow: bool,
    pub(crate) unlit: bool,
    pub(crate) holes: bool,
    pub(crate) sun_shadow: bool,
    pub(crate) spot_shadow: bool,
}

/// What every shader of one view is told, once: std140's layout, all of it
/// in fours. Places are from the camera, so that a surface a centimetre
/// away and ten metres from the origin still lands where it should.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct View {
    pub(crate) clip: [f32; 16],
    /// Which way the camera looks; 1 for one with no perspective.
    pub(crate) forward: [f32; 4],
    /// Exposure; 1 to ease light into white; how many lights; how many of
    /// the sun's maps.
    pub(crate) settings: [f32; 4],
    pub(crate) sky: [f32; 4],
    pub(crate) ground: [f32; 4],
    pub(crate) sun_toward: [f32; 4],
    pub(crate) sun_light: [f32; 4],
    pub(crate) sun_clip: [[f32; 16]; MOST_SUN_MAPS],
    /// The way planes go through the matrix above it.
    pub(crate) sun_plane: [[f32; 16]; MOST_SUN_MAPS],
    /// A texel's share of the map's side; the part of the map in use; the
    /// depth a surface is let off; the steepest slope followed.
    pub(crate) sun_size: [[f32; 4]; MOST_SUN_MAPS],
    /// Place, and range.
    pub(crate) light_at: [[f32; 4]; MOST_LIGHTS],
    /// Colour, and its shadow map, or -1.
    pub(crate) light_colour: [[f32; 4]; MOST_LIGHTS],
    /// The way a spot shines, and the cosine it is gone at.
    pub(crate) light_toward: [[f32; 4]; MOST_LIGHTS],
    /// How much the cosine grows from there to whole light, one over it.
    pub(crate) light_cone: [[f32; 4]; MOST_LIGHTS],
    pub(crate) spot_clip: [[f32; 16]; MOST_SPOT_SHADOWS],
    pub(crate) spot_plane: [[f32; 16]; MOST_SPOT_SHADOWS],
    pub(crate) spot_size: [[f32; 4]; MOST_SPOT_SHADOWS],
}

const VIEW: &str = "
layout(std140) uniform View {
    mat4 clip;
    vec4 forward;
    vec4 settings;
    vec4 sky;
    vec4 ground;
    vec4 sunToward;
    vec4 sunLight;
    mat4 sunClip[3];
    mat4 sunPlane[3];
    vec4 sunSize[3];
    vec4 lightAt[8];
    vec4 lightColour[8];
    vec4 lightToward[8];
    vec4 lightCone[8];
    mat4 spotClip[4];
    mat4 spotPlane[4];
    vec4 spotSize[4];
};
";

const VERTEX: &str = "
layout(location = 0) in vec3 place;
layout(location = 1) in vec3 facing;
layout(location = 2) in vec2 uv;
layout(location = 3) in vec4 rowX;
layout(location = 4) in vec4 rowY;
layout(location = 5) in vec4 rowZ;
layout(location = 6) in vec4 tint;
uniform vec2 uvScale;
out vec3 at;
out vec3 out_;
out vec2 where;
out vec4 tinted;
void main() {
    vec4 p = vec4(place, 1.0);
    at = vec3(dot(rowX, p), dot(rowY, p), dot(rowZ, p));
    // What keeps a normal square to a surface scaled unevenly: the
    // matrix's cofactors, the other way round for a mirrored one.
    vec3 x = vec3(rowX.x, rowY.x, rowZ.x);
    vec3 y = vec3(rowX.y, rowY.y, rowZ.y);
    vec3 z = vec3(rowX.z, rowY.z, rowZ.z);
    vec3 yz = cross(y, z);
    out_ = (yz * facing.x + cross(z, x) * facing.y + cross(x, y) * facing.z) * sign(dot(x, yz));
    where = uv * uvScale;
    tinted = tint;
    gl_Position = clip * vec4(at, 1.0);
}
";

/// Colour as a screen has it, from light. Khronos's neutral easing keeps
/// every colour below four fifths of white as it is, so a picture on an
/// evenly lit wall looks like the picture.
const SHOWN: &str = "
vec3 eased(vec3 c) {
    float least = min(c.r, min(c.g, c.b));
    float lift = least < 0.08 ? least - 6.25 * least * least : 0.04;
    c -= lift;
    float peak = max(c.r, max(c.g, c.b));
    if (peak < 0.76) return c;
    float room = 0.24;
    float now = 1.0 - room * room / (peak + room - 0.76);
    c *= now / peak;
    float grey = 1.0 - 1.0 / (0.15 * (peak - now) + 1.0);
    return mix(c, vec3(now), grey);
}
vec3 onScreen(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c * 12.92, 1.055 * pow(max(c, vec3(1e-5)), vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
}
";

const FRAGMENT: &str = "
in vec3 at;
in vec3 out_;
in vec2 where;
in vec4 tinted;
uniform vec4 colour;
uniform vec4 glow;
// Roughness, metalness, how much of the occlusion counts, and the alpha
// under which there is a hole.
uniform vec4 surface;
uniform float normalStrength;
#ifdef BASE
uniform sampler2D baseMap;
#endif
#ifdef NORMAL
uniform sampler2D normalMap;
#endif
#ifdef ROUGH_METAL
uniform sampler2D roughMetalMap;
#endif
#ifdef GLOW
uniform sampler2D glowMap;
#endif
out vec4 shown;

#if defined(SUN_SHADOW) || defined(SPOT_SHADOW)
// How much light gets past, over a tent five texels wide: nine looks, each
// a mix of four, weighed so that the edge has no steps in it.
//
// Each look compares with where the surface itself is under that look, not
// under the middle: the surface goes on as a plane (`slope`, the depth it
// gains across and up the map), so a wide soft edge puts no surface in its
// own shadow and needs hardly any bias, and a shadow starts where its
// caster stands.
float past(highp sampler2DArrayShadow map, float layer, vec3 p, vec2 slope, vec4 size) {
    vec2 at = p.xy / size.x;
    vec2 base = floor(at + 0.5);
    vec2 f = at + 0.5 - base;
    vec3 wu = vec3(4.0 - 3.0 * f.x, 7.0, 1.0 + 3.0 * f.x);
    vec3 wv = vec3(4.0 - 3.0 * f.y, 7.0, 1.0 + 3.0 * f.y);
    vec3 u = vec3((3.0 - 2.0 * f.x) / wu.x - 2.0, (3.0 + f.x) / wu.y, f.x / wu.z + 2.0);
    vec3 v = vec3((3.0 - 2.0 * f.y) / wv.x - 2.0, (3.0 + f.y) / wv.y, f.y / wv.z + 2.0);
    base -= 0.5;
    // A look mixes texels up to one away from it, each with a depth of
    // its own: the whole of what the surface gains in between, or some of
    // them would be in front of it, and stripe it.
    float slack = (abs(slope.x) + abs(slope.y)) * size.x + size.z;
    float sum = 0.0;
    for (int i = 0; i < 3; i++) {
        for (int j = 0; j < 3; j++) {
            vec2 q = clamp((base + vec2(u[i], v[j])) * size.x, vec2(0.0), vec2(size.y));
            float depth = p.z + dot(q - p.xy, slope) - slack;
            sum += wu[i] * wv[j] * texture(map, vec4(q, layer, clamp(depth, 0.0, 1.0)));
        }
    }
    return sum / 144.0;
}
// How the depth of the plane through `at` facing `n` changes across the map.
// Seen edge on, a plane has no end of slope: kept to `most`.
vec2 slopeOf(mat4 planes, vec3 n, float most) {
    vec4 p = planes * vec4(n, -dot(n, at));
    float z = p.z;
    z = abs(z) < 1e-9 ? 1e-9 : z;
    vec2 s = -p.xy / z;
    float steep = max(abs(s.x), abs(s.y));
    return s * min(1.0, most / max(steep, 1e-9));
}
#endif
#ifdef SUN_SHADOW
uniform highp sampler2DArrayShadow sunMap;
float sunPast(vec3 n) {
    int maps = int(settings.w);
    for (int i = 0; i < maps; i++) {
        vec3 p = (sunClip[i] * vec4(at, 1.0)).xyz;
        vec4 size = sunSize[i];
        vec2 edge = min(p.xy, vec2(size.y) - p.xy) / size.x;
        float inside = min(edge.x, edge.y);
        if (inside > 3.0 && p.z < 1.0) {
            float lit = past(sunMap, float(i), p, slopeOf(sunPlane[i], n, size.w), size);
            // The last map ends in no shadow, gently.
            if (i == maps - 1) lit = mix(1.0, lit, clamp((inside - 3.0) / 24.0, 0.0, 1.0));
            return lit;
        }
    }
    return 1.0;
}
#endif
#ifdef SPOT_SHADOW
uniform highp sampler2DArrayShadow spotMap;
float spotPast(int i, vec3 n) {
    vec4 p = spotClip[i] * vec4(at, 1.0);
    if (p.w <= 0.0) return 1.0;
    p.xyz /= p.w;
    vec4 size = spotSize[i];
    if (min(p.x, p.y) < 0.0 || max(p.x, p.y) > size.y || p.z >= 1.0) return 1.0;
    return past(spotMap, float(i), p.xyz, slopeOf(spotPlane[i], n, size.w), size);
}
#endif

// One light, `toward` it, on the surface: what it sends to the eye for
// each unit that arrives (Lambert's, and GGX's shine with Smith's height).
vec3 lit(vec3 toward, vec3 n, vec3 eye, float nv, vec3 matt, vec3 shine, float a2) {
    float nl = dot(n, toward);
    if (nl <= 0.0) return vec3(0.0);
    vec3 h = normalize(toward + eye);
    float nh = clamp(dot(n, h), 0.0, 1.0);
    float vh = clamp(dot(eye, h), 0.0, 1.0);
    float d = nh * nh * (a2 - 1.0) + 1.0;
    float spread = a2 / (d * d);
    float seen = 0.5 / (nl * sqrt(nv * nv * (1.0 - a2) + a2) + nv * sqrt(nl * nl * (1.0 - a2) + a2) + 1e-5);
    float grazing = pow(1.0 - vh, 5.0);
    vec3 f = shine + (vec3(clamp(50.0 * shine.g, 0.0, 1.0)) - shine) * grazing;
    return (matt * (1.0 - f) + f * spread * seen) * nl;
}

void main() {
    vec4 c = colour * tinted;
#ifdef BASE
    c *= texture(baseMap, where);
#endif
#ifdef HOLES
    // The edge of a hole as wide as a pixel, for the samples to smooth.
    if (c.a < surface.w) discard;
    c.a = 1.0;
#endif
    // Below 0: the surface is solid, whatever its alpha says.
    if (surface.w < 0.0) c.a = 1.0;
    vec3 light = glow.rgb;
#ifdef GLOW
    light *= texture(glowMap, where).rgb;
#endif
#ifdef UNLIT
    // As it is, whatever the light: no exposure and no easing either.
    shown = vec4(onScreen(c.rgb + light) * c.a, c.a).bgra;
#else
    vec3 eye = forward.w > 0.5 ? -forward.xyz : normalize(-at);
    vec3 dx = dFdx(at), dy = dFdy(at);
    vec3 n = normalize(gl_FrontFacing ? out_ : -out_);
    // The flat of the triangle, which its shadow goes by.
    vec3 flat_ = cross(dx, dy);
    float side = dot(flat_, n) < 0.0 ? -1.0 : 1.0;
    flat_ = dot(flat_, flat_) > 0.0 ? normalize(flat_) * side : n;
#ifdef NORMAL
    // The texture's own axes on the surface, from how it changes across
    // the pixel.
    vec2 du = dFdx(where), dv = dFdy(where);
    vec3 px = cross(n, dx) * side, py = cross(dy, n) * side;
    vec3 t = py * du.x + px * dv.x;
    vec3 b = py * du.y + px * dv.y;
    float longest = max(dot(t, t), dot(b, b));
    if (longest > 0.0) {
        vec3 m = texture(normalMap, where).xyz * 2.0 - 1.0;
        m.xy *= normalStrength;
        float s = inversesqrt(longest);
        n = normalize(t * s * m.x - b * s * m.y + n * m.z);
    }
#endif
    float rough = surface.x, metal = surface.y, open = 1.0;
#ifdef ROUGH_METAL
    vec3 rm = texture(roughMetalMap, where).rgb;
    rough *= rm.g;
    metal *= rm.b;
    open = mix(1.0, rm.r, surface.z);
#endif
    rough = clamp(rough, 0.045, 1.0);
    float a = rough * rough;
    // Shine finer than a pixel would sparkle: made as rough as the
    // surface turns within one.
    vec3 nx = dFdx(n), ny = dFdy(n);
    float a2 = clamp(a * a + min(0.25 * (dot(nx, nx) + dot(ny, ny)), 0.18), 0.0, 1.0);
    float nv = clamp(abs(dot(n, eye)), 1e-4, 1.0);
    vec3 matt = c.rgb * (1.0 - metal) * c.a;
    vec3 shine = mix(vec3(0.04), c.rgb, metal);

    if (sunLight.w > 0.5) {
        vec3 one = lit(sunToward.xyz, n, eye, nv, matt, shine, a2);
#ifdef SUN_SHADOW
        if (dot(one, one) > 0.0) one *= sunPast(flat_);
#endif
        light += one * sunLight.rgb;
    }
    int count = int(settings.z);
    for (int i = 0; i < count; i++) {
        vec3 to = lightAt[i].xyz - at;
        float far2 = dot(to, to);
        float range2 = lightAt[i].w * lightAt[i].w;
        if (far2 >= range2) continue;
        to *= inversesqrt(max(far2, 1e-12));
        float reach = far2 / range2;
        reach = 1.0 - reach * reach;
        float cone = clamp((dot(-to, lightToward[i].xyz) - lightToward[i].w) * lightCone[i].x, 0.0, 1.0);
        float strength = reach * reach * cone * cone / max(far2, 1e-4);
        if (strength <= 0.0) continue;
        vec3 one = lit(to, n, eye, nv, matt, shine, a2);
#ifdef SPOT_SHADOW
        if (lightColour[i].w >= 0.0 && dot(one, one) > 0.0) one *= spotPast(int(lightColour[i].w), flat_);
#endif
        light += one * lightColour[i].rgb * strength;
    }

    // The light from everywhere: the sky's from above, the ground's from
    // below, and on what shines a picture of the two, blurred as the
    // surface is rough (Karis's fit for how much of it).
    vec3 around = mix(ground.rgb, sky.rgb, n.y * 0.5 + 0.5);
    vec3 back = reflect(-eye, n);
    float wide = mix(0.12, 1.0, rough);
    vec3 mirrored = mix(ground.rgb, sky.rgb, smoothstep(-wide, wide, back.y));
    vec4 r = rough * vec4(-1.0, -0.0275, -0.572, 0.022) + vec4(1.0, 0.0425, 1.04, -0.04);
    float a004 = min(r.x * r.x, exp2(-9.28 * nv)) * r.x + r.y;
    vec2 ab = vec2(-1.04, 1.04) * a004 + r.zw;
    light += (matt * around + (shine * ab.x + ab.y) * mirrored) * open;

    light *= settings.x;
    if (settings.y > 0.5) light = eased(light);
    shown = vec4(onScreen(light), c.a).bgra;
#endif
}
";

/// What throws a shadow: only how far away it is.
const SHADOW_VERTEX: &str = "
layout(location = 0) in vec3 place;
layout(location = 2) in vec2 uv;
layout(location = 3) in vec4 rowX;
layout(location = 4) in vec4 rowY;
layout(location = 5) in vec4 rowZ;
layout(location = 6) in vec4 tint;
uniform mat4 lightClip;
uniform vec2 uvScale;
out vec2 where;
out float alpha;
void main() {
    vec4 p = vec4(place, 1.0);
    where = uv * uvScale;
    alpha = tint.a;
    gl_Position = lightClip * vec4(dot(rowX, p), dot(rowY, p), dot(rowZ, p), 1.0);
}
";

const SHADOW_FRAGMENT: &str = "
in vec2 where;
in float alpha;
#ifdef HOLES
uniform vec4 colour;
uniform vec4 surface;
#ifdef BASE
uniform sampler2D baseMap;
#endif
#endif
void main() {
#ifdef HOLES
    float a = colour.a * alpha;
#ifdef BASE
    a *= texture(baseMap, where).a;
#endif
    if (a < surface.w) discard;
#endif
}
";

/// A whole texture onto another: a canvas made ready to lie on a surface,
/// or a finished view bent as its lens bends it.
const WHOLE_VERTEX: &str = "
out vec2 where;
void main() {
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    where = corner;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
";

const COPY_FRAGMENT: &str = "
in vec2 where;
uniform sampler2D from;
out vec4 shown;
void main() {
    vec4 c = texture(from, where).bgra;
    // As light: the chip turns it back as it writes.
    c.rgb = mix(c.rgb / 12.92, pow((c.rgb + 0.055) / 1.055, vec3(2.4)), step(0.04045, c.rgb));
    shown = c;
}
";

const LENS_FRAGMENT: &str = "
in vec2 where;
uniform sampler2D from;
// What the finished picture spans one away from the camera (left, top,
// width, height), the same of the straight one it is made from, and the
// lens's two numbers.
uniform vec4 spans;
uniform vec4 straight;
uniform vec2 bend;
out vec4 shown;
void main() {
    vec2 p = spans.xy + where * spans.zw;
    float bent = length(p);
    if (bent > 1e-9 && bend != vec2(0.0)) {
        float r = bent;
        for (int i = 0; i < 8; i++) {
            float r2 = r * r;
            float slope = max(1.0 + r2 * (3.0 * bend.x + 5.0 * bend.y * r2), 0.1);
            r -= (r * (1.0 + r2 * (bend.x + bend.y * r2)) - bent) / slope;
            r = clamp(r, 0.0, bent * 4.0);
        }
        p *= r / bent;
    }
    vec4 c = texture(from, (p - straight.xy) / straight.zw);
#ifdef CLEAR
    // Canvases hold a colour whole, however little of it there is.
    c.rgb = c.a > 0.0 ? c.rgb / c.a : vec3(0.0);
#endif
    shown = c;
}
";

/// A linked program and where the uniforms it has are.
pub(crate) struct Program {
    pub(crate) program: glow::Program,
    uniforms: Vec<(&'static str, glow::UniformLocation)>,
}

const NAMES: [&str; 9] =
    ["uvScale", "colour", "glow", "surface", "normalStrength", "lightClip", "spans", "straight", "bend"];

impl Program {
    /// Where `name` is; `None` in a program without it, which GL then
    /// takes for a uniform to leave alone.
    pub(crate) fn at(&self, name: &str) -> Option<&glow::UniformLocation> {
        self.uniforms.iter().find(|(known, _)| *known == name).map(|(_, at)| at)
    }

    pub(crate) fn surface(gl: &glow::Context, es: bool, key: Key) -> Result<Program, String> {
        let mut defines = String::new();
        for (on, name) in [
            (key.base, "BASE"),
            (key.normal, "NORMAL"),
            (key.rough_metal, "ROUGH_METAL"),
            (key.glow, "GLOW"),
            (key.unlit, "UNLIT"),
            (key.holes, "HOLES"),
            (key.sun_shadow, "SUN_SHADOW"),
            (key.spot_shadow, "SPOT_SHADOW"),
        ] {
            if on {
                defines += &format!("#define {name}\n");
            }
        }
        Program::link(gl, es, &defines, &format!("{VIEW}{VERTEX}"), &format!("{VIEW}{SHOWN}{FRAGMENT}"))
    }

    /// `holes`: with holes in it, by its texture's alpha too if `base`.
    pub(crate) fn shadow(gl: &glow::Context, es: bool, holes: bool, base: bool) -> Result<Program, String> {
        let defines = match (holes, base) {
            (false, _) => "",
            (true, false) => "#define HOLES\n",
            (true, true) => "#define HOLES\n#define BASE\n",
        };
        Program::link(gl, es, defines, SHADOW_VERTEX, SHADOW_FRAGMENT)
    }

    pub(crate) fn copy(gl: &glow::Context, es: bool) -> Result<Program, String> {
        Program::link(gl, es, "", WHOLE_VERTEX, COPY_FRAGMENT)
    }

    /// `clear`: for a view with something of what is behind it to be seen.
    pub(crate) fn lens(gl: &glow::Context, es: bool, clear: bool) -> Result<Program, String> {
        Program::link(gl, es, if clear { "#define CLEAR\n" } else { "" }, WHOLE_VERTEX, LENS_FRAGMENT)
    }

    fn link(gl: &glow::Context, es: bool, defines: &str, vertex: &str, fragment: &str) -> Result<Program, String> {
        let header = if es {
            "#version 300 es\nprecision highp float;\nprecision highp int;\nprecision highp sampler2D;\n"
        } else {
            "#version 330\n"
        };
        // SAFETY: GL calls on the caller's current context, on objects made
        // here.
        unsafe {
            let program = gl.create_program().map_err(|e| format!("GL program: {e}"))?;
            for (kind, source) in [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, fragment)] {
                let shader = gl.create_shader(kind).map_err(|e| format!("GL shader: {e}"))?;
                gl.shader_source(shader, &format!("{header}{defines}{source}"));
                gl.compile_shader(shader);
                let compiled = gl.get_shader_compile_status(shader);
                let log = if compiled { String::new() } else { gl.get_shader_info_log(shader) };
                if compiled {
                    gl.attach_shader(program, shader);
                }
                // Marked: it goes when the program does.
                gl.delete_shader(shader);
                if !compiled {
                    gl.delete_program(program);
                    return Err(format!("a shader does not compile: {}", log.trim()));
                }
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                let log = gl.get_program_info_log(program);
                gl.delete_program(program);
                return Err(format!("a program does not link: {}", log.trim()));
            }
            gl.use_program(Some(program));
            for (name, unit) in UNITS {
                if let Some(at) = gl.get_uniform_location(program, name) {
                    gl.uniform_1_i32(Some(&at), unit);
                }
            }
            if let Some(view) = gl.get_uniform_block_index(program, "View") {
                gl.uniform_block_binding(program, view, 0);
            }
            let uniforms = NAMES
                .into_iter()
                .filter_map(|name| gl.get_uniform_location(program, name).map(|at| (name, at)))
                .collect();
            Ok(Program { program, uniforms })
        }
    }
}
