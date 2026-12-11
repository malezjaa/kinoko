//! Draws particle systems. Each frame the core simulation's particles become quads in one vertex
//! buffer, drawn with one indexed call; the quads' corners come out of WE's `genericparticle`
//! vertex shader.

use glow::HasContext;
use kinoko_core::particle::{Renderer, Simulation};
use kinoko_core::scene::{Blend, Particles};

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

/// A particle system and its children: one simulation tree, and one [`Node`] per system in it,
/// in the tree's order.
pub(super) struct System {
    sim: Simulation,
    nodes: Vec<Node>,
    /// The scene node that places it.
    pub(super) node: usize,
    /// Hidden by a script: it keeps running, undrawn.
    pub(super) hidden: bool,
}

/// What drawing one system of the tree takes.
struct Node {
    step: Step,
    blend: Blend,
    /// Moves each quad by this many seconds of its velocity: rope trails hang behind.
    lag: f32,
    /// Rope trails pass velocity over size, so the shader's trail doesn't grow with size.
    rope: bool,
    /// System space to scene space, through the perspective camera for perspective systems.
    model: [f32; 16],
    /// Scales system z.
    depth: f32,
    /// The perspective camera, for perspective systems.
    eye: Option<[f32; 3]>,
    vertices: glow::Buffer,
    /// Two triangles per particle, for as many as the system can hold; never changes.
    indices: glow::Buffer,
    /// This frame's vertices, kept to save allocating each frame.
    scratch: Vec<f32>,
}

impl System {
    /// Builds the tree and runs its prewarm. `steps` holds each system's compiled material, in
    /// the tree's order (a system, then its children's trees); a child whose material didn't
    /// compile is left out. The GL context must be current.
    pub(super) unsafe fn new(
        gl: &glow::Context,
        root: Particles,
        steps: Vec<Option<Step>>,
        seed: u64,
    ) -> Result<Self> {
        let node = root.node;
        let mut nodes = Vec::new();
        let mut steps = steps.into_iter();
        let mut sim = unsafe { grow(gl, root, &mut steps, seed, &mut nodes)? }
            .ok_or("its material didn't compile")?;
        sim.start();
        Ok(Self {
            sim,
            nodes,
            node,
            hidden: false,
        })
    }

    /// Moves the systems to `transform` (system space to scene space, as [`Particles`] has it).
    pub(super) fn place(&mut self, transform: [f32; 6]) {
        for node in &mut self.nodes {
            node.model = model(transform, node.depth, node.eye);
        }
    }

    /// True when some system in it draws over a copy of the frame (refracts).
    pub(super) fn reads_frame(&self) -> bool {
        self.nodes.iter().any(|n| n.step.frame.is_some())
    }

    pub(super) fn advance(&mut self, dt: f32) {
        self.sim.advance(dt);
    }

    pub(super) unsafe fn draw(&mut self, f: &Frame) {
        if self.hidden {
            return;
        }
        for (node, sim) in self.nodes.iter_mut().zip(self.sim.tree()) {
            unsafe { node.draw(f, sim) };
        }
    }

    pub(super) unsafe fn delete(&self, gl: &glow::Context) {
        for node in &self.nodes {
            unsafe {
                gl.delete_buffer(node.vertices);
                gl.delete_buffer(node.indices);
            }
        }
    }
}

