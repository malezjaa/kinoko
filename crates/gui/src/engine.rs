//! Starting the daemon and managing its login autostart entry.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use kinoko_core::paths;

const DAEMON: &str = "kinoko-daemon";

/// The daemon next to this executable, else whatever is on PATH.
fn daemon_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(DAEMON)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(DAEMON))
}

/// Starts the daemon detached from the GUI, logging to the runtime dir.
pub fn spawn_daemon() -> io::Result<()> {
    fs::create_dir_all(paths::runtime_dir())?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths::runtime_dir().join("daemon.log"))?;
    let mut child = Command::new(daemon_path())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()?;
    // Reap it if it exits while the GUI is still open.
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub fn autostart_enabled() -> bool {
    paths::autostart_file().is_file()
}

pub fn set_autostart(enabled: bool) -> io::Result<()> {
    let file = paths::autostart_file();
    if !enabled {
        return match fs::remove_file(&file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    // Desktop Entry spec: quoted-arg escaping, then string escaping doubles each backslash.
    let mut exec = String::new();
    for c in daemon_path().to_string_lossy().chars() {
        match c {
            '\\' => exec.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                exec.push_str(r"\\");
                exec.push(c);
            }
            _ => exec.push(c),
        }
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(
        file,
        format!(
            "[Desktop Entry]\nType=Application\nName=Kinoko daemon\nExec=\"{exec}\"\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n"
        ),
    )
}
