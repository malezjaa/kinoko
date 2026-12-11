//! Wallpaper Engine scenes, reduced to what draws: image layers (a quad, its material's shader,
//! and its effects) and particle systems.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::particle::{self, Overrides, Renderer};
use crate::pkg::{Package, invalid};
use crate::shader;
use crate::tex::{self, Image, Video};
use crate::text;

pub struct Scene {
    /// Size in scene units; layers are placed in this space, y up.
    pub width: f32,
    pub height: f32,
    pub clear: [f32; 3],
    /// Back to front.
    pub objects: Vec<Object>,
    /// Textures the passes sample, by name. Empty when loaded without decoding.
    pub images: HashMap<String, Image>,
    /// Video textures, by name, likewise.
    pub videos: HashMap<String, Video>,
    /// What lights lit materials: a colour everywhere, and point lights.
    pub ambient: [f32; 3],
    pub lights: Vec<Light>,
    /// Every object's changeable state, in the scene's order; drawn objects point into it.
    pub nodes: Vec<Node>,
    /// Scripts on object properties. Empty when WE's script classes are missing.
    pub scripts: Vec<Binding>,
    /// What scripts run on: WE's `baseclasses.js`, and its modules by import name.
    pub script_library: Option<(String, Vec<(String, String)>)>,
    /// The project's user properties, as `project.json` has them.
    pub user_properties: Value,
    /// Layers and effects that were left out, and why.
    pub skipped: Vec<String>,
}

/// What scripts may change about an object, and drawing follows each frame.
#[derive(Clone)]
pub struct Node {
    pub id: i64,
    pub name: String,
    pub parent: Option<usize>,
    pub origin: [f32; 3],
    pub scale: [f32; 3],
    /// Radians.
    pub angles: [f32; 3],
    pub visible: bool,
    pub alpha: f32,
    pub color: [f32; 3],
    pub brightness: f32,
    /// Its size in layer units, as the scene gives it.
    pub size: [f32; 2],
    pub text: Option<Text>,
    /// Whether each of its effects shows, in the scene file's order.
    pub effects: Vec<bool>,
    /// Effect constants scripts drive: effect, pass, material key, and value.
    pub constants: Vec<Constant>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Constant {
    pub effect: usize,
    pub pass: usize,
    pub key: String,
    pub value: Vec<f32>,
}

/// A text layer's string and how it is laid out.
#[derive(Clone)]
pub struct Text {
    pub string: String,
    pub font: Arc<ab_glyph::FontVec>,
    pub pointsize: f32,
    pub padding: f32,
    pub align: [text::Align; 2],
    pub max_width: f32,
    pub limit_width: bool,
    pub max_rows: f32,
    pub limit_rows: bool,
}

impl Text {
    pub fn style(&self, size: [f32; 2]) -> text::Style {
        text::Style {
            pointsize: self.pointsize,
            padding: self.padding,
            size,
            align: self.align,
            max_width: (self.limit_width && self.max_width > 0.).then_some(self.max_width),
            max_rows: self.limit_rows.then_some(self.max_rows.max(1.) as usize),
        }
    }
}

/// A script on one of an object's properties.
pub struct Binding {
    pub node: usize,
    /// The property's name, as `thisLayer` spells it.
    pub property: String,
    pub source: String,
    /// The values the scene sets for the script's own properties, by name.
    pub properties: Map<String, Value>,
}

/// Object properties that scripts drive (besides effects' visibility and constants). Others
/// (sound volume, particle rates) keep their authored value.
const SCRIPTED: [&str; 9] = [
    "text",
    "visible",
    "scale",
    "origin",
    "alpha",
    "color",
    "angles",
    "pointsize",
    "maxwidth",
];

/// Where a node is in the scene, through its parents.
pub fn world(nodes: &[Node], node: usize) -> Affine {
    let mut out = Affine::IDENTITY;
    let mut at = Some(node);
    for _ in 0..32 {
        let Some(i) = at else { break };
        let n = &nodes[i];
        out = Affine::new(
            [n.origin[0], n.origin[1]],
            [n.scale[0], n.scale[1]],
            n.angles[2],
        )
        .then(out);
        at = n.parent;
    }
    out
}

/// True when the node and all its parents are visible.
pub fn shown(nodes: &[Node], node: usize) -> bool {
    let mut at = Some(node);
    for _ in 0..32 {
        let Some(i) = at else { return true };
        if !nodes[i].visible {
            return false;
        }
        at = nodes[i].parent;
    }
    false
}

/// A quad of `size` around `centre`, in object space: top-left, top-right, bottom-left,
/// bottom-right.
pub fn quad([w, h]: [f32; 2], [cx, cy]: [f32; 2]) -> [[f32; 2]; 4] {
    [[-w, h], [w, h], [-w, -h], [w, -h]].map(|[x, y]| [x / 2. + cx, y / 2. + cy])
}

pub enum Object {
    Layer(Layer),
    Particles(Particles),
}

#[derive(Clone)]
pub struct Layer {
    pub name: String,
    pub node: usize,
    /// A plain colour, usually a canvas for its effects.
    pub solid: bool,
    /// Top-left, top-right, bottom-left, bottom-right, in scene units.
    pub corners: [[f32; 2]; 4],
    /// The corners in object space, which its node's transform places; `None` for layers that
    /// cover the scene.
    pub quad: Option<[[f32; 2]; 4]>,
    pub blend: Blend,
    /// Pixel size of the buffers its effects run in.
    pub size: [u32; 2],
    /// Draws the layer with its material's own shader.
    pub material: Pass,
    /// Applied in order to the material's output.
    pub effects: Vec<Effect>,
}

pub struct Particles {
    pub name: String,
    pub node: usize,
    /// System space to scene space: x' = a x + c y + e, y' = b x + d y + f, as [a b c d e f].
    pub transform: [f32; 6],
    /// Scales system z; only perspective systems use it.
    pub depth: f32,
    /// The camera a perspective system is seen through, in scene space: it looks down -z at
    /// the scene's centre, from where the z = 0 plane fills the scene. `None` for flat systems.
    pub eye: Option<[f32; 3]>,
    pub blend: Blend,
    /// Draws the particles with `genericparticle`.
    pub material: Pass,
    pub definition: particle::Definition,
    pub overrides: Overrides,
    /// Its share of the scene's particle budget.
    pub max: usize,
    /// Systems that run off this one, drawn after it.
    pub children: Vec<Child>,
}

/// A point light, in scene space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    pub origin: [f32; 3],
    /// Colour times intensity.
    pub color: [f32; 3],
    /// Where it fades out, and how its strength falls towards there.
    pub radius: f32,
    pub exponent: f32,
}

