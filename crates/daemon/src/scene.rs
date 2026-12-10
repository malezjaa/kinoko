//! Draws a Wallpaper Engine scene's layers with GL. A still frame for now: effects come later.

use std::path::{Path, PathBuf};

use glow::HasContext;
use kinoko_core::Scaling;
use kinoko_core::scene::{Blend, Layer, Scene};

use crate::Result;
use crate::player::Settings;

const VERTEX: &str = "#version 120
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() {
    v_uv = a_uv;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}";

/// `u_mode` shapes the output for the blend function: 0 straight, 1 premultiplied (screen),
/// 2 faded to white by alpha (multiply).
const FRAGMENT: &str = "#version 120
uniform sampler2D u_tex;
uniform vec4 u_tint;
uniform int u_mode;
varying vec2 v_uv;
void main() {
    vec4 c = texture2D(u_tex, v_uv) * u_tint;
    if (u_mode == 1) c.rgb *= c.a;
    if (u_mode == 2) c.rgb = mix(vec3(1.0), c.rgb, c.a);
    gl_FragColor = c;
}";

pub struct ScenePlayer {
    gl: glow::Context,
    program: glow::Program,
    buffer: glow::Buffer,
    tint: Option<glow::UniformLocation>,
    mode: Option<glow::UniformLocation>,
    /// Each layer with its texture; solid layers have none and draw `white`.
    layers: Vec<(Layer, Option<glow::Texture>)>,
    white: glow::Texture,
    scene: Scene,
    file: PathBuf,
    settings: Settings,
}

impl ScenePlayer {
    /// Loads the scene beside `file` (its scene.json). The target's GL context must be current.
    pub fn new(file: &Path, settings: Settings) -> Result<Self> {
        let mut scene = Scene::load(file, kinoko_core::steam::assets_dir().as_deref())?;
        for skipped in &scene.skipped {
            eprintln!("{}: left out {skipped}", file.display());
        }
        // SAFETY: the caller made a GL context current; the loader only resolves symbols.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| crate::gl::get_proc_address(&(), name))
        };
        unsafe {
            let program = link(&gl)?;
            let buffer = gl.create_buffer()?;
            let white = texture(&gl, 1, 1, &[255; 4])?;
            let layers = std::mem::take(&mut scene.layers)
                .into_iter()
                .map(|mut layer| {
                    let tex = match layer.image.take() {
                        Some(img) => Some(texture(&gl, img.width, img.height, &img.rgba)?),
                        None => None,
                    };
                    Ok((layer, tex))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Self {
                tint: gl.get_uniform_location(program, "u_tint"),
                mode: gl.get_uniform_location(program, "u_mode"),
                gl,
                program,
                buffer,
                layers,
                white,
                scene,
                file: file.to_path_buf(),
                settings,
            })
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn update(&mut self, settings: Settings) {
        self.settings = settings;
    }

    /// Draws into the default framebuffer of the current GL context.
    pub fn render(&self, width: i32, height: i32) {
        let (w, h) = (width as f32, height as f32);
        let (sw, sh) = (self.scene.width, self.scene.height);
        // Fill and Fit keep the scene's aspect ratio: one scale for both axes.
        let both = |s: f32| (s, s);
        let (sx, sy) = match self.settings.playback.scaling {
            Scaling::Fill => both((w / sw).max(h / sh)),
            Scaling::Fit => both((w / sw).min(h / sh)),
            Scaling::Stretch => (w / sw, h / sh),
            Scaling::Center => (1., 1.),
        };
        // Scene units, y up, to normalized device coordinates.
        let ndc = |[x, y]: [f32; 2]| [(x - sw / 2.) * sx / (w / 2.), (y - sh / 2.) * sy / (h / 2.)];
        let gl = &self.gl;
        unsafe {
            gl.viewport(0, 0, width, height);
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0., 0., 0., 1.);
            gl.clear(glow::COLOR_BUFFER_BIT);
            // The scene's own background, only where the scene is (letterboxing stays black).
            let (cw, ch) = (sw * sx, sh * sy);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                ((w - cw) / 2.) as i32,
                ((h - ch) / 2.) as i32,
                cw.ceil() as i32,
                ch.ceil() as i32,
            );
            let [r, g, b] = self.scene.clear;
            gl.clear_color(r, g, b, 1.);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.disable(glow::SCISSOR_TEST);

            gl.use_program(Some(self.program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            gl.enable_vertex_attrib_array(0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 16, 0);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 16, 8);
            gl.enable(glow::BLEND);
            for (layer, tex) in &self.layers {
                // Corners are top-left, top-right, bottom-left, bottom-right: a triangle strip.
                let uv = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]];
                let mut vertices = [0f32; 16];
                for (i, (corner, uv)) in layer.corners.iter().zip(uv).enumerate() {
                    let [x, y] = ndc(*corner);
                    vertices[i * 4..][..4].copy_from_slice(&[x, y, uv[0], uv[1]]);
                }
                let bytes: Vec<u8> = vertices.iter().flat_map(|v| v.to_ne_bytes()).collect();
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STREAM_DRAW);
                let (mode, src, dst) = match layer.blend {
                    Blend::Normal => (0, glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA),
                    Blend::Add => (0, glow::SRC_ALPHA, glow::ONE),
                    Blend::Screen => (1, glow::ONE_MINUS_DST_COLOR, glow::ONE),
                    Blend::Multiply => (2, glow::DST_COLOR, glow::ZERO),
                };
                gl.blend_func(src, dst);
                gl.uniform_1_i32(self.mode.as_ref(), mode);
                gl.uniform_4_f32_slice(self.tint.as_ref(), &layer.tint);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex.unwrap_or(self.white)));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            gl.disable(glow::BLEND);
        }
    }
}

impl Drop for ScenePlayer {
    /// Runs with the target's context current (see `Surface`), so the objects can be freed.
    fn drop(&mut self) {
        let gl = &self.gl;
        unsafe {
            for t in self
                .layers
                .iter()
                .filter_map(|(_, t)| *t)
                .chain([self.white])
            {
                gl.delete_texture(t);
            }
            gl.delete_buffer(self.buffer);
            gl.delete_program(self.program);
        }
    }
}

unsafe fn link(gl: &glow::Context) -> Result<glow::Program> {
    unsafe {
        let program = gl.create_program()?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, VERTEX),
            (glow::FRAGMENT_SHADER, FRAGMENT),
        ] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(format!("scene shader: {}", gl.get_shader_info_log(shader)).into());
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.bind_attrib_location(program, 0, "a_pos");
        gl.bind_attrib_location(program, 1, "a_uv");
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(format!("scene shader: {}", gl.get_program_info_log(program)).into());
        }
        Ok(program)
    }
}

/// Uploads RGBA8 pixels, rows top to bottom, with mipmaps for downscaled layers.
unsafe fn texture(
    gl: &glow::Context,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<glow::Texture> {
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(rgba)),
        );
        gl.generate_mipmap(glow::TEXTURE_2D);
        let param = |name, value: u32| gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        param(glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR);
        param(glow::TEXTURE_MAG_FILTER, glow::LINEAR);
        param(glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE);
        param(glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE);
        Ok(tex)
    }
}
