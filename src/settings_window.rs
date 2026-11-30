//! The settings window: each control reads and writes `settings` directly.

use std::rc::Rc;

use global_hotkey::hotkey::HotKey;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{InlineToken, InlineTokenContext, Input, InputContent, InputEvent, InputState, InputToken};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::settings::{self, AreaSelection, Capture, ColorFormat, Preview, SaveFormat, WindowBackground};

actions!(settings_window, [CloseSettings]);

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx, [KeyBinding::new(crate::keys("cmd-w"), CloseSettings, Some("SettingsWindow"))]);
}

/// The system's own shortcuts, read again whenever the settings window comes forward, since
/// they change in the system's settings.
#[derive(Default)]
pub struct SystemShortcuts(pub Vec<crate::mac::SystemShortcut>);

impl Global for SystemShortcuts {}

pub fn refresh_system_shortcuts(cx: &mut App) {
    cx.set_global(SystemShortcuts(crate::mac::system_shortcuts()));
}

/// What to do about the system's shortcut on `keys`, when it has one.
pub fn system_conflict(keys: &str, cx: &App) -> Option<String> {
    let all = &cx.try_global::<SystemShortcuts>()?.0;
    Some(conflict(keys, crate::mac::system_shortcut(all, keys)?))
}

fn conflict(keys: &str, taken: &crate::mac::SystemShortcut) -> String {
    let uses = format!("{} uses {} for “{}”", crate::platform_text("macOS", "Windows"), pretty(keys), taken.name);
    #[cfg(windows)]
    return match taken.switch {
        Some(switch) => format!("{uses}. Turn off “{switch}” in Kiri's Hotkeys settings."),
        None => format!("{uses}, so Kiri may not get it."),
    };
    #[cfg(target_os = "linux")]
    return uses;
    // No section: it isn't in Apple's table.
    #[cfg(target_os = "macos")]
    match taken.section.as_str() {
        "" => format!("{uses}. Turn it off in Keyboard Shortcuts."),
        section => format!("{uses}. Turn it off in Keyboard Shortcuts › {section}."),
    }
}

/// Screen and Area hotkeys on the system's screenshot keys.
pub const SYSTEM_KEYS: (&str, &str) = if cfg!(windows) { ("shift+printscreen", "printscreen") } else { ("shift+cmd+3", "shift+cmd+4") };

/// Gives Capture Screen and Capture Area `(screen, area)`; `SYSTEM_KEYS` turns those off in the system first.
pub fn set_capture_keys((screen, area): (&str, &str), cx: &mut App) {
    if (screen, area) == SYSTEM_KEYS && let Err(err) = crate::mac::release_screenshot_keys() {
        let whose = crate::platform_text("the macOS shortcuts", "Snipping Tool on Print Screen");
        crate::toast::show(format!("Couldn't turn off {whose}: {err}"), cx);
    }
    refresh_system_shortcuts(cx);
    settings::update(cx, |s| {
        s.hotkeys.insert(Capture::Fullscreen, Some(screen.into()));
        s.hotkeys.insert(Capture::Area, Some(area.into()));
    });
}

pub fn login_switch() -> Switch {
    Switch::new("login").checked(settings::launch_at_login()).on_click(|v, window, cx| {
        crate::set_launch_at_login(*v, cx);
        window.refresh();
    })
}

pub struct Open(pub AnyWindowHandle);

impl Global for Open {}

pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<Open>().map(|o| o.0)
        && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        cx.activate(true);
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(820.), px(640.)), cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("Kiri Settings".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(20.), px(20.))),
        }),
        window_background: WindowBackgroundAppearance::Blurred,
        window_min_size: Some(size(px(680.), px(420.))),
        focus: true,
        show: true,
        ..Default::default()
    };
    let opened = crate::open_window(options, cx, |window, cx| {
        let view = cx.new(|cx| SettingsWindow::new(window, cx));
        window.focus(&view.read(cx).focus.clone(), cx);
        crate::mac::set_on_top(window, settings::get(cx).editor_on_top);
        view
    });
    if let Ok((handle, _)) = opened {
        cx.set_global(Open(handle));
    }
    cx.activate(true);
}

pub struct SettingsWindow {
    focus: FocusHandle,
    page: usize,
    search: Entity<InputState>,
    solid: Entity<ColorPickerState>,
    file_name: Entity<InputState>,
    max_height: Entity<InputState>,
    speed: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        refresh_system_shortcuts(cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings…"));
        let template = settings::get(cx).file_name.clone();
        let file_name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(settings::FILE_NAME);
            input.set_value(name_content(&template), window, cx);
            input
        });
        let color = settings::get(cx).window_background_color;
        let solid = cx.new(|cx| ColorPickerState::new(window, cx).default_value(rgb(color)));
        let height = settings::get(cx).scroll_max_height;
        let max_height = cx.new(|cx| InputState::new(window, cx).default_value(height.to_string()));
        let speed = settings::get(cx).scroll_speed as f32;
        let speed = cx.new(|_| SliderState::new().min(1.).max(5.).step(1.).default_value(speed));
        let subscriptions = vec![
            // Closing the window mid-recording skips the recorder's focus-out, which turns them back on.
            cx.on_release(|_, cx| {
                crate::reload_hotkeys(cx);
            }),
            // Import replaces settings under the fields that keep their own text.
            cx.observe_global_in::<settings::Current>(window, |this, window, cx| {
                let s = settings::get(cx).clone();
                if this.file_name.read(cx).value() != s.file_name.as_str() {
                    this.file_name.update(cx, |input, cx| input.set_value(name_content(&s.file_name), window, cx));
                }
                if this.solid.read(cx).value().map(rgb_u32) != Some(s.window_background_color) {
                    this.solid.update(cx, |picker, cx| picker.set_value(rgb(s.window_background_color), window, cx));
                }
                if parse_height(&this.max_height.read(cx).value()) != Some(s.scroll_max_height) && !this.max_height.focus_handle(cx).is_focused(window) {
                    this.max_height.update(cx, |input, cx| input.set_value(s.scroll_max_height.to_string(), window, cx));
                }
                if this.speed.read(cx).value().start() != s.scroll_speed as f32 {
                    this.speed.update(cx, |slider, cx| slider.set_value(s.scroll_speed as f32, window, cx));
                }
                cx.notify();
            }),
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    refresh_system_shortcuts(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe_in(&file_name, window, |_, input, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    settings::update(cx, |s| s.file_name = value);
                }
                // Fields typed by hand turn into tokens once editing ends: mid-edit it would fight undo.
                InputEvent::Blur => {
                    let value = input.read(cx).value();
                    if input.read(cx).tokens().len() != settings::name_fields(&value).len() {
                        input.update(cx, |input, cx| input.set_value(name_content(&value), window, cx));
                    }
                }
                _ => {}
            }),
            cx.subscribe(&solid, |_, _, e: &ColorPickerEvent, cx| {
                if let ColorPickerEvent::Change(Some(c)) = e {
                    let c = rgb_u32(*c);
                    settings::update(cx, |s| s.window_background_color = c);
                }
            }),
            cx.subscribe_in(&max_height, window, |_, input, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    if let Some(v) = parse_height(&input.read(cx).value()) {
                        settings::update(cx, |s| s.scroll_max_height = v);
                    }
                }
                InputEvent::Blur => {
                    let v = settings::get(cx).scroll_max_height.to_string();
                    input.update(cx, |input, cx| input.set_value(v, window, cx));
                }
                _ => {}
            }),
            cx.subscribe(&speed, |_, _, e: &SliderEvent, cx| {
                let (SliderEvent::Change(v) | SliderEvent::Release(v)) = e;
                let v = v.start().round() as u32;
                if settings::get(cx).scroll_speed != v {
                    settings::update(cx, |s| s.scroll_speed = v);
                }
            }),
        ];
        Self { focus: cx.focus_handle(), page: 0, search, solid, file_name, max_height, speed, _subscriptions: subscriptions }
    }
}