pub struct Child {
    pub link: particle::Link,
    /// The chance a particle of the parent gets this child's particles.
    pub probability: f32,
    pub system: Particles,
}

/// The texture unit refracting particles read the frame from.
const REFRACT_UNIT: u32 = 3;

#[derive(Clone)]
pub struct Effect {
    pub name: String,
    /// Its place among the object's effects in the scene file, which scripts name it by.
    pub index: usize,
    /// Buffers the passes render into besides the output: name, and how many times smaller
    /// than the layer.
    pub buffers: Vec<(String, f32)>,
    pub passes: Vec<Pass>,
}

/// One draw with a WE shader.
#[derive(Clone)]
pub struct Pass {
    /// GLSL bodies, without a `#version` line.
    pub vertex: String,
    pub fragment: String,
    /// Uniform values, each sized to its GLSL type.
    pub constants: Vec<(String, Vec<f32>)>,
    /// The material keys (and labels) scenes set constants by, with the constant each sets.
    pub keys: Vec<(String, usize)>,
    /// Texture unit, and what it samples.
    pub textures: Vec<(u32, Input)>,
    /// One of the effect's buffers; `None` writes the effect's (or the layer's) output.
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// A texture in `Scene::images`.
    Image(String),
    /// [`PREVIOUS`] or one of the effect's buffers.
    Buffer(String),
    /// The frame drawn so far (`_rt_FullFrameBuffer`), in screen space: v runs up.
    Frame,
    /// A video in `Scene::videos`, at its current frame.
    Video(String),
}

/// The buffer an effect reads its input from.
pub const PREVIOUS: &str = "previous";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Blend {
    Normal,
    Add,
    Multiply,
    Screen,
    /// One of WE's `colorBlendMode`s (1 to 32), blended in the shader over a copy of the frame.
    Mode(i32),
}

impl Scene {
    /// Loads a scene file (the project's `file`) from `scene.pkg` or loose files, plus WE's `assets`.
    pub fn load(file: &Path, assets: Option<&Path>) -> io::Result<Self> {
        let scene = Self::read(file, assets, true)?;
        if scene.objects.is_empty() {
            return Err(invalid(&format!(
                "nothing in this scene can be drawn yet ({})",
                scene.skipped.join("; ")
            )));
        }
        Ok(scene)
    }

    /// True when the scene has layers this renderer can draw. Cheap: it reads no textures.
    pub fn drawable(file: &Path, assets: Option<&Path>) -> bool {
        Self::read(file, assets, false).is_ok_and(|s| !s.objects.is_empty())
    }

    /// With `decode` off, no textures are read.
    fn read(file: &Path, assets: Option<&Path>, decode: bool) -> io::Result<Self> {
        let dir = file
            .parent()
            .ok_or_else(|| invalid("scene has no project folder"))?;
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("bad scene file name"))?;
        let pkg = match Package::open(&dir.join("scene.pkg")) {
            Ok(p) => Some(p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let files = Files {
            pkg,
            dir: dir.to_path_buf(),
            assets: assets.map(Path::to_path_buf),
        };
        let project: Value = fs::read(dir.join("project.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let scene = files
            .json(name)
            .ok_or_else(|| invalid(&format!("{name} is missing or broken")))?;
        Self::build(&scene, &project["general"]["properties"], &files, decode)
    }

    fn build(scene: &Value, props: &Value, files: &Files, decode: bool) -> io::Result<Self> {
        let props = Props(props);
        let general = &scene["general"];
        let ortho = &general["orthogonalprojection"];
        if !ortho.is_object() {
            return Err(invalid("3D scenes are not supported yet"));
        }
        let size = |key, default| ortho[key].as_f64().map_or(default, |v| v as f32);
        let objects: Vec<&Map<String, Value>> = scene["objects"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_object).collect())
            .unwrap_or_default();
        let index: HashMap<i64, usize> = objects
            .iter()
            .enumerate()
            .filter_map(|(i, o)| Some((o.get("id")?.as_i64()?, i)))
            .collect();
        let mut nodes: Vec<Node> = objects.iter().map(|o| node(o, &index, &props)).collect();
        let library = script_library(files);
        let scripts: Vec<Binding> = match library {
            Some(_) => bindings(&objects, &props, &mut nodes),
            None => Vec::new(),
        };

        let (width, height) = (size("width", 1920.), size("height", 1080.));
        let mut ctx = Ctx {
            files,
            props,
            scene: [width, height],
            eye: [
                width / 2.,
                height / 2.,
                camera_distance(general, height, &props),
            ],
            decode,
            // Scripts may show hidden objects, so those are built too.
            keep_hidden: !scripts.is_empty(),
            images: HashMap::new(),
            videos: HashMap::new(),
            fonts: HashMap::new(),
        };
        let mut out = Self {
            width,
            height,
            clear: vec3(&props.floats(general.get("clearcolor"), &[0., 0., 0.])),
            objects: Vec::new(),
            images: HashMap::new(),
            videos: HashMap::new(),
            ambient: vec3(&props.floats(general.get("ambientcolor"), &[0., 0., 0.])),
            lights: Vec::new(),
            nodes: Vec::new(),
            scripts,
            script_library: library,
            user_properties: props.0.clone(),
            skipped: Vec::new(),
        };
        for (i, o) in objects.iter().enumerate() {
            let str = |key| o.get(key).and_then(Value::as_str);
            if let Some(kind) = str("light") {
                let name = str("name").filter(|n| !n.is_empty()).unwrap_or(kind);
                match light(o, kind, &nodes, i, &props) {
                    Ok(Some(_)) if out.lights.len() == shader::MAX_LIGHTS => out
                        .skipped
                        .push(format!("{name}: past the {} lights", shader::MAX_LIGHTS)),
                    Ok(Some(l)) => out.lights.push(l),
                    Ok(None) => {}
                    Err(e) => out.skipped.push(format!("{name}: {e}")),
                }
                continue;
            }
            let built = match (str("image"), str("particle"), o.get("text")) {
                (Some(model), ..) => {
                    let name = str("name").unwrap_or(model);
                    image_layer(o, name, model, &nodes, i, &mut ctx, &mut out.skipped)
                        .map(|l| l.map(Object::Layer))
                        .map_err(|e| (name, e))
                }
                (None, None, Some(_)) => {
                    let name = str("name").unwrap_or("text");
                    text_layer(o, name, &mut nodes, i, &mut ctx, &mut out.skipped)
                        .map(|l| l.map(Object::Layer))
                        .map_err(|e| (name, e))
                }
                (None, Some(file), _) => {
                    let name = str("name").unwrap_or(file);
                    particles(o, name, file, &nodes, i, &mut ctx, &mut out.skipped)
                        .map(|p| p.map(Object::Particles))
                        .map_err(|e| (name, e))
                }
                _ => continue,
            };
            match built {
                Ok(Some(object)) => out.objects.push(object),
                Ok(None) => {}
                Err((name, e)) => out.skipped.push(format!("{name}: {e}")),
            }
        }
        out.share_particles();
        out.nodes = nodes;
        out.images = ctx.images;
        out.videos = ctx.videos;
        Ok(out)
    }
}

impl Scene {
    /// Fits the systems' particle limits, children's included, into the scene's budget.
    fn share_particles(&mut self) {
        fn limits<'p>(p: &'p mut Particles, out: &mut Vec<&'p mut usize>) {
            out.push(&mut p.max);
            for child in &mut p.children {
                limits(&mut child.system, out);
            }
        }
        let mut all = Vec::new();
        for object in &mut self.objects {
            if let Object::Particles(p) = object {
                limits(p, &mut all);
            }
        }
        let wanted: Vec<usize> = all.iter().map(|m| **m).collect();
        for (max, share) in all.into_iter().zip(particle::budget(&wanted)) {
            *max = share;
        }
    }
}

/// What building passes needs besides the JSON at hand.
struct Ctx<'a> {
    files: &'a Files,
    props: Props<'a>,
    /// The scene's size, which fullscreen layers cover.
    scene: [f32; 2],
    /// Where perspective particle systems are seen from.
    eye: [f32; 3],
    decode: bool,
    /// Builds objects that start out hidden.
    keep_hidden: bool,
    images: HashMap<String, Image>,
    videos: HashMap<String, Video>,
    /// Fonts text layers use, by their name in the scene.
    fonts: HashMap<String, Arc<ab_glyph::FontVec>>,
}

