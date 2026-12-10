//! Small vector maths, randomness and JSON numbers for the particle simulation.

use std::f32::consts::TAU;

use serde_json::Value;

pub type Vec3 = [f32; 3];

pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] + b[i])
}

pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}

pub fn mul(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] * b[i])
}

pub fn scale(a: Vec3, s: f32) -> Vec3 {
    a.map(|v| v * s)
}

pub fn lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

pub fn length(a: Vec3) -> f32 {
    a.iter().map(|v| v * v).sum::<f32>().sqrt()
}

pub fn normalize(a: Vec3) -> Vec3 {
    let len = length(a);
    if len > 0. { scale(a, 1. / len) } else { a }
}

pub fn cross([ax, ay, az]: Vec3, [bx, by, bz]: Vec3) -> Vec3 {
    [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx]
}

/// splitmix64's mixing step: a good hash of one number.
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The top 24 bits as a number in [0, 1).
fn unit(z: u64) -> f32 {
    (z >> 40) as f32 / (1u64 << 24) as f32
}

/// splitmix64: tiny, fast, and plenty random for particles.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mix(self.0)
    }

    /// In [0, 1).
    pub fn unit(&mut self) -> f32 {
        unit(self.next())
    }

    pub fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.unit()
    }

    /// Each component on its own between `a` and `b`.
    pub fn between(&mut self, a: Vec3, b: Vec3) -> Vec3 {
        std::array::from_fn(|i| self.range(a[i], b[i]))
    }

    /// A uniformly random unit vector.
    pub fn direction(&mut self) -> Vec3 {
        let z = self.range(-1., 1.);
        let angle = self.range(0., TAU);
        let r = (1. - z * z).sqrt();
        [r * angle.cos(), r * angle.sin(), z]
    }
}

/// A fixed random number in [0, 1) for a particle (`seed`), an operator and a slot: operators
/// draw per-particle values from it instead of storing them.
pub fn hashed(seed: u64, operator: usize, slot: u32) -> f32 {
    unit(mix(seed ^ mix(((operator as u64) << 32) | slot as u64)))
}

/// Smooth value noise in [-1, 1], varying over about one unit.
pub fn noise(p: Vec3) -> f32 {
    let cell = p.map(f32::floor);
    let [fx, fy, fz] = sub(p, cell).map(|t| t * t * (3. - 2. * t));
    let [x, y, z] = cell.map(|v| v as i32);
    let corner = |dx: i32, dy: i32, dz: i32| {
        let key = [x + dx, y + dy, z + dz].map(|v| v as u32 as u64);
        unit(mix(key[0] ^ mix(key[1] ^ mix(key[2])))) * 2. - 1.
    };
    let along_x = |dy, dz| {
        let a = corner(0, dy, dz);
        a + (corner(1, dy, dz) - a) * fx
    };
    let along_y = |dz| {
        let a = along_x(0, dz);
        a + (along_x(1, dz) - a) * fy
    };
    let a = along_y(0);
    a + (along_y(1) - a) * fz
}

/// Three unrelated noise fields, as a vector.
pub fn noise3(p: Vec3) -> Vec3 {
    [
        noise(p),
        noise(add(p, [31.4, 0., 0.])),
        noise(add(p, [0., 47.2, 0.])),
    ]
}

/// A number, or the first of space-separated numbers.
pub fn num(v: &Value, default: f32) -> f32 {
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
pub fn vec3(v: &Value, default: Vec3) -> Vec3 {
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

/// Two numbers from `{key}min` and `{key}max`.
pub fn range(v: &Value, key: &str, [min, max]: [f32; 2]) -> [f32; 2] {
    [
        num(&v[format!("{key}min")], min),
        num(&v[format!("{key}max")], max),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_and_vectors() {
        assert_eq!(vec3(&json!("5"), [0.; 3]), [5.; 3]);
        assert_eq!(vec3(&json!("1 2"), [0., 0., 9.]), [1., 2., 9.]);
        assert_eq!(vec3(&json!(3), [0.; 3]), [3.; 3]);
        assert_eq!(num(&json!("7 8"), 0.), 7.);
        assert_eq!(range(&json!({"speedmax": 4}), "speed", [1., 2.]), [1., 4.]);
    }

    #[test]
    fn noise_is_smooth_and_bounded() {
        let mut rng = Rng(7);
        for _ in 0..1000 {
            let p = rng.between([-50.; 3], [50.; 3]);
            let n = noise(p);
            assert!((-1. ..=1.).contains(&n));
            // A hundredth of a cell away, the value barely moves.
            assert!((noise(add(p, [0.01, 0., 0.])) - n).abs() < 0.05);
        }
        assert_ne!(noise([0.5; 3]), noise([3.5, 0.5, 0.5]));
    }
}