fn name_token(field: usize) -> InlineToken {
    let (code, name) = settings::NAME_FIELDS[field];
    InlineToken::new(code, code).with_label(name)
}

/// A file-name template with its named fields as tokens. The text stays the strftime template.
fn name_content(template: &str) -> InputContent {
    settings::name_fields(template).into_iter().fold(InputContent::new(template.to_string()), |content, (range, field)| {
        content.clone().with_token(range, name_token(field)).unwrap_or(content)
    })
}

fn name_chip(token: &InlineTokenContext, cx: &App) -> InputToken {
    let theme = cx.theme();
    let chip = InputToken::new(token).rounded(px(5.)).text_color(theme.primary);
    match token.is_selected() {
        true => chip,
        false => chip.bg(theme.primary.opacity(0.14)).border_color(theme.primary.opacity(0.28)),
    }
}

/// The template as text and tokens, over the fields that can go into it. A click adds one at the caret.
fn name_builder(input: &Entity<InputState>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let fields = settings::NAME_FIELDS.iter().enumerate().map(|(n, (code, name))| {
        let input = input.clone();
        h_flex()
            .id(("name-field", n))
            .h(px(24.))
            .px_2()
            .gap_1p5()
            .rounded(px(6.))
            .bg(theme.secondary)
            .hover(|s| s.bg(theme.secondary_hover))
            .active(|s| s.bg(theme.secondary_active))
            .text_xs()
            .cursor_pointer()
            .child(*name)
            .child(div().text_color(theme.muted_foreground).child(crate::mac::strftime(code)))
            .on_click(move |_, window, cx| {
                input.update(cx, |input, cx| {
                    let _ = input.replace_with_token(name_token(n), window, cx);
                    input.focus(window, cx);
                })
            })
    });
    v_flex()
        .pb_3()
        .gap_2()
        .child(Input::new(input).small().w_full().token(|token, _, cx| name_chip(token, cx)))
        .child(h_flex().flex_wrap().gap_1p5().children(fields))
        .into_any_element()
}

/// Short heights would end most captures at the first screen.
fn parse_height(text: &str) -> Option<u32> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    digits.parse().ok().filter(|v| (1_000..=1_000_000).contains(v))
}

fn rgb_u32(c: Hsla) -> u32 {
    let c = c.to_rgb();
    let ch = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    ch(c.r) << 16 | ch(c.g) << 8 | ch(c.b)
}

struct Page {
    title: &'static str,
    icon: IconName,
    groups: Vec<Group>,
}

struct Group {
    title: Option<&'static str>,
    description: Option<&'static str>,
    rows: Vec<Row>,
}

struct Row {
    title: SharedString,
    description: Option<SharedString>,
    /// The description is a problem to fix.
    alert: bool,
    control: AnyElement,
    /// Something too wide for the control's place, across the card under the row.
    below: Option<AnyElement>,
    disabled: bool,
    hidden: bool,
}

fn group(title: impl Into<Option<&'static str>>, rows: impl IntoIterator<Item = Row>) -> Group {
    Group { title: title.into(), description: None, rows: rows.into_iter().filter(|r| !r.hidden).collect() }
}

fn row(title: impl Into<SharedString>, control: impl IntoElement) -> Row {
    Row { title: title.into(), description: None, alert: false, control: control.into_any_element(), below: None, disabled: false, hidden: false }
}

impl Row {
    fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    fn alert(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self.alert = true;
        self
    }

    fn below(mut self, element: AnyElement) -> Self {
        self.below = Some(element);
        self
    }

    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// For settings that do nothing outside macOS.
    fn mac_only(mut self) -> Self {
        self.hidden = !cfg!(target_os = "macos");
        self
    }

    /// For settings of what a Wayland session doesn't let Kiri do itself.
    fn direct_only(mut self) -> Self {
        self.hidden |= !crate::direct_screen();
        self
    }
}

fn toggle(id: &'static str, get: fn(&settings::Settings) -> bool, set: fn(&mut settings::Settings, bool), cx: &App) -> AnyElement {
    Switch::new(id)
        .checked(get(settings::get(cx)))
        .on_click(move |v, _, cx| settings::update(cx, |s| set(s, *v)))
        .into_any_element()
}

fn dropdown(id: impl Into<ElementId>, labels: Vec<SharedString>, selected: Option<usize>, pick: impl Fn(usize, &mut App) + 'static) -> AnyElement {
    let pick = Rc::new(pick);
    let label = selected.and_then(|i| labels.get(i).cloned()).unwrap_or_else(|| "—".into());
    Button::new(id)
        .label(label)
        .ghost()
        .small()
        .dropdown_caret(true)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let scrollable = labels.len() > 12;
            labels
                .iter()
                .enumerate()
                .fold(menu, |menu, (i, label)| {
                    let pick = pick.clone();
                    menu.item(PopupMenuItem::new(label.clone()).checked(selected == Some(i)).on_click(move |_, _, cx| pick(i, cx)))
                })
                .scrollable(scrollable)
        })
        .into_any_element()
}

fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &'static [(T, &'static str)],
    get: fn(&settings::Settings) -> T,
    set: fn(&mut settings::Settings, T),
    cx: &App,
) -> AnyElement {
    let now = get(settings::get(cx));
    dropdown(
        id,
        options.iter().map(|(_, l)| SharedString::from(*l)).collect(),
        options.iter().position(|(o, _)| *o == now),
        move |i, cx| settings::update(cx, |s| set(s, options[i].0)),
    )
}