/// Where a pass's material lives, and the buffers it may name.
#[derive(Default)]
struct Scope<'a> {
    /// The effect's folder: its files may sit there instead of at the root.
    dir: &'a str,
    /// Texture units bound to buffers.
    binds: &'a [(u32, String)],
    buffers: &'a [(String, f32)],
    /// Effect passes read [`PREVIOUS`] on unit 0 unless told otherwise.
    effect: bool,
    /// Particle materials read sprite sheets whole, and get the engine's particle combos.
    particles: bool,
    /// Particles stretch along their velocity (`TRAILRENDERER`).
    trail: bool,
}

/// Builds one image object's layer; `None` for hidden layers and ones that only matter with effects.
fn image_layer(
    o: &Map<String, Value>,
    name: &str,
    model: &str,
    nodes: &[Node],
    node: usize,
    ctx: &mut Ctx,
    skipped: &mut Vec<String>,
) -> io::Result<Option<Layer>> {
    if !ctx.keep_hidden && !shown(nodes, node) {
        return Ok(None);
    }
    let model = ctx
        .files
        .json(model)
        .ok_or_else(|| invalid("model is missing"))?;
    layer(o, name, &model, None, nodes, node, ctx, skipped)
}

/// Builds a text object's layer: its text rasterized into a texture that WE's font material
/// tints. `None` when hidden.
fn text_layer(
    o: &Map<String, Value>,
    name: &str,
    nodes: &mut [Node],
    node: usize,
    ctx: &mut Ctx,
    skipped: &mut Vec<String>,
) -> io::Result<Option<Layer>> {
    let props = ctx.props;
    if !ctx.keep_hidden && !shown(nodes, node) {
        return Ok(None);
    }
    let font_name = o.get("font").and_then(Value::as_str).unwrap_or_default();
    let font = match ctx.fonts.get(font_name) {
        Some(f) => f.clone(),
        None => {
            let bytes = font_file(font_name, ctx.files)
                .ok_or_else(|| invalid(&format!("font {font_name} is missing")))?;
            let f = Arc::new(text::font(bytes)?);
            ctx.fonts.insert(font_name.to_owned(), f.clone());
            f
        }
    };
    let string = |key: &str| props.string(o.get(key)).unwrap_or_default();
    let text = Text {
        string: string("text"),
        font,
        pointsize: props.float(o.get("pointsize"), 32.),
        padding: props.float(o.get("padding"), 0.),
        align: [
            text::Align::parse(&string("horizontalalign")),
            text::Align::parse(&string("verticalalign")),
        ],
        max_width: props.float(o.get("maxwidth"), 0.),
        limit_width: props.bool(o.get("limitwidth"), false),
        max_rows: props.float(o.get("maxrows"), 1.),
        limit_rows: props.bool(o.get("limitrows"), false),
    };
    let raster = text::raster(&text.font, &text.string, &text.style(nodes[node].size));
    nodes[node].text = Some(text);
    let key = format!("text {}", nodes[node].id);
    ctx.images.insert(key.clone(), raster.image);
    let model = json!({"material": "materials/fonts/basefont.json", "textures": [key]});
    let quad = quad(raster.size, raster.centre);
    layer(o, name, &model, Some(quad), nodes, node, ctx, skipped)
}

/// A font file: the scene's or WE's, or for WE's `systemfont_<family>` the system's closest.
fn font_file(name: &str, files: &Files) -> Option<Vec<u8>> {
    let system = name.strip_prefix("systemfont_").and_then(|family| {
        let out = std::process::Command::new("fc-match")
            .args(["-f", "%{file}", family])
            .output()
            .ok()?;
        fs::read(String::from_utf8(out.stdout).ok()?).ok()
    });
    system
        .or_else(|| files.read(name))
        .or_else(|| files.read("fonts/NotoSans-Regular.ttf"))
}

