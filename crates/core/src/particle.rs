//! Wallpaper Engine particle systems: what a particle file describes, and a CPU simulation of it.
//! Drawing is the renderer's business: it reads [`Simulation::particles`] each frame.
//!
//! A system is emitters (where particles appear), initializers (their starting values) and
//! operators (what happens to them each frame), plus up to [`POINTS`] control points that
//! emitters and operators can centre on. Child systems hang off it, emitting from its particles.
//!
//! WE leaves out every field at its default, and keeps the defaults in compiled code; the ones
//! here are read off its stock presets.

mod emitter;
mod initializer;
mod math;
mod operator;
mod simulation;

use serde_json::Value;

pub use emitter::{Emitter, Shape};
pub use initializer::{Initializer, Random};
use math::{Vec3, num, vec3};
pub use operator::{Change, Operator, Wave};
pub use simulation::{Particle, Simulation};

/// Most particles one system keeps alive. A few ask for 100 000, far past what they show.
pub const MAX_PER_SYSTEM: usize = 10_000;
/// Most particles a whole scene keeps alive; systems share it in proportion to what they ask.
pub const MAX_PER_SCENE: usize = 40_000;
/// Control points a system has.
pub const POINTS: usize = 8;
/// Simulation step for prewarming (`starttime`) and for long frames.
const STEP: f32 = 1. / 30.;
/// Prewarming further than this costs load time and looks the same.
const MAX_PREWARM: f32 = 10.;
/// A control point flag: it follows the pointer.
const FOLLOWS_POINTER: u64 = 1;
/// A system flag: it's seen through a perspective camera, so depth shrinks and slows particles.
const PERSPECTIVE: u64 = 4;

pub struct Definition {
    /// Most particles alive at once.
    pub max: usize,
    /// Seconds simulated before the first frame.
    pub prewarm: f32,
    pub emitters: Vec<Emitter>,
    pub initializers: Vec<Initializer>,
    pub operators: Vec<Operator>,
    pub points: [ControlPoint; POINTS],
    pub animation: Animation,
    pub renderer: Renderer,
    pub children: Vec<ChildEntry>,
    pub perspective: bool,
    /// Parts of the file the simulation doesn't run yet.
    pub unsupported: Vec<String>,
}

/// A child system a definition names; the scene loads its file.
#[derive(Debug, Clone)]
pub struct ChildEntry {
    pub file: String,
    pub link: Link,
    /// Moves the child's emitters.
    pub origin: Vec3,
    /// Replaces the child's own `maxcount`.
    pub max: Option<usize>,
    /// The chance a parent particle gets this child's particles.
    pub probability: f32,
}

/// How a child system hangs off its parent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Link {
    /// Runs on its own, in the parent's space.
    Static,
    /// Emits around each parent particle, and its particles move with it.
    Follow,
    /// Emits where parent particles are born.
    Spawn,
    /// Emits where parent particles die.
    Death,
}

/// How particles become quads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Renderer {
    Sprite,
    /// Stretched along their velocity: `length` seconds of motion long, at most `max` times
    /// their size.
    SpriteTrail {
        length: f32,
        max: f32,
    },
    /// A streak behind them over the last `length` seconds of motion.
    RopeTrail {
        length: f32,
    },
}

/// How particles go through their sprite sheet, when they have one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Animation {
    /// Plays the frames this many times over a particle's life.
    Sequence(f32),
    /// Each particle keeps one random frame.
    RandomFrame,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ControlPoint {
    /// Position in system space.
    pub offset: Vec3,
    pub follows_pointer: bool,
}

/// A scene object's changes to its system: multipliers, and control points it moves.
#[derive(Debug, Clone, Copy)]
pub struct Overrides {
    /// Scales the system's clock: how fast its particles move, age, animate and are emitted.
    pub rate: f32,
    pub lifetime: f32,
    pub size: f32,
    pub speed: f32,
    pub alpha: f32,
    pub color: Vec3,
    pub points: [Option<Vec3>; POINTS],
}