/// Presets for a number, keeping a value set by hand in the settings file.
fn preset(
    id: &'static str,
    presets: &[u32],
    unit: impl Fn(u32) -> String,
    get: fn(&settings::Settings) -> u32,
    set: fn(&mut settings::Settings, u32),
    cx: &App,
) -> AnyElement {
    let now = get(settings::get(cx));
    let mut values = presets.to_vec();
    if !values.contains(&now) {
        values.push(now);
        values.sort();
    }
    dropdown(
        id,
        values.iter().map(|&v| unit(v).into()).collect(),
        values.iter().position(|&v| v == now),
        move |i, cx| settings::update(cx, |s| set(s, values[i])),
    )
}

fn button(id: &'static str, label: &'static str, on_click: impl Fn(&mut App) + 'static) -> Button {
    Button::new(id).label(label).outline().small().on_click(move |_, _, cx| on_click(cx))
}

const SAVE_FORMATS: &[(SaveFormat, &str)] = &[
    (SaveFormat::Auto, "Auto (PNG or JPEG)"),
    (SaveFormat::Png, "PNG"),
    (SaveFormat::WebP, "WebP"),
    (SaveFormat::Avif, "AVIF"),
];
const HIDE_AFTER: &[(u32, &str)] = &[(0, "Manually"), (3, "After 3 seconds"), (5, "After 5 seconds"), (10, "After 10 seconds")];
const SELECTIONS: &[(AreaSelection, &str)] = &[(AreaSelection::System, "macOS"), (AreaSelection::Kiri, "Kiri")];
const CMD_Q: &[(settings::CmdQ, &str)] = &[
    (settings::CmdQ::Ask, "Ask"),
    (settings::CmdQ::Quit, "Quits Kiri"),
    (settings::CmdQ::CloseWindow, "Closes the window"),
];

fn general(file_name: &Entity<InputState>, cx: &App) -> Page {
    let now = settings::get(cx);
    let dir = now.save_dir();
    let dir = match std::env::var_os("HOME").and_then(|home| dir.strip_prefix(home).ok().map(|p| p.to_path_buf())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    };
    let folder = button("folder", "Choose…", |cx| {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Choose".into()) });
        cx.spawn(async move |cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                cx.update(|cx| settings::update(cx, |s| s.save_folder = Some(dir)));
            }
        })
        .detach();
    });
    Page {
        title: "General",
        icon: IconName::Settings,
        groups: vec![
            group(
                None,
                [
                    row("Launch at login", login_switch()),
                    row("Appearance", appearance_picker(64., cx)),
                    row("Check for updates automatically", toggle("updates", |s| s.auto_update, |s, v| s.auto_update = v, cx))
                        .description(format!(
                            "Checks GitHub once a day. A red dot on the {} icon means a new version is out. This is {}.",
                            crate::platform_text("menu bar", "tray"),
                            env!("CARGO_PKG_VERSION")
                        )),
                ],
            ),
            group(
                "After capture",
                [
                    row("Show", toggle("show", |s| s.after_show, |s, v| s.after_show = v, cx)),
                    row("Copy to clipboard", toggle("copy", |s| s.after_copy, |s, v| s.after_copy = v, cx)),
                    row("Save to folder", toggle("save", |s| s.after_save, |s, v| s.after_save = v, cx)),
                    row("Show in", preview_picker(cx))
                        .description("The thumbnail is a small card with Copy, Save, Edit, and Pin."),
                    row("Hide thumbnail", choice("hide", HIDE_AFTER, |s| s.thumbnail_seconds, |s, v| s.thumbnail_seconds = v, cx))
                        .disabled(now.area_preview != Preview::Thumbnail),
                    row("⌘Q in Kiri's windows", choice("cmd-q", CMD_Q, |s| s.cmd_q, |s, v| s.cmd_q = v, cx)).mac_only(),
                    row("Confirm saving", toggle("confirm", |s| s.confirmations, |s, v| s.confirmations = v, cx))
                        .description("A short toast with the folder after saving. Errors always show."),
                ],
            ),
            group(
                "Saving",
                [
                    row("Save folder", folder).description(dir),
                    row("File name", button("reset-name", "Reset", |cx| settings::update(cx, |s| s.file_name = settings::FILE_NAME.into())))
                        .description(format!("Saves as “{}”", crate::settings::file_stem(&now.file_name)))
                        .below(name_builder(file_name, cx)),
                    row("Save format", choice("format", SAVE_FORMATS, |s| s.save_format, |s, v| s.save_format = v, cx)).description(match now.save_format {
                        SaveFormat::Auto => "Saves a JPEG when it is smaller, which suits photos. Transparent images stay PNG.",
                        SaveFormat::Png => "Every pixel as captured. Opens anywhere.",
                        SaveFormat::WebP => "Every pixel as captured, in about half the size of a PNG.",
                        SaveFormat::Avif => "The smallest file, close to the original. Takes longer to save, and very large images stay PNG.",
                        SaveFormat::Jpeg => "Always a JPEG. Transparency turns white.",
                    }),
                    row(crate::platform_text("Downscale Retina screenshots", "Downscale high-DPI screenshots"), toggle("downscale", |s| s.downscale_retina, |s, v| s.downscale_retina = v, cx))
                        .description("Copy and save at one pixel per point."),
                ],
            ),
        ],
    }
}

