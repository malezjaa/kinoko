//! Wayland side: one background layer surface per output that has a wallpaper.

use std::collections::HashSet;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::Duration;

use kinoko_core::{Config, Kind, Wallpaper, state};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputInfo, OutputState},
    reexports::{
        calloop::{
            LoopHandle,
            ping::Ping,
            timer::{TimeoutAction, Timer},
        },
        client::{
            Connection, Proxy, QueueHandle,
            globals::GlobalList,
            protocol::{
                wl_output::{Transform, WlOutput},
                wl_surface::WlSurface,
            },
        },
        protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
};

use crate::Result;
use crate::gl::{Egl, Target};
use crate::player::{Renderer, Settings};

/// Animated scenes redraw at most this often.
const FRAME: Duration = Duration::from_millis(1000 / 30);

/// What an output should be showing.
#[derive(Clone)]
struct Job {
    file: PathBuf,
    kind: Kind,
    settings: Settings,
}

struct Surface {
    output: WlOutput,
    layer: LayerSurface,
    viewport: Option<WpViewport>,
    /// Created on the first configure.
    target: Option<Target>,
    /// Buffer size in physical pixels.
    size: (i32, i32),
    job: Job,
    player: Option<Renderer>,
    frame_pending: bool,
    dirty: bool,
}

impl Surface {
    /// Creates, updates or replaces the player to match the job. Needs a configured target.
    fn sync_player(&mut self, wl_display: *mut c_void, wake: &Ping) {
        let Some(target) = &self.target else { return };
        if let Err(e) = target.make_current() {
            eprintln!("make_current: {e}");
            return;
        }
        let result = match &mut self.player {
            Some(p) if p.file() == self.job.file => p.update(self.job.settings.clone()),
            _ => {
                self.player = None;
                Renderer::new(
                    self.job.kind,
                    &self.job.file,
                    self.job.settings.clone(),
                    wl_display,
                    wake.clone(),
                )
                .map(|p| self.player = Some(p))
            }
        };
        if let Err(e) = result {
            eprintln!("{}: {e}", self.job.file.display());
        }
    }

    fn draw(&mut self, qh: &QueueHandle<App>) {
        if self.frame_pending {
            self.dirty = true;
            return;
        }
        let (Some(target), Some(player)) = (&self.target, &mut self.player) else {
            return;
        };
        self.dirty = false;
        let (w, h) = self.size;
        let rendered = target.make_current().and_then(|()| player.render(w, h));
        if let Err(e) = rendered {
            eprintln!("render: {e}");
            return;
        }
        let surface = self.layer.wl_surface();
        surface.frame(qh, FrameCallbackData(surface.clone()));
        match target.swap() {
            Ok(()) => self.frame_pending = true,
            Err(e) => eprintln!("swap: {e}"),
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // The mpv render context must be freed with its GL context current.
        if let Some(target) = &self.target {
            let _ = target.make_current();
        }
        self.player = None;
        self.target = None;
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
    }
}

pub struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    viewporter: Option<WpViewporter>,
    /// Created with the first surface: loading the GL driver costs tens of MB an idle daemon doesn't need.
    egl: Option<Egl>,
    wl_display: *mut c_void,
    qh: QueueHandle<App>,
    wake: Ping,
    handle: LoopHandle<'static, App>,
    /// True while the frame timer for animated scenes is armed.
    ticking: bool,
    config: Config,
    surfaces: Vec<Surface>,
}

impl App {
    pub fn new(
        conn: &Connection,
        globals: &GlobalList,
        qh: QueueHandle<App>,
        wake: Ping,
        handle: LoopHandle<'static, App>,
    ) -> Result<Self> {
        Ok(Self {
            registry: RegistryState::new(globals),
            outputs: OutputState::new(globals, &qh),
            compositor: CompositorState::bind(globals, &qh)?,
            layer_shell: LayerShell::bind(globals, &qh)?,
            viewporter: globals.bind(&qh, 1..=1, NoEvents).ok(),
            egl: None,
            wl_display: conn.backend().display_ptr() as *mut c_void,
            qh,
            wake,
            handle,
            ticking: false,
            config: load_config().unwrap_or_default(),
            surfaces: Vec::new(),
        })
    }

