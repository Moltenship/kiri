//! Kiri's own toast, for notes and for actions that close the window they came from.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, h_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::tr;
use crate::mac;

#[derive(Default)]
struct Current(Option<Shown>);

impl Global for Current {}

struct Shown {
    toast: Entity<Toast>,
    window: Option<AnyWindowHandle>,
    /// Dropped with the rest, so a toast hidden before it opened never does.
    _opening: Task<Option<AnyWindowHandle>>,
}

pub fn show(text: impl Into<SharedString>, cx: &mut App) {
    open(text.into(), None, Style::Note, cx);
}

/// A toast with one button; clicking it runs `run` and dismisses the toast.
pub fn with_action(
    text: impl Into<SharedString>,
    label: &'static str,
    run: impl Fn(&mut App) + 'static,
    cx: &mut App,
) {
    open(text.into(), Some((label, Rc::new(run))), Style::Note, cx);
}

/// A success, marked with a check; `action` is an optional button as in `with_action`.
pub fn done(text: impl Into<SharedString>, action: Option<Action>, cx: &mut App) {
    open(text.into(), action, Style::Done, cx);
}

pub fn saved(path: PathBuf, cx: &mut App) {
    if !crate::settings::get(cx).confirmations {
        return;
    }
    let folder = path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    let text = folder.map_or(tr!("Saved").into(), |f| tr!("Saved to {folder}", folder = f));
    done(text, Some((tr!("Show"), Rc::new(move |cx: &mut App| cx.reveal_path(&path)))), cx);
}

pub type Action = (&'static str, Rc<dyn Fn(&mut App)>);

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Note,
    Done,
    Countdown,
    Progress,
}

/// Stays up until another toast or `hide`, and updates in place; `fraction` (0 to 1) adds a bar.
pub fn progress(text: impl Into<SharedString>, fraction: Option<f32>, cx: &mut App) {
    let text = text.into();
    let shown = cx.try_global::<Current>().and_then(|c| Some(c.0.as_ref()?.toast.clone()));
    let shown = shown.filter(|toast| toast.read(cx).style == Style::Progress);
    let Some(toast) = shown.or_else(|| open(text.clone(), None, Style::Progress, cx)) else { return };
    toast.update(cx, |toast, cx| {
        toast.text = text;
        toast.fraction = fraction;
        cx.notify();
    });
}

/// The delayed-capture countdown; `hide` takes it down before the shot.
pub fn countdown(seconds: u32, cx: &mut App) {
    open(seconds.to_string().into(), None, Style::Countdown, cx);
}

pub fn hide(cx: &mut App) {
    if let Some(window) = cx.default_global::<Current>().0.take().and_then(|shown| shown.window) {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
}

fn open(text: SharedString, action: Option<Action>, style: Style, cx: &mut App) -> Option<Entity<Toast>> {
    #[cfg(target_os = "linux")]
    if !crate::direct_screen() {
        notify(text, action, style, cx);
        return None;
    }
    let big = style == Style::Countdown;
    hide(cx);
    let Some(display) = cx
        .displays()
        .into_iter()
        .find(|d| u64::from(d.id()) as u32 == mac::display_under_cursor())
        .or_else(|| cx.primary_display())
    else {
        return None;
    };
    let b = display.bounds();
    let (w, h) = if big { (px(120.), px(120.)) } else { (px(420.), px(48.)) };
    let origin = if big {
        point(b.center().x - w / 2., b.center().y - h / 2.)
    } else {
        point(b.center().x - w / 2., b.bottom() - px(140.))
    };
    let clickable = action.is_some();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(w, h)))),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        show: true,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let toast = cx.new(|_| Toast { text, action, style, fraction: None });
    let view = toast.clone();
    let _opening = crate::open_clear_window(options, cx, move |window, cx| {
        if let Some(shown) = &mut cx.default_global::<Current>().0 {
            shown.window = Some(window.window_handle());
        }
        window.defer(cx, move |window, _| mac::make_floating(window, mac::Level::Status, false, !clickable));
        view
    });
    cx.set_global(Current(Some(Shown { toast: toast.clone(), window: None, _opening })));
    if style == Style::Progress {
        return Some(toast);
    }
    let this = toast.clone();
    cx.spawn(async move |cx| {
        let ms = if clickable { 4000 } else { 1800 };
        cx.background_executor().timer(Duration::from_millis(ms)).await;
        cx.update(|cx| {
            if cx.try_global::<Current>().is_some_and(|c| c.0.as_ref().is_some_and(|shown| shown.toast == this)) {
                hide(cx);
            }
        });
    })
    .detach();
    Some(toast)
}