fn capture(solid: &Entity<ColorPickerState>, max_height: &Entity<InputState>, speed: &Entity<SliderState>, cx: &App) -> Page {
    let now = settings::get(cx);
    Page {
        title: "Capture",
        icon: IconName::Camera,
        groups: vec![
            group(
                "Area",
                [
                    row("Selection", choice("selection", SELECTIONS, |s| s.area_selection, |s, v| s.area_selection = v, cx))
                        .description(
                            "macOS selects the same way as ⇧⌘4. Kiri magnifies the screen while Z is held, moves the pointer with the arrow keys by a point or by a pixel with ⌥, remembers the area for Repeat Area Capture, and has the options below.",
                        )
                        .mac_only(),
                    row("Freeze the screen while selecting", toggle("freeze", |s| s.freeze_screen, |s, v| s.freeze_screen = v, cx))
                        .description("Selects on a still of the moment you pressed the hotkey, so menus and hover states stay put.")
                        .disabled(!now.kiri_selects())
                        .direct_only(),
                ],
            ),
            group(
                "Screen",
                [row("All displays in one image", toggle("all-displays", |s| s.fullscreen_all_displays, |s, v| s.fullscreen_all_displays = v, cx))
                    .description("Capture Screen takes every display as they are arranged, instead of the one under the pointer.")
                    // X11 reports every monitor as one display.
                    .disabled(cx.displays().len() < 2 && !cfg!(target_os = "linux"))
                    .direct_only()],
            ),
            group(
                "Windows",
                [
                    row("Window background", background_picker(cx)).direct_only(),
                    row("Solid color", ColorPicker::new(solid).small().anchor(Anchor::TopRight))
                        .disabled(now.window_background != WindowBackground::Solid)
                        .direct_only(),
                ],
            ),
            group(
                "Delayed screenshot",
                [row(
                    "Delay",
                    preset("delay", &[1, 2, 3, 5, 10, 15, 30, 60], |v| format!("{v} s"), |s| s.delay_seconds, |s, v| s.delay_seconds = v, cx),
                )],
            ),
            group(
                "Scrolling capture",
                [
                    row("Max height", Input::new(max_height).small().w(px(110.)).suffix("px")).direct_only(),
                    row(
                        "Speed",
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Slow")
                            .child(div().w(px(160.)).child(Slider::new(speed).horizontal()))
                            .child("Fast"),
                    )
                    .description("Faster scrolls further between frames. Slow down for pages that load as you scroll.")
                    .disabled(now.scroll_manual)
                    .direct_only(),
                    row("Scroll by hand", toggle("manual", |s| s.scroll_manual, |s, v| s.scroll_manual = v, cx))
                        .description(crate::platform_text(
                            "Kiri stitches while you scroll, for apps that ignore automatic scrolling. Doesn't need Accessibility.",
                            "Kiri stitches while you scroll, for apps that ignore automatic scrolling.",
                        ))
                        .direct_only(),
                    row("Reverse scroll direction", toggle("reverse", |s| s.scroll_reverse, |s, v| s.scroll_reverse = v, cx))
                        .description(crate::platform_text("For apps like Mos or Scroll Reverser that invert the wheel.", "For tools that invert the mouse wheel."))
                        .direct_only(),
                ],
            ),
        ],
    }
}

fn editor(cx: &App) -> Page {
    let on_top = Switch::new("on-top").checked(settings::get(cx).editor_on_top).on_click(|v, _, cx| {
        settings::update(cx, |s| s.editor_on_top = *v);
        // Deferred: this window is mid-update, and it changes level too.
        cx.defer(crate::editor::apply_on_top);
    });
    Page {
        title: "Editor",
        icon: IconName::Pen,
        groups: vec![
            group(
                "Esc closes the editor and",
                [
                    row("Copies the image", toggle("esc-copy", |s| s.esc_copies, |s, v| s.esc_copies = v, cx)),
                    row("Saves the image", toggle("esc-save", |s| s.esc_saves, |s, v| s.esc_saves = v, cx)),
                ],
            ),
            group("Window", [row("Always on top", on_top)]),
            group(
                "Tools",
                [row("Open with the last tool", toggle("last-tool", |s| s.reopen_last_tool, |s, v| s.reopen_last_tool = v, cx))
                    .description("Off, the editor opens with Select.")],
            ),
            group(
                "Canvas",
                [
                    row("Measure in pixels", toggle("unit", |s| s.unit_px, |s, v| s.unit_px = v, cx))
                        .description("Points by default. P toggles it in the editor."),
                    row("Reverse wheel zoom", toggle("wheel", |s| s.reverse_wheel_zoom, |s, v| s.reverse_wheel_zoom = v, cx)),
                    row("Color format", choice("color-format", ColorFormat::OPTIONS, |s| s.color_format, |s, v| s.color_format = v, cx))
                        .description("What Tab copies from the color under the cursor."),
                ],
            ),
        ],
    }
}

fn hotkeys(window: &mut Window, cx: &mut App) -> Page {
    #[cfg(not(target_os = "linux"))]
    let system = h_flex()
        .gap_2()
        .children(KEYBOARD_SETTINGS.map(|url| button("keyboard", "Open Keyboard Shortcuts", move |cx| cx.open_url(url))))
        .child(button("system-keys", crate::platform_text("Use ⇧⌘3 and ⇧⌘4", "Use Print Screen"), |cx| {
            set_capture_keys(SYSTEM_KEYS, cx);
            crate::rebind_hotkeys(cx);
        }));
    let all = cx.try_global::<SystemShortcuts>().map(|s| s.0.clone()).unwrap_or_default();
    let keys = Capture::ALL
        .into_iter()
        .filter(|capture| capture.available())
        .map(|capture| {
            let taken = settings::get(cx).hotkey(capture).and_then(|keys| Some((crate::mac::system_shortcut(&all, &keys)?, keys)));
            let recorder = recorder(capture, window, cx);
            let Some((taken, keys)) = taken else { return row(capture.label(), recorder) };
            let open = KEYBOARD_SETTINGS.map(|url| {
                Button::new(("open-keyboard", capture as usize)).label("Open Settings").outline().small().on_click(move |_, _, cx| cx.open_url(url))
            });
            row(capture.label(), h_flex().gap_2().children(open).child(recorder)).alert(conflict(&keys, taken))
        })
        .collect::<Vec<_>>();
    Page {
        title: "Hotkeys",
        icon: if cfg!(target_os = "macos") { IconName::Command } else { IconName::Keyboard },
        groups: vec![
            Group {
                description: Some(if crate::direct_screen() {
                    "Click a shortcut, then press the new keys. Esc clears it, a click elsewhere keeps it."
                } else {
                    "Click a shortcut, then press the new keys. The desktop may ask before it lets Kiri have them. Where it can't, add a shortcut in its keyboard settings that runs kiri --capture area."
                }),
                ..group(None, keys)
            },
            #[cfg(not(target_os = "linux"))]
            group(
                "System shortcuts",
                std::iter::once(row(crate::platform_text("Screenshots in macOS", "Print Screen"), system).description(crate::platform_text(
                    "Use ⇧⌘3 and ⇧⌘4 turns those off in macOS and gives them to Capture Screen and Capture Area.",
                    "Use Print Screen stops it opening Snipping Tool and gives it to Capture Area, and Shift+PrtScn to Capture Screen.",
                )))
                .chain(snipping_row()),
            ),
        ],
    }
}

/// Where the system's screenshot shortcuts turn off. Windows moves its Print Screen switch between
/// releases, so Kiri has its own instead.
pub const KEYBOARD_SETTINGS: Option<&str> =
    if cfg!(target_os = "macos") { Some("x-apple.systempreferences:com.apple.Keyboard-Settings.extension?Shortcuts") } else { None };

#[cfg(windows)]
fn snipping_row() -> Option<Row> {
    let switch = Switch::new("snipping").checked(crate::mac::snipping_on_print_screen()).on_click(|v, window, cx| {
        if let Err(err) = crate::mac::set_snipping_on_print_screen(*v) {
            crate::toast::show(format!("Couldn't change Print Screen: {err}"), cx);
        }
        refresh_system_shortcuts(cx);
        crate::rebind_hotkeys(cx);
        window.refresh();
    });
    Some(row(crate::mac::SNIPPING_SWITCH, switch).description("Windows' “Use the Print screen key to open screen capture”. Off, Kiri can take Print Screen."))
}

