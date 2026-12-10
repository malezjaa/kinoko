//! Wallpaper Engine scenes, reduced to what a still frame needs: textured and solid quads.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use crate::pkg::{Package, invalid};
use crate::tex::{self, Image};

pub struct Scene {
    /// Size in scene units; layers are placed in this space, y up.
    pub width: f32,
    pub height: f32,
    pub clear: [f32; 3],
    /// Back to front.
    pub layers: Vec<Layer>,
    /// Layers that were left out, and why.
    pub skipped: Vec<String>,
}

pub struct Layer {
    /// `None` draws a solid quad in `tint`.
    pub image: Option<Image>,
    /// Top-left, top-right, bottom-left, bottom-right, in scene units.
    pub corners: [[f32; 2]; 4],
    /// Multiplies the texture; alpha includes the layer's opacity.
    pub tint: [f32; 4],
    pub blend: Blend,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Blend {
    Normal,
    Add,
    Multiply,
    Screen,
}

impl Scene {
    /// Loads a scene file (the project's `file`) from `scene.pkg` or loose files, plus WE's `assets`.
    pub fn load(file: &Path, assets: Option<&Path>) -> io::Result<Self> {
        let scene = Self::read(file, assets, true)?;
        if scene.layers.is_empty() {
            return Err(invalid(&format!(
                "nothing in this scene can be drawn yet ({})",
                scene.skipped.join("; ")
            )));
        }
        Ok(scene)
    }

    /// True when the scene has layers this renderer can draw. Cheap: it reads no textures.
    pub fn drawable(file: &Path, assets: Option<&Path>) -> bool {
        Self::read(file, assets, false).is_ok_and(|s| !s.layers.is_empty())
    }

    /// With `decode` off, textured layers come back without their image.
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
        let by_id: HashMap<i64, &Map<String, Value>> = objects
            .iter()
            .filter_map(|o| Some((o.get("id")?.as_i64()?, *o)))
            .collect();

        let mut out = Self {
            width: size("width", 1920.),
            height: size("height", 1080.),
            clear: vec3(&props.floats(general.get("clearcolor"), &[0., 0., 0.])),
            layers: Vec::new(),
            skipped: Vec::new(),
        };
        for o in &objects {
            let Some(model_name) = o.get("image").and_then(Value::as_str) else {
                continue;
            };
            let name = o.get("name").and_then(Value::as_str).unwrap_or(model_name);
            match layer(o, model_name, &by_id, &props, files, decode) {
                Ok(Some(l)) => out.layers.push(l),
                Ok(None) => {}
                Err(e) => out.skipped.push(format!("{name}: {e}")),
            }
        }
        Ok(out)
    }
}

