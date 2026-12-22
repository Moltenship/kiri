//! The capture overlay: one frozen, borderless window per display. It selects an
//! area for a plain capture, OCR, or scrolling capture, or picks a window.
//!
//! On macOS it behaves like the system grabber (⇧⌘4), which the alternative uses
//! as is: Space while dragging moves the selection, Shift locks the axis the cursor
//! moves least along, Option grows it from its center, and Space before dragging
//! switches between area and window picking. Arrow keys move the pointer by a point,
//! or by a pixel with Option, and holding Z magnifies the screen around the pointer.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::tr;
use crate::mac::{self, Shot};
use crate::tiled::{PxRect, TiledImage};
use crate::window_capture::WindowInfo;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Area,
    Text,
    Scroll { up: bool },
    Window,
}

const SPACE: u16 = 49;
const TAB: u16 = 48;
const LEFT: u16 = 123;
const RIGHT: u16 = 124;
const DOWN: u16 = 125;
const UP: u16 = 126;
const Z: u16 = 6;

/// How much holding Z magnifies, as in the alternative.
const ZOOM: f32 = 10.;
/// How far the magnified still is scaled here, with hard pixel edges. GPUI only scales
/// smoothly, so it does the rest, and the blur stays a fifth of a pixel wide.
const SHARP: u32 = 5;

/// The still magnified around `anchor` while Z is held. Pointer positions map back through
/// it, so everything else keeps working in display points.
struct Zoom {
    anchor: Point<Pixels>,
    /// The part of the still in view, in display points.
    area: Bounds<Pixels>,
    image: Arc<RenderImage>,
}

/// Where a display point shows while the view is magnified around `anchor`.
fn shown(anchor: Point<Pixels>, p: Point<Pixels>) -> Point<Pixels> {
    point(anchor.x + (p.x - anchor.x) * ZOOM, anchor.y + (p.y - anchor.y) * ZOOM)
}

/// The display point a pointer at `at` aims at in the magnified view, on the still's pixel grid.
fn aim(anchor: Point<Pixels>, at: Point<Pixels>, scale: f32) -> Point<Pixels> {
    let on_grid = |anchor: Pixels, at: Pixels| px(((anchor + (at - anchor) / ZOOM).as_f32() * scale).round() / scale);
    point(on_grid(anchor.x, at.x), on_grid(anchor.y, at.y))
}

/// `bgra` scaled up `k` times with hard pixel edges.
fn magnify(bgra: &[u8], w: u32, k: u32) -> Vec<u8> {
    let (row_len, k) = (w as usize * 4, k as usize);
    let mut out = Vec::with_capacity(bgra.len() * k * k);
    for row in bgra.chunks_exact(row_len) {
        let start = out.len();
        for pixel in row.chunks_exact(4) {
            for _ in 0..k {
                out.extend_from_slice(pixel);
            }
        }
        for _ in 1..k {
            out.extend_from_within(start..start + row_len * k);
        }
    }
    out
}

#[derive(Default)]
struct Session {
    windows: Vec<AnyWindowHandle>,
    /// The display and global rect of the last area capture, for Repeat Area.
    last_area: Option<(u32, (f32, f32, f32, f32))>,
    /// The editor window that asked for this capture with Add Capture.
    add_to: Option<AnyWindowHandle>,
}

impl Global for Session {}

pub fn last_area(cx: &App) -> Option<(u32, (f32, f32, f32, f32))> {
    cx.try_global::<Session>().and_then(|s| s.last_area)
}