/// Builds a layer from its model (an image's model file, or what stands in for one); `None` for
/// hidden layers and ones that only matter with effects.
#[allow(clippy::too_many_arguments)]
fn layer(
    o: &Map<String, Value>,
    name: &str,
    model: &Value,
    text_quad: Option<[[f32; 2]; 4]>,
    nodes: &[Node],
    node: usize,
    ctx: &mut Ctx,
    skipped: &mut Vec<String>,
) -> io::Result<Option<Layer>> {
    let props = ctx.props;
    let world = world(nodes, node);
    // Fullscreen layers are passthrough layers over the whole scene. Their own material samples
    // the frame with uvs, upside down under GL; composelayer finds it by screen position.
    let fullscreen = model["fullscreen"] == true;
    let material = match fullscreen {
        true => "materials/util/composelayer.json",
        false => model["material"].as_str().unwrap_or_default(),
    };
    let material = ctx
        .files
        .json(material)
        .ok_or_else(|| invalid("material is missing"))?;
    let mat_pass = &material["passes"][0];

    let Node {
        color,
        brightness,
        alpha,
        ..
    } = nodes[node];
    // The stock image shaders take alpha and brightness under these material keys.
    let object = json!({"Alpha": alpha, "Brightness": brightness});
    // A model naming textures stands in for the scene picking them.
    let mut material = pass(mat_pass, model, &object, &Scope::default(), ctx)?;
    if material
        .textures
        .iter()
        .any(|(_, t)| matches!(t, Input::Buffer(_)))
    {
        return Err(invalid("material reads a render target"));
    }
    // Set by the engine rather than the material: genericimage's versioned colour, and flat's.
    let [r, g, b] = color.map(|c| c * brightness);
    material.constants.extend([
        ("g_Color4".to_owned(), vec![r, g, b, alpha]),
        ("g_Color".to_owned(), color.to_vec()),
        ("g_Alpha".to_owned(), vec![alpha]),
    ]);

    let natural = material
        .textures
        .iter()
        .find_map(|(unit, t)| match t {
            _ if *unit != 0 => None,
            Input::Image(n) => ctx.images.get(n).map(|i| [i.width, i.height]),
            Input::Video(n) => ctx.videos.get(n).map(|v| [v.width, v.height]),
            Input::Buffer(_) | Input::Frame => None,
        })
        .map_or([1., 1.], |size| size.map(|v| v as f32));
    let [w, h] = match fullscreen {
        true => ctx.scene,
        false => vec2(&props.floats(o.get("size"), &natural)),
    };
    if w <= 0. || h <= 0. {
        return Err(invalid("layer has no size"));
    }
    let quad = match fullscreen {
        true => None,
        false => Some(text_quad.unwrap_or_else(|| quad([w, h], [0., 0.]))),
    };
    let corners = match quad {
        Some(q) => q.map(|p| world.apply(p)),
        None => [[0., h], [w, h], [0., 0.], [w, 0.]],
    };
    // Effects run at the texture's resolution; solid layers have none and use their size.
    let [bw, bh] = match natural {
        [1., 1.] => [w, h],
        n => n,
    };
    let size = [bw, bh].map(|v| (v.round() as u32).clamp(1, 8192));

    let blend = match (
        props.float(o.get("colorBlendMode"), 0.) as i32,
        &mat_pass["blending"],
    ) {
        (9 | 31, _) => Blend::Add,
        (0, b) if b == "additive" => Blend::Add,
        (0, _) => Blend::Normal,
        (2, _) => Blend::Multiply,
        (7, _) => Blend::Screen,
        (mode @ 1..=32, _) => Blend::Mode(mode),
        (mode, _) => return Err(invalid(&format!("unknown blend mode {mode}"))),
    };

    let mut effects = Vec::new();
    for (index, e) in o
        .get("effects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        // Scripts may show hidden effects; the node says which show.
        if !ctx.keep_hidden && !props.bool(e.get("visible"), true) {
            continue;
        }
        let file = e["file"].as_str().unwrap_or_default();
        match effect(file, index, e, ctx) {
            Ok(fx) => effects.push(fx),
            // A solid is a canvas for its effects (audio bars, gradients); alone it's a box.
            Err(err) if model["solidlayer"] == true => {
                return Err(invalid(&format!("solid layer lost effect {file}: {err}")));
            }
            Err(err) => skipped.push(format!("{name}: effect {file}: {err}")),
        }
    }
    // Without effects a layer over the frame draws the frame again.
    let compose = material.textures.iter().any(|(_, t)| *t == Input::Frame);
    if compose && effects.is_empty() {
        return Ok(None);
    }
    Ok(Some(Layer {
        name: name.to_owned(),
        node,
        solid: model["solidlayer"] == true,
        corners,
        quad,
        blend,
        size,
        material,
        effects,
    }))
}

/// A light object; `None` when it or a parent is hidden.
fn light(
    o: &Map<String, Value>,
    kind: &str,
    nodes: &[Node],
    node: usize,
    props: &Props,
) -> io::Result<Option<Light>> {
    if !matches!(kind, "point" | "lpoint") {
        return Err(invalid(&format!("{kind} lights are not supported yet")));
    }
    if !shown(nodes, node) {
        return Ok(None);
    }
    let [x, y] = world(nodes, node).apply([0., 0.]);
    let z = props.floats(o.get("origin"), &[0.; 3])[2];
    let intensity = props.float(o.get("intensity"), 1.);
    let color = vec3(&props.floats(o.get("color"), &[1.; 3]));
    // The radius divides the distance: it must not be zero.
    let radius = props.float(o.get("radius"), 1.);
    Ok(Some(Light {
        origin: [x, y, z],
        color: color.map(|c| c * intensity),
        radius: if radius > 0. { radius } else { 1. },
        exponent: props.float(o.get("exponent"), 2.),
    }))
}

/// Builds one particle object's system and its children; `None` when it or a parent is hidden.
fn particles(
    o: &Map<String, Value>,
    name: &str,
    file: &str,
    nodes: &[Node],
    node: usize,
    ctx: &mut Ctx,
    skipped: &mut Vec<String>,
) -> io::Result<Option<Particles>> {
    let props = ctx.props;
    if !ctx.keep_hidden && !shown(nodes, node) {
        return Ok(None);
    }
    let world = world(nodes, node);
    let over = o.get("instanceoverride").unwrap_or(&Value::Null);
    let factor = |key| props.float(over.get(key), 1.);
    let color = match (over.get("colorn"), over.get("color")) {
        (Some(c), _) => vec3(&props.floats(Some(c), &[1.; 3])),
        (None, Some(c)) => vec3(&props.floats(Some(c), &[255.; 3])).map(|v| v / 255.),
        _ => [1.; 3],
    };
    let overrides = Overrides {
        rate: factor("rate"),
        lifetime: factor("lifetime"),
        size: factor("size"),
        speed: factor("speed"),
        alpha: factor("alpha"),
        color,
        points: std::array::from_fn(|i| {
            let point = over.get(format!("controlpoint{i}"))?;
            Some(vec3(&props.floats(Some(point), &[0.; 3])))
        }),
    };
    let system = System {
        name,
        node,
        file,
        transform: world.0,
        depth: props
            .floats(o.get("scale"), &[1.; 3])
            .get(2)
            .copied()
            .unwrap_or(1.),
        overrides,
        count: factor("count").max(0.),
        max: None,
        origin: [0.; 3],
    };
    system.load(ctx, skipped, 0).map(Some)
}