/// Builds one image object's quad; `None` for hidden layers and ones that only matter with effects.
fn layer(
    o: &Map<String, Value>,
    model_name: &str,
    by_id: &HashMap<i64, &Map<String, Value>>,
    props: &Props,
    files: &Files,
    decode: bool,
) -> io::Result<Option<Layer>> {
    let Some(world) = world(o, by_id, props, 0) else {
        return Ok(None);
    };
    let model = files
        .json(model_name)
        .ok_or_else(|| invalid("model is missing"))?;
    // Fullscreen and passthrough layers redraw the frame through effects; alone they change nothing.
    if model["fullscreen"] == true || model["passthrough"] == true {
        return Ok(None);
    }
    let material = model["material"]
        .as_str()
        .and_then(|m| files.json(m))
        .ok_or_else(|| invalid("material is missing"))?;
    let pass = &material["passes"][0];
    // Only WE's stock image shaders are emulated; custom ones read textures as masks or flow maps.
    let shader = pass["shader"].as_str().unwrap_or_default();
    if !matches!(
        shader,
        "genericimage" | "genericimage2" | "genericimage3" | "genericimage4" | "flat"
    ) {
        return Err(invalid(&format!("custom shader {shader}")));
    }
    let effects = o.get("effects").and_then(Value::as_array);
    let has_effect = |name: &str| {
        effects.is_some_and(|e| {
            e.iter()
                .any(|e| e["file"].as_str().is_some_and(|f| f.contains(name)))
        })
    };
    // A colour key's black or green background would show as a box.
    if has_effect("/colorkey/") {
        return Err(invalid("needs its colorkey effect"));
    }

    let image = match model["solidlayer"] == true {
        // A solid with effects is a canvas for them (audio bars, gradients), not a fill.
        true if effects.is_some_and(|e| !e.is_empty()) => {
            return Err(invalid("solid layer drawn by its effects"));
        }
        true => None,
        false => {
            let texture = pass["textures"][0]
                .as_str()
                .filter(|t| !t.starts_with("_rt_"))
                .ok_or_else(|| invalid("no texture"))?;
            match decode {
                true => {
                    let data = files
                        .read(&format!("materials/{texture}.tex"))
                        .ok_or_else(|| invalid("texture is missing"))?;
                    Some(tex::decode(&data)?)
                }
                false => None,
            }
        }
    };
    let natural = image
        .as_ref()
        .map_or([1., 1.], |i| [i.width as f32, i.height as f32]);
    let [w, h] = vec2(&props.floats(o.get("size"), &natural));
    if w <= 0. || h <= 0. {
        return Err(invalid("layer has no size"));
    }
    let corners = [[-w, h], [w, h], [-w, -h], [w, -h]].map(|[x, y]| world.apply([x / 2., y / 2.]));

    let color = vec3(&props.floats(o.get("color"), &[1., 1., 1.]));
    let brightness = props.float(o.get("brightness"), 1.);
    // genericimage2 only takes the layer colour in its versioned form.
    let combos = pass["combos"].as_object();
    let versioned = combos.is_some_and(|c| c.keys().any(|k| k.eq_ignore_ascii_case("version")));
    let color = match shader == "genericimage2" && !versioned {
        true => [1., 1., 1.],
        false => color,
    };
    let tint = [
        color[0] * brightness,
        color[1] * brightness,
        color[2] * brightness,
        props.float(o.get("alpha"), 1.),
    ];
    let blend = match (
        props.float(o.get("colorBlendMode"), 0.) as i32,
        &pass["blending"],
    ) {
        (9 | 31, _) => Blend::Add,
        (0, b) if b == "additive" => Blend::Add,
        (0, _) => Blend::Normal,
        (2, _) => Blend::Multiply,
        (7, _) => Blend::Screen,
        // shortcut: the other modes need a copy of the background, which comes with the effect pipeline.
        (mode, _) => return Err(invalid(&format!("blend mode {mode} is not supported yet"))),
    };
    Ok(Some(Layer {
        image,
        corners,
        tint,
        blend,
    }))
}

/// The object's transform to scene space, or `None` if it or a parent is hidden.
fn world(
    o: &Map<String, Value>,
    by_id: &HashMap<i64, &Map<String, Value>>,
    props: &Props,
    depth: u32,
) -> Option<Affine> {
    if depth > 32 || !props.bool(o.get("visible"), true) {
        return None;
    }
    let origin = props.floats(o.get("origin"), &[0., 0.]);
    let scale = props.floats(o.get("scale"), &[1., 1.]);
    let angles = props.floats(o.get("angles"), &[0., 0., 0.]);
    let local = Affine::new(vec2(&origin), vec2(&scale), angles[2]);
    match o.get("parent").and_then(Value::as_i64) {
        Some(id) => Some(world(by_id.get(&id)?, by_id, props, depth + 1)?.then(local)),
        None => Some(local),
    }
}

/// 2D affine map: x' = a x + c y + e, y' = b x + d y + f.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Affine([f32; 6]);

impl Affine {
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

    fn apply(self, p: [f32; 2]) -> [f32; 2] {
        let [x, y] = self.apply_linear(p);
        [x + self.0[4], y + self.0[5]]
    }
}

/// The project's user properties, which scene values can bind to.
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

    #[test]
    fn parent_transforms() {
        let parent =
            json!({"id": 1, "origin": "100 100 0", "scale": "2 2 1", "angles": "0 0 1.5707964"});
        let child = json!({"id": 2, "parent": 1, "origin": "10 0 0"});
        let hidden = json!({"id": 3, "parent": 4});
        let none = json!({});
        let by_id = HashMap::from([
            (1, parent.as_object().unwrap()),
            (2, child.as_object().unwrap()),
        ]);
        let w = world(child.as_object().unwrap(), &by_id, &props(&none), 0).unwrap();
        // The parent's scale doubles the child's offset, and its quarter turn points it up.
        let [x, y] = w.apply([0., 0.]);
        assert!(
            (x - 100.).abs() < 1e-3 && (y - 120.).abs() < 1e-3,
            "{x} {y}"
        );
        assert!(world(hidden.as_object().unwrap(), &by_id, &props(&none), 0).is_none());
    }
}
