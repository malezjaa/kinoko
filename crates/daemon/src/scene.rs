//! Draws a Wallpaper Engine scene with GL, running WE's own shaders.
//!
//! Each layer is its material pass, then its effects. A layer without effects draws straight to
//! the screen. With effects, the material and each effect render into the layer's own buffers
//! (ping-pong), and the last pass draws onto the screen.
//!
//! Some passes read the frame drawn so far: passthrough layers, refracting particles, and the
//! blend modes GL can't do. They read a copy of it, taken just before they draw.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use glow::HasContext;
use kinoko_core::Scaling;
use kinoko_core::scene::{
    self, Blend, Input, Layer, Light, Node, Object, PREVIOUS, Particles, Pass, Scene,
};
use kinoko_core::script::Scripts;
use kinoko_core::tex::{self, Image, Pixels};
use kinoko_core::text;

use crate::Result;
use crate::player::Settings;

mod particles;
mod video;

/// WE shaders mix `attribute`, `texture2D` and `gl_FragColor` with newer built-ins (`textureLod`,
/// `inverse`): the compatibility profile has both.
const VERSION: &str = "#version 150 compatibility\n";

/// Runs after WE's `main` to shape its output for the layer's blend function: 0 straight,
/// 1 premultiplied (screen), 2 faded to white by alpha (multiply), 3 blended in here over
/// `k_Frame`, a copy of the frame so far, with WE's `colorBlendMode` `k_Blend` (its
/// `common_blending.h`, with the alpha as opacity). WE's `common.h` swaps `min`/`max` arguments,
/// so both are always vec3 here, and effects may declare their own `mod`, hiding GLSL's.
const BLEND_STEP: &str = "
#undef main
uniform int k_Mode;
uniform int k_Blend;
uniform sampler2D k_Frame;

vec3 k_toHsl(vec3 c) {
    float hi = max(max(c.r, c.g), c.b), lo = min(min(c.r, c.g), c.b), d = hi - lo, l = (hi + lo) / 2.0;
    if (d == 0.0) return vec3(0.0, 0.0, l);
    float s = l < 0.5 ? d / (hi + lo) : d / (2.0 - hi - lo);
    float h = c.r == hi ? (c.g - c.b) / d : c.g == hi ? 2.0 + (c.b - c.r) / d : 4.0 + (c.r - c.g) / d;
    return vec3(fract(h / 6.0), s, l);
}
vec3 k_toRgb(vec3 c) {
    vec3 k = clamp(abs(fract(c.x + vec3(0.0, 4.0, 2.0) / 6.0) * 6.0 - 3.0) - 1.0, 0.0, 1.0);
    return c.z + c.y * (k - 0.5) * (1.0 - abs(2.0 * c.z - 1.0));
}
vec3 k_overlay(vec3 a, vec3 b) {
    return mix(1.0 - 2.0 * (1.0 - a) * (1.0 - b), 2.0 * a * b, lessThan(a, vec3(0.5)));
}
vec3 k_burn(vec3 a, vec3 b) {
    return mix(max(1.0 - (1.0 - a) / b, vec3(0.0)), vec3(0.0), equal(b, vec3(0.0)));
}
vec3 k_dodge(vec3 a, vec3 b) {
    return mix(min(a / (1.0 - b), vec3(1.0)), vec3(1.0), equal(b, vec3(1.0)));
}
vec3 k_reflect(vec3 a, vec3 b) {
    return mix(min(a * a / (1.0 - b), vec3(1.0)), vec3(1.0), equal(b, vec3(1.0)));
}
vec3 k_vivid(vec3 a, vec3 b) {
    return mix(k_dodge(a, 2.0 * (b - 0.5)), k_burn(a, 2.0 * b), lessThan(b, vec3(0.5)));
}
vec3 k_blend(vec3 a, vec3 b, float o) {
    bvec3 low = lessThan(b, vec3(0.5));
    vec3 r = b;
    switch (k_Blend) {
    case 1: r = min(a, b); break;
    case 2: r = a * b; break;
    case 3: r = k_burn(a, b); break;
    case 4: case 20: r = max(a + b - 1.0, vec3(0.0)); break;
    case 5: return min(a, b);
    case 6: r = max(a, b); break;
    case 7: r = 1.0 - (1.0 - a) * (1.0 - b); break;
    case 8: r = k_dodge(a, b); break;
    case 9: r = min(a + b, vec3(1.0)); break;
    case 10: return max(a, b);
    case 11: r = k_overlay(a, b); break;
    case 12: r = mix(sqrt(a) * (2.0 * b - 1.0) + 2.0 * a * (1.0 - b), 2.0 * a * b + a * a * (1.0 - 2.0 * b), low); break;
    case 13: r = k_overlay(b, a); break;
    case 14: r = k_vivid(a, b); break;
    case 15: r = mix(a + 2.0 * (b - 0.5), max(a + 2.0 * b - 1.0, vec3(0.0)), low); break;
    case 16: r = mix(max(a, 2.0 * (b - 0.5)), min(a, 2.0 * b), low); break;
    case 17: r = step(0.5, k_vivid(a, b)); break;
    case 18: r = abs(a - b); break;
    case 19: r = a + b - 2.0 * a * b; break;
    case 21: r = k_reflect(a, b); break;
    case 22: r = k_reflect(b, a); break;
    case 23: r = min(a, b) - max(a, b) + 1.0; break;
    case 24: r = (a + b) / 2.0; break;
    case 25: r = 1.0 - abs(1.0 - a - b); break;
    case 26: r = k_toRgb(vec3(k_toHsl(b).x, k_toHsl(a).yz)); break;
    case 27: r = k_toRgb(vec3(k_toHsl(a).x, k_toHsl(b).y, k_toHsl(a).z)); break;
    case 28: r = k_toRgb(vec3(k_toHsl(b).xy, k_toHsl(a).z)); break;
    case 29: r = k_toRgb(vec3(k_toHsl(a).xy, k_toHsl(b).z)); break;
    case 30: r = max(a.r, max(a.g, a.b)) * b; break;
    case 31: return a + b * o;
    case 32: r = a + a * b; break;
    }
    return mix(a, r, o);
}

void main() {
    we_main();
    if (k_Mode == 1) gl_FragColor.rgb *= gl_FragColor.a;
    if (k_Mode == 2) gl_FragColor.rgb = mix(vec3(1.0), gl_FragColor.rgb, gl_FragColor.a);
    if (k_Mode == 3) {
        vec4 frame = texelFetch(k_Frame, ivec2(gl_FragCoord.xy), 0);
        gl_FragColor = vec4(k_blend(frame.rgb, gl_FragColor.rgb, gl_FragColor.a), frame.a);
    }
}
";

/// The texture unit `k_Frame` reads from, past the eight WE shaders use.
const FRAME_UNIT: u32 = 8;

