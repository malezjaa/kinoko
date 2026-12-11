//! SceneScript: the JavaScript WE scenes attach to object properties, run in QuickJS. Each
//! script is an ES module whose `update(value)` returns the property's next value; scripts also
//! reach other layers through `thisScene`. The scene state they change is a list of [`Node`]s
//! that drawing reads each frame.

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::function::IntoArgs;
use rquickjs::loader::{BuiltinLoader, BuiltinResolver};
use rquickjs::{Array, Context, Ctx, FromJs, Function, IntoJs, Module, Runtime, Value};
use serde_json::Value as Json;

use crate::scene::{Binding, Node, Scene};
use crate::text::Align;

const PRELUDE: &str = include_str!("script/prelude.js");
/// How long loading one script, or running one frame of all of them, may take before QuickJS
/// stops it: a script stuck in a loop must not freeze the wallpaper.
const LOAD_BUDGET: Duration = Duration::from_millis(500);
const FRAME_BUDGET: Duration = Duration::from_millis(50);
const MEMORY_LIMIT: usize = 64 << 20;

#[derive(Default)]
pub struct Scripts {
    nodes: Rc<RefCell<Vec<Node>>>,
    js: Option<Js>,
    time: f64,
}

struct Js {
    // Dropped before the runtime it lives in.
    context: Context,
    _runtime: Runtime,
    deadline: Rc<Cell<Option<Instant>>>,
    log: Rc<RefCell<Vec<String>>>,
    /// Some script has an `update` or a timer, so frames change.
    updates: bool,
}

impl Scripts {
    /// Takes the scene's nodes and loads its scripts; ones that fail are reported in [`log`].
    ///
    /// [`log`]: Self::log
    pub fn from_scene(scene: &mut Scene) -> Self {
        let nodes = std::mem::take(&mut scene.nodes);
        let bindings = std::mem::take(&mut scene.scripts);
        let size = [scene.width, scene.height];
        let library = scene.script_library.as_ref();
        Self::new(nodes, &bindings, library, size, &scene.user_properties)
    }

    pub fn new(
        nodes: Vec<Node>,
        bindings: &[Binding],
        library: Option<&(String, Vec<(String, String)>)>,
        size: [f32; 2],
        user_properties: &Json,
    ) -> Self {
        let nodes = Rc::new(RefCell::new(nodes));
        let js = match library {
            Some((classes, modules)) if !bindings.is_empty() => {
                Js::new(&nodes, classes, modules, bindings, size, user_properties)
                    .map_err(|e| eprintln!("scripts: {e}"))
                    .ok()
            }
            _ => None,
        };
        Self {
            nodes,
            js,
            time: 0.,
        }
    }

    /// True when scripts loaded.
    pub fn active(&self) -> bool {
        self.js.is_some()
    }

    /// True when scripts change the scene over time.
    pub fn running(&self) -> bool {
        self.js.as_ref().is_some_and(|js| js.updates)
    }

    pub fn update(&mut self, dt: f32) {
        self.time += dt as f64;
        if let Some(js) = &mut self.js {
            js.frame(dt, self.time);
        }
    }

    pub fn nodes(&self) -> Ref<'_, Vec<Node>> {
        self.nodes.borrow()
    }

    /// What scripts logged and how they failed, since last asked.
    pub fn log(&self) -> Vec<String> {
        self.js
            .as_ref()
            .map(|js| std::mem::take(&mut *js.log.borrow_mut()))
            .unwrap_or_default()
    }
}

