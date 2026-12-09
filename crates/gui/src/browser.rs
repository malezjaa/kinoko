//! Root view: wallpaper grid, filters, engine controls and the selected wallpaper's settings.

use std::fs;
use std::ops::Range;
use std::time::Duration;

use gpui_kit::component::{window_border, window_corner_radii, window_paddings};
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, IntoElement, ObjectFit, Render,
    SharedString, Subscription, Window, div, img, prelude::*, px, uniform_list,
};
use kinoko_core::config::{ALL_OUTPUTS, SPEED_RANGE};
use kinoko_core::{Config, Kind, Playback, Scaling, Wallpaper, paths, state};

use crate::engine;
use crate::style::{self, UNIT};
use crate::thumb::thumbnail;
use crate::ui::{
    badge::{Badge, BadgeVariant},
    button::{Button, ButtonVariant},
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectItem, SelectState},
    slider::{Slider, SliderEvent, SliderState},
    switch::Switch,
    tabs::{Tab, Tabs},
    theme::UiTheme,
    title_bar::TitleBar,
};

const PANEL_WIDTH: f32 = 340.;
const CARD_MIN_WIDTH: f32 = 220.;
const ROW_HEIGHT: f32 = 196.;
const GAP: f32 = UNIT * 2.;
const CARD_THUMB_EDGE: u32 = 400;
const PANEL_THUMB_EDGE: u32 = 720;

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    Playable,
    Video,
    Image,
    Unsupported,
}

impl Filter {
    const ALL: [(Filter, &str, &str); 4] = [
        (Filter::Playable, "playable", "Playable"),
        (Filter::Video, "video", "Video"),
        (Filter::Image, "image", "Image"),
        (Filter::Unsupported, "unsupported", "Not yet supported"),
    ];

    fn matches(self, w: &Wallpaper) -> bool {
        match self {
            Filter::Playable => w.is_supported(),
            Filter::Video => w.kind == Kind::Video,
            Filter::Image => w.kind == Kind::Image,
            Filter::Unsupported => !w.is_supported(),
        }
    }

    fn value(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(f, ..)| *f == self)
            .map_or("playable", |(_, v, _)| v)
    }
}

fn scaling_value(s: Scaling) -> SharedString {
    s.label().to_lowercase().into()
}

