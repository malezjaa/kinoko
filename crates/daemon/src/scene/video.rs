//! Video textures: an mpv player per video, drawing its frames into a buffer the scene's passes
//! sample like any texture.

use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use glow::HasContext;
use kinoko_core::{Scaling, paths, tex};

use super::{Buffer, Tex, buffer};
use crate::Result;
use crate::player::{Player, Settings};

pub(super) struct Video {
    player: Player,
    buffer: Buffer,
    /// A frame has been drawn into the buffer.
    ready: bool,
}

impl Video {
    /// Starts playing `video`. The GL context must be current.
    pub(super) unsafe fn new(
        gl: &glow::Context,
        video: &tex::Video,
        settings: &Settings,
    ) -> Result<Self> {
        let file = unpack(&video.mp4)?;
        let player = Player::new(&file, own(settings), None, None)?;
        let size = [video.width, video.height].map(|v| v.clamp(1, 8192) as i32);
        Ok(Self {
            player,
            buffer: unsafe { buffer(gl, size)? },
            ready: false,
        })
    }

    pub(super) fn tex(&self) -> Tex {
        self.buffer.tex
    }

    pub(super) fn ready(&self) -> bool {
        self.ready
    }

    /// Draws mpv's newest frame into the buffer, when it has one.
    pub(super) fn refresh(&mut self) -> Result<()> {
        if self.player.wants_frame() {
            let [w, h] = self.buffer.tex.size.map(|v| v as i32);
            self.player.render_into(self.buffer.fbo, w, h)?;
            self.ready = true;
        }
        Ok(())
    }

    pub(super) fn update(&mut self, settings: &Settings) -> Result<()> {
        self.player.update(own(settings))
    }

    pub(super) unsafe fn delete(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_framebuffer(self.buffer.fbo);
            gl.delete_texture(self.buffer.tex.id);
        }
    }
}

/// The scene's settings as a texture plays them: silent, filling its buffer.
fn own(settings: &Settings) -> Settings {
    let mut s = settings.clone();
    s.playback.scaling = Scaling::Stretch;
    s.audio = false;
    s
}

/// Writes the MP4 where mpv can open it, once per distinct video.
fn unpack(mp4: &[u8]) -> Result<PathBuf> {
    let mut hasher = DefaultHasher::new();
    mp4.hash(&mut hasher);
    let dir = paths::cache_dir().join("videos");
    let file = dir.join(format!("{:016x}.mp4", hasher.finish()));
    if fs::metadata(&file).is_ok_and(|m| m.len() == mp4.len() as u64) {
        return Ok(file);
    }
    fs::create_dir_all(&dir)?;
    // Written aside and renamed, so a second daemon never opens half a file.
    let partial = file.with_extension(format!("{}.part", std::process::id()));
    fs::write(&partial, mp4)?;
    fs::rename(&partial, &file)?;
    Ok(file)
}