/// Scene time stops advancing across gaps longer than this (pauses, a stalled compositor).
const MAX_STEP: f32 = 0.1;

/// Uniforms the engine sets on every shader, rather than the material.
struct Program {
    id: glow::Program,
    /// Scene space to clip space. Models sit in scene space, so their view projection is it too.
    mvp: [Option<glow::UniformLocation>; 3],
    time: Option<glow::UniformLocation>,
    frametime: Option<glow::UniformLocation>,
    screen: Option<glow::UniformLocation>,
    texel: [Option<glow::UniformLocation>; 2],
    /// Pointer and parallax positions: the centre, as nothing moves them yet.
    centre: Vec<glow::UniformLocation>,
    identity: Vec<glow::UniformLocation>,
    resolution: Vec<Option<glow::UniformLocation>>,
    mode: Option<glow::UniformLocation>,
    blend: Option<glow::UniformLocation>,
}

#[derive(Clone, Copy)]
struct Tex {
    id: glow::Texture,
    size: [f32; 2],
}

struct Buffer {
    fbo: glow::Framebuffer,
    tex: Tex,
}

struct Step {
    program: usize,
    constants: Vec<(Option<glow::UniformLocation>, Vec<f32>)>,
    textures: Vec<(u32, Tex)>,
    /// The unit it reads the frame copy on.
    frame: Option<u32>,
    /// Index into the layer's buffers; `None` draws onto the screen.
    target: Option<usize>,
    /// The effect (by its place in the scene file) and pass it draws; `None` for materials.
    effect: Option<(usize, usize)>,
    /// Material keys, with the constant each sets.
    keys: Vec<(String, usize)>,
}

struct Run {
    corners: [[f32; 2]; 4],
    blend: Blend,
    buffers: Vec<Buffer>,
    /// How many times smaller than the layer each buffer is.
    scales: Vec<f32>,
    steps: Vec<Step>,
    /// The scene node scripts change it through.
    node: usize,
    /// The corners in object space, which the node places; `None` for layers covering the scene.
    quad: Option<[[f32; 2]; 4]>,
    hidden: bool,
    /// Where the material takes the object's colour and alpha.
    tint: Vec<(glow::UniformLocation, Tint)>,
    /// Colour, brightness and alpha, once scripts may have changed them.
    tinted: Option<([f32; 3], f32, f32)>,
    /// A text layer's string and layout as last rasterized.
    text: Option<(String, text::Style)>,
    /// A layer whose effects scripts show and hide, with which of them it was built with.
    source: Option<(Box<Layer>, Vec<bool>)>,
}

/// Engine uniforms that carry an object's colour and alpha into its material.
#[derive(Clone, Copy)]
enum Tint {
    /// Colour times brightness, and alpha.
    Color4,
    Color,
    Alpha,
}

const TINTS: [(&str, Tint); 5] = [
    ("g_Color4", Tint::Color4),
    ("g_Color", Tint::Color),
    ("g_Alpha", Tint::Alpha),
    ("g_UserAlpha", Tint::Alpha),
    ("g_TintAlpha", Tint::Alpha),
];

impl Run {
    /// True when it draws over a copy of the frame.
    fn reads_frame(&self) -> bool {
        matches!(self.blend, Blend::Mode(_)) || self.steps.iter().any(|s| s.frame.is_some())
    }
}

/// What the scene draws, back to front.
enum Item {
    Layer(Run),
    Particles(particles::System),
}

pub struct ScenePlayer {
    gl: glow::Context,
    /// The quad image layers draw.
    quad: glow::Buffer,
    programs: Vec<Program>,
    textures: Vec<glow::Texture>,
    videos: Vec<video::Video>,
    items: Vec<Item>,
    /// What lit materials take: the scene's ambient colour and its point lights.
    ambient: [f32; 3],
    lights: Vec<Light>,
    /// The copy of the frame `Blend::Mode` layers blend over, and its size.
    frame: Option<(glow::Texture, [i32; 2])>,
    width: f32,
    height: f32,
    clear: [f32; 3],
    animated: bool,
    time: f32,
    last: Instant,
    file: PathBuf,
    settings: Settings,
    scripts: Scripts,
    /// Textures by name, and programs by source, for building layers again.
    uploaded: HashMap<String, Tex>,
    cache: HashMap<(String, String), usize>,
}

impl ScenePlayer {
    /// Loads the scene beside `file` (its scene.json). The target's GL context must be current.
    pub fn new(file: &Path, settings: Settings) -> Result<Self> {
        let mut scene = Scene::load(file, kinoko_core::steam::assets_dir().as_deref())?;
        for skipped in &scene.skipped {
            eprintln!("{}: left out {skipped}", file.display());
        }
        // SAFETY: the caller made a GL context current; the loader only resolves symbols.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| crate::gl::get_proc_address(&(), name))
        };
        let mut player = Self {
            quad: unsafe { gl.create_buffer()? },
            gl,
            programs: Vec::new(),
            textures: Vec::new(),
            videos: Vec::new(),
            items: Vec::new(),
            ambient: scene.ambient,
            lights: std::mem::take(&mut scene.lights),
            frame: None,
            width: scene.width,
            height: scene.height,
            clear: scene.clear,
            animated: false,
            time: 0.,
            last: Instant::now(),
            file: file.to_path_buf(),
            settings,
            scripts: Scripts::default(),
            uploaded: HashMap::new(),
            cache: HashMap::new(),
        };
        // Textures by name: video buffers made up front, images uploaded on first use.
        let mut images = HashMap::new();
        for (name, v) in &scene.videos {
            match unsafe { video::Video::new(&player.gl, v, &player.settings) } {
                Ok(video) => {
                    images.insert(name.clone(), video.tex());
                    player.videos.push(video);
                }
                Err(e) => eprintln!("{}: video {name}: {e}", file.display()),
            }
        }
        player.animated = !player.videos.is_empty();
        let mut cache = HashMap::new();
        for object in std::mem::take(&mut scene.objects) {
            let item = match object {
                Object::Layer(mut layer) => {
                    let toggled = scene.scripts.iter().any(|b| {
                        b.node == layer.node
                            && b.property.starts_with("effect:")
                            && b.property.ends_with(":visible")
                    });
                    // Hidden effects scripts can't show are left out; ones they can are built
                    // now, so their programs and textures are ready when shown.
                    if !toggled {
                        let shown = &scene.nodes[layer.node].effects;
                        layer
                            .effects
                            .retain(|e| shown.get(e.index).copied().unwrap_or(true));
                    }
                    let run =
                        player.build(&layer, &scene.nodes, &scene.images, &mut images, &mut cache);
                    run.map(|mut run| {
                        if toggled {
                            let all = vec![true; layer.effects.len()];
                            run.source = Some((Box::new(layer), all));
                        }
                        Item::Layer(run)
                    })
                }
                Object::Particles(system) => player
                    .particles(system, &scene.images, &mut images, &mut cache)
                    .map(Item::Particles),
            };
            player.animated |= match &item {
                Some(Item::Layer(run)) => run.steps.len() > 1,
                Some(Item::Particles(_)) => true,
                None => false,
            };
            player.items.extend(item);
        }
        if player.items.is_empty() {
            return Err("nothing in this scene compiled".into());
        }
        player.uploaded = images;
        player.cache = cache;
        // After building, which takes the nodes as the scene left them: scripts' `init` runs here.
        player.scripts = Scripts::from_scene(&mut scene);
        player.animated |= player.scripts.running();
        player.follow_scripts();
        Ok(player)
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn update(&mut self, settings: Settings) {
        for v in &mut self.videos {
            if let Err(e) = v.update(&settings) {
                eprintln!("{}: video: {e}", self.file.display());
            }
        }
        self.settings = settings;
    }