#[cfg(target_os = "macos")]
fn snipping_row() -> Option<Row> {
    None
}

struct Recording(Option<Capture>);

impl Global for Recording {}

struct Recorder {
    focus: FocusHandle,
    _subscriptions: [Subscription; 2],
}

/// Kiri's and macOS's global shortcuts are off while recording, so pressing a bound
/// shortcut records it instead of starting a capture.
fn recorder(capture: Capture, window: &mut Window, cx: &mut App) -> AnyElement {
    let state = window.use_keyed_state(("recorder", capture as usize), cx, |window, cx| {
        let focus = cx.focus_handle();
        let suspend = cx.on_focus_in(&focus, window, move |_, window, cx| {
            cx.set_global(Recording(Some(capture)));
            crate::suspend_hotkeys(cx);
            #[cfg(windows)]
            watch_print_screen(capture, window, cx);
            #[cfg(not(windows))]
            let _ = window;
        });
        let restore = cx.on_focus_out(&focus, window, move |_, _, _, cx| {
            // Focus-in of the next recorder may run first; then it owns the suspension.
            if cx.try_global::<Recording>().is_some_and(|r| r.0 != Some(capture)) {
                return;
            }
            cx.set_global(Recording(None));
            crate::rebind_hotkeys(cx);
        });
        Recorder { focus, _subscriptions: [suspend, restore] }
    });
    let focus = state.read(cx).focus.clone();
    let recording = focus.is_focused(window);
    let keys = settings::get(cx).hotkey(capture);
    let label = match &keys {
        _ if recording => "Press keys…".to_string(),
        Some(keys) => pretty(keys),
        None => "Record".to_string(),
    };
    let theme = cx.theme();
    let group = SharedString::from(format!("hotkey-{}", capture as usize));
    let clear = keys.is_some().then(|| {
        div().invisible().group_hover(group.clone(), |s| s.visible()).child(
            Button::new(("clear-hotkey", capture as usize))
                .icon(Icon::new(IconName::X))
                .ghost()
                .xsmall()
                .tooltip("Clear")
                .on_click(move |_, window, cx| {
                    settings::update(cx, |s| s.hotkeys.insert(capture, None));
                    // While a recorder has the global shortcuts off, its focus-out turns them back on.
                    if cx.try_global::<Recording>().is_some_and(|r| r.0.is_some()) {
                        window.blur(cx);
                    } else {
                        crate::rebind_hotkeys(cx);
                    }
                }),
        )
    });
    let field = div()
        .id(("hotkey", capture as usize))
        .track_focus(&focus)
        .h(px(28.))
        .min_w(px(64.))
        .px_2p5()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.radius)
        .border_1()
        .border_color(if recording { theme.ring } else { transparent_black() })
        .bg(if keys.is_some() || recording { theme.secondary } else { transparent_black() })
        .hover(|s| s.bg(theme.secondary_hover))
        .text_sm()
        .text_color(if recording || keys.is_none() { theme.muted_foreground } else { theme.foreground })
        .cursor_pointer()
        .child(label)
        .on_click(move |_, window, cx| focus.focus(window, cx))
        .on_key_down(move |e: &KeyDownEvent, window, cx| {
            cx.stop_propagation();
            let k = &e.keystroke;
            let mut m = k.modifiers;
            let done = match k.key.as_str() {
                key if key == "escape" || matches!(key, "backspace" | "delete") && !(m.control || m.alt || m.shift || m.platform) => {
                    settings::update(cx, |s| s.hotkeys.insert(capture, None));
                    true
                }
                key if m.control || m.alt || m.platform || key.starts_with('f') && key.len() > 1 => {
                    #[cfg(not(windows))]
                    let physical = unshift(key).map(|key| (key, true));
                    #[cfg(windows)]
                    let physical = match key.chars().count() {
                        1 => crate::mac::held_key().or_else(|| crate::mac::physical_key(key)),
                        _ => None,
                    };
                    let key = match physical {
                        Some((key, shift)) => {
                            m.shift |= shift;
                            key
                        }
                        None => key,
                    };
                    let mut parts = Vec::new();
                    for (on, name) in [(m.control, "ctrl"), (m.alt, "alt"), (m.shift, "shift"), (m.platform, crate::platform_text("cmd", "super"))] {
                        if on {
                            parts.push(name);
                        }
                    }
                    parts.push(key);
                    let keys = parts.join("+");
                    if keys.parse::<HotKey>().is_err() {
                        crate::toast::show(format!("{} can't be a global shortcut", pretty(&keys)), cx);
                        return;
                    }
                    if !cx.all_bindings_for_input(std::slice::from_ref(k)).is_empty() {
                        crate::toast::show(format!("{} is also a Kiri shortcut. The global one wins.", pretty(&keys)), cx);
                    }
                    settings::update(cx, |s| s.hotkeys.insert(capture, Some(keys)));
                    true
                }
                _ => false,
            };
            if done {
                window.blur(cx);
            }
        });
    h_flex().group(group).gap_1().children(clear).child(field).into_any_element()
}

/// Windows posts no key-down for Print Screen, so GPUI never sees it; a listening recorder polls it.
#[cfg(windows)]
fn watch_print_screen(capture: Capture, window: &mut Window, cx: &mut Context<Recorder>) {
    // Clears a press from before recording.
    let _ = crate::mac::print_screen_pressed();
    cx.spawn_in(window, async move |_, cx| {
        loop {
            cx.background_executor().timer(std::time::Duration::from_millis(25)).await;
            let done = cx.update(|window, cx| {
                if cx.try_global::<Recording>().is_none_or(|r| r.0 != Some(capture)) {
                    return true;
                }
                let Some(keys) = crate::mac::print_screen_pressed() else { return false };
                settings::update(cx, |s| s.hotkeys.insert(capture, Some(keys)));
                window.blur(cx);
                true
            });
            if done.unwrap_or(true) {
                break;
            }
        }
    })
    .detach();
}

/// macOS reports Shift-9 as "(", while a global hotkey names the physical key.
#[cfg(not(windows))]
fn unshift(key: &str) -> Option<&'static str> {
    const PAIRS: [(&str, &str); 21] = [
        ("!", "1"), ("@", "2"), ("#", "3"), ("$", "4"), ("%", "5"), ("^", "6"), ("&", "7"), ("*", "8"), ("(", "9"), (")", "0"),
        ("_", "-"), ("+", "="), ("{", "["), ("}", "]"), ("|", "\\"), (":", ";"), ("\"", "'"), ("<", ","), (">", "."), ("?", "/"), ("~", "`"),
    ];
    PAIRS.iter().find(|(shifted, _)| *shifted == key).map(|(_, plain)| *plain)
}

