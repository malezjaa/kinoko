//! libmpv instance rendering into the current GL context.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use kinoko_core::{Kind, Playback, Scaling};
use libmpv2::Mpv;
use libmpv2::render::{
    OpenGLInitParams, RenderContext, RenderParam, RenderParamApiType, mpv_render_update,
};
use smithay_client_toolkit::reexports::calloop::ping::Ping;

use crate::scene::ScenePlayer;
use crate::{Result, gl};

/// What a player should currently do. Compared to skip redundant mpv calls.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub playback: Playback,
    pub audio: bool,
    pub paused: bool,
}

pub struct Player {
    // Field order matters: the render context must drop before the mpv core.
    render: RenderContext<'static>,
    mpv: Mpv,
    file: PathBuf,
    settings: Settings,
}

impl Player {
    /// Creates a player. The target's GL context must be current. The Wayland display lets mpv
    /// hand decoded frames to GL without copies; `wake` is pinged when a frame is ready, or
    /// the owner polls [`Self::wants_frame`].
    pub fn new(
        file: &Path,
        settings: Settings,
        wl_display: Option<*mut c_void>,
        wake: Option<Ping>,
    ) -> Result<Self> {
        let mpv = Mpv::with_initializer(|init| {
            for (k, v) in [
                ("vo", "libmpv"),
                // Cheap scalers: a 4K source downscaled with the default linear-light
                // pipeline roughly doubles GPU power draw for no visible gain on a wallpaper.
                ("profile", "fast"),
                ("hwdec", "auto-safe"),
                ("loop-file", "inf"),
                ("image-display-duration", "inf"),
                ("ytdl", "no"),
                ("input-default-bindings", "no"),
                ("osc", "no"),
                // Don't let render() sleep until the frame's display time; frame callbacks pace us.
                ("video-timing-offset", "0"),
                ("terminal", "yes"),
            ] {
                init.set_option(k, v)?;
            }
            let level =
                std::env::var("KINOKO_MPV_MSG_LEVEL").unwrap_or_else(|_| "all=error".into());
            init.set_option("msg-level", level)?;
            Ok(())
        })
        .map_err(|e| format!("mpv init: {e}"))?;

        let mut params = vec![
            RenderParam::ApiType(RenderParamApiType::OpenGl),
            RenderParam::InitParams(OpenGLInitParams {
                get_proc_address: gl::get_proc_address,
                ctx: (),
            }),
        ];
        params.extend(wl_display.map(|d| RenderParam::WaylandDisplay(d)));
        let render = mpv
            .create_render_context(params)
            .map_err(|e| format!("mpv render context: {e}"))?;
        // SAFETY: RenderContext only holds mpv's raw render handle, and the field order above
        // guarantees it is freed before `mpv`, so extending the borrow is sound.
        let mut render: RenderContext<'static> = unsafe { std::mem::transmute(render) };
        if let Some(wake) = wake {
            render.set_update_callback(move || wake.ping());
        }

        let path = file.to_str().ok_or("non UTF-8 path")?;
        let player = Self {
            render,
            mpv,
            file: file.to_path_buf(),
            settings: settings.clone(),
        };
        player
            .set_all(&settings)
            .map_err(|e| format!("mpv settings: {e}"))?;
        player
            .mpv
            .command("loadfile", &[path, "replace"])
            .map_err(|e| format!("mpv loadfile: {e}"))?;
        Ok(player)
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn update(&mut self, settings: Settings) -> Result<()> {
        if settings != self.settings {
            self.set_all(&settings)?;
            self.settings = settings;
        }
        Ok(())
    }

    fn set_all(&self, s: &Settings) -> Result<()> {
        let p = s.playback;
        let (keepaspect, panscan, unscaled) = match p.scaling {
            Scaling::Fill => (true, 1.0, false),
            Scaling::Fit => (true, 0.0, false),
            Scaling::Stretch => (false, 0.0, false),
            Scaling::Center => (true, 0.0, true),
        };
        let m = &self.mpv;
        m.set_property("keepaspect", keepaspect)?;
        m.set_property("panscan", panscan)?;
        m.set_property("video-unscaled", unscaled)?;
        m.set_property("speed", p.speed as f64)?;
        m.set_property("volume", p.volume as i64)?;
        m.set_property("mute", p.muted)?;
        // No audio track at all saves decoding work on secondary outputs.
        m.set_property("aid", if s.audio { "auto" } else { "no" }.to_string())?;
        m.set_property("pause", s.paused)?;
        Ok(())
    }

    /// True when mpv has a new frame to draw. Call on the render thread after a wake.
    pub fn wants_frame(&self) -> bool {
        self.render
            .update()
            .is_ok_and(|f| f & mpv_render_update::Frame != 0)
    }

    /// Draws into the default framebuffer of the current GL context.
    pub fn render(&self, width: i32, height: i32) -> Result<()> {
        self.render.render::<()>(0, width, height, true)?;
        Ok(())
    }

    /// Draws into a framebuffer object, top row first, as textures are uploaded.
    pub fn render_into(&self, fbo: glow::NativeFramebuffer, width: i32, height: i32) -> Result<()> {
        self.render
            .render::<()>(fbo.0.get() as i32, width, height, false)?;
        Ok(())
    }
}

/// What draws a surface: mpv for videos and images, our own renderer for scenes.
pub enum Renderer {
    Mpv(Player),
    Scene(Box<ScenePlayer>),
}

impl Renderer {
    /// The target's GL context must be current.
    pub fn new(
        kind: Kind,
        file: &Path,
        settings: Settings,
        wl_display: *mut c_void,
        wake: Ping,
    ) -> Result<Self> {
        Ok(match kind {
            Kind::Scene => Self::Scene(Box::new(ScenePlayer::new(file, settings)?)),
            _ => Self::Mpv(Player::new(file, settings, Some(wl_display), Some(wake))?),
        })
    }

    pub fn file(&self) -> &Path {
        match self {
            Self::Mpv(p) => p.file(),
            Self::Scene(s) => s.file(),
        }
    }

    pub fn update(&mut self, settings: Settings) -> Result<()> {
        match self {
            Self::Mpv(p) => p.update(settings),
            Self::Scene(s) => {
                s.update(settings);
                Ok(())
            }
        }
    }

    /// mpv asks for new frames itself; animated scenes are drawn on the app's tick instead.
    pub fn wants_frame(&self) -> bool {
        matches!(self, Self::Mpv(p) if p.wants_frame())
    }

    /// True for a scene that changes over time and isn't paused.
    pub fn animated(&self) -> bool {
        matches!(self, Self::Scene(s) if s.animated())
    }

    pub fn render(&mut self, width: i32, height: i32) -> Result<()> {
        match self {
            Self::Mpv(p) => p.render(width, height),
            Self::Scene(s) => {
                s.render(width, height);
                Ok(())
            }
        }
    }
}