    /// True when frames change over time and playback isn't paused.
    pub fn animated(&self) -> bool {
        self.animated && !self.settings.paused
    }

    /// Compiles a layer's passes and wires them through its buffers. Effects that fail are left
    /// out; `None` when the material itself fails.
    fn build(
        &mut self,
        layer: &Layer,
        nodes: &[Node],
        images: &HashMap<String, Image>,
        uploaded: &mut HashMap<String, Tex>,
        cache: &mut HashMap<(String, String), usize>,
    ) -> Option<Run> {
        let file = self.file.display().to_string();
        let report = |what: &str, e: &dyn std::fmt::Display| {
            eprintln!("{file}: {}: {what}: {e}", layer.name);
        };
        let material = match self.program(&layer.material, cache) {
            Ok(p) => p,
            Err(e) => {
                report("material", &e);
                return None;
            }
        };
        let mut effects = Vec::new();
        for effect in &layer.effects {
            let compiled: Result<Vec<usize>> = effect
                .passes
                .iter()
                .map(|p| self.program(p, cache))
                .collect();
            match compiled {
                Ok(programs) => effects.push((effect, programs)),
                // Without its effects a solid layer is just a box over the scene.
                Err(e) if layer.solid => {
                    report(&effect.name, &e);
                    return None;
                }
                Err(e) => report(&effect.name, &e),
            }
        }
        // A layer over the frame only matters through its effects; its material alone fills the
        // screen with what's under it.
        let compose = layer
            .material
            .textures
            .iter()
            .any(|(_, t)| *t == Input::Frame);
        if compose && effects.is_empty() {
            return None;
        }

        let id = self.programs[material].id;
        let tint = TINTS
            .iter()
            .filter_map(|(name, t)| Some((unsafe { self.gl.get_uniform_location(id, name) }?, *t)))
            .collect();
        let node = &nodes[layer.node];
        let mut run = Run {
            corners: layer.corners,
            blend: layer.blend,
            buffers: Vec::new(),
            scales: Vec::new(),
            steps: Vec::new(),
            node: layer.node,
            quad: layer.quad,
            hidden: false,
            tint,
            tinted: None,
            text: node
                .text
                .as_ref()
                .map(|t| (t.string.clone(), t.style(node.size))),
            source: None,
        };
        // Named buffers, by name and downscale; the two chain buffers come first.
        let mut names: Vec<(String, f32)> = Vec::new();
        let mut alloc = |this: &mut Self, run: &mut Run, name: &str, scale: f32| -> Option<usize> {
            if let Some(i) = names.iter().position(|(n, s)| n == name && *s == scale) {
                return Some(i);
            }
            let size = layer.size.map(|v| ((v as f32 / scale) as i32).max(1));
            match unsafe { buffer(&this.gl, size) } {
                Ok(b) => {
                    names.push((name.to_owned(), scale));
                    run.buffers.push(b);
                    run.scales.push(scale);
                    Some(run.buffers.len() - 1)
                }
                Err(e) => {
                    eprintln!("{}: render target: {e}", this.file.display());
                    None
                }
            }
        };

        let chain = match effects.is_empty() {
            true => None,
            false => Some([
                alloc(self, &mut run, "chain a", 1.)?,
                alloc(self, &mut run, "chain b", 1.)?,
            ]),
        };
        let first = self.step(
            material,
            &layer.material,
            &[],
            images,
            uploaded,
            &run.buffers,
        );
        run.steps.push(Step {
            target: chain.map(|c| c[0]),
            ..first
        });
        let mut current = 0;
        let count = effects.len();
        for (k, (effect, programs)) in effects.into_iter().enumerate() {
            let out = 1 - current;
            let chain = chain.expect("effects have chain buffers");
            let mut named = vec![(PREVIOUS.to_owned(), chain[current])];
            for (n, scale) in &effect.buffers {
                named.push((n.clone(), alloc(self, &mut run, n, *scale)?));
            }
            for (j, (pass, program)) in effect.passes.iter().zip(programs).enumerate() {
                let last = k + 1 == count && j + 1 == effect.passes.len();
                let target = match &pass.target {
                    Some(t) => named.iter().find(|(n, _)| n == t).map(|(_, i)| *i),
                    None if last => None,
                    None => Some(chain[out]),
                };
                let step = self.step(program, pass, &named, images, uploaded, &run.buffers);
                run.steps.push(Step {
                    target,
                    effect: Some((effect.index, j)),
                    ..step
                });
            }
            current = out;
        }
        Some(run)
    }

    /// Compiles a particle system's materials, children's included, and sets up its buffers;
    /// `None` when its own material fails.
    fn particles(
        &mut self,
        system: Particles,
        images: &HashMap<String, Image>,
        uploaded: &mut HashMap<String, Tex>,
        cache: &mut HashMap<(String, String), usize>,
    ) -> Option<particles::System> {
        let (file, name) = (self.file.display().to_string(), system.name.clone());
        let report = |e: &dyn std::fmt::Display| eprintln!("{file}: {name}: particles: {e}");
        // Each system's material, a system before its children, as `System::new` takes them.
        let mut steps = Vec::new();
        let mut pending = vec![&system];
        while let Some(s) = pending.pop() {
            let step = match self.program(&s.material, cache) {
                Ok(program) => Some(self.step(program, &s.material, &[], images, uploaded, &[])),
                Err(e) => {
                    report(&e);
                    None
                }
            };
            steps.push(step);
            pending.extend(s.children.iter().rev().map(|c| &c.system));
        }
        // Seeded by position in the scene: the same scene looks the same each time it loads.
        let seed = self.items.len() as u64;
        unsafe { particles::System::new(&self.gl, system, steps, seed) }
            .inspect_err(|e| report(e))
            .ok()
    }

