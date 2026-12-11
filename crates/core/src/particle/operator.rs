//! What happens to particles every frame.
//!
//! Operators that need a value per particle (a frequency, a phase) draw it from the particle's
//! seed with [`hashed`], so nothing per operator is stored.

use std::f32::consts::TAU;

use serde_json::Value;

use super::math::{
    Vec3, add, cross, hashed, length, lerp, mul, noise3, normalize, num, range, scale, sub, vec3,
};
use super::{POINTS, Particle};

pub enum Operator {
    /// Applies gravity and drag to velocity, and velocity to position.
    Movement {
        gravity: Vec3,
        drag: f32,
    },
    /// Fades in over the first `fade_in` of life and out over the last `fade_out` (fractions).
    AlphaFade {
        fade_in: f32,
        fade_out: f32,
    },
    SizeChange(Change<f32>),
    AlphaChange(Change<f32>),
    ColorChange(Change<Vec3>),
    /// Scales alpha by a wave between the wave's scales.
    OscillateAlpha(Wave),
    OscillateSize(Wave),
    /// Sways position along `mask`: the wave is a speed, so its scale over its frequency is
    /// how far a particle sways.
    OscillatePosition {
        wave: Wave,
        mask: Vec3,
    },
    /// Spins particles up by `force` and down by `drag`.
    AngularMovement {
        force: Vec3,
        drag: f32,
    },
    /// Carries particles through a noise field drifting over time: the field is a velocity of
    /// up to `speed`, so turbulence alone never speeds a particle up without bound.
    Turbulence {
        speed: [f32; 2],
        scale: f32,
        timescale: f32,
        mask: Vec3,
        phase: [f32; 2],
    },
    /// Pulls particles toward a control point (pushes, with a negative `scale`), within
    /// `threshold` of it, fading out toward the threshold.
    Attract {
        point: usize,
        origin: Vec3,
        scale: f32,
        threshold: f32,
    },
    /// Swirls particles about `axis` through a control point, `speed[0]` fast at
    /// `distance[0]` and `speed[1]` at `distance[1]`.
    Vortex {
        point: usize,
        offset: Vec3,
        axis: Vec3,
        distance: [f32; 2],
        speed: [f32; 2],
    },
}

/// A value going from `start` to `end` between two points of a particle's life (fractions).
pub struct Change<T> {
    pub start: T,
    pub end: T,
    pub from: f32,
    pub to: f32,
}

/// A sine wave per particle: frequency (radians a second) and phase picked from their ranges,
/// swinging between `scale[0]` and `scale[1]`.
pub struct Wave {
    pub frequency: [f32; 2],
    pub phase: [f32; 2],
    pub scale: [f32; 2],
}

/// What operators see besides the particle.
pub(super) struct Env<'a> {
    pub dt: f32,
    pub time: f32,
    /// Control points in system space; `None` follows the pointer, which isn't tracked.
    pub points: &'a [Option<Vec3>; POINTS],
}

impl Operator {
    pub(super) fn parse(v: &Value) -> Option<Self> {
        let point = || (num(&v["controlpoint"], 0.) as usize).min(POINTS - 1);
        let wave = |scale| Wave {
            frequency: range(v, "frequency", [0., 10.]),
            phase: range(v, "phase", [0., TAU]),
            scale: range(v, "scale", scale),
        };
        Some(match v["name"].as_str()? {
            "movement" => Self::Movement {
                gravity: vec3(&v["gravity"], [0.; 3]),
                drag: num(&v["drag"], 0.),
            },
            "alphafade" => Self::AlphaFade {
                fade_in: num(&v["fadeintime"], 0.5),
                fade_out: num(&v["fadeouttime"], 0.5),
            },
            "sizechange" => Self::SizeChange(Change::parse(v, 1., 0., num)),
            "alphachange" => Self::AlphaChange(Change::parse(v, 1., 0., num)),
            "colorchange" => Self::ColorChange(Change::parse(v, [1.; 3], [1.; 3], vec3)),
            "oscillatealpha" => Self::OscillateAlpha(wave([0., 1.])),
            "oscillatesize" => Self::OscillateSize(wave([0.8, 1.2])),
            "oscillateposition" => Self::OscillatePosition {
                wave: wave([0., 1.]),
                mask: vec3(&v["mask"], [1., 1., 0.]),
            },
            "angularmovement" => Self::AngularMovement {
                force: vec3(&v["force"], [0.; 3]),
                drag: num(&v["drag"], 0.),
            },
            "turbulence" => Self::Turbulence {
                speed: range(v, "speed", [500., 1000.]),
                scale: num(&v["scale"], 0.005),
                timescale: num(&v["timescale"], 1.),
                mask: vec3(&v["mask"], [1., 1., 0.]),
                phase: range(v, "phase", [0., 0.]),
            },
            "controlpointattract" => Self::Attract {
                point: point(),
                origin: vec3(&v["origin"], [0.; 3]),
                scale: num(&v["scale"], 0.),
                threshold: num(&v["threshold"], 1024.),
            },
            "vortex" => Self::Vortex {
                point: point(),
                offset: vec3(&v["offset"], [0.; 3]),
                axis: normalize(vec3(&v["axis"], [0., 0., 1.])),
                distance: [num(&v["distanceinner"], 0.), num(&v["distanceouter"], 500.)],
                speed: [num(&v["speedinner"], 100.), num(&v["speedouter"], 0.)],
            },
            _ => return None,
        })
    }