impl Js {
    fn new(
        nodes: &Rc<RefCell<Vec<Node>>>,
        classes: &str,
        modules: &[(String, String)],
        bindings: &[Binding],
        [width, height]: [f32; 2],
        user_properties: &Json,
    ) -> rquickjs::Result<Self> {
        let runtime = Runtime::new()?;
        runtime.set_memory_limit(MEMORY_LIMIT);
        let mut resolver = BuiltinResolver::default();
        let mut loader = BuiltinLoader::default();
        for (name, source) in modules {
            resolver.add_module(name.clone());
            loader.add_module(name.clone(), source.clone());
        }
        runtime.set_loader(resolver, loader);
        let deadline = Rc::new(Cell::new(None::<Instant>));
        let watch = deadline.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            watch.get().is_some_and(|d| Instant::now() > d)
        })));
        let context = Context::full(&runtime)?;
        let log = Rc::new(RefCell::new(Vec::new()));
        let js = Self {
            context,
            _runtime: runtime,
            deadline,
            log,
            updates: false,
        };

        js.context.with(|ctx| -> rquickjs::Result<()> {
            js.natives(&ctx, nodes)?;
            ctx.eval::<(), _>(classes)?;
            ctx.eval::<(), _>(PRELUDE)?;
            let setup: Function = ctx.globals().get("__setup")?;
            setup.call::<_, ()>((width, height, user_properties.to_string()))?;
            Ok(())
        })?;

        for (i, b) in bindings.iter().enumerate() {
            js.budget(LOAD_BUDGET);
            let loaded = js.context.with(|ctx| {
                let run = || -> rquickjs::Result<()> {
                    let begin: Function = ctx.globals().get("__begin")?;
                    begin.call::<_, ()>((b.node as i32, b.property.as_str()))?;
                    let (module, promise) =
                        Module::declare(ctx.clone(), format!("script{i}"), b.source.as_str())?
                            .eval()?;
                    promise.finish::<()>()?;
                    let register: Function = ctx.globals().get("__register")?;
                    let properties = Json::Object(b.properties.clone()).to_string();
                    register.call::<_, ()>((module.namespace()?, properties))
                };
                run().map_err(|e| {
                    let abandon = ctx.globals().get::<_, Function>("__abandon");
                    let _ = abandon.and_then(|f| f.call::<_, ()>(()));
                    describe(&ctx, e)
                })
            });
            if let Err(e) = loaded {
                js.report(format!("{} script: {e}", b.property));
            }
        }

        js.budget(LOAD_BUDGET);
        let mut js = js;
        js.call("__init", ());
        js.updates = js.context.with(|ctx| {
            ctx.globals()
                .get::<_, Function>("__updates")
                .and_then(|f| f.call::<_, bool>(()))
                .unwrap_or(false)
        });
        Ok(js)
    }

    /// The functions the prelude reaches the scene through.
    fn natives<'js>(&self, ctx: &Ctx<'js>, nodes: &Rc<RefCell<Vec<Node>>>) -> rquickjs::Result<()> {
        let g = ctx.globals();
        let n = nodes.clone();
        g.set(
            "__get",
            Function::new(ctx.clone(), move |i: usize, property: String| {
                n.borrow()
                    .get(i)
                    .map_or(Prop::None, |node| get(node, &property))
            })?,
        )?;
        let n = nodes.clone();
        g.set(
            "__set",
            Function::new(
                ctx.clone(),
                move |i: usize, property: String, value: Prop| {
                    if let Some(node) = n.borrow_mut().get_mut(i) {
                        set(node, &property, value);
                    }
                },
            )?,
        )?;
        let n = nodes.clone();
        g.set(
            "__find",
            Function::new(ctx.clone(), move |name: String| {
                n.borrow()
                    .iter()
                    .position(|node| node.name == name)
                    .map_or(-1, |i| i as i64)
            })?,
        )?;
        let n = nodes.clone();
        g.set(
            "__parent",
            Function::new(ctx.clone(), move |i: usize| {
                n.borrow()
                    .get(i)
                    .and_then(|node| node.parent)
                    .map_or(-1, |p| p as i64)
            })?,
        )?;
        let n = nodes.clone();
        g.set(
            "__count",
            Function::new(ctx.clone(), move || n.borrow().len())?,
        )?;
        let log = self.log.clone();
        g.set(
            "__log",
            Function::new(ctx.clone(), move |_level: i32, message: String| {
                log.borrow_mut().push(message);
            })?,
        )?;
        Ok(())
    }

    fn frame(&mut self, dt: f32, time: f64) {
        self.budget(FRAME_BUDGET);
        self.call("__frame", (dt as f64, time));
    }

    fn budget(&self, budget: Duration) {
        self.deadline.set(Some(Instant::now() + budget));
    }

    /// Calls one of the prelude's functions. A script that ran out of time is stopped for good.
    fn call<A: for<'js> IntoArgs<'js>>(&self, name: &str, args: A) {
        let failed = self.context.with(|ctx| {
            let f: Function = ctx.globals().get(name).map_err(|e| describe(&ctx, e))?;
            let out = f.call::<_, ()>(args).map_err(|e| describe(&ctx, e));
            if out.is_err() {
                self.deadline.set(None);
                let index: i32 = ctx.globals().get("__index").unwrap_or(-1);
                if let Ok(kill) = ctx.globals().get::<_, Function>("__kill") {
                    let _ = kill.call::<_, ()>((index,));
                }
            }
            out
        });
        self.deadline.set(None);
        if let Err(e) = failed {
            self.report(format!("{name}: {e}"));
        }
    }

    fn report(&self, message: String) {
        self.log.borrow_mut().push(message);
    }
}

