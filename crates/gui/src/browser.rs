//! Root view: wallpaper grid, filters, engine controls and the selected wallpaper's settings.

use std::fs;
use std::ops::Range;
use std::time::Duration;

use gpui_icons::{LucideIcon, lucide};
use gpui_kit::component::{window_border, window_corner_radii, window_paddings};
use gpui_kit::{
    AnyElement, App, BoxShadow, ClickEvent, Context, Div, Entity, FontWeight, Hsla, IntoElement,
    ObjectFit, Pixels, Render, SharedString, Subscription, Window, black, div, img,
    linear_color_stop, linear_gradient, prelude::*, px, uniform_list,
};
use kinoko_core::config::{ALL_OUTPUTS, SPEED_RANGE};
use kinoko_core::{Config, Kind, Playback, Scaling, Wallpaper, paths, state};

use crate::engine;
use crate::style::{self, UNIT};
use crate::thumb::thumbnail;
use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant, style_button},
    input::{Input, InputEvent, InputState},
    menu::{Menu, MenuItem, MenuState},
    select::{Select, SelectEvent, SelectItem, SelectState},
    slider::{Slider, SliderEvent, SliderState},
    tabs::{Tab, Tabs, TabsVariant},
    tag::{Tag, TagVariant},
    theme::{UiColors, UiTheme},
    title_bar::TitleBar,
};