    /// `index` is the operator's place in its system, for per-particle values.
    pub(super) fn apply(&self, index: usize, p: &mut Particle, env: &Env) {
        let dt = env.dt;
        let random = |slot| hashed(p.seed, index, slot);
        match self {
            Self::Movement { gravity, drag } => {
                let v = add(p.velocity, scale(*gravity, dt));
                p.velocity = scale(v, (1. - drag * dt).max(0.));
                p.position = add(p.position, scale(p.velocity, dt));
            }
            Self::AlphaFade { fade_in, fade_out } => {
                let life = p.life();
                let mut a: f32 = 1.;
                if life < *fade_in {
                    a = life / fade_in;
                }
                if life > 1. - fade_out {
                    a = a.min((1. - life) / fade_out);
                }
                p.alpha *= a.clamp(0., 1.);
            }
            Self::SizeChange(c) => p.size *= c.at(p.life(), |a, b, t| a + (b - a) * t),
            Self::AlphaChange(c) => p.alpha *= c.at(p.life(), |a, b, t| a + (b - a) * t),
            Self::ColorChange(c) => p.color = mul(p.color, c.at(p.life(), lerp)),
            Self::OscillateAlpha(w) => p.alpha *= w.at(p.age, random(0), random(1)),
            Self::OscillateSize(w) => p.size *= w.at(p.age, random(0), random(1)),
            Self::OscillatePosition { wave, mask } => {
                let sway: Vec3 = std::array::from_fn(|axis| {
                    let slot = axis as u32 * 3;
                    let (f, ph) = wave.pick(random(slot), random(slot + 1));
                    let amount = wave.scale[0] + (wave.scale[1] - wave.scale[0]) * random(slot + 2);
                    amount * (p.age * f + ph).sin()
                });
                p.position = add(p.position, scale(mul(sway, *mask), dt));
            }
            Self::AngularMovement { force, drag } => {
                let w = add(p.angular_velocity, scale(*force, dt));
                p.angular_velocity = scale(w, (1. - drag * dt).max(0.));
                p.rotation = add(p.rotation, scale(p.angular_velocity, dt));
            }
            Self::Turbulence {
                speed,
                scale: size,
                timescale,
                mask,
                phase,
            } => {
                let drift =
                    env.time * timescale * size + phase[0] + (phase[1] - phase[0]) * random(0);
                let at = add(scale(p.position, *size), [drift; 3]);
                let strength = speed[0] + (speed[1] - speed[0]) * random(1);
                let carry = scale(mul(noise3(at), *mask), strength * dt);
                p.position = add(p.position, carry);
            }
            Self::Attract {
                point,
                origin,
                scale: strength,
                threshold,
            } => {
                let Some(centre) = env.points[*point] else {
                    return;
                };
                let to = sub(add(centre, *origin), p.position);
                let distance = length(to);
                if distance > 0. && distance < *threshold {
                    let pull = strength * dt * (1. - distance / threshold);
                    p.velocity = add(p.velocity, scale(to, pull / distance));
                }
            }
            Self::Vortex {
                point,
                offset,
                axis,
                distance,
                speed,
            } => {
                let Some(centre) = env.points[*point] else {
                    return;
                };
                let out = sub(p.position, add(centre, *offset));
                let span = (distance[1] - distance[0]).max(1e-3);
                let t = ((length(out) - distance[0]) / span).clamp(0., 1.);
                let swirl = speed[0] + (speed[1] - speed[0]) * t;
                let along = normalize(cross(*axis, out));
                p.position = add(p.position, scale(along, swirl * dt));
            }
        }
    }
}

impl<T: Copy> Change<T> {
    fn parse(v: &Value, start: T, end: T, read: impl Fn(&Value, T) -> T) -> Self {
        Self {
            start: read(&v["startvalue"], start),
            end: read(&v["endvalue"], end),
            from: num(&v["starttime"], 0.),
            to: num(&v["endtime"], 1.),
        }
    }

    fn at(&self, life: f32, lerp: impl Fn(T, T, f32) -> T) -> T {
        let t = match self.to > self.from {
            true => ((life - self.from) / (self.to - self.from)).clamp(0., 1.),
            false => (life >= self.from) as u8 as f32,
        };
        lerp(self.start, self.end, t)
    }
}

impl Wave {
    /// Frequency and phase for a particle's two random numbers.
    fn pick(&self, a: f32, b: f32) -> (f32, f32) {
        let [f0, f1] = self.frequency;
        let [p0, p1] = self.phase;
        (f0 + (f1 - f0) * a, p0 + (p1 - p0) * b)
    }

    /// Between `scale[0]` and `scale[1]` at `age` seconds.
    fn at(&self, age: f32, a: f32, b: f32) -> f32 {
        let (f, ph) = self.pick(a, b);
        let s = (age * f + ph).sin() * 0.5 + 0.5;
        self.scale[0] + (self.scale[1] - self.scale[0]) * s
    }
}