/// One overlay per display; a display with a `Shot` shows that still, one without shows the live screen.
pub fn start(screens: Vec<(u32, Option<Shot>)>, mode: Mode, targets: Vec<WindowInfo>, hotkey_at: Instant, add_to: Option<AnyWindowHandle>, cx: &mut App) {
    close_all(cx);
    if mode == Mode::Window && targets.is_empty() {
        crate::toast::show(tr!("No windows to capture. Try Capture Screen instead"), cx);
        return;
    }
    let first_paint = Rc::new(Cell::new(Some(hotkey_at)));
    let targets = Rc::new(targets);
    let mut windows = Vec::new();
    for (display, shot) in screens {
        let (w, h) = mac::display_points(display);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(w), px(h))))),
            titlebar: None,
            kind: WindowKind::PopUp,
            display_id: Some(DisplayId::new(display as u64)),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            focus: true,
            show: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let first_paint = first_paint.clone();
        let targets = targets.clone();
        let opened = crate::open_clear_window(options, cx, |window, cx| {
            let overlay = cx.new(|cx| Overlay::new(display, (w, h), shot, mode, targets, first_paint, cx.focus_handle()));
            window.focus(&overlay.read(cx).focus.clone(), cx);
            overlay
        });
        match opened {
            Ok((handle, _)) => {
                // After open, so GPUI's own show does not reorder the window again.
                let _ = handle.update(cx, |_, window, _| {
                    mac::make_overlay(window, display);
                });
                windows.push(handle);
            }
            Err(err) => eprintln!("kiri: overlay window failed: {err:#}"),
        }
    }
    // The overlay is a non-activating panel; activating Kiri would repaint the front app as inactive.
    if !windows.is_empty() {
        crate::grab_escape(true, cx);
    }
    let last_area = last_area(cx);
    cx.set_global(Session { windows, last_area, add_to });
}