/// Builds `system`'s simulation and node, then its children's, taking materials from `steps`
/// in the same order. `None` when its material is missing; its children's steps are used up
/// either way, to keep the order.
unsafe fn grow(
    gl: &glow::Context,
    system: Particles,
    steps: &mut impl Iterator<Item = Option<Step>>,
    seed: u64,
    nodes: &mut Vec<Node>,
) -> Result<Option<Simulation>> {
    let Some(step) = steps.next().flatten() else {
        for child in system.children {
            unsafe { grow(gl, child.system, steps, seed, &mut Vec::new())? };
        }
        return Ok(None);
    };
    nodes.push(unsafe { Node::new(gl, &system, step)? });
    let mut sim = Simulation::new(system.definition, system.overrides, system.max, seed);
    for (i, child) in system.children.into_iter().enumerate() {
        let child_seed = seed ^ (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        if let Some(c) = unsafe { grow(gl, child.system, steps, child_seed, nodes)? } {
            sim.adopt(c, child.link, child.probability);
        }
    }
    Ok(Some(sim))
}

impl Node {
    unsafe fn new(gl: &glow::Context, system: &Particles, step: Step) -> Result<Self> {
        let (lag, rope) = match system.definition.renderer {
            Renderer::RopeTrail { length } => (-length / 2., true),
            _ => (0., false),
        };
        let quads = system.max as u32;
        let indices: Vec<u8> = (0..quads)
            .flat_map(|q| [0, 1, 2, 2, 1, 3].map(|k| q * 4 + k))
            .flat_map(u32::to_ne_bytes)
            .collect();
        unsafe {
            let index_buffer = gl.create_buffer()?;
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(index_buffer));
            gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, &indices, glow::STATIC_DRAW);
            Ok(Self {
                scratch: Vec::with_capacity(system.max * 4 * FLOATS),
                step,
                blend: system.blend,
                lag,
                rope,
                model: model(system.transform, system.depth, system.eye),
                depth: system.depth,
                eye: system.eye,
                vertices: gl.create_buffer()?,
                indices: index_buffer,
            })
        }
    }

    unsafe fn draw(&mut self, f: &Frame, sim: &Simulation) {
        let particles = sim.particles();
        // Without the frame behind them refracting particles would tint garbage.
        let reads = self.step.frame.is_some();
        if particles.is_empty() || (reads && f.copy.is_none()) {
            return;
        }
        self.scratch.clear();
        for p in particles {
            let [x, y, z] = std::array::from_fn(|i| p.position[i] + p.velocity[i] * self.lag);
            let [r, g, b] = p.color;
            let [rx, ry, rz] = p.rotation;
            let stretch = match self.rope {
                true => 1. / p.size.max(1e-3),
                false => 1.,
            };
            let [vx, vy, vz] = p.velocity.map(|v| v * stretch);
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
            if reads {
                f.copy_frame(f.everywhere());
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
}

/// System space to scene space: the 2D transform, z scaled by `depth`, then for perspective
/// systems the camera at `eye`.
fn model([a, b, c, d, e, f]: [f32; 6], depth: f32, eye: Option<[f32; 3]>) -> [f32; 16] {
    #[rustfmt::skip]
    let flat = [
        a, b, 0., 0.,
        c, d, 0., 0.,
        0., 0., depth, 0.,
        e, f, 0., 1.,
    ];
    match eye {
        Some(eye) => mul(&perspective(eye), &flat),
        None => flat,
    }
}

/// Projects scene space through a camera at `eye` looking down -z: a point at depth z moves
/// toward the eye's x and y by z / (eye z - z) of its offset, so the z = 0 plane stays put and
/// far particles look smaller and slower. Points behind the camera get w < 0 and are clipped.
fn perspective([x, y, distance]: [f32; 3]) -> [f32; 16] {
    #[rustfmt::skip]
    let m = [
        1., 0., 0., 0.,
        0., 1., 0., 0.,
        -x / distance, -y / distance, 0., -1. / distance,
        0., 0., 0., 1.,
    ];
    m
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

    #[test]
    fn perspective_shrinks_toward_the_centre() {
        let m = perspective([100., 50., 1000.]);
        let project = |[x, y, z]: [f32; 3]| {
            let p: [f32; 4] =
                std::array::from_fn(|r| m[r] * x + m[4 + r] * y + m[8 + r] * z + m[12 + r]);
            [p[0] / p[3], p[1] / p[3], p[3]]
        };
        // At z = 0 nothing moves; 1000 units back, offsets from the centre halve.
        assert_eq!(project([30., 70., 0.]), [30., 70., 1.]);
        assert_eq!(project([300., 50., -1000.]), [200., 50., 2.]);
        // Behind the camera, w is negative.
        assert!(project([0., 0., 1500.])[2] < 0.);
    }
}
