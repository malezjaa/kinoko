//! Wallpaper Engine particle systems: what a particle file describes, and a CPU simulation of it.
//! Drawing is the renderer's business: it reads [`Simulation::particles`] each frame.
//!
//! WE leaves out every field at its default, and keeps the defaults in compiled code; the ones
//! here are read off its stock presets.

use std::f32::consts::TAU;

use serde_json::Value;

/// Most particles one system keeps alive. A few ask for 100 000, far past what they show.
pub const MAX_PER_SYSTEM: usize = 10_000;
/// Most particles a whole scene keeps alive; systems share it in proportion to what they ask.
pub const MAX_PER_SCENE: usize = 40_000;
/// Simulation step for prewarming (`starttime`) and for long frames.
const STEP: f32 = 1. / 30.;
/// Prewarming further than this costs load time and looks the same.
const MAX_PREWARM: f32 = 10.;

type Vec3 = [f32; 3];

pub struct Definition {
    /// Most particles alive at once.
    pub max: usize,
    /// Seconds simulated before the first frame.
    pub prewarm: f32,
    pub emitters: Vec<Emitter>,
    pub initializers: Vec<Initializer>,
    pub operators: Vec<Operator>,
    /// Parts of the file the simulation doesn't run yet.
    pub unsupported: Vec<String>,
}

pub struct Emitter {
    pub shape: Shape,
    pub origin: Vec3,
    /// Spawn distance from the origin, per axis.
    pub distance: [Vec3; 2],
    /// Scales each axis of the spawn direction (`0` flattens it).
    pub directions: Vec3,
    /// Per axis: positive keeps spawns on the positive side, negative on the negative.
    pub sign: Vec3,
    /// Initial speed away from the origin.
    pub speed: [f32; 2],
    /// Particles per second.
    pub rate: f32,
    /// Particles emitted at once on the first frame.
    pub burst: u32,
    /// Seconds it emits for; 0 is forever.
    pub duration: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Sphere,
    Box,
}

/// Picks a particle's starting values.
pub enum Initializer {
    Lifetime(Random),
    Size(Random),
    Alpha(Random),
    /// Two colours, 0 to 1; each particle gets one between them.
    Color(Vec3, Vec3),
    Velocity(Vec3, Vec3),
    Rotation(Vec3, Vec3),
    AngularVelocity(Vec3, Vec3),
}

/// A number between `min` and `max`, skewed toward `min` by `exponent` above 1.
#[derive(Debug, Clone, Copy)]
pub struct Random {
    pub min: f32,
    pub max: f32,
    pub exponent: f32,
}

/// Changes particles every frame.
pub enum Operator {
    /// Applies gravity and drag to velocity, and velocity to position.
    Movement { gravity: Vec3, drag: f32 },
    /// Fades in over the first `fade_in` of life and out over the last `fade_out` (fractions).
    AlphaFade { fade_in: f32, fade_out: f32 },
}

/// A scene object's multipliers on its system's values.
#[derive(Debug, Clone, Copy)]
pub struct Overrides {
    pub rate: f32,
    pub lifetime: f32,
    pub size: f32,
    pub speed: f32,
    pub alpha: f32,
    pub color: Vec3,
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
        }
    }
}

impl Definition {
    pub fn parse(v: &Value) -> Self {
        let mut unsupported = Vec::new();
        let list = |key: &str| v[key].as_array().map(Vec::as_slice).unwrap_or_default();
        let mut emitters = Vec::new();
        for e in list("emitter") {
            match Emitter::parse(e) {
                Some(e) => emitters.push(e),
                None => unsupported.push(format!("emitter {}", e["name"])),
            }
        }
        let mut initializers = Vec::new();
        for i in list("initializer") {
            match Initializer::parse(i) {
                Some(i) => initializers.push(i),
                None => unsupported.push(format!("initializer {}", i["name"])),
            }
        }
        let mut operators = Vec::new();
        for o in list("operator") {
            match Operator::parse(o) {
                Some(o) => operators.push(o),
                None => unsupported.push(format!("operator {}", o["name"])),
            }
        }
        for r in list("renderer") {
            if r["name"] != "sprite" {
                unsupported.push(format!("renderer {}", r["name"]));
            }
        }
        Self {
            max: (num(&v["maxcount"], 100.).max(0.) as usize).min(MAX_PER_SYSTEM),
            prewarm: num(&v["starttime"], 0.).clamp(0., MAX_PREWARM),
            emitters,
            initializers,
            operators,
            unsupported,
        }
    }
}

