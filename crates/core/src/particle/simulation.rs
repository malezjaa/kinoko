//! Runs a particle system, and the child systems hanging off it.

use std::collections::HashMap;

use super::math::{Rng, Vec3, add, hashed, mul, scale, sub};
use super::operator::Env;
use super::{Animation, Definition, Link, Overrides, POINTS, STEP};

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
    pub(super) initial: Look,
    /// Its identity, and where operators' per-particle random values come from.
    pub(super) seed: u64,
    /// The parent particle it moves with (a `Link::Follow` child's), and where that parent was
    /// last frame.
    parent: Option<(u64, Vec3)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Look {
    pub(super) size: f32,
    pub(super) color: Vec3,
    pub(super) alpha: f32,
}

impl Particle {
    /// How far through its life it is, 0 to 1.
    pub fn life(&self) -> f32 {
        (self.age / self.lifetime).min(1.)
    }
}

/// What a parent's frame passes on to its children.
#[derive(Default)]
struct Events {
    /// Particles born this frame: identity and position.
    born: Vec<(u64, Vec3)>,
    /// Where particles died this frame.
    died: Vec<Vec3>,
    /// Every live particle, and the same as a lookup; filled only for `Link::Follow` children.
    alive: Vec<(u64, Vec3)>,
    by_id: HashMap<u64, Vec3>,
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
    /// How it hangs off its parent, and the chance a parent particle gets its particles.
    link: Link,
    probability: f32,
    children: Vec<Simulation>,
    /// This frame's events, kept between frames to save allocating.
    events: Events,
}

impl Simulation {
    /// A system that hasn't run yet: [`adopt`](Self::adopt) its children, then
    /// [`start`](Self::start) it. `max` is its share of the scene's budget, see
    /// [`budget`](super::budget).
    pub fn new(def: Definition, overrides: Overrides, max: usize, seed: u64) -> Self {
        // shortcut: pointer-following control points stay put (and operators on them idle)
        // until the daemon tracks the pointer.
        let points = std::array::from_fn(|i| {
            let p = def.points[i];
            (!p.follows_pointer).then(|| overrides.points[i].unwrap_or(p.offset))
        });
        Self {
            owed: vec![0.; def.emitters.len()],
            max,
            points,
            particles: Vec::with_capacity(max),
            rng: Rng(seed),
            time: 0.,
            def,
            overrides,
            link: Link::Static,
            probability: 1.,
            children: Vec::new(),
            events: Events::default(),
        }
    }

    /// Hangs `child` off this system; it runs when this one does.
    pub fn adopt(&mut self, mut child: Simulation, link: Link, probability: f32) {
        child.link = link;
        child.probability = probability;
        self.children.push(child);
    }

    /// Runs the prewarm (`starttime`, in scene seconds), children included.
    pub fn start(&mut self) {
        self.advance(self.def.prewarm);
    }

    /// Most particles alive at once.
    pub fn capacity(&self) -> usize {
        self.max
    }

    pub fn particles(&self) -> &[Particle] {
        &self.particles
    }