pub struct Browser {
    config: Config,
    wallpapers: Vec<Wallpaper>,
    /// Indexes into `wallpapers` that pass the filter and search.
    visible: Vec<usize>,
    selected: Option<usize>,
    filter: Filter,
    outputs: Vec<state::Output>,
    running: bool,
    autostart: bool,
    error: Option<SharedString>,
    search: Entity<InputState>,
    target: Entity<SelectState>,
    scaling: Entity<SelectState>,
    volume: Entity<SliderState>,
    speed: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl Browser {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut error = None;
        let config = Config::load().unwrap_or_else(|e| {
            // Keep the unreadable file instead of overwriting it on the next save.
            let file = paths::config_file();
            let _ = fs::rename(&file, file.with_extension("toml.broken"));
            error =
                Some(format!("Config was unreadable ({e}); moved to config.toml.broken").into());
            Config::default()
        });

        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search title or tag"));
        let target = cx.new(|cx| SelectState::new([], window, cx));
        let scaling = cx.new(|cx| {
            let items = Scaling::ALL.map(|s| SelectItem::new(scaling_value(s), s.label()));
            SelectState::new(items, window, cx)
        });
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(50.)
        });
        let speed = cx.new(|_| {
            SliderState::new()
                .min(SPEED_RANGE.0)
                .max(SPEED_RANGE.1)
                .step(0.05)
                .default_value(1.)
        });

        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refilter(cx);
                }
            }),
            cx.subscribe_in(
                &scaling,
                window,
                |this, _, SelectEvent::Change(value), _, cx| {
                    let Some(value) = value else { return };
                    if let Some(s) = Scaling::ALL
                        .into_iter()
                        .find(|s| scaling_value(*s) == *value)
                    {
                        this.update_playback(|p| p.scaling = s, cx);
                    }
                },
            ),
            cx.subscribe_in(&volume, window, |this, _, event, _, cx| match event {
                SliderEvent::Release(v) => {
                    this.update_playback(|p| p.volume = v.end().round() as u8, cx)
                }
                SliderEvent::Change(_) => cx.notify(),
            }),
            cx.subscribe_in(&speed, window, |this, _, event, _, cx| match event {
                SliderEvent::Release(v) => this.update_playback(|p| p.speed = v.end(), cx),
                SliderEvent::Change(_) => cx.notify(),
            }),
        ];

        // Daemon liveness and its output list change outside this process; poll them.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                if this
                    .update_in(cx, |this, window, cx| this.poll(window, cx))
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        })
        .detach();

        let mut this = Self {
            wallpapers: kinoko_core::scan_all(&config),
            config,
            visible: Vec::new(),
            selected: None,
            filter: Filter::Playable,
            outputs: Vec::new(),
            running: false,
            autostart: engine::autostart_enabled(),
            error,
            search,
            target,
            scaling,
            volume,
            speed,
            _subscriptions: subscriptions,
        };
        this.refilter(cx);
        // Open on the wallpaper that is currently showing.
        if let Some(index) = this.wallpapers.iter().position(|w| this.is_active(w)) {
            this.select(index, window, cx);
        }
        this.ensure_daemon();
        this
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let running = state::daemon_running();
        let outputs = state::State::load().map(|s| s.outputs).unwrap_or_default();
        if running == self.running
            && outputs == self.outputs
            && !self.target.read(cx).items().is_empty()
        {
            return;
        }
        self.running = running;
        self.outputs = outputs;
        let items = std::iter::once(SelectItem::new(ALL_OUTPUTS, "All displays")).chain(
            self.outputs.iter().map(|o| {
                let label = match o.description.is_empty() {
                    true => o.name.clone(),
                    false => format!("{} ({})", o.name, o.description),
                };
                SelectItem::new(o.name.clone(), label)
            }),
        );
        self.target.update(cx, |s, cx| {
            s.set_items(items, cx);
            if s.value().is_none() {
                s.set_value(Some(ALL_OUTPUTS.into()), window, cx);
            }
        });
        cx.notify();
    }

    /// Starts the daemon if needed. It runs even with the engine disabled, since it hosts the tray icon.
    fn ensure_daemon(&mut self) {
        if !state::daemon_running() {
            match engine::spawn_daemon() {
                Ok(()) => self.running = true,
                Err(e) => self.error = Some(format!("Could not start the daemon: {e}").into()),
            }
        }
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save() {
            self.error = Some(format!("Could not save config: {e}").into());
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_lowercase();
        let matches = |w: &Wallpaper| {
            query.is_empty()
                || w.title.to_lowercase().contains(&query)
                || w.tags.iter().any(|t| t.to_lowercase().contains(&query))
        };
        self.visible = (0..self.wallpapers.len())
            .filter(|&i| self.filter.matches(&self.wallpapers[i]) && matches(&self.wallpapers[i]))
            .collect();
        cx.notify();
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_wallpaper().map(|w| w.path.clone());
        self.wallpapers = kinoko_core::scan_all(&self.config);
        self.selected = selected.and_then(|p| self.wallpapers.iter().position(|w| w.path == p));
        self.refilter(cx);
    }

    fn selected_wallpaper(&self) -> Option<&Wallpaper> {
        self.selected.and_then(|i| self.wallpapers.get(i))
    }

    fn is_active(&self, w: &Wallpaper) -> bool {
        self.config.assignments.values().any(|p| *p == w.path)
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(index);
        let p = self.config.playback(&self.wallpapers[index].id);
        self.volume
            .update(cx, |s, cx| s.set_value(p.volume as f32, window, cx));
        self.speed
            .update(cx, |s, cx| s.set_value(p.speed, window, cx));
        self.scaling.update(cx, |s, cx| {
            s.set_value(Some(scaling_value(p.scaling)), window, cx)
        });
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .selected_wallpaper()
            .filter(|w| w.is_supported())
            .map(|w| w.path.clone())
        else {
            return;
        };
        let target = self
            .target
            .read(cx)
            .value()
            .cloned()
            .unwrap_or(ALL_OUTPUTS.into());
        if target == ALL_OUTPUTS {
            self.config.assignments.clear();
        }
        self.config.assignments.insert(target.to_string(), path);
        self.config.enabled = true;
        self.save();
        self.ensure_daemon();
        cx.notify();
    }

    /// Edits the selected wallpaper's playback settings, saving only real changes.
    fn update_playback(&mut self, edit: impl FnOnce(&mut Playback), cx: &mut Context<Self>) {
        let Some(id) = self.selected_wallpaper().map(|w| w.id.clone()) else {
            return;
        };
        let old = self.config.playback(&id);
        let mut new = old;
        edit(&mut new);
        let new = new.sanitized();
        if new != old {
            self.config.settings.insert(id, new);
            self.save();
        }
        cx.notify();
    }

    /// Column count and card width for the grid area.
    fn columns(window: &Window) -> (usize, f32) {
        let insets = window_paddings(window);
        let viewport = window.viewport_size().width - insets.left - insets.right;
        let width = f32::from(viewport) - PANEL_WIDTH - GAP * 2.;
        let columns = ((width + GAP) / (CARD_MIN_WIDTH + GAP)).floor().max(1.);
        (
            columns as usize,
            ((width - GAP * (columns - 1.)) / columns).max(CARD_MIN_WIDTH),
        )
    }

    fn render_title_bar(
        &self,
        left: gpui_kit::Pixels,
        right: gpui_kit::Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = UiTheme::read(cx);
        // A small hollow frame as the mark, echoing Graphite's outlined polygons.
        let mark = div()
            .size(px(12.))
            .rounded(px(3.))
            .border_1()
            .border_color(theme.colors.foreground);
        TitleBar::new()
            .rounded_tl(left)
            .rounded_tr(right)
            .child(mark)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Kinoko"),
            )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx);
        let tabs = Filter::ALL.iter().fold(
            Tabs::new("filter").selected(self.filter.value()),
            |tabs, (_, value, label)| tabs.item(Tab::new(*value, *value, *label)),
        );
        let status = match (self.running, self.config.enabled) {
            (false, _) => ("Stopped", theme.colors.ring),
            (true, false) => ("Disabled", theme.colors.muted_foreground),
            (true, true) => ("Running", theme.colors.success),
        };

        div()
            .flex()
            .items_center()
            .gap(px(UNIT))
            .px(px(UNIT * 2.))
            .py(px(UNIT))
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .w(px(260.))
                    .child(Input::new(&self.search).aria_label("Search wallpapers")),
            )
            .child(
                tabs.on_change(cx.listener(|this, value: &SharedString, _, cx| {
                    if let Some((f, ..)) = Filter::ALL.iter().find(|(_, v, _)| *v == value.as_ref())
                    {
                        this.filter = *f;
                        this.refilter(cx);
                    }
                })),
            )
            .child(div().flex_1())
            .child(
                Button::new("rescan")
                    .variant(ButtonVariant::Outline)
                    .label("Rescan")
                    .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(div().size_2().rounded_full().bg(status.1))
                    .child(status.0),
            )
            .child(labeled(
                "Pause",
                Switch::new("paused")
                    .checked(self.config.paused)
                    .aria_label("Pause playback")
                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                        this.config.paused = *on;
                        this.save();
                        cx.notify();
                    })),
            ))
            .child(labeled(
                "Engine",
                Switch::new("enabled")
                    .checked(self.config.enabled)
                    .aria_label("Enable engine")
                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                        this.config.enabled = *on;
                        this.save();
                        this.ensure_daemon();
                        cx.notify();
                    })),
            ))
    }

    fn render_row(
        &self,
        row: usize,
        (columns, width): (usize, f32),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let start = row * columns;
        let cards = &self.visible[start..(start + columns).min(self.visible.len())];
        div()
            .flex()
            .gap(px(GAP))
            .px(px(GAP))
            .pb(px(GAP))
            .h(px(ROW_HEIGHT))
            .children(
                cards
                    .iter()
                    .map(|&index| self.render_card(index, width, cx).into_any_element())
                    .collect::<Vec<_>>(),
            )
            .into_any_element()
    }

    fn render_card(&self, index: usize, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx);
        let w = &self.wallpapers[index];
        let selected = self.selected == Some(index);
        div()
            .id(("card", index))
            .w(px(width))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(theme.radius.lg)
            .border_1()
            .border_color(if selected {
                style::steel_border()
            } else {
                theme.colors.border
            })
            .bg(theme.colors.card)
            .cursor_pointer()
            .when(!w.is_supported(), |d| d.opacity(0.5))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select(index, window, cx);
                if event.click_count() >= 2 {
                    this.apply(cx);
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(preview(w, CARD_THUMB_EDGE, cx)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(w.title.clone()),
                    )
                    .when(self.is_active(w), |d| d.child(Badge::new("Active")))
                    .child(Badge::new(w.kind.label()).variant(BadgeVariant::Secondary)),
            )
    }

    fn render_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx);
        let panel = div()
            .id("panel")
            .overflow_y_scroll()
            .w(px(PANEL_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(UNIT * 2.))
            .p(px(UNIT * 2.))
            .border_l_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card);

        let Some(w) = self.selected_wallpaper() else {
            return panel
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child("Select a wallpaper")
                .child(self.render_autostart(cx));
        };

        let muted = theme.colors.muted_foreground;
        let p = self.config.playback(&w.id);
        let volume = self.volume.read(cx).value().end().round();
        let speed = self.speed.read(cx).value().end();
        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .relative()
                    .h(px(PANEL_WIDTH * 9. / 16.))
                    .rounded(theme.radius.lg)
                    .overflow_hidden()
                    .child(preview(w, PANEL_THUMB_EDGE, cx)),
            )
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::MEDIUM)
                    .child(w.title.clone()),
            )
            .when(!w.tags.is_empty(), |d| {
                d.child(div().text_xs().text_color(muted).child(w.tags.join(", ")))
            });

        if !w.is_supported() {
            return panel
                .child(header)
                .child(div().text_sm().text_color(muted).child(format!(
                    "{} wallpapers are not supported yet.",
                    w.kind.label()
                )));
        }

        let is_video = w.kind == Kind::Video;
        panel
            .child(header)
            .child(
                section("Display", muted)
                    .child(Select::new(&self.target).aria_label("Display"))
                    .child(
                        Button::new("apply")
                            .label("Apply")
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
            )
            .child(
                section("Playback", muted)
                    .when(is_video, |d| {
                        d.child(value_row("Volume", format!("{volume:.0}%"), muted))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(UNIT * 2.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(Slider::new(&self.volume).aria_label("Volume")),
                                    )
                                    .child(labeled(
                                        "Mute",
                                        Switch::new("muted")
                                            .checked(p.muted)
                                            .aria_label("Mute")
                                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                                let on = *on;
                                                this.update_playback(|p| p.muted = on, cx);
                                            })),
                                    )),
                            )
                    })
                    .child(value_row("Speed", format!("{speed:.2}x"), muted))
                    .child(Slider::new(&self.speed).aria_label("Playback speed"))
                    .child(value_row("Scaling", String::new(), muted))
                    .child(Select::new(&self.scaling).aria_label("Scaling")),
            )
            .child(div().flex_1())
            .child(self.render_autostart(cx))
    }

    fn render_autostart(&self, cx: &mut Context<Self>) -> impl IntoElement {
        labeled(
            "Start on login",
            Switch::new("autostart")
                .checked(self.autostart)
                .aria_label("Start on login")
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    match engine::set_autostart(*on) {
                        Ok(()) => this.autostart = *on,
                        Err(e) => this.error = Some(format!("Autostart: {e}").into()),
                    }
                    cx.notify();
                })),
        )
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx);
        let (bg, fg, font) = (
            theme.colors.background,
            theme.colors.foreground,
            theme.fonts.body.clone(),
        );
        let (muted, destructive) = (theme.colors.muted_foreground, theme.colors.destructive);
        let columns = Self::columns(window);
        let rows = self.visible.len().div_ceil(columns.0);

        let grid = if rows == 0 {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child("No wallpapers match. Install some from the Steam Workshop, then Rescan.")
                .into_any_element()
        } else {
            uniform_list(
                "grid",
                rows,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    range
                        .map(|row| this.render_row(row, columns, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .pt(px(GAP))
            .into_any_element()
        };

        // Client-side decorations: rounded corners unless tiled; corner elements with a fill round too.
        let radii = window_corner_radii(window, cx);
        let content = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .font_family(font)
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .child(self.render_title_bar(radii.top_left, radii.top_right, cx))
            .child(self.render_toolbar(cx))
            .when_some(self.error.clone(), |d, e| {
                d.child(
                    div()
                        .px(px(UNIT * 2.))
                        .py_1()
                        .text_sm()
                        .text_color(destructive)
                        .child(e),
                )
            })
            .child(
                div().flex_1().min_h_0().flex().child(grid).child(
                    div()
                        .flex()
                        .rounded_br(radii.bottom_right)
                        .child(self.render_panel(cx)),
                ),
            );
        window_border().child(content)
    }
}

fn preview(w: &Wallpaper, edge: u32, cx: &App) -> AnyElement {
    let theme = UiTheme::read(cx);
    let placeholder = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.colors.muted)
        .text_xs()
        .text_color(theme.colors.muted_foreground);
    match &w.preview {
        // Absolute so the image's natural size never drives layout.
        Some(path) => img(thumbnail(path.clone(), edge))
            .absolute()
            .inset_0()
            .size_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        None => placeholder.child("No preview").into_any_element(),
    }
}

fn labeled(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .child(label)
        .child(control)
}

fn section(title: &'static str, muted: impl Into<gpui_kit::Hsla>) -> gpui_kit::Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_xs().text_color(muted).child(title))
}

fn value_row(
    label: &'static str,
    value: String,
    muted: impl Into<gpui_kit::Hsla>,
) -> impl IntoElement {
    div()
        .flex()
        .justify_between()
        .text_sm()
        .child(label)
        .child(div().text_color(muted).child(value))
}