/// All four modifiers at once: what a Hyper key holds down, as set up in Raycast or Karabiner.
const HYPER: &str = "✦";

pub fn pretty(keys: &str) -> String {
    if !cfg!(target_os = "macos") {
        return pretty_windows(keys);
    }
    const MODIFIERS: [(&str, &str); 4] = [("ctrl", "⌃"), ("alt", "⌥"), ("shift", "⇧"), ("cmd", "⌘")];
    let parts: Vec<&str> = keys.split('+').collect();
    let hyper = MODIFIERS.iter().all(|(name, _)| parts.contains(name));
    let mut text = if hyper { HYPER.to_string() } else { String::new() };
    for part in parts {
        match MODIFIERS.iter().find(|(name, _)| *name == part) {
            Some(_) if hyper => {}
            Some((_, symbol)) => text.push_str(symbol),
            None if part == "space" => text.push_str(" Space"),
            None => text.push_str(&part.to_uppercase()),
        }
    }
    text
}

/// As Windows writes shortcuts: "Win+Ctrl+Shift+2", "PrtScn". Linux desktops call Win Super.
fn pretty_windows(keys: &str) -> String {
    const MODIFIERS: [(&[&str], &str); 4] =
        [(&["super", "cmd", "meta"], crate::os_text("Win", "Win", "Super")), (&["ctrl", "control"], "Ctrl"), (&["alt", "option"], "Alt"), (&["shift"], "Shift")];
    let parts: Vec<String> = keys.split('+').map(|p| p.to_ascii_lowercase()).collect();
    let modifier = |p: &str| MODIFIERS.iter().any(|(names, _)| names.contains(&p));
    let key = parts.iter().find(|p| !modifier(p)).map(|key| match key.as_str() {
        "printscreen" => "PrtScn".to_string(),
        "escape" => "Esc".to_string(),
        "pageup" => "Page Up".to_string(),
        "pagedown" => "Page Down".to_string(),
        k => k[..1].to_uppercase() + &k[1..],
    });
    let held: Vec<&str> =
        MODIFIERS.iter().filter(|(names, _)| parts.iter().any(|p| names.contains(&p.as_str()))).map(|(_, name)| *name).collect();
    let held = if held.len() == MODIFIERS.len() { vec![HYPER] } else { held };
    held.into_iter().map(str::to_string).chain(key).collect::<Vec<_>>().join("+")
}

fn advanced(cx: &App) -> Page {
    let code = settings::get(cx).ocr_languages.first().cloned().unwrap_or_default();
    let languages = crate::ocr::languages();
    let language = dropdown(
        "ocr-language",
        std::iter::once(SharedString::from("Automatic")).chain(languages.iter().map(|(_, l)| SharedString::from(l.clone()))).collect(),
        Some(languages.iter().position(|(c, _)| *c == code).map_or(0, |i| i + 1)),
        |i, cx| {
            let code = i.checked_sub(1).and_then(|i| crate::ocr::languages().get(i)).map(|(c, _)| c.clone());
            settings::update(cx, |s| s.ocr_languages = code.into_iter().collect());
        },
    );
    let file = h_flex()
        .gap_2()
        .child(button("reveal", crate::os_text("Show in Finder", "Show in Explorer", "Show in Files"), |cx| {
            let path = settings::path();
            if !path.exists() {
                settings::update(cx, |_| {});
            }
            cx.reveal_path(&path);
        }))
        .child(button("export", "Export…", |cx| {
            let rx = cx.prompt_for_new_path(&crate::mac::desktop_dir(), Some("Kiri settings.json"));
            cx.spawn(async move |cx| {
                if let Ok(Ok(Some(path))) = rx.await {
                    cx.update(|cx| {
                        if let Err(err) = settings::export(&path, cx) {
                            crate::toast::show(format!("Couldn't export: {err}"), cx);
                        }
                    });
                }
            })
            .detach();
        }))
        .child(button("import", "Import…", |cx| {
            let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
            cx.spawn(async move |cx| {
                if let Ok(Ok(Some(paths))) = rx.await
                    && let Some(path) = paths.into_iter().next()
                {
                    cx.update(|cx| match settings::import(&path, cx) {
                        Ok(()) => {
                            crate::rebind_hotkeys(cx);
                            crate::apply_appearance(cx);
                            crate::editor::apply_on_top(cx);
                        }
                        Err(err) => crate::toast::show(format!("Couldn't import: {err}"), cx),
                    });
                }
            })
            .detach();
        }));
    Page {
        title: "Advanced",
        icon: IconName::Wrench,
        groups: vec![
            group(
                "Text recognition",
                [
                    row("Primary language", language),
                    row("Remove line breaks", toggle("join-lines", |s| s.ocr_join_lines, |s, v| s.ocr_join_lines = v, cx)),
                ],
            ),
            group(
                "Automation",
                [row(
                    "Allow kiri --capture",
                    toggle("automation", |s| s.automation, |s, v| s.automation = v, cx),
                )
                .description(crate::platform_text(
                    "Lets scripts, Shortcuts, and launchers run captures, as in kiri --capture area.",
                    "Lets scripts and launchers run captures, as in kiri --capture area.",
                ))],
            ),
            group("Settings file", [row("Your settings as JSON", file)]),
        ],
    }
}

