mod app;
mod gl;
mod player;
mod scene;
mod tray;

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::process::ExitCode;

use inotify::{Inotify, WatchMask};
use kinoko_core::{paths, state};
use smithay_client_toolkit::reexports::{
    calloop::{EventLoop, Interest, Mode, PostAction, channel, generic::Generic, ping},
    calloop_wayland_source::WaylandSource,
    client::{Connection, globals::registry_queue_init},
};

use app::App;

pub type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kinoko-daemon: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, file, out, rest @ ..] = &args[..]
        && flag == "--snapshot"
    {
        let time = rest.first().and_then(|t| t.parse().ok()).unwrap_or(0.);
        return scene::snapshot(file.as_ref(), out.as_ref(), time, [1920, 1080]);
    }
    let Some(_lock) = state::acquire_lock()? else {
        eprintln!("kinoko-daemon: already running");
        return Ok(());
    };

    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let mut event_loop = EventLoop::<App>::try_new()?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue)
        .insert(handle.clone())
        .map_err(|e| e.error)?;

    // mpv render threads ping this when a player has a new frame.
    let (wake, wake_source) = ping::make_ping()?;
    handle
        .insert_source(wake_source, |_, _, app| app.on_mpv_wake())
        .map_err(|e| e.error)?;

    // The GUI controls the daemon by rewriting the config file.
    let config_dir = paths::config_dir();
    fs::create_dir_all(&config_dir)?;
    let inotify = Inotify::init()?;
    inotify.watches().add(
        &config_dir,
        WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::DELETE,
    )?;
    let config_name = paths::config_file().file_name().map(OsStr::to_owned);
    handle
        .insert_source(
            Generic::new(inotify, Interest::READ, Mode::Level),
            move |_, inotify, app| {
                let mut buf = [0; 4096];
                let mut changed = false;
                // SAFETY: we only read events; the fd is never closed or replaced here.
                let inotify = unsafe { inotify.get_mut() };
                loop {
                    match inotify.read_events(&mut buf) {
                        Ok(events) => {
                            let mut any = false;
                            for e in events {
                                any = true;
                                changed |= e.name.map(OsStr::to_owned) == config_name;
                            }
                            if !any {
                                break;
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(e) => return Err(e),
                    }
                }
                if changed {
                    app.reload_config();
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| e.error)?;

    let (commands, command_source) = channel::channel();
    let signal = event_loop.get_signal();
    handle
        .insert_source(command_source, move |event, _, _| match event {
            channel::Event::Msg(tray::Command::OpenGui) => tray::open_gui(),
            channel::Event::Msg(tray::Command::Quit) => signal.stop(),
            channel::Event::Closed => {}
        })
        .map_err(|e| e.error)?;
    // Kept alive for the whole run; the daemon works without a tray host.
    let _tray = tray::spawn(commands)
        .inspect_err(|e| eprintln!("tray: {e}"))
        .ok();

    let mut app = App::new(&conn, &globals, qh, wake, handle)?;
    event_loop.run(None, &mut app, |_| {})?;
    Ok(())
}