/// A particle system file to load, and what the scene or its parent changes about it.
struct System<'a> {
    name: &'a str,
    node: usize,
    file: &'a str,
    transform: [f32; 6],
    depth: f32,
    overrides: Overrides,
    /// Multiplies its particle limit.
    count: f32,
    /// Replaces its particle limit.
    max: Option<usize>,
    /// Moves its emitters.
    origin: [f32; 3],
}

impl System<'_> {
    /// Loads the definition, its material and its children. Children that fail are left out.
    fn load(&self, ctx: &mut Ctx, skipped: &mut Vec<String>, depth: u32) -> io::Result<Particles> {
        let name = self.name;
        let def = ctx
            .files
            .json(self.file)
            .ok_or_else(|| invalid("particle system is missing"))?;
        let mut definition = particle::Definition::parse(&def);
        if definition.emitters.is_empty() {
            return Err(invalid(
                "particle system has no emitter this renderer knows",
            ));
        }
        for e in &mut definition.emitters {
            e.origin = std::array::from_fn(|i| e.origin[i] + self.origin[i]);
        }
        skipped.extend(
            definition
                .unsupported
                .iter()
                .map(|u| format!("{name}: {u}")),
        );
        let material = def["material"]
            .as_str()
            .and_then(|m| ctx.files.json(m))
            .ok_or_else(|| invalid("material is missing"))?;
        let mat_pass = &material["passes"][0];
        let scope = Scope {
            particles: true,
            trail: definition.renderer != Renderer::Sprite,
            ..Scope::default()
        };
        let mut material = pass(mat_pass, &Value::Null, &Value::Null, &scope, ctx)?;
        if material
            .textures
            .iter()
            .any(|(_, t)| matches!(t, Input::Buffer(_)))
        {
            return Err(invalid("particle material reads a render target"));
        }
        // The sprite sheet's layout, for the shader's frame picking: one frame's size in uv,
        // how many there are, and a frame's height over its width.
        if let Some((tex, sheet)) = sheet(&material, ctx) {
            let [w, h] = sheet.size;
            let (tw, th) = (tex.width as f32, tex.height as f32);
            let layout = vec![w / tw, h / th, sheet.count as f32, h / w];
            material.constants.push(("g_RenderVar1".to_owned(), layout));
        }
        // Trail length: per unit of speed, then most and least, in particle sizes.
        let trail = match definition.renderer {
            Renderer::Sprite => None,
            Renderer::SpriteTrail { length, max } => Some([length, max]),
            // A rope is `length` seconds of motion long, in scene units. The shader also scales
            // trails by size, which the renderer divides out of the velocity, and by the
            // texture's aspect, divided out here.
            Renderer::RopeTrail { length } => Some([length / aspect(&material, ctx), f32::MAX]),
        };
        if let Some([length, max]) = trail {
            let lengths = vec![length, max, 0., 0.];
            material
                .constants
                .push(("g_RenderVar0".to_owned(), lengths));
        }
        let blend = match &mat_pass["blending"] {
            b if b == "additive" => Blend::Add,
            _ => Blend::Normal,
        };
        // Refracting particles tint the frame behind them, bent by their normal map.
        if ctx.props.float(mat_pass["combos"].get("REFRACT"), 0.) != 0. {
            material.textures.push((REFRACT_UNIT, Input::Frame));
        }

        let mut children = Vec::new();
        // Children of children exist in WE; none in the library go deeper, and a system
        // naming itself must not recurse forever.
        for entry in definition.children.iter().filter(|_| depth < 2) {
            let child = System {
                name,
                node: self.node,
                file: &entry.file,
                transform: self.transform,
                depth: self.depth,
                overrides: self.overrides,
                count: self.count,
                max: entry.max,
                origin: entry.origin,
            };
            match child.load(ctx, skipped, depth + 1) {
                Ok(system) => children.push(Child {
                    link: entry.link,
                    probability: entry.probability,
                    system,
                }),
                Err(e) => skipped.push(format!("{name}: child {}: {e}", entry.file)),
            }
        }
        let max = self.max.unwrap_or(definition.max);
        Ok(Particles {
            name: name.to_owned(),
            node: self.node,
            transform: self.transform,
            depth: self.depth,
            eye: definition.perspective.then_some(ctx.eye),
            blend,
            material,
            max: ((max as f32 * self.count) as usize).min(particle::MAX_PER_SYSTEM),
            definition,
            overrides: self.overrides,
            children,
        })
    }
}

/// Loads an effect from its `effect.json` and the scene's settings for it.
fn effect(file: &str, index: usize, instance: &Value, ctx: &mut Ctx) -> io::Result<Effect> {
    let def = ctx
        .files
        .json(file)
        .ok_or_else(|| invalid("effect is missing"))?;
    let dir = file.rsplit_once('/').map_or("", |(d, _)| d);
    let buffers: Vec<(String, f32)> = def["fbos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let scale = f["scale"].as_f64().unwrap_or(1.).max(1.) as f32;
            Some((f["name"].as_str()?.to_owned(), scale))
        })
        .collect();
    let known = |n: &str| n == PREVIOUS || buffers.iter().any(|(b, _)| b == n);
    let mut passes = Vec::new();
    for (i, p) in def["passes"].as_array().into_iter().flatten().enumerate() {
        let (material, binds) = match p["command"].as_str() {
            None => {
                let material = p["material"]
                    .as_str()
                    .and_then(|m| ctx.files.json_in(m, dir))
                    .ok_or_else(|| invalid("material is missing"))?;
                let binds: Vec<(u32, String)> = p["bind"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|b| {
                        Some((b["index"].as_u64()? as u32, b["name"].as_str()?.to_owned()))
                    })
                    .collect();
                (material, binds)
            }
            // A copy draws its source into its target with WE's plain passthrough shader.
            Some("copy") => {
                let source = p["source"]
                    .as_str()
                    .ok_or_else(|| invalid("copy has no source"))?;
                if p["target"].as_str().is_none() {
                    return Err(invalid("copy has no target"));
                }
                let material = json!({"passes": [{"shader": "passthrough"}]});
                (material, vec![(0, source.to_owned())])
            }
            Some(command) => {
                return Err(invalid(&format!(
                    "{command} commands are not supported yet"
                )));
            }
        };
        let scope = Scope {
            dir,
            binds: &binds,
            buffers: &buffers,
            effect: true,
            particles: false,
            trail: false,
        };
        let mut pass = pass(
            &material["passes"][0],
            &instance["passes"][i],
            &Value::Null,
            &scope,
            ctx,
        )?;
        pass.target = p["target"].as_str().map(str::to_owned);
        let names = pass.textures.iter().filter_map(|(_, t)| match t {
            Input::Buffer(n) => Some(n),
            Input::Image(_) | Input::Frame | Input::Video(_) => None,
        });
        if let Some(n) = names.chain(&pass.target).find(|n| !known(n)) {
            return Err(invalid(&format!("needs render target {n}")));
        }
        passes.push(pass);
    }
    if passes.is_empty() {
        return Err(invalid("effect has no passes"));
    }
    Ok(Effect {
        name: file.to_owned(),
        index,
        buffers,
        passes,
    })
}

