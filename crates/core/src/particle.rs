//! Wallpaper Engine particle systems: what a particle file describes, and a CPU simulation of it.
//! Drawing is the renderer's business: it reads [`Simulation::particles`] each frame.
//!
//! A system is emitters (where particles appear), initializers (their starting values) and
//! operators (what happens to them each frame), plus up to [`POINTS`] control points that
//! emitters and operators can centre on.
//!
//! WE leaves out every field at its default, and keeps the defaults in compiled code; the ones
//! here are read off its stock presets.

mod emitter;
mod initializer;
mod math;
mod operator;

use serde_json::Value;

pub use emitter::{Emitter, Shape};
pub use initializer::{Initializer, Random};
use math::{Rng, Vec3, hashed, mul, num, scale, vec3};
use operator::Env;
pub use operator::{Change, Operator, Wave};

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
    /// Parts of the file the simulation doesn't run yet.
    pub unsupported: Vec<String>,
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
            animation: match v["animationmode"].as_str() {
                Some("randomframe") => Animation::RandomFrame,
                _ => Animation::Sequence(num(&v["sequencemultiplier"], 1.)),
            },
            unsupported,
        }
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

#[derive(Debug, Clone)]
pub struct Particle {
    pub position: Vec3,
    pub velocity: Vec3,
    /// Radians about x, y and z.
    pub rotation: Vec3,
    pub angular_velocity: Vec3,
    /// Width in system units, after this frame's operators.
    pub size: f32,
    pub color: Vec3,
    pub alpha: f32,
    pub age: f32,
    pub lifetime: f32,
    /// Where it is in its sprite sheet, 0 to 1: frame `floor(frame × count)` shows.
    pub frame: f32,
    /// What operators scale each frame.
    initial: Look,
    /// Where operators' per-particle random values come from.
    seed: u64,
}

#[derive(Debug, Clone, Copy)]
struct Look {
    size: f32,
    color: Vec3,
    alpha: f32,
}

impl Particle {
    /// How far through its life it is, 0 to 1.
    pub fn life(&self) -> f32 {
        (self.age / self.lifetime).min(1.)
    }
}

pub struct Simulation {
    def: Definition,
    overrides: Overrides,
    max: usize,
    /// Control points in system space; `None` follows the pointer.
    points: [Option<Vec3>; POINTS],
    particles: Vec<Particle>,
    rng: Rng,
    time: f32,
    /// Fractions of a particle each emitter owes.
    owed: Vec<f32>,
}

impl Simulation {
    /// `max` is the system's share of the scene's budget, see [`budget`].
    pub fn new(def: Definition, overrides: Overrides, max: usize, seed: u64) -> Self {
        // shortcut: pointer-following control points stay put (and operators on them idle)
        // until the daemon tracks the pointer.
        let points = std::array::from_fn(|i| {
            let p = def.points[i];
            (!p.follows_pointer).then(|| overrides.points[i].unwrap_or(p.offset))
        });
        let mut sim = Self {
            owed: vec![0.; def.emitters.len()],
            max,
            points,
            particles: Vec::with_capacity(max),
            rng: Rng(seed),
            time: 0.,
            def,
            overrides,
        };
        let mut left = sim.def.prewarm;
        while left > 0. {
            sim.step(left.min(STEP));
            left -= STEP;
        }
        sim
    }

    /// Most particles alive at once.
    pub fn capacity(&self) -> usize {
        self.max
    }

    pub fn particles(&self) -> &[Particle] {
        &self.particles
    }

    /// Advances by `dt` seconds, in steps no longer than a 30 fps frame.
    pub fn advance(&mut self, mut dt: f32) {
        while dt > 0. {
            self.step(dt.min(STEP));
            dt -= STEP;
        }
    }

    fn step(&mut self, dt: f32) {
        let first = self.time == 0.;
        self.time += dt;
        self.particles.retain_mut(|p| {
            p.age += dt;
            p.age < p.lifetime
        });
        for i in 0..self.def.emitters.len() {
            let e = &self.def.emitters[i];
            let mut count = 0;
            if first {
                count += e.burst as usize;
            }
            if e.duration == 0. || self.time <= e.duration {
                self.owed[i] += e.rate * self.overrides.rate * dt;
                count += self.owed[i] as usize;
                self.owed[i] = self.owed[i].fract();
            }
            for _ in 0..count.min(self.max - self.particles.len()) {
                let p = self.spawn(i);
                self.particles.push(p);
            }
        }
        let env = Env {
            dt,
            time: self.time,
            points: &self.points,
        };
        let o = self.overrides;
        for p in &mut self.particles {
            p.size = p.initial.size * o.size;
            p.color = mul(p.initial.color, o.color);
            p.alpha = p.initial.alpha * o.alpha;
            for (index, op) in self.def.operators.iter().enumerate() {
                op.apply(index, p, &env);
            }
            p.frame = match self.def.animation {
                Animation::Sequence(times) => (p.life() * times).fract(),
                Animation::RandomFrame => hashed(p.seed, usize::MAX, 0),
            };
        }
    }

    fn spawn(&mut self, emitter: usize) -> Particle {
        let e = &self.def.emitters[emitter];
        // An emitter on a pointer-following point emits where that point starts.
        let centre = self.points[e.point].unwrap_or(self.def.points[e.point].offset);
        let (position, velocity) = e.spawn(centre, &mut self.rng);
        let mut p = Particle {
            position,
            velocity,
            rotation: [0.; 3],
            angular_velocity: [0.; 3],
            size: 0.,
            color: [1.; 3],
            alpha: 1.,
            age: 0.,
            lifetime: 1.,
            frame: 0.,
            initial: Look {
                size: 20.,
                color: [1.; 3],
                alpha: 1.,
            },
            seed: self.rng.next(),
        };
        for init in &self.def.initializers {
            init.apply(&mut p, &mut self.rng, self.time);
        }
        p.velocity = scale(p.velocity, self.overrides.speed);
        p.lifetime = (p.lifetime * self.overrides.lifetime).max(1e-3);
        p
    }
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
        Simulation::new(def, Overrides::default(), max, 1)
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
        s.advance(0.1);
        let before: Vec<f32> = s.particles().iter().map(|p| p.frame).collect();
        s.advance(1.);
        let after: Vec<f32> = s.particles().iter().map(|p| p.frame).collect();
        assert_eq!(before, after, "random frames hold still");
        assert!(after.iter().any(|f| *f < 0.3) && after.iter().any(|f| *f > 0.7));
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