pub fn close_all(cx: &mut App) {
    let windows = cx.try_global::<Session>().map(|s| s.windows.clone()).unwrap_or_default();
    for handle in &windows {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    if !windows.is_empty() {
        crate::grab_escape(false, cx);
    }
    let last_area = last_area(cx);
    cx.set_global(Session { windows: Vec::new(), last_area, add_to: None });
}

pub struct Overlay {
    display: u32,
    origin: (f32, f32),
    /// The display's size in points.
    size: (f32, f32),
    /// Pixels per point of `image`.
    scale: f32,
    mode: Mode,
    /// The still shown while selecting, when the screen is frozen.
    image: Option<TiledImage>,
    zoom: Option<Zoom>,
    /// Zoomed stills that are over, until the next paint frees their textures.
    stale: Vec<Arc<RenderImage>>,
    /// Nothing of the overlay's own is drawn while the still for a zoom is taken.
    blank: bool,
    targets: Rc<Vec<WindowInfo>>,
    picking: bool,
    /// How many windows under the cursor `Tab` has skipped.
    skip: usize,
    drag: Option<Drag>,
    cursor: Option<Point<Pixels>>,
    /// Key codes that are down; see `press`.
    held: Vec<u16>,
    modifiers: Modifiers,
    first_paint: Rc<Cell<Option<Instant>>>,
    focus: FocusHandle,
}

impl Overlay {
    fn new(
        display: u32,
        size: (f32, f32),
        shot: Option<Shot>,
        mode: Mode,
        targets: Rc<Vec<WindowInfo>>,
        first_paint: Rc<Cell<Option<Instant>>>,
        focus: FocusHandle,
    ) -> Self {
        let scale = shot.as_ref().map_or(1., |s| s.scale);
        let image = shot.map(|s| TiledImage::from_bgra(s.width, s.height, &s.bgra));
        Self {
            display,
            origin: mac::display_origin(display),
            size,
            scale,
            mode,
            image,
            zoom: None,
            stale: Vec::new(),
            blank: false,
            targets,
            picking: mode == Mode::Window,
            skip: 0,
            drag: None,
            cursor: None,
            held: Vec::new(),
            modifiers: Modifiers::default(),
            first_paint,
            focus,
        }
    }

    fn selection(&self) -> Option<Bounds<Pixels>> {
        let (a, b) = (self.drag?.anchor, self.drag?.corner);
        let (w, h) = self.size;
        let clamp = |v: Pixels, max: f32| px(v.as_f32().clamp(0., max));
        Some(Bounds::from_corners(
            point(clamp(a.x.min(b.x), w), clamp(a.y.min(b.y), h)),
            point(clamp(a.x.max(b.x), w), clamp(a.y.max(b.y), h)),
        ))
    }

    fn track(&mut self, cursor: Point<Pixels>, cx: &mut Context<Self>) {
        if self.picking && self.cursor.is_some_and(|c| c != cursor) {
            self.skip = 0;
        }
        self.cursor = Some(cursor);
        if let Some(drag) = &mut self.drag {
            drag.update(cursor, self.held.contains(&SPACE), self.modifiers.shift, self.modifiers.alt);
        }
        cx.notify();
    }

    /// Returns false for a key that is already down. The panel gets each key-down
    /// twice and never a key-up, so the key itself is watched until it is released.
    fn press(&mut self, code: u16, cx: &mut Context<Self>) -> bool {
        if self.held.contains(&code) {
            return false;
        }
        self.held.push(code);
        cx.spawn(async move |this, cx| {
            while mac::key_pressed(code) {
                cx.background_executor().timer(Duration::from_millis(20)).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.held.retain(|&c| c != code);
                if code == Z {
                    this.zoom_out();
                }
                this.refresh(cx);
            });
        })
        .detach();
        true
    }

    /// Arrow keys move the pointer by `(dx, dy)`, before or during a drag, and repeat
    /// while held. Repeat is timed here because the panel's own key repeat arrives doubled.
    fn nudge(&mut self, code: u16, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if !self.press(code, cx) {
            return;
        }
        self.step(dx, dy, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(350)).await;
            while mac::key_pressed(code) {
                if this.update(cx, |this, cx| this.step(dx, dy, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(Duration::from_millis(30)).await;
            }
        })
        .detach();
    }

    fn step(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        let Some(c) = self.cursor else { return };
        let (w, h) = self.size;
        let to = point(px((c.x.as_f32() + dx).clamp(0., w - 1.)), px((c.y.as_f32() + dy).clamp(0., h - 1.)));
        let at = self.shown(to);
        mac::warp_cursor(self.display, self.origin.0 + at.x.as_f32(), self.origin.1 + at.y.as_f32());
        self.track(to, cx);
    }

    /// Where a display point shows in the window.
    fn shown(&self, p: Point<Pixels>) -> Point<Pixels> {
        self.zoom.as_ref().map_or(p, |zoom| shown(zoom.anchor, p))
    }

    /// The display point a pointer position in the window stands for.
    fn aimed(&self, at: Point<Pixels>) -> Point<Pixels> {
        self.zoom.as_ref().map_or(at, |zoom| aim(zoom.anchor, at, self.scale))
    }

    fn zoom_in(&mut self, cx: &mut Context<Self>) {
        let Some(anchor) = self.cursor else { return };
        let Some(image) = &self.image else { return self.freeze(cx) };
        let (s, (w, h)) = (self.scale, self.size);
        // A tenth of the display stays in view, with the anchor where it was.
        let (x, y) = (anchor.x.as_f32() * (1. - 1. / ZOOM), anchor.y.as_f32() * (1. - 1. / ZOOM));
        let (x0, y0) = (((x * s).floor() as u32).min(image.width - 1), ((y * s).floor() as u32).min(image.height - 1));
        let (x1, y1) = ((((x + w / ZOOM) * s).ceil() as u32).min(image.width), (((y + h / ZOOM) * s).ceil() as u32).min(image.height));
        let rect = PxRect { x: x0, y: y0, w: x1.saturating_sub(x0).max(1), h: y1.saturating_sub(y0).max(1) };
        let pixels = magnify(&image.read(rect), rect.w, SHARP);
        self.zoom = Some(Zoom {
            anchor,
            area: Bounds::new(point(px(x0 as f32 / s), px(y0 as f32 / s)), size(px(rect.w as f32 / s), px(rect.h as f32 / s))),
            image: Arc::new(crate::tiled::frame_image(rect.w * SHARP, rect.h * SHARP, pixels)),
        });
        cx.notify();
    }

    /// The pointer goes to what it aimed at, so the selection doesn't jump.
    fn zoom_out(&mut self) {
        let Some(zoom) = self.zoom.take() else { return };
        self.stale.push(zoom.image);
        if let Some(c) = self.cursor {
            mac::warp_cursor(self.display, self.origin.0 + c.x.as_f32(), self.origin.1 + c.y.as_f32());
        }
    }

    /// A zoom needs a still. On a live screen it is taken now, and the selection goes on over it.
    fn freeze(&mut self, cx: &mut Context<Self>) {
        if self.blank {
            return;
        }
        self.blank = true;
        cx.notify();
        let display = self.display;
        cx.spawn(async move |this, cx| {
            // Lets the window server show the emptied overlay before the frame is taken.
            cx.background_executor().timer(Duration::from_millis(60)).await;
            let shot = mac::capture_display(display).await;
            let _ = this.update(cx, |this, cx| {
                this.blank = false;
                if let Some(shot) = shot {
                    this.scale = shot.scale;
                    this.image = Some(TiledImage::from_bgra(shot.width, shot.height, &shot.bgra));
                    if this.held.contains(&Z) {
                        this.zoom_in(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.cursor {
            Some(c) => self.track(c, cx),
            None => cx.notify(),
        }
    }

    /// The window under the cursor, in this display's local points.
    fn target(&self) -> Option<(&WindowInfo, Bounds<Pixels>)> {
        let c = self.cursor?;
        let (gx, gy) = (self.origin.0 + c.x.as_f32(), self.origin.1 + c.y.as_f32());
        let under: Vec<_> = self
            .targets
            .iter()
            .filter(|w| {
                let (x, y, ww, hh) = w.frame;
                gx >= x && gx < x + ww && gy >= y && gy < y + hh
            })
            .collect();
        let w = *under.get(self.skip % under.len().max(1))?;
        let (x, y, ww, hh) = w.frame;
        Some((w, Bounds::new(point(px(x - self.origin.0), px(y - self.origin.1)), size(px(ww), px(hh)))))
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        if self.picking {
            return self.finish_window(cx);
        }
        let Some(sel) = self.selection() else { return };
        let (x, y, w, h) = (sel.origin.x.as_f32(), sel.origin.y.as_f32(), sel.size.width.as_f32(), sel.size.height.as_f32());
        if w < 2. || h < 2. {
            // A click without a drag does nothing, like the system grabber.
            self.drag = None;
            cx.notify();
            return;
        }
        let (display, mode, s) = (self.display, self.mode, self.scale);
        let global = (self.origin.0 + x, self.origin.1 + y, w, h);
        let frozen = self.image.as_ref().map(|image| {
            let px = |v: f32| (v * s).round().max(0.) as u32;
            let (px_x, px_y) = (px(x).min(image.width - 1), px(y).min(image.height - 1));
            let rect = PxRect { x: px_x, y: px_y, w: px(w).min(image.width - px_x), h: px(h).min(image.height - px_y) };
            mac::Shot { display, width: rect.w, height: rect.h, scale: s, bgra: image.read(rect) }
        });
        // App-level defer: a window can't be updated from inside its own `window.defer`.
        cx.defer(move |cx| {
            let add_to = cx.global_mut::<Session>().add_to.take();
            close_all(cx);
            if let Mode::Scroll { up } = mode {
                return crate::scrolling::start(global, display, up, cx);
            }
            match frozen {
                Some(shot) => finish_area(mode, global, shot, add_to, cx),
                None => cx
                    .spawn(async move |cx| {
                        // Lets the window server drop the overlay before the frame is taken.
                        let settle = if cfg!(target_os = "macos") { 40 } else { 120 };
                        cx.background_executor().timer(Duration::from_millis(settle)).await;
                        let Some(shot) = mac::capture_area(display, global).await else {
                            return cx.update(|cx| crate::toast::show(tr!("Couldn't capture the screen"), cx));
                        };
                        cx.update(|cx| finish_area(mode, global, shot, add_to, cx));
                    })
                    .detach(),
            }
        });
    }

    fn finish_window(&mut self, cx: &mut Context<Self>) {
        let Some((target, _)) = self.target() else { return };
        let id = target.id;
        let (background, color) = crate::window_style(cx);
        cx.defer(move |cx| {
            let add_to = cx.global_mut::<Session>().add_to.take();
            close_all(cx);
            cx.spawn(async move |cx| {
                let shot = crate::window_capture::capture(id, background, color).await;
                cx.update(|cx| match shot {
                    Some(shot) => hand_over(shot, add_to, cx),
                    None => crate::toast::show(tr!("Couldn't capture that window"), cx),
                });
            })
            .detach();
        });
    }
}

/// `area` is where the shot was taken, in global points.
fn finish_area(mode: Mode, area: (f32, f32, f32, f32), shot: mac::Shot, add_to: Option<AnyWindowHandle>, cx: &mut App) {
    if mode == Mode::Text {
        return crate::ocr::recognize_and_copy(shot.bgra, shot.width, shot.height, cx);
    }
    cx.global_mut::<Session>().last_area = Some((shot.display, area));
    hand_over(shot, add_to, cx);
}

fn hand_over(shot: mac::Shot, add_to: Option<AnyWindowHandle>, cx: &mut App) {
    match add_to {
        Some(editor) => {
            let image = TiledImage::from_bgra(shot.width, shot.height, &shot.bgra);
            crate::editor::add_capture(editor, image, shot.scale, cx)
        }
        None => crate::deliver_shot(shot, cx),
    }
}

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.stale.drain(..) {
            let _ = window.drop_image(image);
        }
        let tiles: Vec<(PxRect, Arc<RenderImage>)> =
            self.image.iter().flat_map(|image| image.tiles().map(|(r, t)| (r, t.clone()))).collect();
        let scale = self.scale;
        let picking = self.picking;
        let selection = if picking { self.target().map(|(_, b)| b) } else { self.selection() };
        let cursor = self.cursor;
        let first_paint = self.first_paint.clone();
        let blank = self.blank;
        let zoom = self.zoom.as_ref().map(|zoom| (zoom.area, zoom.image.clone()));
        // Where things are drawn: display points, magnified while zoomed.
        let anchor = self.zoom.as_ref().map(|zoom| zoom.anchor);
        let place = move |p: Point<Pixels>| anchor.map_or(p, |anchor| shown(anchor, p));

        let label = match (picking, selection, cursor) {
            (true, _, Some(c)) => self.target().map(|(w, _)| {
                let name = if w.title.is_empty() { w.app.clone() } else { format!("{} — {}", w.app, w.title) };
                (c, name)
            }),
            _ => None,
        };
        let numbers = match (picking, selection, cursor) {
            (false, Some(sel), Some(_)) => Some([sel.size.width, sel.size.height]),
            (false, None, Some(c)) => Some([c.x, c.y]),
            _ => None,
        }
        .map(|n| n.map(|v| v.as_f32().round() as i32));
        // Without the system's screenshot cursor, the numbers it would carry go by the pointer.
        let label = label.or_else(|| match (mac::has_screenshot_cursor(), numbers, cursor) {
            (false, Some([a, b]), Some(c)) => Some((c, format!("{a}\n{b}"))),
            _ => None,
        });
        let label = label.filter(|_| !blank).map(|(c, text)| (place(c), text));
        let hint = match self.mode {
            Mode::Text => Some(tr!("Select text or a QR code")),
            Mode::Scroll { .. } if crate::settings::get(cx).scroll_manual => Some(tr!("Select the area, then scroll it slowly · Esc stops")),
            Mode::Scroll { .. } => Some(tr!("Select the area to scroll · Hands off the mouse until it stops · Esc stops")),
            Mode::Window => Some(tr!("Click a window · Tab for the one behind · Space for an area")),
            Mode::Area => None,
        }
        .filter(|_| !blank);

        div()
            .track_focus(&self.focus)
            .size_full()
            .relative()
            // GPUI's cursor only when the system's is missing: setting one makes GPUI rebuild
            // the cursor rects, which would drop the system cursor put in at paint.
            .when(!mac::has_screenshot_cursor(), |d| {
                d.cursor(if picking { CursorStyle::PointingHand } else { CursorStyle::Crosshair })
            })
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                // A point, or a pixel with Option.
                let step = if e.keystroke.modifiers.alt { 1. / window.scale_factor() } else { 1. };
                match e.keystroke.key.as_str() {
                    "tab" if this.picking && this.press(TAB, cx) => {
                        this.skip += 1;
                        cx.notify();
                    }
                    "left" => this.nudge(LEFT, -step, 0., cx),
                    "right" => this.nudge(RIGHT, step, 0., cx),
                    "up" => this.nudge(UP, 0., -step, cx),
                    "down" => this.nudge(DOWN, 0., step, cx),
                    "space" if this.press(SPACE, cx) => {
                        if this.drag.is_none() && matches!(this.mode, Mode::Area | Mode::Window) {
                            this.picking = !this.picking;
                            this.skip = 0;
                        }
                        this.refresh(cx);
                    }
                    // The key itself rather than its letter, so it works in every keyboard layout.
                    _ if !this.picking && mac::key_pressed(Z) && this.press(Z, cx) => {
                        this.cursor.get_or_insert(window.mouse_position());
                        this.zoom_in(cx)
                    }
                    _ => {}
                }
            }))
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.defer(close_all))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.modifiers = e.modifiers;
                    let at = this.aimed(e.position);
                    if !this.picking {
                        this.drag = Some(Drag::new(at));
                    }
                    this.track(at, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                // Keys go to the key window, so it follows the pointer across displays.
                if !window.is_window_active() {
                    mac::make_key(window);
                }
                this.modifiers = e.modifiers;
                this.track(this.aimed(e.position), cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, _, cx| {
                    this.track(this.aimed(e.position), cx);
                    this.finish(cx);
                }),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        mac::set_screenshot_cursor(window, picking, numbers);
                        let zoomed = zoom.is_some();
                        match zoom {
                            Some((area, image)) => {
                                let b = Bounds::from_corners(place(area.origin), place(area.bottom_right()));
                                let _ = window.paint_image(b, b, Corners::default(), image, 0, false);
                            }
                            None => {
                                for (r, tile) in tiles {
                                    let b = Bounds::new(
                                        point(px(r.x as f32 / scale), px(r.y as f32 / scale)),
                                        size(px(r.w as f32 / scale), px(r.h as f32 / scale)),
                                    );
                                    let _ = window.paint_image(b, b, Corners::default(), tile, 0, false);
                                }
                            }
                        }
                        if let Some(sel) = selection.filter(|_| !blank) {
                            let tint = if picking { hsla(0.58, 0.9, 0.6, 0.3) } else { hsla(0., 0., 0.5, 0.2) };
                            window.paint_quad(fill(Bounds::from_corners(place(sel.origin), place(sel.bottom_right())), tint));
                        }
                        // The pointer sits between pixels while zoomed; the lines show the edge it aims at.
                        if let Some(c) = cursor.filter(|_| zoomed && !picking).map(place) {
                            let view = window.viewport_size();
                            for (shift, shade) in [(-0.5, 0.), (0., 1.)] {
                                let color = hsla(0., 0., shade, 0.6);
                                window.paint_quad(fill(Bounds::new(point(c.x + px(shift), px(0.)), size(px(0.5), view.height)), color));
                                window.paint_quad(fill(Bounds::new(point(px(0.), c.y + px(shift)), size(view.width, px(0.5))), color));
                            }
                        }
                        if let Some(at) = first_paint.take() {
                            eprintln!("kiri: hotkey → overlay painted in {} ms", at.elapsed().as_millis());
                        }
                    },
                )
                .size_full(),
            )
            .children(hint.map(|hint| {
                div().absolute().top(px(48.)).w_full().flex().justify_center().child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(hsla(0., 0., 0.08, 0.82))
                        .text_color(hsla(0., 0., 1., 0.95))
                        .text_sm()
                        .child(hint),
                )
            }))
            .children(label.map(|(c, text)| {
                div()
                    .absolute()
                    .left(c.x + px(14.))
                    .top(c.y + px(14.))
                    .px_1p5()
                    .py(px(2.))
                    .rounded(cx.theme().radius)
                    .bg(hsla(0., 0., 0.08, 0.72))
                    .text_color(hsla(0., 0., 1., 0.95))
                    .text_xs()
                    .line_height(px(14.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .children(text.lines().map(|l| div().child(l.to_string())).collect::<Vec<_>>())
            }))
    }
}