    /// This system, then its children's trees, depth first.
    pub fn tree(&self) -> Box<dyn Iterator<Item = &Simulation> + '_> {
        Box::new(std::iter::once(self).chain(self.children.iter().flat_map(|c| c.tree())))
    }

    /// Advances by `dt` seconds of the scene's time, in steps no longer than a 30 fps frame of
    /// the system's own clock. Children step with their parent.
    pub fn advance(&mut self, dt: f32) {
        let mut dt = dt * self.overrides.rate.max(0.);
        while dt > 0. {
            self.step(dt.min(STEP), None);
            dt -= STEP;
        }
    }

    /// `parent` holds the parent's events for this frame, for a child that isn't static.
    fn step(&mut self, dt: f32, parent: Option<&Events>) {
        let first = self.time == 0.;
        self.time += dt;
        let record = !self.children.is_empty();
        self.events.born.clear();
        self.events.died.clear();
        let died = &mut self.events.died;
        self.particles.retain_mut(|p| {
            p.age += dt;
            let alive = p.age < p.lifetime;
            if !alive && record {
                died.push(p.position);
            }
            alive
        });
        match (self.link, parent) {
            (Link::Static, _) | (_, None) => self.emit(dt, first),
            (link, Some(events)) => self.emit_on(link, events, dt),
        }
        self.operate(dt, parent);
        if record {
            self.step_children(dt);
        }
    }

    /// Emits from the system's own emitters.
    fn emit(&mut self, dt: f32, first: bool) {
        for i in 0..self.def.emitters.len() {
            let e = &self.def.emitters[i];
            let mut count = 0;
            if first {
                count += e.burst as usize;
            }
            if e.duration == 0. || self.time <= e.duration {
                self.owed[i] += e.rate * dt;
                count += self.owed[i] as usize;
                self.owed[i] = self.owed[i].fract();
            }
            // An emitter on a pointer-following point emits where that point starts.
            let centre = self.points[e.point].unwrap_or(self.def.points[e.point].offset);
            for _ in 0..count {
                self.spawn(i, centre, None);
            }
        }
    }

    /// Emits from the parent's particles instead: around each one (following it), where they
    /// are born, or where they die.
    fn emit_on(&mut self, link: Link, events: &Events, dt: f32) {
        let chosen = |id: u64, p: f32| hashed(id, usize::MAX - 1, 0) < p;
        for i in 0..self.def.emitters.len() {
            let e = &self.def.emitters[i];
            let burst = e.burst as usize;
            match link {
                Link::Static => unreachable!("static children emit on their own"),
                Link::Follow => {
                    for &(id, at) in &events.born {
                        if chosen(id, self.probability) {
                            for _ in 0..burst {
                                self.spawn(i, at, Some((id, at)));
                            }
                        }
                    }
                    if events.alive.is_empty() {
                        continue;
                    }
                    // Each parent particle carries the emitter, at its rate.
                    let rate = self.def.emitters[i].rate;
                    self.owed[i] += rate * dt * events.alive.len() as f32 * self.probability;
                    for _ in 0..self.owed[i] as usize {
                        let (id, at) = events.alive[self.rng.next() as usize % events.alive.len()];
                        self.spawn(i, at, Some((id, at)));
                    }
                    self.owed[i] = self.owed[i].fract();
                }
                Link::Spawn => {
                    for &(id, at) in &events.born {
                        if chosen(id, self.probability) {
                            for _ in 0..burst.max(1) {
                                self.spawn(i, at, None);
                            }
                        }
                    }
                }
                Link::Death => {
                    for &at in &events.died {
                        for _ in 0..burst.max(1) {
                            self.spawn(i, at, None);
                        }
                    }
                }
            }
        }
    }

    /// Runs the operators, then moves `Link::Follow` particles with their parents.
    fn operate(&mut self, dt: f32, parent: Option<&Events>) {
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
            if let (Some((id, was)), Some(events)) = (p.parent, parent) {
                // A particle whose parent died carries on from where it is.
                p.parent = events.by_id.get(&id).map(|&now| {
                    p.position = add(p.position, sub(now, was));
                    (id, now)
                });
            }
        }
    }

    fn step_children(&mut self, dt: f32) {
        let events = &mut self.events;
        events.alive.clear();
        events.by_id.clear();
        if self.children.iter().any(|c| c.link == Link::Follow) {
            events
                .alive
                .extend(self.particles.iter().map(|p| (p.seed, p.position)));
            events.by_id.extend(events.alive.iter().copied());
        }
        for child in &mut self.children {
            let parent = (child.link != Link::Static).then_some(&self.events);
            child.step(dt, parent);
        }
    }

    /// Adds a particle from emitter `emitter` around `centre`, if there's room. Its birth is
    /// recorded for children.
    fn spawn(&mut self, emitter: usize, centre: Vec3, parent: Option<(u64, Vec3)>) {
        if self.particles.len() >= self.max {
            return;
        }
        let (position, velocity) = self.def.emitters[emitter].spawn(centre, &mut self.rng);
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
            parent,
        };
        for init in &self.def.initializers {
            init.apply(&mut p, &mut self.rng, self.time);
        }
        p.velocity = scale(p.velocity, self.overrides.speed);
        p.lifetime = (p.lifetime * self.overrides.lifetime).max(1e-3);
        if !self.children.is_empty() {
            self.events.born.push((p.seed, p.position));
        }
        self.particles.push(p);
    }
}