    pub fn reload_config(&mut self) {
        if let Some(config) = load_config() {
            self.config = config;
            self.reconcile();
        }
    }

    /// mpv signalled that some player may have a new frame.
    pub fn on_mpv_wake(&mut self) {
        let qh = self.qh.clone();
        for s in &mut self.surfaces {
            if s.player.as_ref().is_some_and(Renderer::wants_frame) {
                s.draw(&qh);
            }
        }
    }

    /// Arms the frame timer if some surface shows an animated scene. It disarms itself once none do.
    fn start_ticking(&mut self) {
        let animated = self
            .surfaces
            .iter()
            .any(|s| s.player.as_ref().is_some_and(Renderer::animated));
        if self.ticking || !animated {
            return;
        }
        let timer = self
            .handle
            .insert_source(Timer::from_duration(FRAME), |_, _, app| {
                let qh = app.qh.clone();
                let mut any = false;
                for s in &mut app.surfaces {
                    if s.player.as_ref().is_some_and(Renderer::animated) {
                        any = true;
                        s.draw(&qh);
                    }
                }
                app.ticking = any;
                match any {
                    true => TimeoutAction::ToDuration(FRAME),
                    false => TimeoutAction::Drop,
                }
            });
        match timer {
            Ok(_) => self.ticking = true,
            Err(e) => eprintln!("frame timer: {e}"),
        }
    }

    fn output_name(info: &OutputInfo) -> String {
        info.name
            .clone()
            .unwrap_or_else(|| format!("output-{}", info.id))
    }

    /// Brings surfaces and players in line with the config and the current outputs.
    fn reconcile(&mut self) {
        let mut jobs = Vec::new();
        let mut with_audio = HashSet::new();
        if self.config.enabled {
            for output in self.outputs.outputs() {
                let Some(info) = self.outputs.info(&output) else {
                    continue;
                };
                let Some(path) = self.config.assignment(&Self::output_name(&info)) else {
                    continue;
                };
                let Some(file) = Wallpaper::load(path)
                    .filter(Wallpaper::is_supported)
                    .and_then(|w| {
                        let playback = self.config.playback(&w.id);
                        w.file.map(|f| (f, w.kind, playback))
                    })
                else {
                    eprintln!("{}: missing or unsupported wallpaper", path.display());
                    continue;
                };
                let (file, kind, playback) = file;
                // Only one output plays a given file's audio.
                let audio = !playback.muted && with_audio.insert(file.clone());
                let settings = Settings {
                    playback,
                    audio,
                    paused: self.config.paused,
                };
                jobs.push((
                    output,
                    Job {
                        file,
                        kind,
                        settings,
                    },
                ));
            }
        }

        self.surfaces
            .retain(|s| jobs.iter().any(|(o, _)| *o == s.output));
        for (output, job) in jobs {
            if let Some(s) = self.surfaces.iter_mut().find(|s| s.output == output) {
                s.job = job;
                s.sync_player(self.wl_display, &self.wake);
                s.draw(&self.qh);
            } else {
                self.surfaces.push(self.create_surface(output, job));
            }
        }
        self.start_ticking();
        self.publish_state();
    }