const PANEL_WIDTH: f32 = 340.;
const CARD_MIN_WIDTH: f32 = 220.;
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
    /// Engine and library actions, opened from the status pill.
    menu: Entity<MenuState>,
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
            menu: cx.new(|cx| MenuState::new([], cx).width(px(200.))),
            _subscriptions: subscriptions,
        };
        this.refilter(cx);
        this.sync_menu(cx);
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
        // Grid padding on both sides, plus the panel's outer margin.
        let width = f32::from(viewport) - PANEL_WIDTH - GAP * 3.;
        let columns = ((width + GAP) / (CARD_MIN_WIDTH + GAP)).floor().max(1.);
        (
            columns as usize,
            ((width - GAP * (columns - 1.)) / columns).max(CARD_MIN_WIDTH),
        )
    }

    /// Rebuilds the engine menu, so its checks follow the state after every change.
    fn sync_menu(&mut self, cx: &mut Context<Self>) {
        let browser = cx.weak_entity();
        let act = |run: fn(&mut Self, &mut Context<Self>)| {
            let browser = browser.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = browser.update(cx, |this, cx| {
                    run(this, cx);
                    this.sync_menu(cx);
                });
            }
        };
        let items = [
            MenuItem::new("enabled", "Play wallpapers")
                .checked(self.config.enabled)
                .on_click(act(|this, _| {
                    this.config.enabled = !this.config.enabled;
                    this.save();
                    this.ensure_daemon();
                })),
            MenuItem::new("paused", "Pause")
                .checked(self.config.paused)
                .on_click(act(|this, _| {
                    this.config.paused = !this.config.paused;
                    this.save();
                })),
            MenuItem::separator(),
            MenuItem::new("autostart", "Start on login")
                .checked(self.autostart)
                .on_click(act(|this, _| {
                    match engine::set_autostart(!this.autostart) {
                        Ok(()) => this.autostart = !this.autostart,
                        Err(e) => this.error = Some(format!("Autostart: {e}").into()),
                    }
                })),
            MenuItem::separator(),
            MenuItem::new("rescan", "Rescan library").on_click(act(|this, cx| this.rescan(cx))),
        ];
        self.menu.update(cx, |menu, cx| menu.set_items(items, cx));
        cx.notify();
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let colors = theme.colors;
        let muted = colors.muted_foreground;
        let live = self.running && self.config.enabled && !self.config.paused;
        let (label, dot) = match (self.running, self.config.enabled, self.config.paused) {
            (false, ..) => ("Stopped", colors.warning),
            (true, false, _) => ("Off", muted),
            (true, true, true) => ("Paused", muted),
            (true, true, false) => ("Playing", colors.success),
        };
        let clear = colors.background.opacity(0.);
        // The mark lights up while wallpapers are playing.
        let cap = if live { colors.success } else { muted };
        TitleBar::new()
            // Clear, so the bar and toolbar read as one header.
            .bg(clear)
            .border_color(clear)
            .child(style::mushroom(1.2, cap, colors.foreground, live))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child("kinoko"),
            )
            .child(div().flex_1())
            .child(
                // The status pill opens the engine menu.
                Menu::new(&self.menu, "Engine and library")
                    .trigger_style_with(move |button| {
                        style_button(
                            button,
                            false,
                            ButtonVariant::Secondary,
                            ButtonSize::Xs,
                            &theme,
                        )
                        .rounded_full()
                        .text_color(muted)
                    })
                    .trigger(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .size_1p5()
                                    .rounded_full()
                                    .bg(dot)
                                    .when(live, |d| d.shadow(style::glow(dot, 6.))),
                            )
                            .child(label)
                            .child(
                                lucide(LucideIcon::ChevronDown)
                                    .size(px(12.))
                                    .text_color(muted),
                            ),
                    )
                    .mr(px(UNIT)),
            )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = UiTheme::read(cx).colors;
        let tabs = Filter::ALL.iter().fold(
            Tabs::new("filter")
                .variant(TabsVariant::Line)
                .text_colors(colors.foreground, colors.muted_foreground)
                .selected(self.filter.value()),
            |tabs, (_, value, label)| tabs.item(Tab::new(*value, *value, *label)),
        );

        div()
            .flex()
            .items_center()
            .gap(px(UNIT * 2.))
            .px(px(GAP))
            .pb(px(UNIT))
            .child(
                div()
                    .relative()
                    .w(px(280.))
                    .child(
                        Input::new(&self.search)
                            .rounded_full()
                            .pl(px(UNIT * 4.))
                            .aria_label("Search wallpapers"),
                    )
                    .child(
                        lucide(LucideIcon::Search)
                            .absolute()
                            .left(px(UNIT * 1.5))
                            .top(px(9.))
                            .size(px(14.))
                            .text_color(colors.muted_foreground),
                    ),
            )
            .child(
                tabs.border_b_0()
                    .on_change(cx.listener(|this, value: &SharedString, _, cx| {
                        if let Some((f, ..)) =
                            Filter::ALL.iter().find(|(_, v, _)| *v == value.as_ref())
                        {
                            this.filter = *f;
                            this.refilter(cx);
                        }
                    })),
            )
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
        let (colors, radius) = (theme.colors, theme.radius.lg);
        let w = &self.wallpapers[index];
        let selected = self.selected == Some(index);
        let faint = colors.foreground.opacity(0.6);
        let caption = div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .flex()
            .items_end()
            .gap_2()
            .px(px(UNIT * 1.5))
            .pt(px(UNIT * 4.))
            .pb(px(UNIT))
            .rounded_b(radius)
            .bg(linear_gradient(
                180.,
                linear_color_stop(black().opacity(0.), 0.),
                linear_color_stop(black().opacity(0.8), 1.),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(w.title.clone()),
            )
            .child(match kind_icon(w.kind) {
                Some(icon) => lucide(icon)
                    .flex_none()
                    .size(px(14.))
                    .mb(px(2.))
                    .text_color(faint)
                    .into_any_element(),
                None => div()
                    .flex_none()
                    .text_xs()
                    .text_color(faint)
                    .child(w.kind.label())
                    .into_any_element(),
            });
        div()
            .id(("card", index))
            .relative()
            .flex_none()
            .w(px(width))
            // Screen-shaped, like the wallpaper itself.
            .h(px(width * 9. / 16.))
            .rounded(radius)
            .border_1()
            .border_color(colors.foreground.opacity(0.06))
            .bg(colors.muted)
            .cursor_pointer()
            .map(|d| match selected {
                // A cream ring with a gap: drawn as two spread shadows, the later one on top.
                true => d.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), colors.foreground.into()).spread_radius(px(4.)),
                    BoxShadow::new(px(0.), px(0.), colors.background.into()).spread_radius(px(2.)),
                ]),
                false => d.hover(move |s| s.border_color(colors.foreground.opacity(0.3))),
            })
            .when(!w.is_supported(), |d| d.opacity(0.45))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select(index, window, cx);
                if event.click_count() >= 2 {
                    this.apply(cx);
                }
            }))
            .child(preview(w, CARD_THUMB_EDGE, radius - px(1.), cx))
            .when(self.is_active(w), |d| d.child(active_pill(&colors)))
            .child(caption)
    }

    fn render_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx);
        let (colors, radius) = (theme.colors, theme.radius.lg);
        let muted = colors.muted_foreground;
        let panel = div()
            .id("panel")
            .overflow_y_scroll()
            .w(px(PANEL_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(UNIT * 2.5))
            .mt(px(UNIT))
            .mr(px(GAP))
            .mb(px(GAP))
            .p(px(GAP))
            .rounded(theme.radius.xl)
            .border_1()
            .border_color(colors.border)
            .bg(colors.card);
        let Some(w) = self.selected_wallpaper() else {
            return panel.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(dim_mushroom(3., &colors).mb(px(UNIT)))
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .child("Pick a wallpaper"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child("Double-click one to set it right away."),
                    ),
            );
        };

        let p = self.config.playback(&w.id);
        let volume = self.volume.read(cx).value().end().round();
        let speed = self.speed.read(cx).value().end();
        // Panel width less its padding and border.
        let inner = PANEL_WIDTH - GAP * 2. - 2.;
        let chips =
            div()
                .flex()
                .flex_wrap()
                .gap_1p5()
                .child(Tag::new("kind", w.kind.label()).when_some(kind_icon(w.kind), Tag::icon))
                .children(w.tags.iter().enumerate().map(|(i, tag)| {
                    Tag::new(("tag", i), tag.clone()).variant(TagVariant::Outline)
                }));
        let header = div()
            .flex()
            .flex_col()
            .gap(px(UNIT * 1.5))
            .child(
                div()
                    .relative()
                    .h(px(inner * 9. / 16.))
                    .rounded(radius)
                    .bg(colors.muted)
                    .child(preview(w, PANEL_THUMB_EDGE, radius, cx))
                    .when(self.is_active(w), |d| d.child(active_pill(&colors))),
            )
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child(w.title.clone()),
            )
            .child(chips);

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
                section("Display", &colors)
                    .child(Select::new(&self.target).aria_label("Display"))
                    .child(
                        Button::new("apply")
                            .label("Set as wallpaper")
                            .w_full()
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
            )
            .child(
                section("Playback", &colors)
                    .when(is_video, |d| {
                        d.child(
                            setting_row("Volume", Slider::new(&self.volume).aria_label("Volume"))
                                .child(readout(format!("{volume:.0}%"), muted))
                                .child(
                                    Button::new("muted")
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::IconSm)
                                        .aria_label(if p.muted { "Unmute" } else { "Mute" })
                                        .child(
                                            lucide(if p.muted {
                                                LucideIcon::VolumeX
                                            } else {
                                                LucideIcon::Volume2
                                            })
                                            .size(px(16.))
                                            .text_color(if p.muted {
                                                colors.foreground
                                            } else {
                                                muted
                                            }),
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.update_playback(|p| p.muted = !p.muted, cx);
                                        })),
                                ),
                        )
                    })
                    .child(
                        setting_row(
                            "Speed",
                            Slider::new(&self.speed).aria_label("Playback speed"),
                        )
                        .child(readout(format!("{speed:.2}x"), muted))
                        // Room for the mute button above, so the sliders end together.
                        .when(is_video, |d| d.child(div().flex_none().w(px(28.)))),
                    )
                    .child(setting_row(
                        "Scaling",
                        Select::new(&self.scaling).aria_label("Scaling"),
                    )),
            )
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx);
        let (colors, font) = (theme.colors, theme.fonts.body.clone());
        let error_radius = theme.radius.md;
        let columns = Self::columns(window);
        let rows = self.visible.len().div_ceil(columns.0);

        let grid = if rows == 0 {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(dim_mushroom(4., &colors).mb(px(UNIT)))
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::BOLD)
                        .child("Nothing sprouted here"),
                )
                .child(div().text_sm().text_color(colors.muted_foreground).child(
                    "No wallpapers match. Install some from the Steam Workshop, then Rescan.",
                ))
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
            .pt(px(UNIT))
            .into_any_element()
        };

        // Client-side decorations: rounded corners unless tiled.
        let radii = window_corner_radii(window, cx);
        let content = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .font_family(font)
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .child(self.render_title_bar(cx))
            .child(self.render_toolbar(cx))
            .when_some(self.error.clone(), |d, e| {
                d.child(
                    div()
                        .mx(px(GAP))
                        .mb(px(UNIT))
                        .px(px(UNIT * 1.5))
                        .py(px(UNIT))
                        .rounded(error_radius)
                        .bg(colors.destructive.opacity(0.12))
                        .text_sm()
                        .text_color(colors.destructive)
                        .child(e),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(grid)
                    .child(self.render_panel(cx)),
            );
        window_border().child(content)
    }
}

