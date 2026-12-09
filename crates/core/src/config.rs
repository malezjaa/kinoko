use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths;

/// Assignment key that applies to every output without its own entry.
pub const ALL_OUTPUTS: &str = "*";

pub const SPEED_RANGE: (f32, f32) = (0.25, 4.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scaling {
    /// Cover the output, cropping overflow.
    #[default]
    Fill,
    /// Fit inside the output, letterboxing.
    Fit,
    Stretch,
    /// Native size, centered.
    Center,
}

impl Scaling {
    pub const ALL: [Scaling; 4] = [
        Scaling::Fill,
        Scaling::Fit,
        Scaling::Stretch,
        Scaling::Center,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Scaling::Fill => "Fill",
            Scaling::Fit => "Fit",
            Scaling::Stretch => "Stretch",
            Scaling::Center => "Center",
        }
    }
}

/// Per-wallpaper playback settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Playback {
    /// 0..=100
    pub volume: u8,
    pub muted: bool,
    pub speed: f32,
    pub scaling: Scaling,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            volume: 50,
            muted: false,
            speed: 1.0,
            scaling: Scaling::Fill,
        }
    }
}

impl Playback {
    /// Clamps values that may come from a hand-edited file.
    pub fn sanitized(mut self) -> Self {
        self.volume = self.volume.min(100);
        self.speed = if self.speed.is_finite() {
            self.speed.clamp(SPEED_RANGE.0, SPEED_RANGE.1)
        } else {
            1.0
        };
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// When false the daemon removes its surfaces and the desktop's own wallpaper shows.
    pub enabled: bool,
    pub paused: bool,
    /// Output name (or `*`) to wallpaper path (project dir or media file).
    pub assignments: BTreeMap<String, PathBuf>,
    /// Wallpaper id to its playback settings.
    pub settings: HashMap<String, Playback>,
    /// Extra folders with loose image/video files.
    pub extra_dirs: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            paused: false,
            assignments: BTreeMap::new(),
            settings: HashMap::new(),
            extra_dirs: Vec::new(),
        }
    }
}

impl Config {
    /// Loads the config; a missing file gives defaults, a broken one is an error.
    pub fn load() -> io::Result<Self> {
        Self::load_from(&paths::config_file())
    }

    pub fn load_from(path: &Path) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&paths::config_file())
    }

    /// Writes to a temp file and renames, so readers never see a partial file.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(io::Error::other)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, text)?;
        fs::rename(tmp, path)
    }

    /// Wallpaper path for an output: its own entry, else the `*` entry.
    pub fn assignment(&self, output: &str) -> Option<&Path> {
        self.assignments
            .get(output)
            .or_else(|| self.assignments.get(ALL_OUTPUTS))
            .map(PathBuf::as_path)
    }

    pub fn playback(&self, id: &str) -> Playback {
        self.settings
            .get(id)
            .copied()
            .unwrap_or_default()
            .sanitized()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_lookup() {
        let dir = std::env::temp_dir().join(format!("kinoko-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut cfg = Config::default();
        cfg.assignments.insert(ALL_OUTPUTS.into(), "/w/1".into());
        cfg.assignments.insert("DP-1".into(), "/w/2".into());
        cfg.settings.insert(
            "1".into(),
            Playback {
                volume: 80,
                muted: true,
                speed: 1.5,
                scaling: Scaling::Fit,
            },
        );
        cfg.save_to(&path).unwrap();
        let loaded = Config::load_from(&path).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(loaded, cfg);
        assert_eq!(loaded.assignment("DP-1"), Some(Path::new("/w/2")));
        assert_eq!(loaded.assignment("HDMI-A-1"), Some(Path::new("/w/1")));
        assert_eq!(loaded.playback("1").speed, 1.5);
        assert_eq!(loaded.playback("missing"), Playback::default());
    }

    #[test]
    fn missing_and_partial() {
        assert_eq!(
            Config::load_from(Path::new("/nonexistent/x.toml")).unwrap(),
            Config::default()
        );
        let cfg: Config = toml::from_str("paused = true\n[settings.a]\nspeed = 99.0").unwrap();
        assert!(cfg.enabled && cfg.paused);
        assert_eq!(cfg.playback("a").speed, SPEED_RANGE.1);
        assert_eq!(cfg.playback("a").volume, 50);
    }
}