/// Builds a draw from a material pass, with the scene's per-instance settings on top.
/// `fallback` holds values for material keys neither of them sets.
fn pass(
    mat: &Value,
    instance: &Value,
    fallback: &Value,
    scope: &Scope,
    ctx: &mut Ctx,
) -> io::Result<Pass> {
    let shader_name = mat["shader"]
        .as_str()
        .ok_or_else(|| invalid("material has no shader"))?;
    let files = ctx.files;
    let source = shader::Source::load(shader_name, &|n| {
        let bytes = files.read_in(&format!("shaders/{n}"), scope.dir)?;
        String::from_utf8(bytes).ok()
    })?;
    let uniforms = source.uniforms();
    let mut combos = source.combos();

    let mut textures = Vec::new();
    for unit in 0..8u32 {
        let meta = uniforms
            .iter()
            .find(|u| u.name == format!("g_Texture{unit}"))
            .map(|u| &u.meta);
        let named = [instance, mat]
            .iter()
            .find_map(|v| v["textures"][unit as usize].as_str());
        let bound = scope.binds.iter().find(|(i, _)| *i == unit);
        let input = match (bound, named) {
            (Some((_, b)), _) => Input::Buffer(b.clone()),
            (None, Some(n)) => ctx.input(n, scope)?,
            (None, None) if unit == 0 && scope.effect => Input::Buffer(PREVIOUS.to_owned()),
            // A default that can't be had (a render target the shader only reads behind a combo)
            // stays unbound.
            (None, None) => match meta.and_then(|m| m["default"].as_str()) {
                Some(n) => match ctx.input(n, scope) {
                    Ok(Input::Image(i)) => Input::Image(i),
                    _ => continue,
                },
                None => continue,
            },
        };
        // Textures the scene picked switch on the shader's code for them.
        if (bound.is_some() || named.is_some())
            && let Some(combo) = meta.and_then(|m| m["combo"].as_str())
        {
            combos.insert(combo.to_owned(), 1);
        }
        textures.push((unit, input));
    }

    for (key, value) in [mat, instance]
        .iter()
        .filter_map(|v| v["combos"].as_object())
        .flatten()
    {
        let value = ctx.props.float(Some(value), 0.) as i64;
        combos.insert(key.to_uppercase(), value);
    }

    // Set by the engine: shaders convert one- and two-channel textures by their format.
    for (unit, input) in &textures {
        if let Input::Image(n) = input
            && let Some(img) = ctx.images.get(n)
        {
            combos.insert(format!("TEX{unit}FORMAT"), img.format as i64);
        }
    }

    // Particles always pass the full vertex format; frames come from sheets on unit 0.
    if scope.particles {
        combos.insert("THICKFORMAT".to_owned(), 1);
        combos.insert("TRAILRENDERER".to_owned(), scope.trail as i64);
        let unit0 = textures.iter().find(|(unit, _)| *unit == 0);
        if let Some((_, Input::Image(n))) = unit0
            && ctx.images.get(n).is_some_and(|i| i.sheet.is_some())
        {
            combos.insert("SPRITESHEET".to_owned(), 1);
        }
    }

    // The renderer blends layers itself; a layer material's own blend reads a frame copy it lacks.
    if !scope.effect {
        combos.insert("BLENDMODE".to_owned(), 0);
    }

    // Set by the engine: only flat scenes load, which lit materials view head-on.
    combos.insert("SCENE_ORTHO".to_owned(), 1);

    let mut constants = Vec::new();
    let mut names = Vec::new();
    for u in &uniforms {
        let (Some(n), Some(key)) = (shader::float_count(&u.ty), u.meta["material"].as_str()) else {
            continue;
        };
        let keys = [Some(key), u.meta["label"].as_str()];
        fn set<'v>(v: &'v Value, keys: &[Option<&str>]) -> Option<&'v Value> {
            keys.iter()
                .flatten()
                .find_map(|k| v["constantshadervalues"].get(*k))
        }
        let default = ctx.props.floats(u.meta.get("default"), &vec![0.; n]);
        // `usershadervalues` binds material keys to the project's user properties.
        let user = mat["usershadervalues"]
            .as_object()
            .and_then(|u| u.iter().find(|(_, k)| *k == key))
            .and_then(|(prop, _)| ctx.props.0[prop].get("value"));
        let value = set(instance, &keys)
            .or(user)
            .or_else(|| set(mat, &keys))
            .or_else(|| fallback.get(key));
        let mut v = ctx.props.floats(value, &default);
        v.truncate(n);
        for k in keys.iter().flatten() {
            names.push(((*k).to_owned(), constants.len()));
        }
        constants.push((u.name.clone(), v));
    }

    let (vertex, fragment) = source.finish(&combos);
    Ok(Pass {
        vertex,
        fragment,
        constants,
        keys: names,
        textures,
        target: None,
    })
}

/// A particle's height over its width as the shader draws it: a sprite sheet frame's, else its
/// texture's.
fn aspect(material: &Pass, ctx: &Ctx) -> f32 {
    if let Some((_, sheet)) = sheet(material, ctx) {
        let [w, h] = sheet.size;
        return h / w;
    }
    let image = material
        .textures
        .iter()
        .find_map(|(unit, input)| match input {
            Input::Image(n) if *unit == 0 => ctx.images.get(n),
            _ => None,
        });
    image.map_or(1., |i| i.height as f32 / i.width as f32)
}

/// The sprite sheet a particle material draws from on unit 0, with its texture.
fn sheet<'c>(material: &Pass, ctx: &'c Ctx) -> Option<(&'c Image, tex::Sheet)> {
    let (_, input) = material.textures.iter().find(|(unit, _)| *unit == 0)?;
    let Input::Image(n) = input else {
        return None;
    };
    let tex = ctx.images.get(n)?;
    Some((tex, tex.sheet?))
}