    fn create_surface(&self, output: WlOutput, job: Job) -> Surface {
        let wl_surface = self.compositor.create_surface(&self.qh);
        // Plasma's desktop window shares KWin's background layer and rises over us when clicked;
        // the bottom layer keeps us above it (and below every window), at the cost of its icons.
        let kde =
            std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == "KDE"));
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            wl_surface,
            if kde {
                Layer::Bottom
            } else {
                Layer::Background
            },
            Some("kinoko"),
            Some(&output),
        );
        layer.set_anchor(Anchor::all());
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        // Empty input region: clicks fall through to the desktop.
        if let Ok(region) = Region::new(&self.compositor) {
            layer
                .wl_surface()
                .set_input_region(Some(region.wl_region()));
        }
        let viewport = self
            .viewporter
            .as_ref()
            .map(|v| v.get_viewport(layer.wl_surface(), &self.qh, NoEvents));
        layer.commit();
        Surface {
            output,
            layer,
            viewport,
            target: None,
            size: (0, 0),
            job,
            player: None,
            frame_pending: false,
            dirty: true,
        }
    }

    fn publish_state(&self) {
        let outputs = self
            .outputs
            .outputs()
            .filter_map(|o| self.outputs.info(&o))
            .map(|info| {
                let (width, height) = info.logical_size.unwrap_or_default();
                state::Output {
                    name: Self::output_name(&info),
                    description: info.description.clone().unwrap_or_default(),
                    width,
                    height,
                }
            })
            .collect();
        if let Err(e) = (state::State { outputs }).save() {
            eprintln!("writing state: {e}");
        }
    }
}

fn load_config() -> Option<Config> {
    Config::load()
        .inspect_err(|e| eprintln!("config: {e}"))
        .ok()
}

/// Physical pixel size of an output's current mode, in surface orientation.
fn physical_size(info: &OutputInfo) -> Option<(i32, i32)> {
    let (w, h) = info.modes.iter().find(|m| m.current)?.dimensions;
    let rotated = matches!(
        info.transform,
        Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270
    );
    Some(if rotated { (h, w) } else { (w, h) })
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.surfaces.retain(|s| &s.layer != layer);
    }

    fn configure(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let Some(s) = self.surfaces.iter_mut().find(|s| &s.layer == layer) else {
            return;
        };
        let info = self.outputs.info(&s.output);
        let logical = match configure.new_size {
            (0, _) | (_, 0) => info.as_ref().and_then(|i| i.logical_size).unwrap_or((1, 1)),
            (w, h) => (w as i32, h as i32),
        };
        let size = match (&s.viewport, info.as_ref().and_then(physical_size)) {
            // Viewporter maps the native-resolution buffer onto the logical size (fractional scaling).
            (Some(vp), Some(physical)) => {
                vp.set_destination(logical.0, logical.1);
                physical
            }
            _ => {
                let scale = info.map_or(1, |i| i.scale_factor.max(1));
                s.layer.wl_surface().set_buffer_scale(scale);
                (logical.0 * scale, logical.1 * scale)
            }
        };

        if self.egl.is_none() {
            match Egl::new(conn) {
                Ok(egl) => self.egl = Some(egl),
                Err(e) => return eprintln!("EGL: {e}"),
            }
        }
        let egl = self.egl.as_ref().expect("initialized above");
        match &s.target {
            Some(t) if s.size != size => t.resize(size.0, size.1),
            Some(_) => {}
            None => match egl.create_target(s.layer.wl_surface(), size.0, size.1) {
                Ok(t) => {
                    s.target = Some(t);
                    s.size = size;
                    s.sync_player(self.wl_display, &self.wake);
                }
                Err(e) => {
                    eprintln!("EGL surface: {e}");
                    return;
                }
            },
        }
        s.size = size;
        s.draw(qh);
        self.start_ticking();
    }
}

impl CompositorHandler for App {
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &WlSurface, _: u32) {
        if let Some(s) = self
            .surfaces
            .iter_mut()
            .find(|s| s.layer.wl_surface() == surface)
        {
            s.frame_pending = false;
            if s.dirty {
                s.draw(qh);
            }
        }
    }

    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: Transform,
    ) {
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        self.reconcile();
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        self.reconcile();
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.surfaces.retain(|s| s.output != output);
        self.publish_state();
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_registry!(App);
delegate_dispatch2!(App);

/// User data for protocol objects that send no events (viewporter).
struct NoEvents;

impl<I: Proxy> Dispatch2<I, App> for NoEvents {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}
