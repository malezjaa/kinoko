//! A particle's starting values.

use std::f32::consts::{PI, TAU};

use serde_json::Value;

use super::Particle;
use super::math::{Rng, Vec3, add, lerp, noise, num, range, scale, vec3};

pub enum Initializer {
    Lifetime(Random),
    Size(Random),
    Alpha(Random),
    /// Two colours, 0 to 1; each particle gets one between them.
    Color(Vec3, Vec3),
    Velocity(Vec3, Vec3),
    Rotation(Vec3, Vec3),
    AngularVelocity(Vec3, Vec3),
    /// A push in a direction that varies smoothly with where the particle starts: up, turned by
    /// `offset` radians and by noise spread over `scale` half turns.
    TurbulentVelocity {
        speed: [f32; 2],
        scale: f32,
        offset: f32,
        timescale: f32,
    },
}

/// A number between `min` and `max`, skewed toward `min` by `exponent` above 1.
#[derive(Debug, Clone, Copy)]
pub struct Random {
    pub min: f32,
    pub max: f32,
    pub exponent: f32,
}

impl Initializer {
    pub(super) fn parse(v: &Value) -> Option<Self> {
        let random = |min, max| Random {
            min: num(&v["min"], min),
            max: num(&v["max"], max),
            exponent: num(&v["exponent"], 1.),
        };
        let between = |min, max| (vec3(&v["min"], min), vec3(&v["max"], max));
        Some(match v["name"].as_str()? {
            "lifetimerandom" => Self::Lifetime(random(1., 1.)),
            "sizerandom" => Self::Size(random(0., 20.)),
            "alpharandom" => Self::Alpha(random(0.05, 1.)),
            "colorrandom" => {
                let (min, max) = between([0.; 3], [255.; 3]);
                Self::Color(scale(min, 1. / 255.), scale(max, 1. / 255.))
            }
            "velocityrandom" => {
                let (min, max) = between([-32., -32., 0.], [32., 32., 0.]);
                Self::Velocity(min, max)
            }
            "rotationrandom" => {
                let (min, max) = between([0.; 3], [0., 0., TAU]);
                Self::Rotation(min, max)
            }
            "angularvelocityrandom" => {
                let (min, max) = between([0., 0., -5.], [0., 0., 5.]);
                Self::AngularVelocity(min, max)
            }
            "turbulentvelocityrandom" => Self::TurbulentVelocity {
                speed: range(v, "speed", [100., 250.]),
                scale: num(&v["scale"], 1.),
                offset: num(&v["offset"], 0.),
                timescale: num(&v["timescale"], 1.),
            },
            _ => return None,
        })
    }

    pub(super) fn apply(&self, p: &mut Particle, rng: &mut Rng, time: f32) {
        match *self {
            Self::Lifetime(r) => p.lifetime = r.pick(rng),
            Self::Size(r) => p.initial.size = r.pick(rng),
            Self::Alpha(r) => p.initial.alpha = r.pick(rng),
            Self::Color(a, b) => p.initial.color = lerp(a, b, rng.unit()),
            Self::Velocity(a, b) => p.velocity = add(p.velocity, rng.between(a, b)),
            Self::Rotation(a, b) => p.rotation = rng.between(a, b),
            Self::AngularVelocity(a, b) => p.angular_velocity = rng.between(a, b),
            Self::TurbulentVelocity {
                speed,
                scale: spread,
                offset,
                timescale,
            } => {
                // Sampled a cell apart per 100 units, so neighbours start out alike.
                let at = add(scale(p.position, 0.01), [time * timescale; 3]);
                let angle = offset + noise(at) * spread * PI;
                let push = scale(
                    [-angle.sin(), angle.cos(), 0.],
                    rng.range(speed[0], speed[1]),
                );
                p.velocity = add(p.velocity, push);
            }
        }
    }
}

impl Random {
    fn pick(self, rng: &mut Rng) -> f32 {
        self.min + (self.max - self.min) * rng.unit().powf(self.exponent)
    }
}
