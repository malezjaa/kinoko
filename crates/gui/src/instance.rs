//! Single-instance handoff: a second launch asks the running GUI to show its window.

use std::io::{self, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::{fs, thread};

use async_channel::Sender;
use kinoko_core::paths;

fn socket() -> PathBuf {
    paths::runtime_dir().join("gui.sock")
}

/// Asks an already running GUI to show its window. True if one answered.
pub fn show_existing() -> bool {
    UnixStream::connect(socket())
        .and_then(|mut s| s.write_all(b"show"))
        .is_ok()
}

/// Sends `()` on `show` for every later launch.
pub fn listen(show: Sender<()>) -> io::Result<()> {
    let path = socket();
    fs::create_dir_all(paths::runtime_dir())?;
    // A leftover socket from a crashed GUI; show_existing() already found nobody on it.
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails only once the UI has quit.
            if stream.is_ok() && show.try_send(()).is_err() {
                break;
            }
        }
    });
    Ok(())
}