    /// Resolves a pass's textures and constants; the caller sets its target.
    fn step(
        &mut self,
        program: usize,
        pass: &Pass,
        named: &[(String, usize)],
        images: &HashMap<String, Image>,
        uploaded: &mut HashMap<String, Tex>,
        buffers: &[Buffer],
    ) -> Step {
        let gl = &self.gl;
        let id = self.programs[program].id;
        let constants = pass
            .constants
            .iter()
            .map(|(name, v)| (unsafe { gl.get_uniform_location(id, name) }, v.clone()))
            .collect();
        let mut textures = Vec::new();
        let mut frame = None;
        for (unit, input) in &pass.textures {
            let tex = match input {
                Input::Frame => {
                    frame = Some(*unit);
                    None
                }
                Input::Buffer(n) => named
                    .iter()
                    .find(|(b, _)| b == n)
                    .map(|(_, i)| buffers[*i].tex),
                Input::Video(n) => uploaded.get(n).copied(),
                Input::Image(n) => match uploaded.get(n) {
                    Some(t) => Some(*t),
                    None => images.get(n).and_then(|img| {
                        let t = unsafe { texture(gl, img) }
                            .inspect_err(|e| eprintln!("{}: texture {n}: {e}", self.file.display()))
                            .ok()?;
                        self.textures.push(t.id);
                        uploaded.insert(n.clone(), t);
                        Some(t)
                    }),
                },
            };
            textures.extend(tex.map(|t| (*unit, t)));
        }
        Step {
            program,
            constants,
            textures,
            frame,
            target: None,
            effect: None,
            keys: pass.keys.clone(),
        }
    }

    /// Compiles a pass's shaders once per distinct source.
    fn program(
        &mut self,
        pass: &Pass,
        cache: &mut HashMap<(String, String), usize>,
    ) -> Result<usize> {
        let key = (pass.vertex.clone(), pass.fragment.clone());
        if let Some(&i) = cache.get(&key) {
            return Ok(i);
        }
        let gl = &self.gl;
        let vertex = format!("{VERSION}{}", pass.vertex);
        let fragment = format!(
            "{VERSION}#define main we_main\n{}{BLEND_STEP}",
            pass.fragment
        );
        let id = unsafe { link(gl, &vertex, &fragment)? };
        let loc = |name: &str| unsafe { gl.get_uniform_location(id, name) };
        unsafe {
            gl.use_program(Some(id));
            for unit in 0..8 {
                gl.uniform_1_i32(loc(&format!("g_Texture{unit}")).as_ref(), unit);
            }
            gl.uniform_1_i32(loc("k_Frame").as_ref(), FRAME_UNIT as i32);
        }
        self.programs.push(Program {
            id,
            mvp: [
                loc("g_ModelViewProjectionMatrix"),
                loc("g_EffectModelViewProjectionMatrix"),
                loc("g_ViewProjectionMatrix"),
            ],
            time: loc("g_Time"),
            frametime: loc("g_Frametime"),
            screen: loc("g_Screen"),
            texel: [loc("g_TexelSize"), loc("g_TexelSizeHalf")],
            centre: [
                "g_PointerPosition",
                "g_PointerPositionLast",
                "g_ParallaxPosition",
            ]
            .into_iter()
            .filter_map(loc)
            .collect(),
            identity: [
                "g_EffectTextureProjectionMatrix",
                "g_EffectTextureProjectionMatrixInverse",
                "g_ModelMatrix",
                "g_ModelMatrixInverse",
                "g_LayerModelMatrix",
            ]
            .into_iter()
            .filter_map(loc)
            .collect(),
            resolution: (0..8)
                .map(|u| loc(&format!("g_Texture{u}Resolution")))
                .collect(),
            mode: loc("k_Mode"),
            blend: loc("k_Blend"),
        });
        unsafe {
            // Sprite sheets aren't animated yet: the whole texture, unrotated.
            gl.uniform_4_f32(loc("g_Texture0Rotation").as_ref(), 1., 0., 0., 1.);
            // Particles face the camera of a flat scene: x right, y up, z out of the screen.
            for (name, v) in [
                ("g_OrientationRight", [1., 0., 0.]),
                ("g_ViewRight", [1., 0., 0.]),
                ("g_OrientationUp", [0., 1., 0.]),
                ("g_ViewUp", [0., 1., 0.]),
                ("g_OrientationForward", [0., 0., 1.]),
            ] {
                gl.uniform_3_f32_slice(loc(name).as_ref(), &v);
            }
            // Far in front, so trails turn their faces to the screen.
            gl.uniform_3_f32(loc("g_EyePosition").as_ref(), 0., 0., 1e5);
            self.light(&loc);
        }
        cache.insert(key, self.programs.len() - 1);
        Ok(self.programs.len() - 1)
    }

    /// Sets the scene's lights on the current program, for `LightingV1` (see `kinoko_core::shader`).
    // shortcut: a lit layer drawn into a buffer for its effects is lit in the buffer's space, not
    // the scene's; no lit layer in the library has effects. Draw it by its corners if one does.
    unsafe fn light(&self, loc: &dyn Fn(&str) -> Option<glow::UniformLocation>) {
        let gl = &self.gl;
        let each =
            |f: fn(&Light) -> Vec<f32>| -> Vec<f32> { self.lights.iter().flat_map(f).collect() };
        unsafe {
            gl.uniform_3_f32_slice(loc("g_LightAmbientColor").as_ref(), &self.ambient);
            #[rustfmt::skip]
            gl.uniform_matrix_3_f32_slice(loc("g_NormalModelMatrix").as_ref(), false, &[
                1., 0., 0.,
                0., 1., 0.,
                0., 0., 1.,
            ]);
            gl.uniform_1_i32(loc("k_LightCount").as_ref(), self.lights.len() as i32);
            if !self.lights.is_empty() {
                gl.uniform_3_f32_slice(loc("k_LightOrigin").as_ref(), &each(|l| l.origin.to_vec()));
                gl.uniform_3_f32_slice(loc("k_LightColor").as_ref(), &each(|l| l.color.to_vec()));
                gl.uniform_2_f32_slice(
                    loc("k_LightFalloff").as_ref(),
                    &each(|l| vec![l.radius, l.exponent]),
                );
            }
        }
    }

    /// Advances the scene by the time since the last frame, then draws it into the default
    /// framebuffer of the current GL context.
    pub fn render(&mut self, width: i32, height: i32) {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(MAX_STEP);
        self.last = now;
        let dt = match self.settings.paused {
            true => 0.,
            false => dt * self.settings.playback.speed,
        };
        self.advance(dt);
        self.draw(width, height, dt);
    }

