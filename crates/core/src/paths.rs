use std::env;
use std::path::PathBuf;

const APP: &str = "kinoko";

pub fn home() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
}

pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn config_dir() -> PathBuf {
    config_home().join(APP)
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

/// Files that can be made again, such as videos unpacked from scenes.
pub fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache").join(APP)
}

/// Per-session files (lock, state). Falls back to /tmp when XDG_RUNTIME_DIR is unset.
pub fn runtime_dir() -> PathBuf {
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    base.join(APP)
}

pub fn lock_file() -> PathBuf {
    runtime_dir().join("daemon.lock")
}

pub fn state_file() -> PathBuf {
    runtime_dir().join("state.json")
}

pub fn autostart_file() -> PathBuf {
    config_home()
        .join("autostart")
        .join("kinoko-daemon.desktop")
}