const SIDEBAR_W: f32 = 232.;

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = [general(&self.file_name, cx), capture(&self.solid, &self.max_height, &self.speed, cx), editor(cx), hotkeys(window, cx), advanced(cx)];
        let query = self.search.read(cx).value().trim().to_lowercase();
        let theme = cx.theme().clone();

        let sidebar = v_flex()
            .w(px(SIDEBAR_W))
            .h_full()
            .flex_none()
            .px(px(10.))
            .pt(px(52.))
            .gap(px(2.))
            .bg(theme.sidebar)
            .child(
                div().mb(px(14.)).child(
                    Input::new(&self.search)
                        .appearance(false)
                        .prefix(Icon::new(IconName::Search).small().text_color(theme.muted_foreground))
                        .h(px(32.))
                        .px_3()
                        .rounded_full()
                        .bg(theme.foreground.opacity(0.08)),
                ),
            )
            .children(pages.iter().enumerate().map(|(i, page)| {
                let active = query.is_empty() && i == self.page;
                h_flex()
                    .id(("page", i))
                    .h(px(32.))
                    .px(px(6.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .text_sm()
                    .when(active, |s| s.bg(theme.sidebar_accent))
                    .hover(|s| s.bg(theme.sidebar_accent.opacity(0.6)))
                    .child(tile(page.icon))
                    .child(page.title)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.page = i;
                        this.search.update(cx, |s, cx| s.set_value("", window, cx));
                        cx.notify();
                    }))
            }));

        let groups: Vec<(Option<SharedString>, Group)> = if query.is_empty() {
            let page = pages.into_iter().nth(self.page).unwrap();
            page.groups.into_iter().filter(|g| !g.rows.is_empty()).map(|g| (g.title.map(SharedString::from), g)).collect()
        } else {
            pages
                .into_iter()
                .flat_map(|page| {
                    let query = query.clone();
                    page.groups.into_iter().filter_map(move |mut g| {
                        let hit = |r: &Row| {
                            r.title.to_lowercase().contains(&query) || r.description.as_ref().is_some_and(|d| d.to_lowercase().contains(&query))
                        };
                        g.rows.retain(hit);
                        let title = match g.title {
                            Some(t) => format!("{} › {t}", page.title),
                            None => page.title.to_string(),
                        };
                        (!g.rows.is_empty()).then(|| (Some(title.into()), Group { description: None, ..g }))
                    })
                })
                .collect()
        };
        let empty = groups.is_empty();

        let content = div()
            .id("settings-content")
            .flex_1()
            .h_full()
            .min_w_0()
            .overflow_y_scroll()
            .bg(theme.background)
            .child(
                v_flex()
                    .px_4()
                    .pt(px(52.))
                    .pb_6()
                    .children(groups.into_iter().enumerate().map(|(i, (title, g))| card(i, title, g, &theme)))
                    .when(empty, |s| {
                        s.child(div().pt_16().w_full().text_center().text_sm().text_color(theme.muted_foreground).child("No matching settings"))
                    }),
            );

        // The titlebar is transparent, so this band stands in for it.
        let titlebar = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(44.))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move());
        // The caption buttons sit over the content, so the band covers what scrolls under them.
        #[cfg(not(target_os = "macos"))]
        let titlebar = titlebar.window_control_area(WindowControlArea::Drag).flex().child(div().w(px(SIDEBAR_W + 1.)).flex_none()).child(
            div().flex_1().h_full().flex().justify_end().bg(theme.background).child(crate::mac::caption_buttons(window, cx)),
        );

        h_flex()
            .relative()
            .size_full()
            .text_color(theme.foreground)
            .key_context("SettingsWindow")
            .track_focus(&self.focus)
            .on_action(|_: &CloseSettings, window, _| window.remove_window())
            .child(sidebar)
            .child(div().w_px().h_full().bg(theme.border))
            .child(content)
            .child(titlebar)
    }
}

fn tile(icon: IconName) -> impl IntoElement {
    div()
        .size(px(22.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(0x696B6E))
        .bg(linear_gradient(180., linear_color_stop(rgb(0x4A4C4F), 0.), linear_color_stop(rgb(0x313336), 1.)))
        .child(Icon::new(icon).size(px(14.)).text_color(white()))
}

fn card(i: usize, title: Option<SharedString>, group: Group, theme: &gpui_kit::component::Theme) -> impl IntoElement {
    let rows = group.rows.into_iter().enumerate().map(|(j, row)| {
        let line = h_flex()
            .min_h(px(47.))
            .py_2()
            .gap_4()
            .justify_between()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(row.title))
                    .when_some(row.description, |s, d| {
                        s.child(div().text_xs().text_color(if row.alert { theme.danger } else { theme.muted_foreground }).child(d))
                    }),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(row.control)
                    .when(row.disabled, |s| s.child(div().absolute().inset_0().occlude())),
            );
        v_flex()
            .when(j > 0, |s| s.border_t_1().border_color(theme.border))
            .when(row.disabled, |s| s.opacity(0.4))
            .child(line)
            .children(row.below)
    });
    v_flex()
        .when(i > 0, |s| s.mt_4())
        .when_some(title, |s, t| s.child(div().px_3().pt_2().pb_2().text_sm().child(t)))
        .when_some(group.description, |s, d| s.child(div().px_3().pb_2().text_xs().text_color(theme.muted_foreground).child(d)))
        .child(v_flex().px_3().rounded(px(12.)).bg(theme.group_box).children(rows))
}

const APPEARANCES: [(settings::Appearance, &str); 3] =
    [(settings::Appearance::System, "System"), (settings::Appearance::Light, "Light"), (settings::Appearance::Dark, "Dark")];

/// Options as small drawings `width` wide, each with its label underneath.
fn pictures<T: Copy + PartialEq + 'static>(
    options: impl IntoIterator<Item = (T, &'static str, AnyElement)>,
    now: T,
    width: f32,
    pick: impl Fn(T, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let pick = Rc::new(pick);
    // Labels can be wider than the drawings, so every column takes the same width.
    h_flex()
        .children(options.into_iter().map(|(value, label, drawing)| {
            let selected = value == now;
            let pick = pick.clone();
            v_flex()
                .id(label)
                .w(px(width + 18.))
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .child(
                    div()
                        .p(px(2.))
                        .rounded(px(9.))
                        .border_2()
                        .border_color(if selected { theme.ring } else { transparent_black() })
                        .child(drawing),
                )
                .child(div().text_xs().whitespace_nowrap().text_color(if selected { theme.foreground } else { theme.muted_foreground }).child(label))
                .on_click(move |_, _, cx| pick(value, cx))
        }))
        .into_any_element()
}

/// System, Light, and Dark as small drawings of a Kiri window, `width` wide each.
pub fn appearance_picker(width: f32, cx: &App) -> AnyElement {
    let height = (width * 0.64).round();
    let options = APPEARANCES.into_iter().map(|(appearance, label)| {
        let drawing = match appearance {
            settings::Appearance::Light => wireframe(false, width, height).into_any_element(),
            settings::Appearance::Dark => wireframe(true, width, height).into_any_element(),
            settings::Appearance::System => {
                let half = |dark: bool| {
                    div()
                        .absolute()
                        .top_0()
                        .left(px(if dark { width / 2. } else { 0. }))
                        .w(px(width / 2.))
                        .h(px(height))
                        .overflow_hidden()
                        .child(div().absolute().top_0().left(px(if dark { -width / 2. } else { 0. })).child(wireframe(dark, width, height)))
                };
                div().relative().w(px(width)).h(px(height)).child(half(false)).child(half(true)).into_any_element()
            }
        };
        (appearance, label, drawing)
    });
    pictures(options, settings::get(cx).appearance, width, |appearance, cx| {
        settings::update(cx, |s| s.appearance = appearance);
        crate::apply_appearance(cx);
    }, cx)
}

const PICTURE: (f32, f32) = (64., 41.);

fn wallpaper() -> Background {
    linear_gradient(150., linear_color_stop(rgb(0x2F6FB5), 0.), linear_color_stop(rgb(0x7CC8B0), 1.))
}

/// A light window with its traffic lights, `w` wide.
fn mini_window(w: f32, h: f32) -> Div {
    let dot = |color: u32| div().size(px(4.)).rounded_full().bg(rgb(color));
    div()
        .w(px(w))
        .h(px(h))
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(0xD4D4D4))
        .bg(rgb(0xF5F5F5))
        .child(h_flex().gap(px(2.5)).p(px(4.)).child(dot(0xFF5F57)).child(dot(0xFEBC2E)).child(dot(0x28C840)))
}