/// An exception's message and stack.
fn describe(ctx: &Ctx, e: rquickjs::Error) -> String {
    if !matches!(e, rquickjs::Error::Exception) {
        return e.to_string();
    }
    let caught = ctx.catch();
    match caught.as_object() {
        Some(o) => {
            let message: String = o.get("message").unwrap_or_default();
            let stack: String = o.get("stack").unwrap_or_default();
            format!("{message}\n{stack}").trim_end().to_owned()
        }
        None => format!("{caught:?}"),
    }
}

/// A property value as scripts and the scene exchange it; vectors are plain arrays, which the
/// prelude turns into `Vec2`/`Vec3`.
#[derive(Debug, Clone, PartialEq)]
enum Prop {
    None,
    Number(f64),
    Bool(bool),
    String(String),
    Vector(Vec<f64>),
}

impl<'js> IntoJs<'js> for Prop {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        match self {
            Self::None => Ok(Value::new_undefined(ctx.clone())),
            Self::Number(n) => n.into_js(ctx),
            Self::Bool(b) => b.into_js(ctx),
            Self::String(s) => s.into_js(ctx),
            Self::Vector(v) => v.into_js(ctx),
        }
    }
}

impl<'js> FromJs<'js> for Prop {
    fn from_js(_: &Ctx<'js>, v: Value<'js>) -> rquickjs::Result<Self> {
        if let Some(b) = v.as_bool() {
            return Ok(Self::Bool(b));
        }
        if let Some(n) = v.as_number() {
            return Ok(Self::Number(n));
        }
        if let Some(s) = v.as_string() {
            return Ok(Self::String(s.to_string()?));
        }
        if let Some(a) = v.as_array() {
            return Ok(Self::Vector(numbers(a)));
        }
        Ok(Self::None)
    }
}

fn numbers(a: &Array) -> Vec<f64> {
    a.iter::<Value>()
        .map(|v| v.ok().and_then(|v| v.as_number()).unwrap_or(0.))
        .collect()
}

fn vector(v: [f32; 3]) -> Prop {
    Prop::Vector(v.iter().map(|&x| x as f64).collect())
}

fn align(a: Align, horizontal: bool) -> Prop {
    let name = match (a, horizontal) {
        (Align::Start, true) => "left",
        (Align::End, true) => "right",
        (Align::Start, false) => "top",
        (Align::End, false) => "bottom",
        (Align::Centre, _) => "center",
    };
    Prop::String(name.to_owned())
}

/// An effect's property: `effect:<effect>:visible`, or `effect:<effect>:<pass>:<key>` for one
/// of its constants.
enum EffectProperty<'a> {
    Visible(usize),
    Constant(usize, usize, &'a str),
}

fn effect_property(property: &str) -> Option<EffectProperty<'_>> {
    let mut parts = property.strip_prefix("effect:")?.splitn(3, ':');
    let effect = parts.next()?.parse().ok()?;
    match (parts.next()?, parts.next()) {
        ("visible", None) => Some(EffectProperty::Visible(effect)),
        (pass, Some(key)) => Some(EffectProperty::Constant(effect, pass.parse().ok()?, key)),
        _ => None,
    }
}

fn constant<'n>(n: &'n mut Node, e: usize, p: usize, key: &str) -> Option<&'n mut Vec<f32>> {
    n.constants
        .iter_mut()
        .find(|c| c.effect == e && c.pass == p && c.key == key)
        .map(|c| &mut c.value)
}