    fn advance(&mut self, dt: f32) {
        self.time += dt;
        if self.scripts.running() {
            self.scripts.update(dt);
            self.follow_scripts();
        }
        for item in &mut self.items {
            if let Item::Particles(system) = item {
                system.advance(dt);
            }
        }
    }

    /// Builds again the layers whose effects scripts showed or hid, with the effects now shown.
    fn reshow_effects(&mut self) {
        let mut changed = Vec::new();
        {
            let nodes = self.scripts.nodes();
            for (i, item) in self.items.iter().enumerate() {
                if let Item::Layer(run) = item
                    && let Some((layer, built)) = &run.source
                {
                    let shown = &nodes[run.node].effects;
                    let now: Vec<bool> = layer
                        .effects
                        .iter()
                        .map(|e| shown.get(e.index).copied().unwrap_or(true))
                        .collect();
                    if now != *built {
                        changed.push((i, now));
                    }
                }
            }
        }
        if changed.is_empty() {
            return;
        }
        let nodes = self.scripts.nodes().clone();
        let mut uploaded = std::mem::take(&mut self.uploaded);
        let mut cache = std::mem::take(&mut self.cache);
        for (i, shown) in changed {
            let Item::Layer(run) = &mut self.items[i] else {
                continue;
            };
            let (layer, _) = run.source.take().expect("only layers with a source change");
            let mut filtered = (*layer).clone();
            let mut keep = shown.iter();
            filtered.effects.retain(|_| *keep.next().unwrap_or(&true));
            let built = self.build(
                &filtered,
                &nodes,
                &HashMap::new(),
                &mut uploaded,
                &mut cache,
            );
            let Item::Layer(run) = &mut self.items[i] else {
                unreachable!()
            };
            unsafe { free(&self.gl, run) };
            match built {
                Some(mut new) => {
                    // Rasterized again, sized to the new buffers, on the next follow.
                    new.text = None;
                    *run = new;
                }
                // A layer over the frame with no effects left draws nothing.
                None => run.steps.clear(),
            }
            run.source = Some((layer, shown));
        }
        self.uploaded = uploaded;
        self.cache = cache;
    }

    /// Brings what's drawn in line with the scene nodes scripts change: where layers and
    /// systems are, whether they show, their colour and alpha, and texts.
    fn follow_scripts(&mut self) {
        for line in self.scripts.log() {
            eprintln!("{}: script: {line}", self.file.display());
        }
        if !self.scripts.active() {
            return;
        }
        self.reshow_effects();
        let nodes = self.scripts.nodes();
        for item in &mut self.items {
            match item {
                Item::Layer(run) => {
                    run.hidden = !scene::shown(&nodes, run.node);
                    if run.hidden {
                        continue;
                    }
                    let n = &nodes[run.node];
                    if let Some(t) = &n.text {
                        let file = self.file.display();
                        unsafe { retext(&self.gl, run, t, n.size) }
                            .unwrap_or_else(|e| eprintln!("{file}: text: {e}"));
                    }
                    if let Some(q) = run.quad {
                        let world = scene::world(&nodes, run.node);
                        run.corners = q.map(|p| world.apply(p));
                    }
                    run.tinted = Some((n.color, n.brightness, n.alpha));
                    for c in &n.constants {
                        let steps = run.steps.iter_mut();
                        for step in steps.filter(|s| s.effect == Some((c.effect, c.pass))) {
                            let Some(&(_, i)) = step.keys.iter().find(|(k, _)| *k == c.key) else {
                                continue;
                            };
                            let v = &mut step.constants[i].1;
                            for (old, new) in v.iter_mut().zip(&c.value) {
                                *old = *new;
                            }
                        }
                    }
                }
                Item::Particles(system) => {
                    system.hidden = !scene::shown(&nodes, system.node);
                    system.place(scene::world(&nodes, system.node).0);
                }
            }
        }
    }

    fn draw(&mut self, width: i32, height: i32, dt: f32) {
        for v in &mut self.videos {
            if let Err(e) = v.refresh() {
                eprintln!("{}: video: {e}", self.file.display());
            }
        }
        if !self.videos.is_empty() {
            // mpv leaves its own vertex array bound.
            unsafe { self.gl.bind_vertex_array(None) };
        }
        let (w, h) = (width as f32, height as f32);
        let (sw, sh) = (self.width, self.height);
        // Fill and Fit keep the scene's aspect ratio: one scale for both axes.
        let both = |s: f32| (s, s);
        let (sx, sy) = match self.settings.playback.scaling {
            Scaling::Fill => both((w / sw).max(h / sh)),
            Scaling::Fit => both((w / sw).min(h / sh)),
            Scaling::Stretch => (w / sw, h / sh),
            Scaling::Center => (1., 1.),
        };
        // Scene units, y up, to normalized device coordinates; GL matrices are column-major.
        let (ax, ay) = (2. * sx / w, 2. * sy / h);
        #[rustfmt::skip]
        let mvp = [
            ax, 0., 0., 0.,
            0., ay, 0., 0.,
            0., 0., 1., 0.,
            -sw / 2. * ax, -sh / 2. * ay, 0., 1.,
        ];
        let copies = self.items.iter().any(|i| match i {
            Item::Layer(run) => run.reads_frame(),
            Item::Particles(system) => system.reads_frame(),
        });
        if copies && self.frame.is_none_or(|(_, size)| size != [width, height]) {
            self.frame = unsafe { frame(&self.gl, self.frame.map(|(t, _)| t), [width, height]) }
                .inspect_err(|e| eprintln!("{}: frame copy: {e}", self.file.display()))
                .ok()
                .map(|t| (t, [width, height]));
        }
        let f = Frame {
            gl: &self.gl,
            programs: &self.programs,
            mvp,
            size: [width, height],
            dt,
            time: self.time,
            copy: self.frame.map(|(t, _)| t),
        };
        let gl = &self.gl;
        unsafe {
            f.screen();
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0., 0., 0., 1.);
            gl.clear(glow::COLOR_BUFFER_BIT);
            // The scene's own background, only where the scene is (letterboxing stays black).
            let (cw, ch) = (sw * sx, sh * sy);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                ((w - cw) / 2.) as i32,
                ((h - ch) / 2.) as i32,
                cw.ceil() as i32,
                ch.ceil() as i32,
            );
            let [r, g, b] = self.clear;
            gl.clear_color(r, g, b, 1.);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.disable(glow::SCISSOR_TEST);

            for item in &mut self.items {
                match item {
                    Item::Layer(run) => f.layer(run, self.quad),
                    Item::Particles(system) => system.draw(&f),
                }
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.disable(glow::BLEND);
        }
    }
}

/// What every draw of one frame shares.
struct Frame<'a> {
    gl: &'a glow::Context,
    programs: &'a [Program],
    /// Scene units to clip space.
    mvp: [f32; 16],
    /// The screen's size in pixels.
    size: [i32; 2],
    dt: f32,
    time: f32,
    /// Where passes that read the frame copy it to.
    copy: Option<glow::Texture>,
}