impl Default for Overrides {
    fn default() -> Self {
        Self {
            rate: 1.,
            lifetime: 1.,
            size: 1.,
            speed: 1.,
            alpha: 1.,
            color: [1.; 3],
            points: [None; POINTS],
        }
    }
}

impl Definition {
    pub fn parse(v: &Value) -> Self {
        let mut unsupported = Vec::new();
        let list = |key: &str| v[key].as_array().map(Vec::as_slice).unwrap_or_default();
        let emitters = parse_all(list("emitter"), "emitter", Emitter::parse, &mut unsupported);
        let initializers = parse_all(
            list("initializer"),
            "initializer",
            Initializer::parse,
            &mut unsupported,
        );
        let operators = parse_all(
            list("operator"),
            "operator",
            Operator::parse,
            &mut unsupported,
        );
        let renderers = parse_all(
            list("renderer"),
            "renderer",
            Renderer::parse,
            &mut unsupported,
        );

        let mut points = [ControlPoint::default(); POINTS];
        for p in list("controlpoint") {
            if let Some(point) = points.get_mut(num(&p["id"], -1.) as usize) {
                *point = ControlPoint {
                    offset: vec3(&p["offset"], [0.; 3]),
                    follows_pointer: p["flags"].as_u64().unwrap_or(0) & FOLLOWS_POINTER != 0,
                };
            }
        }
        Self {
            max: (num(&v["maxcount"], 100.).max(0.) as usize).min(MAX_PER_SYSTEM),
            prewarm: num(&v["starttime"], 0.).clamp(0., MAX_PREWARM),
            emitters,
            initializers,
            operators,
            points,
            renderer: renderers.first().copied().unwrap_or(Renderer::Sprite),
            children: parse_all(
                list("children"),
                "child",
                ChildEntry::parse,
                &mut unsupported,
            ),
            animation: match v["animationmode"].as_str() {
                Some("randomframe") => Animation::RandomFrame,
                _ => Animation::Sequence(num(&v["sequencemultiplier"], 1.)),
            },
            perspective: v["flags"].as_u64().unwrap_or(0) & PERSPECTIVE != 0,
            unsupported,
        }
    }
}

impl ChildEntry {
    fn parse(v: &Value) -> Option<Self> {
        let link = match v["type"].as_str() {
            None | Some("static") => Link::Static,
            Some("eventfollow") => Link::Follow,
            Some("eventspawn") => Link::Spawn,
            Some("eventdeath") => Link::Death,
            Some(_) => return None,
        };
        Some(Self {
            file: v["name"].as_str()?.to_owned(),
            link,
            origin: vec3(&v["origin"], [0.; 3]),
            max: v["maxcount"]
                .as_f64()
                .map(|m| (m.max(0.) as usize).min(MAX_PER_SYSTEM)),
            probability: num(&v["probability"], 1.),
        })
    }
}

impl Renderer {
    fn parse(v: &Value) -> Option<Self> {
        let length = num(&v["length"], 0.05);
        Some(match v["name"].as_str()? {
            "sprite" => Self::Sprite,
            "spritetrail" => Self::SpriteTrail {
                length,
                max: num(&v["maxlength"], 10.),
            },
            // shortcut: a straight streak; curving ropes need each particle's past positions.
            "ropetrail" => Self::RopeTrail { length },
            _ => return None,
        })
    }
}

/// Parses each item, noting the ones `parse` doesn't know as "{kind} {name}".
fn parse_all<T>(
    items: &[Value],
    kind: &str,
    parse: impl Fn(&Value) -> Option<T>,
    unsupported: &mut Vec<String>,
) -> Vec<T> {
    let mut out = Vec::new();
    for item in items {
        match parse(item) {
            Some(t) => out.push(t),
            None => unsupported.push(format!("{kind} {}", item["name"])),
        }
    }
    out
}