impl Emitter {
    fn parse(v: &Value) -> Option<Self> {
        let (shape, max) = match v["name"].as_str()? {
            "sphererandom" => (Shape::Sphere, 256.),
            "boxrandom" => (Shape::Box, 256.),
            _ => return None,
        };
        Some(Self {
            shape,
            origin: vec3(&v["origin"], [0.; 3]),
            distance: [
                vec3(&v["distancemin"], [0.; 3]),
                vec3(&v["distancemax"], [max; 3]),
            ],
            directions: vec3(&v["directions"], [1., 1., 0.]),
            sign: vec3(&v["sign"], [0.; 3]),
            speed: [num(&v["speedmin"], 0.), num(&v["speedmax"], 0.)],
            rate: num(&v["rate"], 5.).max(0.),
            burst: num(&v["instantaneous"], 0.).max(0.) as u32,
            duration: num(&v["duration"], 0.).max(0.),
        })
    }

    /// A spawn position and its velocity, in system space.
    fn spawn(&self, rng: &mut Rng) -> (Vec3, Vec3) {
        let [lo, hi] = self.distance;
        let mut offset = match self.shape {
            Shape::Sphere => {
                let dir = normalize(mul(rng.direction(), self.directions));
                let t = rng.unit();
                std::array::from_fn(|i| dir[i] * (lo[i] + (hi[i] - lo[i]) * t))
            }
            Shape::Box => std::array::from_fn(|i| {
                let side = if rng.unit() < 0.5 { -1. } else { 1. };
                side * rng.range(lo[i], hi[i]) * self.directions[i].signum().abs()
            }),
        };
        for (o, s) in offset.iter_mut().zip(self.sign) {
            if s != 0. {
                *o = o.abs() * s.signum();
            }
        }
        let speed = rng.range(self.speed[0], self.speed[1]);
        (add(self.origin, offset), scale(normalize(offset), speed))
    }
}

impl Initializer {
    fn parse(v: &Value) -> Option<Self> {
        let random = |min, max| Random {
            min: num(&v["min"], min),
            max: num(&v["max"], max),
            exponent: num(&v["exponent"], 1.),
        };
        let range = |min, max| (vec3(&v["min"], min), vec3(&v["max"], max));
        Some(match v["name"].as_str()? {
            "lifetimerandom" => Self::Lifetime(random(1., 1.)),
            "sizerandom" => Self::Size(random(0., 20.)),
            "alpharandom" => Self::Alpha(random(0.05, 1.)),
            "colorrandom" => {
                let (min, max) = range([0.; 3], [255.; 3]);
                Self::Color(scale(min, 1. / 255.), scale(max, 1. / 255.))
            }
            "velocityrandom" => {
                let (min, max) = range([-32., -32., 0.], [32., 32., 0.]);
                Self::Velocity(min, max)
            }
            "rotationrandom" => {
                let (min, max) = range([0.; 3], [0., 0., TAU]);
                Self::Rotation(min, max)
            }
            "angularvelocityrandom" => {
                let (min, max) = range([0., 0., -5.], [0., 0., 5.]);
                Self::AngularVelocity(min, max)
            }
            _ => return None,
        })
    }

    fn apply(&self, p: &mut Particle, rng: &mut Rng) {
        match *self {
            Self::Lifetime(r) => p.lifetime = r.pick(rng),
            Self::Size(r) => p.initial.size = r.pick(rng),
            Self::Alpha(r) => p.initial.alpha = r.pick(rng),
            Self::Color(a, b) => p.initial.color = lerp(a, b, rng.unit()),
            Self::Velocity(a, b) => p.velocity = add(p.velocity, rng.between(a, b)),
            Self::Rotation(a, b) => p.rotation = rng.between(a, b),
            Self::AngularVelocity(a, b) => p.angular_velocity = rng.between(a, b),
        }
    }
}

impl Random {
    fn pick(self, rng: &mut Rng) -> f32 {
        self.min + (self.max - self.min) * rng.unit().powf(self.exponent)
    }
}

impl Operator {
    fn parse(v: &Value) -> Option<Self> {
        Some(match v["name"].as_str()? {
            "movement" => Self::Movement {
                gravity: vec3(&v["gravity"], [0.; 3]),
                drag: num(&v["drag"], 0.),
            },
            "alphafade" => Self::AlphaFade {
                fade_in: num(&v["fadeintime"], 0.5),
                fade_out: num(&v["fadeouttime"], 0.5),
            },
            _ => return None,
        })
    }

