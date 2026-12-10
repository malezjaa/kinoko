use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::paths::home;

/// Wallpaper Engine's Steam app id.
pub const APP_ID: &str = "431960";

fn candidate_roots() -> Vec<PathBuf> {
    let h = home();
    vec![
        h.join(".local/share/Steam"),
        h.join(".steam/steam"),
        h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        h.join("snap/steam/common/.local/share/Steam"),
    ]
}

/// Extracts every `"path"` value from a libraryfolders.vdf.
pub fn parse_library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let mut quoted = line.split('"').skip(1).step_by(2);
            match (quoted.next(), quoted.next()) {
                (Some("path"), Some(value)) => Some(PathBuf::from(value.replace("\\\\", "\\"))),
                _ => None,
            }
        })
        .collect()
}

/// All Steam library folders on this machine, deduplicated.
pub fn libraries() -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in candidate_roots() {
        let vdf = root.join("steamapps/libraryfolders.vdf");
        let mut libs = vec![root];
        if let Ok(text) = fs::read_to_string(&vdf) {
            libs.extend(parse_library_paths(&text));
        }
        for lib in libs {
            if let Ok(canon) = lib.canonicalize()
                && canon.join("steamapps").is_dir()
                && seen.insert(canon.clone())
            {
                out.push(canon);
            }
        }
    }
    out
}

/// Wallpaper Engine's shared assets (util materials, shaders), when it is installed.
pub fn assets_dir() -> Option<PathBuf> {
    libraries()
        .into_iter()
        .map(|l| l.join("steamapps/common/wallpaper_engine/assets"))
        .find(|p| p.is_dir())
}

/// Directories that each hold one wallpaper project per subdirectory.
pub fn project_roots(library: &Path) -> Vec<PathBuf> {
    let apps = library.join("steamapps");
    let we = apps.join("common/wallpaper_engine/projects");
    [
        apps.join("workshop/content").join(APP_ID),
        we.join("myprojects"),
        we.join("defaultprojects"),
    ]
    .into_iter()
    .filter(|p| p.is_dir())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_library_paths() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"/home/u/.local/share/Steam"
		"label"		""
		"apps"
		{
			"431960"		"123"
		}
	}
	"1"
	{
		"path"		"/mnt/games/SteamLibrary"
	}
}"#;
        assert_eq!(
            parse_library_paths(vdf),
            vec![
                PathBuf::from("/home/u/.local/share/Steam"),
                PathBuf::from("/mnt/games/SteamLibrary"),
            ]
        );
    }
}
