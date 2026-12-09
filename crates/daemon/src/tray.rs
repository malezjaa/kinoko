//! Tray icon (StatusNotifierItem). Lives in the daemon so it stays while the GUI is closed.

use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Command as Process, Stdio};
use std::thread;

use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{MenuItem, StandardItem};
use smithay_client_toolkit::reexports::calloop::channel::Sender;

pub enum Command {
    OpenGui,
    Quit,
}

struct Tray(Sender<Command>);

impl Tray {
    fn send(&self, command: Command) {
        // Fails only once the event loop is gone.
        let _ = self.0.send(command);
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "kinoko".into()
    }

    fn title(&self) -> String {
        "Kinoko".into()
    }

    fn icon_name(&self) -> String {
        "preferences-desktop-wallpaper".into()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Command::OpenGui);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Open Kinoko".into(),
                activate: Box::new(|t: &mut Self| t.send(Command::OpenGui)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit (stops the wallpaper)".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self| t.send(Command::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Shows the tray icon. Fails when no tray host (StatusNotifierWatcher) is running.
pub fn spawn(commands: Sender<Command>) -> Result<Handle<impl ksni::Tray>, ksni::Error> {
    Tray(commands).spawn()
}

/// Launches the GUI; a running one is brought forward by its single-instance socket.
pub fn open_gui() {
    const GUI: &str = "kinoko";
    let path = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(GUI)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(GUI));
    let spawned = Process::new(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    match spawned {
        // Reap it when it exits.
        Ok(mut child) => drop(thread::spawn(move || child.wait())),
        Err(e) => eprintln!("starting {}: {e}", path.display()),
    }
}