    fn apply(&self, p: &mut Particle, dt: f32) {
        let life = p.life();
        match *self {
            Self::Movement { gravity, drag } => {
                let v = add(p.velocity, scale(gravity, dt));
                p.velocity = scale(v, (1. - drag * dt).max(0.));
                p.position = add(p.position, scale(p.velocity, dt));
            }
            Self::AlphaFade { fade_in, fade_out } => {
                let mut a: f32 = 1.;
                if life < fade_in {
                    a = life / fade_in;
                }
                if life > 1. - fade_out {
                    a = a.min((1. - life) / fade_out);
                }
                p.alpha *= a.clamp(0., 1.);
            }
        }
    }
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
    /// What operators scale each frame.
    initial: Look,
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
    particles: Vec<Particle>,
    rng: Rng,
    time: f32,
    /// Fractions of a particle each emitter owes.
    owed: Vec<f32>,
}

impl Simulation {
    /// `max` is the system's share of the scene's budget, see [`budget`].
    pub fn new(def: Definition, overrides: Overrides, max: usize, seed: u64) -> Self {
        let mut sim = Self {
            owed: vec![0.; def.emitters.len()],
            max,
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
        for p in &mut self.particles {
            let o = self.overrides;
            p.size = p.initial.size * o.size;
            p.color = mul(p.initial.color, o.color);
            p.alpha = p.initial.alpha * o.alpha;
            for op in &self.def.operators {
                op.apply(p, dt);
            }
        }
    }

    fn spawn(&mut self, emitter: usize) -> Particle {
        let (position, velocity) = self.def.emitters[emitter].spawn(&mut self.rng);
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
            initial: Look {
                size: 20.,
                color: [1.; 3],
                alpha: 1.,
            },
        };
        for init in &self.def.initializers {
            init.apply(&mut p, &mut self.rng);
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

/// splitmix64: tiny, fast, and plenty random for particles.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// In [0, 1).
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }

    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.unit()
    }

    /// Each component on its own between `a` and `b`.
    fn between(&mut self, a: Vec3, b: Vec3) -> Vec3 {
        std::array::from_fn(|i| self.range(a[i], b[i]))
    }

    /// A uniformly random unit vector.
    fn direction(&mut self) -> Vec3 {
        let z = self.range(-1., 1.);
        let angle = self.range(0., TAU);
        let r = (1. - z * z).sqrt();
        [r * angle.cos(), r * angle.sin(), z]
    }
}

/// A number, or the first of space-separated numbers.
fn num(v: &Value, default: f32) -> f32 {
    match v {
        Value::Number(n) => n.as_f64().map_or(default, |n| n as f32),
        Value::String(s) => s
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(default),
        _ => default,
    }
}

/// Three space-separated numbers, or one number for all three.
fn vec3(v: &Value, default: Vec3) -> Vec3 {
    let parsed: Vec<f32> = match v {
        Value::Number(n) => return n.as_f64().map_or(default, |n| [n as f32; 3]),
        Value::String(s) => s
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect(),
        _ => return default,
    };
    match parsed[..] {
        [n] => [n; 3],
        _ => std::array::from_fn(|i| parsed.get(i).copied().unwrap_or(default[i])),
    }
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] + b[i])
}

fn mul(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] * b[i])
}

fn scale(a: Vec3, s: f32) -> Vec3 {
    a.map(|v| v * s)
}

fn lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn normalize(a: Vec3) -> Vec3 {
    let len = a.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len > 0. { scale(a, 1. / len) } else { a }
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
        let mut s = sim(json!({
            "maxcount": 10,
            "emitter": [{"name": "sphererandom", "instantaneous": 1, "rate": 0, "distancemax": 0}],
            "initializer": [
                {"name": "lifetimerandom", "min": 4, "max": 4},
                {"name": "velocityrandom", "min": "10 0 0", "max": "10 0 0"},
            ],
            "operator": [
                {"name": "movement", "gravity": "0 -10 0"},
                {"name": "alphafade", "fadeintime": 0.25, "fadeouttime": 0.25},
            ],
        }));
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
    fn numbers_and_vectors() {
        assert_eq!(vec3(&json!("5"), [0.; 3]), [5.; 3]);
        assert_eq!(vec3(&json!("1 2"), [0., 0., 9.]), [1., 2., 9.]);
        assert_eq!(vec3(&json!(3), [0.; 3]), [3.; 3]);
        assert_eq!(num(&json!("7 8"), 0.), 7.);
    }
}
