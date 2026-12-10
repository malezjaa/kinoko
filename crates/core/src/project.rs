use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Video,
    Image,
    Scene,
    Web,
    Application,
    Preset,
    Unknown,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Video => "Video",
            Kind::Image => "Image",
            Kind::Scene => "Scene",
            Kind::Web => "Web",
            Kind::Application => "Application",
            Kind::Preset => "Preset",
            Kind::Unknown => "Unknown",
        }
    }
}

const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];
const VIDEO_EXT: &[&str] = &["mp4", "webm", "mkv", "mov", "avi", "m4v"];

fn ext_kind(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXT.contains(&ext.as_str()) {
        Some(Kind::Image)
    } else if VIDEO_EXT.contains(&ext.as_str()) {
        Some(Kind::Video)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Wallpaper {
    /// Workshop id or directory/file name. Stable key for per-wallpaper settings.
    pub id: String,
    /// Project directory, or the media file itself for loose files.
    pub path: PathBuf,
    pub title: String,
    pub kind: Kind,
    /// Media or scene file to play (absolute); `None` when there is nothing playable.
    pub file: Option<PathBuf>,
    pub preview: Option<PathBuf>,
    pub tags: Vec<String>,
    pub rating: Option<String>,
}

impl Wallpaper {
    pub fn is_supported(&self) -> bool {
        matches!(self.kind, Kind::Video | Kind::Image | Kind::Scene) && self.file.is_some()
    }

    /// Loads a wallpaper from a project dir (with project.json) or a loose media file.
    pub fn load(path: &Path) -> Option<Self> {
        if path.is_dir() {
            let json = fs::read_to_string(path.join("project.json")).ok()?;
            let mut w = Self::from_project(path, &json);
            // A scene with nothing the renderer can draw yet (3D, custom shaders) has nothing to play.
            if w.kind == Kind::Scene
                && !w.file.as_deref().is_some_and(|f| {
                    crate::scene::Scene::drawable(f, crate::steam::assets_dir().as_deref())
                })
            {
                w.file = None;
            }
            Some(w)
        } else {
            Self::from_file(path)
        }
    }

    fn from_file(path: &Path) -> Option<Self> {
        let kind = ext_kind(path)?;
        Some(Self {
            id: path.to_string_lossy().into_owned(),
            path: path.to_path_buf(),
            title: path.file_stem()?.to_string_lossy().into_owned(),
            kind,
            file: Some(path.to_path_buf()),
            preview: (kind == Kind::Image).then(|| path.to_path_buf()),
            tags: Vec::new(),
            rating: None,
        })
    }

    /// Parses project.json text. Malformed JSON still yields an Unknown entry so it shows up.
    pub fn from_project(dir: &Path, json: &str) -> Self {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Project {
            title: Option<String>,
            #[serde(rename = "type")]
            kind: Option<String>,
            file: Option<String>,
            preview: Option<String>,
            tags: Vec<String>,
            contentrating: Option<String>,
        }

        let p: Project = serde_json::from_str(json).unwrap_or_default();
        let file = p.file.filter(|f| !f.is_empty()).map(|f| dir.join(f));
        let kind = match p.kind.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("video") => Kind::Video,
            Some("scene") => Kind::Scene,
            Some("web") => Kind::Web,
            Some("application") => Kind::Application,
            Some("preset") => Kind::Preset,
            // WE has no image type; imported images carry only a file.
            _ => file
                .as_deref()
                .and_then(ext_kind)
                .unwrap_or(if p.kind.is_none() {
                    Kind::Preset
                } else {
                    Kind::Unknown
                }),
        };
        let id = dir
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());

        Self {
            title: p
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| id.clone()),
            id,
            path: dir.to_path_buf(),
            kind,
            file,
            preview: p.preview.map(|f| dir.join(f)).filter(|f| f.is_file()),
            tags: p.tags,
            rating: p.contentrating,
        }
    }
}

/// Scans project roots (one project per subdir) and loose media in extra dirs.
pub fn scan(project_roots: &[PathBuf], extra_dirs: &[PathBuf]) -> Vec<Wallpaper> {
    let mut out = Vec::new();
    for root in project_roots {
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir()
                && let Some(w) = Wallpaper::load(&path)
            {
                out.push(w);
            }
        }
    }
    for dir in extra_dirs {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if let Some(w) = Wallpaper::load(&entry.path()) {
                out.push(w);
            }
        }
    }
    out.sort_by_cached_key(|w| w.title.to_lowercase());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Wallpaper {
        Wallpaper::from_project(Path::new("/w/123"), json)
    }

    #[test]
    fn kinds() {
        assert_eq!(
            parse(r#"{"type":"video","file":"a.mp4"}"#).kind,
            Kind::Video
        );
        assert_eq!(
            parse(r#"{"type":"Scene","file":"scene.json"}"#).kind,
            Kind::Scene
        );
        assert_eq!(parse(r#"{"title":"preset only"}"#).kind, Kind::Preset);
        assert_eq!(
            parse(r#"{"type":"weird","file":"x.png"}"#).kind,
            Kind::Image
        );
        assert_eq!(parse(r#"{"type":"weird"}"#).kind, Kind::Unknown);
        assert_eq!(parse("not json").kind, Kind::Preset);
    }

    #[test]
    fn fields() {
        let w = parse(r#"{"type":"video","file":"a.mp4","title":"Room","tags":["Anime"]}"#);
        assert_eq!(w.id, "123");
        assert_eq!(w.title, "Room");
        assert_eq!(w.file.as_deref(), Some(Path::new("/w/123/a.mp4")));
        assert_eq!(w.tags, ["Anime"]);
        assert!(w.is_supported());
        assert_eq!(parse(r#"{"type":"video","title":"  "}"#).title, "123");
        assert!(!parse(r#"{"type":"video"}"#).is_supported());
    }

    #[test]
    fn loose_files() {
        let img = Wallpaper::from_file(Path::new("/p/Sunset.JPG")).unwrap();
        assert_eq!((img.kind, img.title.as_str()), (Kind::Image, "Sunset"));
        assert_eq!(img.preview, img.file);
        assert_eq!(
            Wallpaper::from_file(Path::new("/p/c.webm")).unwrap().kind,
            Kind::Video
        );
        assert!(Wallpaper::from_file(Path::new("/p/notes.txt")).is_none());
    }
}