impl Frame<'_> {
    /// Targets the screen.
    unsafe fn screen(&self) {
        let [w, h] = self.size;
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, w, h);
        }
    }

    /// Switches to the step's program.
    unsafe fn program(&self, step: &Step) -> &Program {
        let p = &self.programs[step.program];
        unsafe { self.gl.use_program(Some(p.id)) };
        p
    }

    /// Sets the engine's uniforms on the current program, then the step's constants and textures.
    /// `mode` is how `BLEND_STEP` shapes the output.
    unsafe fn uniforms(&self, p: &Program, step: &Step, mvp: &[f32; 16], mode: i32) {
        let gl = self.gl;
        let [w, h] = self.size.map(|v| v as f32);
        unsafe {
            for m in &p.mvp {
                gl.uniform_matrix_4_f32_slice(m.as_ref(), false, mvp);
            }
            for m in &p.identity {
                gl.uniform_matrix_4_f32_slice(Some(m), false, &IDENTITY);
            }
            for c in &p.centre {
                gl.uniform_2_f32(Some(c), 0.5, 0.5);
            }
            gl.uniform_1_f32(p.time.as_ref(), self.time);
            gl.uniform_1_f32(p.frametime.as_ref(), self.dt);
            gl.uniform_3_f32(p.screen.as_ref(), w, h, w / h);
            gl.uniform_1_i32(p.mode.as_ref(), mode);
            for (loc, v) in &step.constants {
                set(gl, loc.as_ref(), v);
            }
            if let (Some(unit), Some(copy)) = (step.frame, self.copy) {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, Some(copy));
                if let Some(r) = p.resolution.get(unit as usize) {
                    gl.uniform_4_f32(r.as_ref(), w, h, w, h);
                }
            }
            for &(unit, t) in &step.textures {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
                let [tw, th] = t.size;
                if let Some(r) = p.resolution.get(unit as usize) {
                    gl.uniform_4_f32(r.as_ref(), tw, th, tw, th);
                }
                if unit == 0 {
                    gl.uniform_2_f32(p.texel[0].as_ref(), 1. / tw, 1. / th);
                    gl.uniform_2_f32(p.texel[1].as_ref(), 0.5 / tw, 0.5 / th);
                }
            }
        }
    }

    /// Copies what's on screen so far into the frame copy, within `area` (x, y, width, height
    /// in pixels), and leaves it bound on [`FRAME_UNIT`]; false without a copy.
    unsafe fn copy_frame(&self, [x, y, w, h]: [i32; 4]) -> bool {
        let Some(copy) = self.copy else {
            return false;
        };
        let gl = self.gl;
        unsafe {
            gl.active_texture(glow::TEXTURE0 + FRAME_UNIT);
            gl.bind_texture(glow::TEXTURE_2D, Some(copy));
            if w > 0 && h > 0 {
                gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, x, y, x, y, w, h);
            }
        }
        true
    }

    /// The whole screen, as an area to copy.
    fn everywhere(&self) -> [i32; 4] {
        [0, 0, self.size[0], self.size[1]]
    }

    /// The pixels scene-space `corners` cover on screen, clipped to it.
    fn area(&self, corners: &[[f32; 2]; 4]) -> [i32; 4] {
        let [w, h] = self.size.map(|v| v as f32);
        let m = &self.mvp;
        let pixels = corners.map(|[x, y]| {
            let px = ((m[0] * x + m[4] * y + m[12]) + 1.) / 2. * w;
            let py = ((m[1] * x + m[5] * y + m[13]) + 1.) / 2. * h;
            [px, py]
        });
        let lo = |i: usize| pixels.iter().map(|p| p[i]).fold(f32::MAX, f32::min);
        let hi = |i: usize| pixels.iter().map(|p| p[i]).fold(f32::MIN, f32::max);
        let x0 = (lo(0).floor().max(0.) as i32).min(self.size[0]);
        let y0 = (lo(1).floor().max(0.) as i32).min(self.size[1]);
        let x1 = (hi(0).ceil().max(0.) as i32).min(self.size[0]);
        let y1 = (hi(1).ceil().max(0.) as i32).min(self.size[1]);
        [x0, y0, x1 - x0, y1 - y0]
    }

    /// Runs an image layer's steps: into its buffers, and the last onto the screen.
    unsafe fn layer(&self, run: &Run, quad: glow::Buffer) {
        let gl = self.gl;
        // Corners are top-left, top-right, bottom-left, bottom-right: a triangle strip.
        let uvs = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]];
        if run.hidden {
            return;
        }
        let area = self.area(&run.corners);
        unsafe {
            let reads = run.steps.iter().any(|s| s.frame.is_some());
            // Without the frame behind it the layer would show garbage.
            if reads && !self.copy_frame(area) {
                return;
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad));
            layout(gl, &[2, 2]);
            for (k, step) in run.steps.iter().enumerate() {
                let p = self.program(step);
                let (positions, mvp, mode) = match step.target {
                    // A material reading the frame is placed where the layer is on screen, to
                    // find what's under it (composelayer), while it draws into the buffer.
                    Some(i) if k == 0 && step.frame.is_some() => {
                        self.target(&run.buffers[i]);
                        (run.corners, self.mvp, 0)
                    }
                    Some(i) => {
                        // Buffers keep the image's top row first, like uploaded textures.
                        self.target(&run.buffers[i]);
                        (uvs.map(|[u, v]| [u * 2. - 1., v * 2. - 1.]), IDENTITY, 0)
                    }
                    None => {
                        self.screen();
                        let mode = match (run.blend, self.copy) {
                            (Blend::Mode(m), Some(_)) => {
                                self.copy_frame(area);
                                gl.disable(glow::BLEND);
                                gl.uniform_1_i32(p.blend.as_ref(), m);
                                3
                            }
                            (blend, _) => blend_func(gl, blend),
                        };
                        (run.corners, self.mvp, mode)
                    }
                };
                let mut vertices = [0f32; 16];
                for (i, (pos, uv)) in positions.iter().zip(uvs).enumerate() {
                    vertices[i * 4..][..4].copy_from_slice(&[pos[0], pos[1], uv[0], uv[1]]);
                }
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&vertices), glow::STREAM_DRAW);
                self.uniforms(p, step, &mvp, mode);
                if k == 0
                    && let Some(([r, g, b], brightness, alpha)) = run.tinted
                {
                    for (loc, t) in &run.tint {
                        match t {
                            Tint::Color4 => {
                                let [r, g, b] = [r, g, b].map(|c| c * brightness);
                                gl.uniform_4_f32(Some(loc), r, g, b, alpha);
                            }
                            Tint::Color => gl.uniform_3_f32(Some(loc), r, g, b),
                            Tint::Alpha => gl.uniform_1_f32(Some(loc), alpha),
                        }
                    }
                }
                let onto_screen = step.target.is_none();
                if onto_screen {
                    self.mipmap(run, step, area, true);
                }
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                if onto_screen {
                    self.mipmap(run, step, area, false);
                }
            }
        }
    }

    /// Turns mipmapping on or off for the step's inputs among the layer's buffers that `area`
    /// shows over twice smaller than they are, building the mips when turning it on. Up to 2x,
    /// bilinear level 0 already averages every texel and stays sharp (4K scenes at 1080p);
    /// past it, a layer aliases and shimmers without mips. Off again, passes into buffers never
    /// sample stale levels.
    unsafe fn mipmap(&self, run: &Run, step: &Step, [_, _, w, h]: [i32; 4], on: bool) {
        let gl = self.gl;
        let filter = if on {
            glow::LINEAR_MIPMAP_LINEAR
        } else {
            glow::LINEAR
        };
        for &(unit, t) in &step.textures {
            let shrunk = t.size[0] > 2. * w as f32 || t.size[1] > 2. * h as f32;
            if !shrunk || !run.buffers.iter().any(|b| b.tex.id == t.id) {
                continue;
            }
            unsafe {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
                if on {
                    gl.generate_mipmap(glow::TEXTURE_2D);
                    // Level 0 up to 2x, level 1 at 4x: trilinear's own choice blurs a 2x shrink.
                    gl.tex_parameter_f32(glow::TEXTURE_2D, glow::TEXTURE_LOD_BIAS, -1.);
                }
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
            }
        }
    }

    /// Targets one of a layer's buffers, unblended.
    unsafe fn target(&self, b: &Buffer) {
        let gl = self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(b.fbo));
            gl.viewport(0, 0, b.tex.size[0] as i32, b.tex.size[1] as i32);
            gl.disable(glow::BLEND);
        }
    }
}