impl Ctx<'_> {
    /// A texture name from a material: a render target, or an image it loads once.
    fn input(&mut self, name: &str, scope: &Scope) -> io::Result<Input> {
        if name == "_rt_FullFrameBuffer" {
            return Ok(Input::Frame);
        }
        if name.starts_with("_rt_") || scope.buffers.iter().any(|(b, _)| b == name) {
            return Ok(Input::Buffer(name.to_owned()));
        }
        // Layers show a sprite sheet's first frame; particles pick frames from the whole sheet.
        let key = match scope.particles {
            true => format!("{name} (sheet)"),
            false => name.to_owned(),
        };
        if self.videos.contains_key(name) {
            return Ok(Input::Video(name.to_owned()));
        }
        if self.decode && !self.images.contains_key(&key) {
            let data = self
                .files
                .read_in(&format!("materials/{name}.tex"), scope.dir)
                .ok_or_else(|| invalid(&format!("texture {name} is missing")))?;
            if let Some(video) = tex::decode_video(&data)? {
                self.videos.insert(name.to_owned(), video);
                return Ok(Input::Video(name.to_owned()));
            }
            let image = match scope.particles {
                true => tex::decode_sheet(&data)?,
                false => tex::decode(&data)?,
            };
            self.images.insert(key.clone(), image);
        }
        Ok(Input::Image(key))
    }
}

/// How far the perspective particle camera stands from the z = 0 plane: 1000 units, or as far
/// as `perspectiveoverridefov` (degrees, vertical) needs to see the scene's height.
fn camera_distance(general: &Value, height: f32, props: &Props) -> f32 {
    match props.float(general.get("perspectiveoverridefov"), 0.) {
        fov if fov > 0. && fov < 179. => height / (2. * (fov.to_radians() / 2.).tan()),
        _ => 1000.,
    }
}

/// An object's starting state. A parent that isn't in the scene hides it, as WE does.
fn node(o: &Map<String, Value>, index: &HashMap<i64, usize>, props: &Props) -> Node {
    let parent = o.get("parent").and_then(Value::as_i64);
    let parent_index = parent.and_then(|id| index.get(&id).copied());
    Node {
        id: o.get("id").and_then(Value::as_i64).unwrap_or(-1),
        name: o
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        parent: parent_index,
        origin: vec3(&props.floats(o.get("origin"), &[0.; 3])),
        scale: vec3(&props.floats(o.get("scale"), &[1.; 3])),
        angles: vec3(&props.floats(o.get("angles"), &[0.; 3])),
        visible: props.bool(o.get("visible"), true) && (parent.is_none() || parent_index.is_some()),
        alpha: props.float(o.get("alpha"), 1.),
        color: vec3(&props.floats(o.get("color"), &[1.; 3])),
        brightness: props.float(o.get("brightness"), 1.),
        size: vec2(&props.floats(o.get("size"), &[0., 0.])),
        text: None,
        effects: o
            .get("effects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|e| props.bool(e.get("visible"), true))
            .collect(),
        constants: Vec::new(),
    }
}

/// The scripts on objects' and their effects' properties, in the scene's order. Effect
/// properties are named `effect:<effect>:visible` and `effect:<effect>:<pass>:<key>`; the
/// constants they drive go into the nodes.
fn bindings(objects: &[&Map<String, Value>], props: &Props, nodes: &mut [Node]) -> Vec<Binding> {
    let mut out = Vec::new();
    let mut bind = |node: usize, property: String, script: &Value| {
        let source = script.get("script").and_then(Value::as_str)?;
        let properties = script
            .get("scriptproperties")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), props.resolve(v).into_owned()))
                    .collect()
            })
            .unwrap_or_default();
        out.push(Binding {
            node,
            property,
            source: source.to_owned(),
            properties,
        });
        Some(())
    };
    for (node, o) in objects.iter().enumerate() {
        for property in SCRIPTED {
            if let Some(script) = o.get(property) {
                bind(node, property.to_owned(), script);
            }
        }
        let effects = o.get("effects").and_then(Value::as_array);
        for (e, effect) in effects.into_iter().flatten().enumerate() {
            if let Some(script) = effect.get("visible") {
                bind(node, format!("effect:{e}:visible"), script);
            }
            let passes = effect.get("passes").and_then(Value::as_array);
            for (p, pass) in passes.into_iter().flatten().enumerate() {
                let values = pass.get("constantshadervalues").and_then(Value::as_object);
                for (key, script) in values.into_iter().flatten() {
                    if bind(node, format!("effect:{e}:{p}:{key}"), script).is_some() {
                        nodes[node].constants.push(Constant {
                            effect: e,
                            pass: p,
                            key: key.clone(),
                            value: props.floats(Some(script), &[]),
                        });
                    }
                }
            }
        }
    }
    out
}

/// WE's script classes and modules, from its assets.
fn script_library(files: &Files) -> Option<(String, Vec<(String, String)>)> {
    let read = |name: &str| String::from_utf8(files.read(name)?).ok();
    let classes = read("scripts/jsclasses/baseclasses.js")?;
    let modules = [
        ("WEMath", "wemath"),
        ("WEColor", "wecolor"),
        ("WEVector", "wevector"),
    ]
    .into_iter()
    .filter_map(|(name, file)| {
        Some((
            name.to_owned(),
            read(&format!("scripts/jsmodules/{file}.js"))?,
        ))
    })
    .collect();
    Some((classes, modules))
}

/// 2D affine map: x' = a x + c y + e, y' = b x + d y + f.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine(pub [f32; 6]);

impl Affine {
    const IDENTITY: Self = Self([1., 0., 0., 1., 0., 0.]);

    /// Translate, then rotate (radians, counter-clockwise), then scale.
    fn new([x, y]: [f32; 2], [sx, sy]: [f32; 2], angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self([c * sx, s * sx, -s * sy, c * sy, x, y])
    }

    /// `self` applied after `inner`.
    fn then(self, inner: Self) -> Self {
        let [p, q] = self.apply_linear([inner.0[0], inner.0[1]]);
        let [r, s] = self.apply_linear([inner.0[2], inner.0[3]]);
        let [t, u] = self.apply([inner.0[4], inner.0[5]]);
        Self([p, q, r, s, t, u])
    }

    fn apply_linear(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [a, b, c, d, ..] = self.0;
        [a * x + c * y, b * x + d * y]
    }

    pub fn apply(self, p: [f32; 2]) -> [f32; 2] {
        let [x, y] = self.apply_linear(p);
        [x + self.0[4], y + self.0[5]]
    }
}

/// The project's user properties, which scene values can bind to.
#[derive(Clone, Copy)]
struct Props<'a>(&'a Value);