fn get(n: &Node, property: &str) -> Prop {
    match effect_property(property) {
        Some(EffectProperty::Visible(e)) => {
            return n.effects.get(e).map_or(Prop::None, |&v| Prop::Bool(v));
        }
        Some(EffectProperty::Constant(e, p, key)) => {
            let c = n
                .constants
                .iter()
                .find(|c| c.effect == e && c.pass == p && c.key == key);
            return match c.map(|c| c.value.as_slice()) {
                Some([x]) => Prop::Number(*x as f64),
                Some(v) => Prop::Vector(v.iter().map(|&x| x as f64).collect()),
                None => Prop::None,
            };
        }
        None => {}
    }
    let text = n.text.as_ref();
    match property {
        "origin" => vector(n.origin),
        "scale" => vector(n.scale),
        // Degrees for scripts, radians in the scene file.
        "angles" => vector(n.angles.map(f32::to_degrees)),
        "color" => vector(n.color),
        "alpha" => Prop::Number(n.alpha as f64),
        "brightness" => Prop::Number(n.brightness as f64),
        "visible" => Prop::Bool(n.visible),
        "name" => Prop::String(n.name.clone()),
        "id" => Prop::Number(n.id as f64),
        "size" => Prop::Vector(n.size.iter().map(|&x| x as f64).collect()),
        "text" => text.map_or(Prop::None, |t| Prop::String(t.string.clone())),
        "pointsize" => text.map_or(Prop::None, |t| Prop::Number(t.pointsize as f64)),
        "maxwidth" => text.map_or(Prop::None, |t| Prop::Number(t.max_width as f64)),
        "padding" => text.map_or(Prop::None, |t| Prop::Number(t.padding as f64)),
        "horizontalalign" => text.map_or(Prop::None, |t| align(t.align[0], true)),
        "verticalalign" => text.map_or(Prop::None, |t| align(t.align[1], false)),
        _ => Prop::None,
    }
}