/// Turns on GL blending for `blend` and returns the `BLEND_STEP` mode its colour needs. A
/// `Blend::Mode` without a frame copy draws as normal.
unsafe fn blend_func(gl: &glow::Context, blend: Blend) -> i32 {
    let (mode, src, dst) = match blend {
        Blend::Normal | Blend::Mode(_) => (0, glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA),
        Blend::Add => (0, glow::SRC_ALPHA, glow::ONE),
        Blend::Screen => (1, glow::ONE_MINUS_DST_COLOR, glow::ONE),
        Blend::Multiply => (2, glow::DST_COLOR, glow::ZERO),
    };
    unsafe {
        gl.enable(glow::BLEND);
        // The screen's alpha stays 1, so copies of the frame are opaque.
        gl.blend_func_separate(src, dst, glow::ZERO, glow::ONE);
    }
    mode
}

/// Points attributes 0, 1, ... at consecutive float groups of these sizes in the bound array
/// buffer, and turns the rest off.
unsafe fn layout(gl: &glow::Context, sizes: &[i32]) {
    let stride = sizes.iter().sum::<i32>() * 4;
    let mut offset = 0;
    unsafe {
        for (i, &n) in sizes.iter().enumerate() {
            gl.enable_vertex_attrib_array(i as u32);
            gl.vertex_attrib_pointer_f32(i as u32, n, glow::FLOAT, false, stride, offset);
            offset += n * 4;
        }
        for i in sizes.len()..particles::ATTRIBUTES.len() {
            gl.disable_vertex_attrib_array(i as u32);
        }
    }
}

/// The bytes of floats, for uploading.
fn bytes(v: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding or invalid bit patterns, and u8 needs no alignment.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
}

/// Renders `file` at `time` seconds into a binary PPM, without a compositor. For checking scenes
/// against their previews.
pub fn snapshot(file: &Path, out: &Path, time: f32, [w, h]: [i32; 2]) -> Result<()> {
    crate::gl::headless(w, h)?;
    let settings = Settings {
        playback: Default::default(),
        audio: false,
        paused: false,
    };
    let mut player = ScenePlayer::new(file, settings)?;
    // Loaded again only to report what the scene asked for.
    let scene = Scene::load(file, kinoko_core::steam::assets_dir().as_deref())?;
    let (mut layers, mut effects, mut systems) = (0, 0, 0);
    for o in &scene.objects {
        match o {
            Object::Layer(l) => (layers, effects) = (layers + 1, effects + l.effects.len()),
            Object::Particles(_) => systems += 1,
        }
    }
    eprintln!("snapshot: {layers} layers, {effects} effects built, {systems} particle systems");
    // Videos decode in the background: wait for their first frames.
    let start = Instant::now();
    while player.videos.iter().any(|v| !v.ready()) && start.elapsed().as_secs() < 10 {
        for v in &mut player.videos {
            v.refresh()?;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Frame by frame, as playing does, so scripts see each frame.
    let (frames, start) = ((time * 30.).ceil().max(1.) as u32, Instant::now());
    for _ in 0..frames {
        player.advance(time / frames as f32);
    }
    let per_frame = start.elapsed().as_secs_f64() * 1000. / frames as f64;
    eprintln!("snapshot: {per_frame:.2} ms per frame to advance");
    player.draw(w, h, 0.);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    unsafe {
        player.gl.read_pixels(
            0,
            0,
            w,
            h,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut rgba)),
        );
    }
    let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
    // GL rows run bottom to top.
    for row in rgba.chunks_exact(w as usize * 4).rev() {
        ppm.extend(row.as_chunks::<4>().0.iter().flat_map(|p| &p[..3]));
    }
    std::fs::write(out, ppm)?;
    Ok(())
}

#[rustfmt::skip]
const IDENTITY: [f32; 16] = [
    1., 0., 0., 0.,
    0., 1., 0., 0.,
    0., 0., 1., 0.,
    0., 0., 0., 1.,
];

/// Sets a float uniform of 1 to 4 components, or a 4x4 matrix.
unsafe fn set(gl: &glow::Context, loc: Option<&glow::UniformLocation>, v: &[f32]) {
    unsafe {
        match v.len() {
            1 => gl.uniform_1_f32(loc, v[0]),
            2 => gl.uniform_2_f32_slice(loc, v),
            3 => gl.uniform_3_f32_slice(loc, v),
            4 => gl.uniform_4_f32_slice(loc, v),
            16 => gl.uniform_matrix_4_f32_slice(loc, false, v),
            _ => {}
        }
    }
}