/// Wayland places no window where Kiri asks, so the desktop's notifications carry toasts there.
/// Those can't be updated or taken back, so the countdown stays quiet and progress shows once.
#[cfg(target_os = "linux")]
fn notify(text: SharedString, action: Option<Action>, style: Style, cx: &mut App) {
    /// The newest notification's button; an older one's does nothing.
    #[derive(Default)]
    struct Posted {
        count: u64,
        progress: bool,
        action: Option<(SharedString, Rc<dyn Fn(&mut App)>)>,
    }
    impl Global for Posted {}
    if style == Style::Countdown || (style == Style::Progress && cx.default_global::<Posted>().progress) {
        return;
    }
    if cx.default_global::<Posted>().count == 0 {
        cx.on_system_notification_response(|response, cx| {
            let posted = cx.default_global::<Posted>();
            let run = match (&response.action_id, &posted.action) {
                (Some(_), Some((tag, _))) if *tag == response.tag => posted.action.take().map(|(_, run)| run),
                _ => None,
            };
            if let Some(run) = run {
                run(cx);
            }
        });
    }
    // Sending takes a moment, and the button works only while Kiri runs.
    let up = Duration::from_secs(if action.is_some() { 10 } else { 2 });
    crate::work(cx, async move |cx| cx.background_executor().timer(up).await);
    let posted = cx.default_global::<Posted>();
    posted.count += 1;
    posted.progress = style == Style::Progress;
    let tag = SharedString::from(format!("kiri-{}", posted.count));
    let actions = action.as_ref().map(|(label, _)| SystemNotificationAction { id: "run".into(), label: (*label).into() });
    posted.action = action.map(|(_, run)| (tag.clone(), run));
    cx.show_system_notification(SystemNotification { tag, title: "Kiri".into(), body: text, actions: actions.into_iter().collect() });
}

struct Toast {
    text: SharedString,
    action: Option<Action>,
    style: Style,
    fraction: Option<f32>,
}

impl Render for Toast {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let action = self.action.clone();
        if self.style == Style::Countdown {
            return div().size_full().flex().items_center().justify_center().child(
                div()
                    .size(px(104.))
                    .rounded(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(hsla(0., 0., 0.08, 0.8))
                    .text_color(white())
                    .text_size(px(52.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .overflow_hidden()
                    .child(div().truncate().child(self.text.clone())),
            );
        }
        div().size_full().flex().items_center().justify_center().child(
            h_flex()
                .id("toast")
                .gap_2()
                .px_4()
                .py_2()
                .rounded_full()
                .bg(cx.theme().popover)
                .border_1()
                .border_color(cx.theme().border)
                .text_sm()
                .text_color(cx.theme().popover_foreground)
                .when(self.style == Style::Done, |d| {
                    d.child(Icon::new(IconName::Check).small().text_color(cx.theme().success))
                })
                .max_w(px(400.))
                .overflow_hidden()
                .child(div().truncate().child(self.text.clone()))
                .when_some(self.fraction, |d, fraction| {
                    d.child(
                        div()
                            .flex_none()
                            .w(px(72.))
                            .h(px(4.))
                            .rounded_full()
                            .bg(cx.theme().muted)
                            .child(div().h_full().rounded_full().bg(cx.theme().primary).w(px(72. * fraction.clamp(0., 1.)))),
                    )
                })
                .when_some(action, |d, (label, run)| {
                    d.child(
                        div()
                            .id("action")
                            .flex_none()
                            .px_2()
                            .rounded_full()
                            .cursor_pointer()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().primary)
                            .hover(|s| s.bg(cx.theme().muted))
                            .child(label)
                            .on_click(move |_, window, cx| {
                                window.remove_window();
                                run(cx);
                            }),
                    )
                }),
        )
    }
}