fn set(n: &mut Node, property: &str, value: Prop) {
    match (effect_property(property), value.clone()) {
        (Some(EffectProperty::Visible(e)), Prop::Bool(b)) => {
            if let Some(v) = n.effects.get_mut(e) {
                *v = b;
            }
            return;
        }
        (Some(EffectProperty::Constant(e, p, key)), value) => {
            let new: Vec<f32> = match value {
                Prop::Number(x) => vec![x as f32],
                Prop::Bool(b) => vec![b as u8 as f32],
                Prop::Vector(v) => v.iter().map(|&x| x as f32).collect(),
                Prop::String(_) | Prop::None => return,
            };
            if let Some(c) = constant(n, e, p, key)
                && new.iter().all(|x| x.is_finite())
            {
                *c = new;
            }
            return;
        }
        (Some(_), _) => return,
        (None, _) => {}
    }
    let vec3 = |v: &[f64], old: [f32; 3]| -> [f32; 3] {
        std::array::from_fn(|i| v.get(i).map_or(old[i], |&x| x as f32))
    };
    let finite = |x: f64| x.is_finite().then_some(x as f32);
    let text = n.text.as_mut();
    match (property, value) {
        ("origin", Prop::Vector(v)) => n.origin = vec3(&v, n.origin),
        ("scale", Prop::Vector(v)) => n.scale = vec3(&v, n.scale),
        ("angles", Prop::Vector(v)) => {
            n.angles = vec3(&v, n.angles.map(f32::to_degrees)).map(f32::to_radians)
        }
        ("color", Prop::Vector(v)) => n.color = vec3(&v, n.color),
        ("alpha", Prop::Number(x)) => n.alpha = finite(x).unwrap_or(n.alpha),
        ("brightness", Prop::Number(x)) => n.brightness = finite(x).unwrap_or(n.brightness),
        ("visible", Prop::Bool(b)) => n.visible = b,
        ("text", Prop::String(s)) => {
            if let Some(t) = text {
                t.string = s;
            }
        }
        ("pointsize", Prop::Number(x)) => {
            if let (Some(t), Some(x)) = (text, finite(x)) {
                t.pointsize = x.max(0.);
            }
        }
        ("maxwidth", Prop::Number(x)) => {
            if let (Some(t), Some(x)) = (text, finite(x)) {
                t.max_width = x;
            }
        }
        ("padding", Prop::Number(x)) => {
            if let (Some(t), Some(x)) = (text, finite(x)) {
                t.padding = x;
            }
        }
        ("horizontalalign", Prop::String(s)) => {
            if let Some(t) = text {
                t.align[0] = Align::parse(&s);
            }
        }
        ("verticalalign", Prop::String(s)) => {
            if let Some(t) = text {
                t.align[1] = Align::parse(&s);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn library() -> Option<(String, Vec<(String, String)>)> {
        let dir = crate::steam::assets_dir()?.join("scripts");
        let read = |p: &str| std::fs::read_to_string(dir.join(p)).ok();
        let modules = vec![("WEMath".to_owned(), read("jsmodules/wemath.js")?)];
        Some((read("jsclasses/baseclasses.js")?, modules))
    }

    fn node(name: &str) -> Node {
        Node {
            id: 0,
            name: name.to_owned(),
            parent: None,
            origin: [0.; 3],
            scale: [1.; 3],
            angles: [0.; 3],
            visible: true,
            alpha: 1.,
            color: [1.; 3],
            brightness: 1.,
            size: [10., 10.],
            text: None,
            effects: vec![true],
            constants: vec![crate::scene::Constant {
                effect: 0,
                pass: 0,
                key: "multiply".to_owned(),
                value: vec![1.],
            }],
        }
    }

    fn bind(node: usize, property: &str, source: &str) -> Binding {
        Binding {
            node,
            property: property.to_owned(),
            source: source.to_owned(),
            properties: Default::default(),
        }
    }

    #[test]
    fn scripts_drive_nodes() {
        let Some(lib) = library() else { return };
        let mut hidden = node("hidden");
        hidden.visible = false;
        let bindings = [
            bind(
                0,
                "scale",
                r#"
                import * as WEMath from 'WEMath';
                export var scriptProperties = createScriptProperties()
                    .addSlider({name: 'grow', value: 1}).finish();
                export function update(value) {
                    value.x = WEMath.mix(1, 3, 0.5) * scriptProperties.grow;
                    return value;
                }"#,
            ),
            bind(
                0,
                "visible",
                r#"
                export function init() { thisScene.getLayer('hidden').visible = true; }"#,
            ),
            bind(
                1,
                "angles",
                "export function update(v) { return new Vec3(0, 0, 90); }",
            ),
            bind(1, "origin", "export function update(v) { while (true) {} }"),
            bind(
                0,
                "alpha",
                "export function update(v) { return undefined.x; }",
            ),
            bind(
                0,
                "effect:0:0:multiply",
                "export function update(v) { return v * 0.5; }",
            ),
            bind(
                0,
                "effect:0:visible",
                "export function init() { thisObject.visible = false; }",
            ),
        ];
        let mut b = bindings;
        b[0].properties.insert("grow".to_owned(), json!(2));
        let mut s = Scripts::new(
            vec![node("a"), hidden],
            &b,
            Some(&lib),
            [100., 100.],
            &json!({}),
        );
        assert!(s.running());
        for _ in 0..5 {
            s.update(1. / 30.);
        }
        let log = s.log();
        let n = s.nodes();
        assert_eq!(n[0].scale, [4., 1., 1.]);
        assert!(n[1].visible, "init showed the other layer");
        assert!((n[1].angles[2] - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert_eq!(n[1].origin, [0.; 3], "the runaway loop was stopped");
        assert_eq!(n[0].alpha, 1.);
        // Five frames, less the one the runaway loop cut short.
        assert_eq!(n[0].constants[0].value, [0.5f32.powi(4)]);
        assert_eq!(n[0].effects, [false]);
        // The loop is reported once and killed; the throwing script gives up after 3 errors.
        let throws = log.iter().filter(|l| l.contains("alpha update")).count();
        assert_eq!(throws, 3, "{log:#?}");
        assert!(log.iter().any(|l| l.contains("interrupted")), "{log:#?}");
    }
}