fn background_picker(cx: &App) -> AnyElement {
    let (w, h) = PICTURE;
    let now = settings::get(cx);
    let tile = || div().relative().w(px(w)).h(px(h)).rounded(px(6.)).overflow_hidden();
    let window = || mini_window(w, h).absolute().left(px(w * 0.22)).top(px(h * 0.3)).shadow_md();
    let cell = 5.;
    let checks = v_flex().children((0..(h / cell).ceil() as usize).map(|y| {
        h_flex().children((0..(w / cell).ceil() as usize).map(move |x| {
            div().size(px(cell)).flex_none().bg(rgb(if (x + y) % 2 == 0 { 0xFFFFFF } else { 0xE4E4E4 }))
        }))
    }));
    let options = [
        (WindowBackground::Transparent, "Transparent", tile().border_1().border_color(rgb(0xDCDCDC)).child(checks).child(window())),
        (WindowBackground::Wallpaper, "Wallpaper", tile().bg(wallpaper()).child(window())),
        (WindowBackground::Solid, "Solid color", tile().bg(rgb(now.window_background_color)).border_1().border_color(rgb(0xDCDCDC)).child(window())),
        (WindowBackground::TrimShadow, "Trim shadow", tile().child(mini_window(w, h))),
    ];
    pictures(options.map(|(v, l, d)| (v, l, d.into_any_element())), now.window_background, w, |v, cx| {
        settings::update(cx, |s| s.window_background = v)
    }, cx)
}

/// The editor opens over the desktop; the thumbnail waits in the corner.
fn preview_picker(cx: &App) -> AnyElement {
    let (w, h) = PICTURE;
    let screen = || div().relative().w(px(w)).h(px(h)).rounded(px(6.)).overflow_hidden().bg(wallpaper());
    let shot = |w: f32, h: f32| div().w(px(w)).h(px(h)).rounded(px(2.)).bg(rgb(0xBFD3EA));
    let editor = mini_window(w * 0.76, h * 0.8)
        .absolute()
        .left(px(w * 0.12))
        .top(px(h * 0.1))
        .shadow_md()
        .child(div().px(px(5.)).child(shot(w * 0.76 - 12., h * 0.8 - 18.)));
    let thumbnail = div()
        .absolute()
        .right(px(4.))
        .bottom(px(4.))
        .p(px(2.))
        .rounded(px(3.))
        .bg(rgb(0xFFFFFF))
        .shadow_md()
        .child(shot(18., 12.));
    let options = [(Preview::Editor, "Editor", screen().child(editor)), (Preview::Thumbnail, "Thumbnail", screen().child(thumbnail))];
    pictures(options.map(|(v, l, d)| (v, l, d.into_any_element())), settings::get(cx).area_preview, w, |v, cx| {
        settings::update(cx, |s| s.area_preview = v)
    }, cx)
}

/// A settings window in outline: a sidebar, and a group of rows with one switch on.
fn wireframe(dark: bool, w: f32, h: f32) -> impl IntoElement {
    let (window, sidebar, group, line, accent, edge) = if dark {
        (rgb(0x131313), rgb(0x1E1E1E), rgb(0x262626), rgb(0x3A3A3A), rgb(0x4FA3F8), rgb(0x2E2E2E))
    } else {
        (rgb(0xF5F5F5), rgb(0xE6E6E6), rgb(0xFFFFFF), rgb(0xD6D6D6), rgb(0x0A84FF), rgb(0xDCDCDC))
    };
    let u = w / 100.;
    let bar = |width: f32, color: Rgba| div().w(px(width * u)).h(px(3. * u)).rounded_full().bg(color);
    let dot = |color: u32| div().size(px(3.2 * u)).rounded_full().bg(rgb(color));
    let rows = (0..3).map(move |i| {
        h_flex()
            .h(px(9. * u))
            .px(px(3. * u))
            .justify_between()
            .when(i > 0, |s| s.border_t_1().border_color(window))
            .child(bar([22., 30., 18.][i], line))
            .child(match i {
                0 => div().w(px(9. * u)).h(px(5. * u)).rounded_full().bg(accent).into_any_element(),
                1 => div().w(px(9. * u)).h(px(5. * u)).rounded_full().bg(line).into_any_element(),
                _ => bar(10., line).into_any_element(),
            })
    });
    // Content masks are rectangles, so the sidebar rounds its own corners.
    h_flex()
        .w(px(w))
        .h(px(h))
        .rounded(px(6.))
        .border_1()
        .border_color(edge)
        .bg(window)
        .child(
            v_flex()
                .w(px(30. * u))
                .h_full()
                .rounded_l(px(5.))
                .bg(sidebar)
                .p(px(4. * u))
                .gap(px(3.5 * u))
                .child(h_flex().gap(px(1.6 * u)).mb(px(2. * u)).child(dot(0xFF5F57)).child(dot(0xFEBC2E)).child(dot(0x28C840)))
                .child(div().h(px(5. * u)).px(px(2. * u)).flex().items_center().rounded(px(1.5 * u)).bg(Hsla::from(line).opacity(0.6)).child(bar(13., accent)))
                .child(div().px(px(2. * u)).child(bar(16., line)))
                .child(div().px(px(2. * u)).child(bar(11., line))),
        )
        .child(
            v_flex()
                .flex_1()
                .h_full()
                .p(px(6. * u))
                .gap(px(4. * u))
                .child(bar(20., line))
                .child(v_flex().rounded(px(2.5 * u)).bg(group).children(rows)),
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_names_keys_as_windows_does() {
        assert_eq!(super::pretty_windows("shift+ctrl+2"), "Ctrl+Shift+2");
        assert_eq!(super::pretty_windows("super+alt+o"), format!("{}+Alt+O", crate::os_text("Win", "Win", "Super")));
        assert_eq!(super::pretty_windows("shift+printscreen"), "Shift+PrtScn");
        assert_eq!(super::pretty_windows("ctrl+f5"), "Ctrl+F5");
        assert_eq!(super::pretty_windows("ctrl+alt+shift+super+b"), "✦+B");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn all_four_modifiers_are_the_hyper_key() {
        assert_eq!(super::pretty("ctrl+alt+shift+cmd+b"), "✦B");
        assert_eq!(super::pretty("shift+cmd+alt+ctrl+space"), "✦ Space");
        assert_eq!(super::pretty("ctrl+alt+cmd+o"), "⌃⌥⌘O");
        assert_eq!(super::pretty("shift+cmd+2"), "⇧⌘2");
    }
}