/// Each system's particle limit, shrunk evenly so the scene stays within [`MAX_PER_SCENE`].
pub fn budget(wanted: &[usize]) -> Vec<usize> {
    let total: usize = wanted.iter().sum();
    if total <= MAX_PER_SCENE {
        return wanted.to_vec();
    }
    let share = MAX_PER_SCENE as f64 / total as f64;
    wanted
        .iter()
        .map(|&w| (w as f64 * share) as usize)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sim(v: Value) -> Simulation {
        let def = Definition::parse(&v);
        let max = def.max;
        let mut s = Simulation::new(def, Overrides::default(), max, 1);
        s.start();
        s
    }

    /// One particle at the origin, living `life` seconds, with these operators.
    fn one(life: f32, initializers: Value, operators: Value) -> Simulation {
        let mut inits = vec![json!({"name": "lifetimerandom", "min": life, "max": life})];
        inits.extend(initializers.as_array().cloned().unwrap_or_default());
        sim(json!({
            "maxcount": 1,
            "emitter": [{"name": "sphererandom", "instantaneous": 1, "rate": 0, "distancemax": 0}],
            "initializer": inits,
            "operator": operators,
        }))
    }

    #[test]
    fn emits_at_rate_and_dies_on_time() {
        let mut s = sim(json!({
            "maxcount": 1000,
            "emitter": [{"name": "sphererandom", "rate": 10, "distancemax": 0}],
            "initializer": [{"name": "lifetimerandom", "min": 2, "max": 2}],
        }));
        s.advance(1.);
        assert!(
            (9..=11).contains(&s.particles().len()),
            "{}",
            s.particles().len()
        );
        // Lifetimes of 2 s at 10 a second settle at 20 alive.
        s.advance(5.);
        assert!(
            (19..=21).contains(&s.particles().len()),
            "{}",
            s.particles().len()
        );
    }

    #[test]
    fn rate_slows_the_clock() {
        let def = Definition::parse(&json!({
            "emitter": [{"name": "sphererandom", "instantaneous": 1, "rate": 0, "distancemax": 0}],
            "initializer": [
                {"name": "lifetimerandom", "min": 2, "max": 2},
                {"name": "velocityrandom", "min": "10 0 0", "max": "10 0 0"},
            ],
            "operator": [{"name": "movement"}],
        }));
        let half = Overrides {
            rate: 0.5,
            ..Overrides::default()
        };
        let mut s = Simulation::new(def, half, 10, 1);
        // Three seconds at half speed: 1.5 s on its clock (less the step it was born in), and
        // still alive.
        s.advance(3.);
        let p = &s.particles()[0];
        assert!((p.age - (1.5 - STEP)).abs() < 1e-3, "{}", p.age);
        assert!(
            (p.position[0] - p.age * 10.).abs() < 0.5,
            "{}",
            p.position[0]
        );
    }

    #[test]
    fn caps_and_budget() {
        let mut s = sim(json!({
            "maxcount": 5,
            "emitter": [{"name": "boxrandom", "instantaneous": 50}],
            "initializer": [{"name": "lifetimerandom", "min": 9, "max": 9}],
        }));
        s.advance(0.1);
        assert_eq!(s.particles().len(), 5);
        assert_eq!(sim(json!({"maxcount": 1e6})).capacity(), MAX_PER_SYSTEM);
        let shares = budget(&[MAX_PER_SCENE, MAX_PER_SCENE]);
        assert!(shares.iter().sum::<usize>() <= MAX_PER_SCENE);
    }

    #[test]
    fn moves_and_fades() {
        let mut s = one(
            4.,
            json!([{"name": "velocityrandom", "min": "10 0 0", "max": "10 0 0"}]),
            json!([
                {"name": "movement", "gravity": "0 -10 0"},
                {"name": "alphafade", "fadeintime": 0.25, "fadeouttime": 0.25},
            ]),
        );
        s.advance(2.);
        let p = &s.particles()[0];
        assert!((p.position[0] - 20.).abs() < 0.5, "{:?}", p.position);
        // Falling under gravity: y = -g t^2 / 2, near -20 at 2 s.
        assert!((p.position[1] + 20.).abs() < 1.5, "{:?}", p.position);
        assert!((p.alpha - 1.).abs() < 1e-3);
        // Half way through the last quarter of its life: half faded.
        s.advance(1.5);
        assert!((s.particles()[0].alpha - 0.5).abs() < 0.05);
    }

    #[test]
    fn changes_over_life() {
        let mut s = one(
            2.,
            json!([{"name": "sizerandom", "min": 10, "max": 10}]),
            json!([
                {"name": "sizechange", "starttime": 0.5},
                {"name": "colorchange", "startvalue": "1 1 1", "endvalue": "0 0 1"},
            ]),
        );
        s.advance(0.5);
        assert!((s.particles()[0].size - 10.).abs() < 1e-3);
        s.advance(1.);
        let p = &s.particles()[0];
        // Three quarters through (a frame less: particles age from the frame after they
        // spawn): half shrunk, and red and green three quarters gone.
        assert!((p.size - 5.).abs() < 0.4, "{}", p.size);
        assert!(
            (p.color[0] - 0.25).abs() < 0.03 && p.color[2] == 1.,
            "{:?}",
            p.color
        );
    }

    #[test]
    fn oscillation_stays_in_range() {
        let mut s = one(
            100.,
            json!([]),
            json!([{"name": "oscillatealpha", "frequencymin": 2, "frequencymax": 4, "scalemin": 0.4, "scalemax": 0.6}]),
        );
        let mut seen = [f32::MAX, f32::MIN];
        for _ in 0..200 {
            s.advance(1. / 30.);
            let a = s.particles()[0].alpha;
            seen = [seen[0].min(a), seen[1].max(a)];
        }
        assert!(seen[0] >= 0.4 - 1e-4 && seen[1] <= 0.6 + 1e-4, "{seen:?}");
        assert!(
            seen[1] - seen[0] > 0.15,
            "it should actually swing: {seen:?}"
        );
    }

    #[test]
    fn attracts_to_a_control_point() {
        let mut s = sim(json!({
            "maxcount": 1,
            "controlpoint": [{"id": 1, "offset": "100 0 0"}],
            "emitter": [{"name": "sphererandom", "instantaneous": 1, "rate": 0, "distancemax": 0}],
            "initializer": [{"name": "lifetimerandom", "min": 10, "max": 10}],
            "operator": [
                {"name": "movement"},
                {"name": "controlpointattract", "controlpoint": 1, "scale": 50},
            ],
        }));
        s.advance(1.);
        let p = &s.particles()[0];
        assert!(p.velocity[0] > 40. && p.position[0] > 10., "{p:?}");
    }

    #[test]
    fn turbulence_never_outruns_its_speed() {
        let mut s = sim(json!({
            "maxcount": 1,
            "emitter": [{"name": "sphererandom", "instantaneous": 1, "rate": 0, "distancemax": 0}],
            "initializer": [{"name": "lifetimerandom", "min": 20, "max": 20}],
            "operator": [
                {"name": "movement"},
                {"name": "turbulence", "speedmin": 100, "speedmax": 100},
            ],
        }));
        let mut last = [0.; 3];
        for _ in 0..300 {
            s.advance(1. / 30.);
            let p = s.particles()[0].position;
            let step = math::length(math::sub(p, last));
            assert!(step <= 100. * 3f32.sqrt() / 30. + 1e-3, "{step}");
            last = p;
        }
        assert!(math::length(last) > 1., "it should actually move: {last:?}");
    }

    #[test]
    fn sprite_frames() {
        let mut s = one(2., json!([]), json!([]));
        s.advance(1.);
        // Half way through life, a sequence played once is half way through its frames.
        assert!((s.particles()[0].frame - 0.5).abs() < 0.05);
        let mut def = Definition::parse(&json!({
            "maxcount": 50,
            "animationmode": "randomframe",
            "emitter": [{"name": "sphererandom", "instantaneous": 50, "rate": 0}],
            "initializer": [{"name": "lifetimerandom", "min": 9, "max": 9}],
        }));
        def.max = 50;
        let mut s = Simulation::new(def, Overrides::default(), 50, 3);
        s.start();
        s.advance(0.1);
        let before: Vec<f32> = s.particles().iter().map(|p| p.frame).collect();
        s.advance(1.);
        let after: Vec<f32> = s.particles().iter().map(|p| p.frame).collect();
        assert_eq!(before, after, "random frames hold still");
        assert!(after.iter().any(|f| *f < 0.3) && after.iter().any(|f| *f > 0.7));
    }

    /// A parent emitting one long-lived particle a second, moving right at 100 a second, with
    /// a child linked by `link` that emits one particle per event.
    fn family(link: &str) -> Simulation {
        let parent = Definition::parse(&json!({
            "maxcount": 10,
            "emitter": [{"name": "sphererandom", "rate": 1, "distancemax": 0}],
            "initializer": [
                {"name": "lifetimerandom", "min": 1.5, "max": 1.5},
                {"name": "velocityrandom", "min": "100 0 0", "max": "100 0 0"},
            ],
            "operator": [{"name": "movement"}],
        }));
        let child = Definition::parse(&json!({
            "maxcount": 50,
            "emitter": [{"name": "sphererandom", "instantaneous": 1, "rate": 0, "distancemax": 0}],
            "initializer": [{"name": "lifetimerandom", "min": 10, "max": 10}],
        }));
        let entry = ChildEntry::parse(&json!({"name": "c", "type": link})).unwrap();
        let mut s = Simulation::new(parent, Overrides::default(), 10, 1);
        s.adopt(
            Simulation::new(child, Overrides::default(), 50, 2),
            entry.link,
            1.,
        );
        s.start();
        s
    }

    #[test]
    fn children_follow_spawn_and_die() {
        let child = |s: &Simulation| s.tree().nth(1).unwrap().particles().to_vec();
        // One child per parent birth, glued to its parent.
        let mut s = family("eventfollow");
        s.advance(1.);
        let (parent, kids) = (s.particles()[0].clone(), child(&s));
        assert_eq!(kids.len(), 1);
        assert!(
            (kids[0].position[0] - parent.position[0]).abs() < 1e-3,
            "{kids:?}"
        );
        // Born where the parent was born, and left there.
        let mut s = family("eventspawn");
        s.advance(1.);
        assert_eq!(child(&s).len(), 1);
        assert!(child(&s)[0].position[0].abs() < 1e-3);
        // Nothing until the first parent (born 1 s in) dies 1.5 s later, far to the right.
        let mut s = family("eventdeath");
        s.advance(2.);
        assert!(child(&s).is_empty());
        s.advance(1.);
        let kids = child(&s);
        assert_eq!(kids.len(), 1);
        assert!(kids[0].position[0] > 100., "{kids:?}");
        assert_eq!(s.tree().count(), 2);
    }

    #[test]
    fn pointer_points_idle() {
        let mut s = sim(json!({
            "maxcount": 1,
            "controlpoint": [{"id": 1, "flags": 1, "offset": "100 0 0"}],
            "emitter": [{"name": "sphererandom", "instantaneous": 1, "rate": 0, "distancemax": 0}],
            "initializer": [{"name": "lifetimerandom", "min": 10, "max": 10}],
            "operator": [{"name": "controlpointattract", "controlpoint": 1, "scale": 50}],
        }));
        s.advance(1.);
        assert_eq!(s.particles()[0].velocity, [0.; 3]);
    }
}
