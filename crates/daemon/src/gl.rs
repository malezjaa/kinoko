//! EGL on Wayland: one display, one context + window surface per output.

use std::ffi::c_void;

use khronos_egl as egl;
use smithay_client_toolkit::reexports::client::{
    Connection, Proxy, protocol::wl_surface::WlSurface,
};
use wayland_egl::WlEglSurface;

use crate::Result;

pub struct Egl {
    display: egl::Display,
    config: egl::Config,
}

impl Egl {
    pub fn new(conn: &Connection) -> Result<Self> {
        let api = &egl::API;
        let ptr = conn.backend().display_ptr() as *mut c_void;
        let display = unsafe { api.get_display(ptr) }.ok_or("no EGL display")?;
        api.initialize(display)?;
        api.bind_api(egl::OPENGL_API)?;
        let attrs = [
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::NONE,
        ];
        let config = api
            .choose_first_config(display, &attrs)?
            .ok_or("no EGL config")?;
        Ok(Self { display, config })
    }

    pub fn create_target(&self, surface: &WlSurface, width: i32, height: i32) -> Result<Target> {
        let api = &egl::API;
        let window = WlEglSurface::new(surface.id(), width, height)?;
        let context = api.create_context(self.display, self.config, None, &[egl::NONE])?;
        let egl_surface = unsafe {
            api.create_window_surface(
                self.display,
                self.config,
                window.ptr() as egl::NativeWindowType,
                None,
            )
        }
        .inspect_err(|_| {
            let _ = api.destroy_context(self.display, context);
        })?;
        let target = Target {
            display: self.display,
            context,
            surface: egl_surface,
            window,
        };
        target.make_current()?;
        // Frame callbacks pace rendering; never block in swap.
        api.swap_interval(self.display, 0)?;
        Ok(target)
    }
}

/// A GL context bound to one wl_surface.
pub struct Target {
    display: egl::Display,
    context: egl::Context,
    surface: egl::Surface,
    window: WlEglSurface,
}

impl Target {
    pub fn make_current(&self) -> Result<()> {
        egl::API.make_current(
            self.display,
            Some(self.surface),
            Some(self.surface),
            Some(self.context),
        )?;
        Ok(())
    }

    pub fn resize(&self, width: i32, height: i32) {
        self.window.resize(width, height, 0, 0);
    }

    /// Presents the frame; this also commits the wl_surface.
    pub fn swap(&self) -> Result<()> {
        egl::API.swap_buffers(self.display, self.surface)?;
        Ok(())
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let api = &egl::API;
        let _ = api.make_current(self.display, None, None, None);
        let _ = api.destroy_surface(self.display, self.surface);
        let _ = api.destroy_context(self.display, self.context);
    }
}

/// GL loader handed to mpv.
pub fn get_proc_address(_: &(), name: &str) -> *mut c_void {
    egl::API
        .get_proc_address(name)
        .map_or(std::ptr::null_mut(), |f| f as *mut c_void)
}

/// Makes a GL context current on an offscreen pbuffer, for rendering without a compositor.
/// It lives until the process exits.
pub fn headless(width: i32, height: i32) -> Result<()> {
    let api = &egl::API;
    // Through the compositor's display, EGL picks the GPU driver the daemon would use.
    let conn = Connection::connect_to_env()?;
    let display = unsafe { api.get_display(conn.backend().display_ptr() as *mut c_void) }
        .ok_or("no EGL display")?;
    std::mem::forget(conn);
    api.initialize(display)?;
    api.bind_api(egl::OPENGL_API)?;
    let attrs = [
        egl::SURFACE_TYPE,
        egl::PBUFFER_BIT,
        egl::RENDERABLE_TYPE,
        egl::OPENGL_BIT,
        egl::RED_SIZE,
        8,
        egl::GREEN_SIZE,
        8,
        egl::BLUE_SIZE,
        8,
        egl::NONE,
    ];
    let config = api
        .choose_first_config(display, &attrs)?
        .ok_or("no EGL config")?;
    let context = api.create_context(display, config, None, &[egl::NONE])?;
    let surface = api.create_pbuffer_surface(
        display,
        config,
        &[egl::WIDTH, width, egl::HEIGHT, height, egl::NONE],
    )?;
    api.make_current(display, Some(surface), Some(surface), Some(context))?;
    Ok(())
}
