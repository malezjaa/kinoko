pub mod config;
pub mod particle;
pub mod paths;
pub mod pkg;
pub mod project;
pub mod scene;
pub mod script;
pub mod shader;
pub mod state;
pub mod steam;
pub mod tex;
pub mod text;

pub use config::{Config, Playback, Scaling};
pub use project::{Kind, Wallpaper};

/// Scans every Steam library plus the configured extra folders.
pub fn scan_all(config: &Config) -> Vec<Wallpaper> {
    let roots: Vec<_> = steam::libraries()
        .iter()
        .flat_map(|l| steam::project_roots(l))
        .collect();
    project::scan(&roots, &config.extra_dirs)
}