/// A selection drag: `anchor` stays put and `corner` follows the cursor.
#[derive(Clone, Copy, Debug)]
struct Drag {
    anchor: Point<Pixels>,
    corner: Point<Pixels>,
    cursor: Point<Pixels>,
    lock: Lock,
    /// Set while Option is held: the selection grows around it.
    center: Option<Point<Pixels>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Lock {
    Off,
    /// Shift is down but the cursor hasn't shown which way it is going yet.
    Pending(Point<Pixels>),
    /// Only this axis follows the cursor.
    X,
    Y,
}

impl Drag {
    fn new(at: Point<Pixels>) -> Self {
        Self { anchor: at, corner: at, cursor: at, lock: Lock::Off, center: None }
    }

    fn update(&mut self, cursor: Point<Pixels>, space: bool, shift: bool, alt: bool) {
        let d = cursor - self.cursor;
        self.cursor = cursor;
        if space {
            self.anchor += d;
            self.corner += d;
            self.center = self.center.map(|c| c + d);
            if let Lock::Pending(p) = &mut self.lock {
                *p += d;
            }
            return;
        }
        self.lock = match (shift, self.lock) {
            (false, _) => Lock::Off,
            (true, Lock::Off) => Lock::Pending(cursor),
            (true, Lock::Pending(p)) => {
                let (dx, dy) = ((cursor.x - p.x).abs(), (cursor.y - p.y).abs());
                match dx.max(dy) < px(3.) {
                    true => Lock::Pending(p),
                    false if dx >= dy => Lock::X,
                    false => Lock::Y,
                }
            }
            (true, lock) => lock,
        };
        self.corner = match self.lock {
            Lock::Off => cursor,
            Lock::Pending(_) => self.corner,
            Lock::X => point(cursor.x, self.corner.y),
            Lock::Y => point(self.corner.x, cursor.y),
        };
        self.center = match (alt, self.center) {
            (false, _) => None,
            (true, None) => Some(point((self.anchor.x + self.corner.x) / 2., (self.anchor.y + self.corner.y) / 2.)),
            (true, c) => c,
        };
        if let Some(c) = self.center {
            self.anchor = point(c.x * 2. - self.corner.x, c.y * 2. - self.corner.y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Drag, aim, magnify, shown};
    use gpui_kit::{Pixels, Point, point, px};

    #[test]
    fn a_zoomed_pointer_aims_at_pixel_edges_and_back() {
        let anchor = p(100., 50.);
        assert_eq!(aim(anchor, anchor, 2.), anchor);
        // 23 points right of the anchor is 2.3 magnified, on a half-point pixel grid.
        assert_eq!(aim(anchor, p(123., 50.), 2.), p(102.5, 50.));
        assert_eq!(aim(anchor, shown(anchor, p(97.5, 61.)), 2.), p(97.5, 61.));
    }

    #[test]
    fn magnify_repeats_each_pixel() {
        let bgra = [1, 1, 1, 1, 2, 2, 2, 2];
        let row = [1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2];
        assert_eq!(magnify(&bgra, 2, 2), [row, row].concat());
    }

    fn p(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    #[test]
    fn space_moves_the_whole_selection() {
        let mut d = Drag::new(p(10., 10.));
        d.update(p(50., 30.), false, false, false);
        d.update(p(70., 40.), true, false, false);
        assert_eq!((d.anchor, d.corner), (p(30., 20.), p(70., 40.)));
        d.update(p(80., 40.), false, false, false);
        assert_eq!((d.anchor, d.corner), (p(30., 20.), p(80., 40.)));
    }

    #[test]
    fn shift_locks_the_axis_moved_least() {
        let mut d = Drag::new(p(0., 0.));
        d.update(p(50., 50.), false, false, false);
        d.update(p(51., 50.), false, true, false);
        d.update(p(70., 52.), false, true, false);
        assert_eq!(d.corner, p(70., 50.));
        d.update(p(90., 80.), false, true, false);
        assert_eq!(d.corner, p(90., 50.));
        d.update(p(90., 80.), false, false, false);
        assert_eq!(d.corner, p(90., 80.));
    }

    #[test]
    fn option_grows_from_the_center() {
        let mut d = Drag::new(p(0., 0.));
        d.update(p(40., 20.), false, false, false);
        d.update(p(40., 20.), false, false, true);
        assert_eq!((d.anchor, d.corner), (p(0., 0.), p(40., 20.)));
        d.update(p(50., 30.), false, false, true);
        assert_eq!((d.anchor, d.corner), (p(-10., -10.), p(50., 30.)));
        d.update(p(60., 30.), false, false, false);
        assert_eq!((d.anchor, d.corner), (p(-10., -10.), p(60., 30.)));
    }
}
