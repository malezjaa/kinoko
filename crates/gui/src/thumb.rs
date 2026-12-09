//! Downscaled first-frame previews, loaded off the UI thread through gpui's asset cache.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{App, Asset, ImageCacheError, ImageSource, RenderImage, Window};
use image::{Frame, ImageReader};

enum Thumbnail {}

impl Asset for Thumbnail {
    /// Image path and the longest edge in pixels.
    type Source = (PathBuf, u32);
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    // Not `async fn`: that would borrow `App`, but gpui needs a 'static future.
    #[allow(clippy::manual_async_fn)]
    fn load(
        (path, edge): Self::Source,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            // decode() reads only the first GIF frame; gpui's own loader would decode them all at full size.
            let image = ImageReader::open(&path)?.with_guessed_format()?.decode()?;
            let mut pixels = image.thumbnail(edge, edge).into_rgba8();
            // gpui wants BGRA.
            for px in pixels.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            Ok(Arc::new(RenderImage::new([Frame::new(pixels)])))
        }
    }
}

pub fn thumbnail(path: PathBuf, edge: u32) -> ImageSource {
    let source = (path, edge);
    ImageSource::from(move |window: &mut Window, cx: &mut App| {
        window.use_asset::<Thumbnail>(&source, cx)
    })
}