impl Drop for ScenePlayer {
    /// Runs with the target's context current (see `Surface`), so the objects can be freed.
    fn drop(&mut self) {
        let gl = &self.gl;
        unsafe {
            for t in &self.textures {
                gl.delete_texture(*t);
            }
            for v in &self.videos {
                v.delete(gl);
            }
            for item in &mut self.items {
                match item {
                    Item::Layer(run) => free(gl, run),
                    Item::Particles(system) => system.delete(gl),
                }
            }
            for p in &self.programs {
                gl.delete_program(p.id);
            }
            if let Some((t, _)) = self.frame {
                gl.delete_texture(t);
            }
            gl.delete_buffer(self.quad);
        }
    }
}

unsafe fn link(gl: &glow::Context, vertex: &str, fragment: &str) -> Result<glow::Program> {
    unsafe {
        let program = gl.create_program()?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, vertex),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let log = errors(&gl.get_shader_info_log(shader));
                gl.delete_shader(shader);
                gl.delete_program(program);
                return Err(log.trim().into());
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.bind_attrib_location(program, 1, "a_TexCoord");
        for (i, (name, _)) in particles::ATTRIBUTES.iter().enumerate() {
            gl.bind_attrib_location(program, i as u32, name);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            let log = errors(&gl.get_program_info_log(program));
            gl.delete_program(program);
            return Err(log.trim().into());
        }
        Ok(program)
    }
}

/// A compile log without its warnings, which WE shaders produce by the dozen.
fn errors(log: &str) -> String {
    let errors: Vec<&str> = log.lines().filter(|l| l.contains("error")).collect();
    match errors.is_empty() {
        true => log.trim().to_owned(),
        false => errors.join("; "),
    }
}

/// Uploads an image with mipmaps for downscaled layers: DXT blocks as they are, with their own
/// mips, where the GPU samples them; anything else as RGBA8.
unsafe fn texture(gl: &glow::Context, img: &Image) -> Result<Tex> {
    let s3tc = gl
        .supported_extensions()
        .contains("GL_EXT_texture_compression_s3tc");
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        let param = |name, value: u32| gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        match &img.pixels {
            Pixels::Blocks(levels) if s3tc => {
                let format = match img.format {
                    tex::DXT1 => glow::COMPRESSED_RGBA_S3TC_DXT1_EXT,
                    tex::DXT3 => glow::COMPRESSED_RGBA_S3TC_DXT3_EXT,
                    _ => glow::COMPRESSED_RGBA_S3TC_DXT5_EXT,
                };
                for (k, data) in levels.iter().enumerate() {
                    let [w, h] = [img.width, img.height].map(|v| (v >> k).max(1) as i32);
                    let (k, size) = (k as i32, data.len() as i32);
                    gl.compressed_tex_image_2d(
                        glow::TEXTURE_2D,
                        k,
                        format as i32,
                        w,
                        h,
                        0,
                        size,
                        data,
                    );
                }
                param(glow::TEXTURE_MAX_LEVEL, levels.len() as u32 - 1);
            }
            _ => {
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    img.width as i32,
                    img.height as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&img.rgba())),
                );
                gl.generate_mipmap(glow::TEXTURE_2D);
            }
        }
        let wrap = match img.clamp {
            true => glow::CLAMP_TO_EDGE,
            false => glow::REPEAT,
        };
        param(glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR);
        param(glow::TEXTURE_MAG_FILTER, glow::LINEAR);
        param(glow::TEXTURE_WRAP_S, wrap);
        param(glow::TEXTURE_WRAP_T, wrap);
        Ok(Tex {
            id: tex,
            size: [img.width as f32, img.height as f32],
        })
    }
}

/// (Re)allocates `old`, or a new texture, at `size` for copies of the frame.
unsafe fn frame(
    gl: &glow::Context,
    old: Option<glow::Texture>,
    [w, h]: [i32; 2],
) -> Result<glow::Texture> {
    unsafe {
        let tex = match old {
            Some(t) => t,
            None => gl.create_texture()?,
        };
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        // No mipmaps (without them a mipmapped filter reads as black), and no wrapping: layers
        // partly off screen read its edge.
        let param = |name, value: u32| gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        param(glow::TEXTURE_MIN_FILTER, glow::LINEAR);
        param(glow::TEXTURE_MAG_FILTER, glow::LINEAR);
        param(glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE);
        param(glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE);
        Ok(tex)
    }
}

/// An RGBA8 render target.
/// Deletes a layer's buffers.
unsafe fn free(gl: &glow::Context, run: &mut Run) {
    for b in run.buffers.drain(..) {
        unsafe {
            gl.delete_framebuffer(b.fbo);
            gl.delete_texture(b.tex.id);
        }
    }
    run.scales.clear();
}

/// Rasterizes a text layer again when its string or layout changed: its texture, its quad, and
/// its buffers follow the new size.
unsafe fn retext(gl: &glow::Context, run: &mut Run, t: &scene::Text, size: [f32; 2]) -> Result<()> {
    let style = t.style(size);
    if run
        .text
        .as_ref()
        .is_some_and(|(s, st)| *s == t.string && *st == style)
    {
        return Ok(());
    }
    let raster = text::raster(&t.font, &t.string, &style);
    run.text = Some((t.string.clone(), style));
    run.quad = Some(scene::quad(raster.size, raster.centre));
    let image = raster.image;
    let Some(id) = run.steps[0]
        .textures
        .iter()
        .find(|(unit, _)| *unit == 0)
        .map(|(_, t)| t.id)
    else {
        return Err("text layer has no texture".into());
    };
    let mut resized = vec![(id, [image.width as f32, image.height as f32])];
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(id));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            image.width as i32,
            image.height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&image.rgba())),
        );
        gl.generate_mipmap(glow::TEXTURE_2D);
        for (b, scale) in run.buffers.iter_mut().zip(&run.scales) {
            let [w, h] = [image.width, image.height].map(|v| ((v as f32 / scale) as i32).max(1));
            gl.bind_texture(glow::TEXTURE_2D, Some(b.tex.id));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w,
                h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            b.tex.size = [w as f32, h as f32];
            resized.push((b.tex.id, b.tex.size));
        }
    }
    for step in &mut run.steps {
        for (_, tex) in &mut step.textures {
            if let Some((_, size)) = resized.iter().find(|(id, _)| *id == tex.id) {
                tex.size = *size;
            }
        }
    }
    Ok(())
}

unsafe fn buffer(gl: &glow::Context, [w, h]: [i32; 2]) -> Result<Buffer> {
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        let param = |name, value: u32| gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        param(glow::TEXTURE_MIN_FILTER, glow::LINEAR);
        param(glow::TEXTURE_MAG_FILTER, glow::LINEAR);
        param(glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE);
        param(glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE);
        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(tex),
            0,
        );
        gl.clear_color(0., 0., 0., 0.);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        Ok(Buffer {
            fbo,
            tex: Tex {
                id: tex,
                size: [w as f32, h as f32],
            },
        })
    }
}