fn preview(w: &Wallpaper, edge: u32, radius: Pixels, cx: &App) -> AnyElement {
    let colors = UiTheme::read(cx).colors;
    match &w.preview {
        // Absolute so the image's natural size never drives layout.
        Some(path) => img(thumbnail(path.clone(), edge))
            .absolute()
            .inset_0()
            .size_full()
            .rounded(radius)
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        None => div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_xs()
            .text_color(colors.muted_foreground)
            .child(dim_mushroom(2., &colors))
            .child("No preview")
            .into_any_element(),
    }
}

/// Icons for the kinds that play; the rest keep their name.
fn kind_icon(kind: Kind) -> Option<LucideIcon> {
    match kind {
        Kind::Video => Some(LucideIcon::Film),
        Kind::Image => Some(LucideIcon::Image),
        _ => None,
    }
}

/// The mark, unlit: for empty states and missing previews.
fn dim_mushroom(scale: f32, colors: &UiColors) -> Div {
    let tone = colors.muted_foreground;
    style::mushroom(scale, tone.opacity(0.35), tone.opacity(0.2), false)
}

/// Marks a wallpaper that is assigned to a display, over its preview.
fn active_pill(colors: &UiColors) -> impl IntoElement {
    div()
        .absolute()
        .top(px(UNIT))
        .left(px(UNIT))
        .flex()
        .items_center()
        .gap_1p5()
        .h(px(20.))
        .px_2()
        .rounded_full()
        .bg(black().opacity(0.6))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.foreground)
        .child(
            div()
                .size_1p5()
                .rounded_full()
                .bg(colors.success)
                .shadow(style::glow(colors.success, 6.)),
        )
        .child("Active")
}

/// A small label followed by a hairline that runs to the edge.
fn section(title: &'static str, colors: &UiColors) -> Div {
    div().flex().flex_col().gap(px(UNIT * 1.5)).child(
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.muted_foreground)
            .child(title)
            .child(div().flex_1().h(px(1.)).bg(colors.border)),
    )
}

/// A label, then a control that fills the rest of the row.
fn setting_row(label: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(UNIT * 1.5))
        .h(px(32.))
        .text_sm()
        .child(div().flex_none().w(px(56.)).child(label))
        .child(div().flex_1().min_w_0().child(control))
}

/// A slider's value, right-aligned so the sliders above and below line up.
fn readout(value: String, muted: impl Into<Hsla>) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(40.))
        .flex()
        .justify_end()
        .text_sm()
        .text_color(muted)
        .child(value)
}
