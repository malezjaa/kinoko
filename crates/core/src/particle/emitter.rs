//! Where and how fast particles appear.

use serde_json::Value;

use super::math::{Rng, Vec3, add, mul, normalize, num, scale, vec3};

pub struct Emitter {
    pub shape: Shape,
    /// Offset from its control point.
    pub origin: Vec3,
    /// The control point it emits around.
    pub point: usize,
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

impl Emitter {
    pub(super) fn parse(v: &Value) -> Option<Self> {
        let (shape, max) = match v["name"].as_str()? {
            "sphererandom" => (Shape::Sphere, 256.),
            "boxrandom" => (Shape::Box, 256.),
            _ => return None,
        };
        Some(Self {
            shape,
            origin: vec3(&v["origin"], [0.; 3]),
            point: (num(&v["controlpoint"], 0.) as usize).min(super::POINTS - 1),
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

    /// A spawn position around `centre` and its velocity, in system space.
    pub(super) fn spawn(&self, centre: Vec3, rng: &mut Rng) -> (Vec3, Vec3) {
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
        let position = add(add(centre, self.origin), offset);
        (position, scale(normalize(offset), speed))
    }
}
