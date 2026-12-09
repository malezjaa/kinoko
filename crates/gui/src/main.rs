mod browser;
mod engine;
mod instance;
mod style;
mod thumb;
mod ui;

use gpui_icons::LucideAssetSource;
use gpui_kit::{
    AppContext as _, AsyncApp, Bounds, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowHandle, WindowOptions, point, px, size,
};
use ui::{app::AppConfig, theme::Appearance};

use browser::Browser;

fn main() {
    // A second launch (e.g. from the daemon's tray icon) just brings this window forward.
    if instance::show_existing() {
        return;
    }
    let (show, show_requests) = async_channel::unbounded();
    if let Err(e) = instance::listen(show) {
        eprintln!("single-instance socket: {e}");
    }

    gpui_kit::platform::application()
        .with_assets(LucideAssetSource)
        .run(move |cx| {
            AppConfig::new("Kinoko")
                .themes(style::theme(), style::theme())
                .appearance(Appearance::Dark)
                .fonts(style::fonts())
                .install(cx);

            cx.spawn(async move |cx| {
                let window = open_window(cx).await;
                while show_requests.recv().await.is_ok() {
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                }
            })
            .detach();
            cx.activate(true);
        });
}

async fn open_window(cx: &mut AsyncApp) -> WindowHandle<Browser> {
    let options = WindowOptions {
        app_id: Some("kinoko".into()),
        titlebar: Some(TitlebarOptions {
            title: Some("Kinoko".into()),
            ..ui::title_bar::title_bar_options()
        }),
        app_owns_titlebar_drag: true,
        window_decorations: Some(WindowDecorations::Client),
        // Transparent so the client-side shadow and rounded corners show.
        window_background: WindowBackgroundAppearance::Transparent,
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1280.), px(800.)),
        ))),
        window_min_size: Some(size(px(760.), px(520.))),
        ..Default::default()
    };
    let opening =
        cx.update(|cx| cx.open_window(options, |window, cx| cx.new(|cx| Browser::new(window, cx))));
    opening.await.unwrap_or_else(|e| {
        eprintln!("error: could not open the window, which needs a working GPU driver: {e:#}");
        std::process::exit(1);
    })
}