impl Props<'_> {
    /// A value with its user binding applied. Scripted and animated values keep their static `value`.
    fn resolve<'v>(&self, v: &'v Value) -> Cow<'v, Value> {
        let Value::Object(o) = v else {
            return Cow::Borrowed(v);
        };
        let fallback = o.get("value").unwrap_or(&Value::Null);
        let prop = |name: &str| self.0[name].get("value").cloned();
        let resolved = match o.get("user") {
            Some(Value::String(name)) => prop(name),
            // A switch: on when a combo property equals the condition.
            Some(Value::Object(u)) => {
                match (u.get("name").and_then(Value::as_str), u.get("condition")) {
                    (Some(name), Some(cond)) => prop(name).map(|p| Value::Bool(same(&p, cond))),
                    _ => None,
                }
            }
            _ => None,
        };
        resolved.map_or(Cow::Borrowed(fallback), Cow::Owned)
    }

    /// Space-separated numbers, padded from `default`.
    fn floats(&self, v: Option<&Value>, default: &[f32]) -> Vec<f32> {
        let v = v.map(|v| self.resolve(v));
        let parsed: Vec<f32> = match v.as_deref() {
            Some(Value::String(s)) => s
                .split_whitespace()
                .filter_map(|n| n.parse().ok())
                .collect(),
            Some(Value::Number(n)) => n.as_f64().map(|n| n as f32).into_iter().collect(),
            Some(Value::Bool(b)) => vec![*b as u8 as f32],
            _ => Vec::new(),
        };
        let mut out = default.to_vec();
        for (o, p) in out.iter_mut().zip(&parsed) {
            *o = *p;
        }
        if out.len() < parsed.len() {
            out.extend_from_slice(&parsed[out.len()..]);
        }
        out
    }

    fn float(&self, v: Option<&Value>, default: f32) -> f32 {
        self.floats(v, &[default])[0]
    }

    fn string(&self, v: Option<&Value>) -> Option<String> {
        match v.map(|v| self.resolve(v)).as_deref()? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    fn bool(&self, v: Option<&Value>, default: bool) -> bool {
        match v.map(|v| self.resolve(v)).as_deref() {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64() != Some(0.),
            Some(Value::String(s)) => !matches!(s.as_str(), "" | "0" | "false"),
            _ => default,
        }
    }
}

/// Property values compare as text, or as numbers when both are numeric (`1` matches `"1.0"`).
fn same(a: &Value, b: &Value) -> bool {
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    let (a, b) = (text(a), text(b));
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn vec2(v: &[f32]) -> [f32; 2] {
    [v[0], v[1]]
}

fn vec3(v: &[f32]) -> [f32; 3] {
    [v[0], v[1], v[2]]
}

/// Scene files: the package first, then loose files beside it, then WE's shared assets.
struct Files {
    pkg: Option<Package>,
    dir: PathBuf,
    assets: Option<PathBuf>,
}

impl Files {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        // Names come from workshop JSON; keep them inside the project and assets folders.
        if !Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return None;
        }
        self.pkg.as_ref().and_then(|p| p.get(name)).or_else(|| {
            std::iter::once(&self.dir)
                .chain(&self.assets)
                .find_map(|root| fs::read(root.join(name)).ok())
        })
    }

    fn json(&self, name: &str) -> Option<Value> {
        serde_json::from_slice(&self.read(name)?).ok()
    }

    /// `name`, or else `name` inside `dir`: effects keep their files in their own folder.
    fn read_in(&self, name: &str, dir: &str) -> Option<Vec<u8>> {
        self.read(name)
            .or_else(|| (!dir.is_empty()).then(|| self.read(&format!("{dir}/{name}")))?)
    }

    fn json_in(&self, name: &str, dir: &str) -> Option<Value> {
        serde_json::from_slice(&self.read_in(name, dir)?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn props(v: &Value) -> Props<'_> {
        Props(v)
    }

    #[test]
    fn user_bindings() {
        let p = json!({"tint": {"value": "1 0 0"}, "mode": {"value": 2}});
        let p = props(&p);
        assert_eq!(
            p.floats(
                Some(&json!({"user": "tint", "value": "0 0 1"})),
                &[1., 1., 1.]
            ),
            [1., 0., 0.]
        );
        assert_eq!(
            p.floats(
                Some(&json!({"user": "gone", "value": "0 0 1"})),
                &[1., 1., 1.]
            ),
            [0., 0., 1.]
        );
        assert_eq!(
            p.float(Some(&json!({"script": "...", "value": 0.5})), 1.),
            0.5
        );
        let on = |cond: &str| {
            p.bool(
                Some(&json!({"user": {"name": "mode", "condition": cond}, "value": false})),
                true,
            )
        };
        assert!(on("2") && !on("1"));
        assert_eq!(p.floats(Some(&json!("3 4")), &[0., 0., 9.]), [3., 4., 9.]);
    }

    fn nodes(objects: &[Value]) -> Vec<Node> {
        let objects: Vec<_> = objects.iter().map(|o| o.as_object().unwrap()).collect();
        let index = objects
            .iter()
            .enumerate()
            .filter_map(|(i, o)| Some((o.get("id")?.as_i64()?, i)))
            .collect();
        let none = json!({});
        objects
            .iter()
            .map(|o| node(o, &index, &props(&none)))
            .collect()
    }

    #[test]
    fn parent_transforms() {
        let nodes = nodes(&[
            json!({"id": 1, "origin": "100 100 0", "scale": "2 2 1", "angles": "0 0 1.5707964"}),
            json!({"id": 2, "parent": 1, "origin": "10 0 0"}),
            json!({"id": 3, "parent": 4}),
        ]);
        // The parent's scale doubles the child's offset, and its quarter turn points it up.
        let [x, y] = world(&nodes, 1).apply([0., 0.]);
        assert!(
            (x - 100.).abs() < 1e-3 && (y - 120.).abs() < 1e-3,
            "{x} {y}"
        );
        assert!(shown(&nodes, 1) && !shown(&nodes, 2));
    }

    #[test]
    fn point_lights() {
        let nodes = nodes(&[
            json!({"id": 1, "origin": "100 0 0"}),
            json!({"light": "lpoint", "parent": 1, "origin": "10 20 250",
                "color": "1 0.5 0", "intensity": 2, "radius": 0, "exponent": 1.5}),
        ]);
        let lamp = json!({"origin": "10 20 250", "color": "1 0.5 0", "intensity": 2,
            "radius": 0, "exponent": 1.5});
        let none = json!({});
        let l = light(
            lamp.as_object().unwrap(),
            "lpoint",
            &nodes,
            1,
            &props(&none),
        )
        .unwrap()
        .unwrap();
        assert_eq!(l.origin, [110., 20., 250.]);
        assert_eq!(l.color, [2., 1., 0.]);
        assert_eq!((l.radius, l.exponent), (1., 1.5));
        let lspot = light(lamp.as_object().unwrap(), "lspot", &nodes, 1, &props(&none));
        assert!(lspot.is_err());
    }
}
