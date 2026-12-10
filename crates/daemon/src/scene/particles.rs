//! Draws particle systems. Each frame the core simulation's particles become quads in one vertex
//! buffer, drawn with one indexed call; the quads' corners come out of WE's `genericparticle`
//! vertex shader.

use glow::HasContext;
use kinoko_core::particle::{Renderer, Simulation};
use kinoko_core::scene::{Blend, Particles, REFRACT_UNIT};

use super::{Frame, Step, blend_func, bytes, layout};
use crate::Result;

/// The vertex attributes `genericparticle` reads, at locations 0, 1, ..., and their floats:
/// the particle's centre; corner uv, z rotation and size; colour; x and y rotation; velocity
/// and its place in its sprite sheet.
pub(super) const ATTRIBUTES: [(&str, i32); 5] = [
    ("a_Position", 3),
    ("a_TexCoordVec4", 4),
    ("a_Color", 4),
    ("a_TexCoordC2", 2),
    ("a_TexCoordVec4C1", 4),
];
const FLOATS: usize = 17;
const CORNERS: [[f32; 2]; 4] = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]];

pub(super) struct System {
    sim: Simulation,
    step: Step,
    blend: Blend,
    refract: bool,
    /// Moves each quad by this many seconds of its velocity: rope trails hang behind.
    lag: f32,
    /// System space to scene space.
    model: [f32; 16],
    vertices: glow::Buffer,
    /// Two triangles per particle, for as many as the system can hold; never changes.
    indices: glow::Buffer,
    /// This frame's vertices, kept to save allocating each frame.
    scratch: Vec<f32>,
}

impl System {
    /// Runs the system's prewarm and sets up its buffers. The GL context must be current.
    pub(super) unsafe fn new(
        gl: &glow::Context,
        system: Particles,
        step: Step,
        seed: u64,
    ) -> Result<Self> {
        let lag = match system.definition.renderer {
            Renderer::RopeTrail { length } => -length / 2.,
            _ => 0.,
        };
        let sim = Simulation::new(system.definition, system.overrides, system.max, seed);
        let quads = sim.capacity() as u32;
        let indices: Vec<u8> = (0..quads)
            .flat_map(|q| [0, 1, 2, 2, 1, 3].map(|k| q * 4 + k))
            .flat_map(u32::to_ne_bytes)
            .collect();
        let [a, b, c, d, e, f] = system.transform;
        unsafe {
            let index_buffer = gl.create_buffer()?;
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(index_buffer));
            gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, &indices, glow::STATIC_DRAW);
            Ok(Self {
                scratch: Vec::with_capacity(sim.capacity() * 4 * FLOATS),
                sim,
                step,
                blend: system.blend,
                refract: system.refract,
                lag,
                #[rustfmt::skip]
                model: [
                    a, b, 0., 0.,
                    c, d, 0., 0.,
                    0., 0., 1., 0.,
                    e, f, 0., 1.,
                ],
                vertices: gl.create_buffer()?,
                indices: index_buffer,
            })
        }
    }

    /// True when it draws over a copy of the frame.
    pub(super) fn refracts(&self) -> bool {
        self.refract
    }

    pub(super) fn advance(&mut self, dt: f32) {
        self.sim.advance(dt);
    }

    pub(super) unsafe fn draw(&mut self, f: &Frame) {
        let particles = self.sim.particles();
        // Without the frame behind them refracting particles would tint garbage.
        if particles.is_empty() || (self.refract && f.copy.is_none()) {
            return;
        }
        self.scratch.clear();
        for p in particles {
            let [x, y, z] = std::array::from_fn(|i| p.position[i] + p.velocity[i] * self.lag);
            let [r, g, b] = p.color;
            let [rx, ry, rz] = p.rotation;
            let [vx, vy, vz] = p.velocity;
            for [u, v] in CORNERS {
                self.scratch.extend_from_slice(&[
                    x, y, z, u, v, rz, p.size, r, g, b, p.alpha, rx, ry, vx, vy, vz, p.frame,
                ]);
            }
        }
        let gl = f.gl;
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vertices));
            // A fresh store each frame, so the driver never waits on the last frame's draw.
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&self.scratch), glow::STREAM_DRAW);
            layout(gl, &ATTRIBUTES.map(|(_, n)| n));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.indices));
            let p = f.program(&self.step);
            f.screen();
            if self.refract {
                f.copy_frame(REFRACT_UNIT);
            }
            let mode = blend_func(gl, self.blend);
            f.uniforms(p, &self.step, &mul(&f.mvp, &self.model), mode);
            gl.draw_elements(
                glow::TRIANGLES,
                particles.len() as i32 * 6,
                glow::UNSIGNED_INT,
                0,
            );
        }
    }

    pub(super) unsafe fn delete(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_buffer(self.vertices);
            gl.delete_buffer(self.indices);
        }
    }
}

/// `a` after `b`, both column-major 4x4.
fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    std::array::from_fn(|i| {
        let (col, row) = (i / 4, i % 4);
        (0..4).map(|k| a[k * 4 + row] * b[col * 4 + k]).sum()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_order() {
        // A translation by (5, 0) after a doubling sends x = 1 to 7.
        #[rustfmt::skip]
        let double = [2., 0., 0., 0., 0., 2., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];
        #[rustfmt::skip]
        let shift = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 5., 0., 0., 1.];
        let m = mul(&shift, &double);
        assert_eq!(m[0] * 1. + m[12], 7.);
    }
}
