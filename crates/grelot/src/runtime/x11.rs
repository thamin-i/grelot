#[path = "x11_interaction.rs"]
mod interaction;
use super::{
    Input, Stop, Toast,
    channel::{Permit, Port},
    content,
    discover::Discovery,
    geometry::{self, Desktop, Rect},
    id,
    layout::{self, Interaction, Prepared, Target},
    motion::{self, Sample, Tween},
};
use crate::diagnostics::Event;
use glib::{ControlFlow, IOCondition, MainContext, Priority, Source, thread_guard::ThreadGuard};
use grelot_config::{Fallback, Settings, Width};
use grelot_core::{DISPATCH_LIMIT, Id, Output, Pause, Urgency, View};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io,
    os::fd::{AsFd, AsRawFd, OwnedFd},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use x11rb::{
    COPY_FROM_PARENT,
    connection::{Connection, RequestConnection},
    protocol::{
        Event as XEvent,
        shape::{self, ConnectionExt as ShapeExt},
        xinput,
        xproto::*,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

type Result<T> = layout::Result<T>;
fn now() -> u64 {
    (glib::monotonic_time().max(0) as u64) / 1000
}

struct Atoms {
    kind: Atom,
    notification: Atom,
    opacity: Atom,
    compositor: Atom,
    clipboard: Atom,
    utf8: Atom,
    targets: Atom,
    start: Atom,
    continue_: Atom,
}
struct WindowView {
    window: Window,
    gc: Gcontext,
    toast: Toast,
    state: Interaction,
    layout: Prepared,
    placement: Rect,
    placed_expanded: bool,
    sample: Sample,
    motion: Tween<Sample>,
    progress: Option<Tween<f64>>,
    icon_start: u64,
    icon_last: u64,
    pixels: Vec<u8>,
}
struct Press {
    window: Window,
    view: View,
    target: Target,
    button: u8,
    completion: Permit<Input>,
    generation: Option<u64>,
}
impl Press {
    fn send(self, event: Input) {
        let event = if let Some(generation) = self.generation {
            Input::Selected {
                view: self.view,
                generation,
                event: Box::new(event),
            }
        } else {
            event
        };
        self.completion.send(event);
    }
}
struct Plan {
    toast: Toast,
    layout: Prepared,
    rect: Rect,
    state: Interaction,
}

pub struct Display {
    x: RustConnection,
    root: Window,
    atoms: Atoms,
    settings: Arc<Settings>,
    discovery: Discovery,
    desktop: Desktop,
    published: Desktop,
    shape: bool,
    xi: bool,
    compositor: bool,
    swapped_bytes: bool,
    windows: BTreeMap<Id, WindowView>,
    retiring: Vec<WindowView>,
    snapshot: Vec<Toast>,
    last_epoch: u64,
    press: Option<Press>,
    hovered: Option<View>,
    last_pointer: Option<(i16, i16)>,
    refresh: bool,
    serial: u64,
    screen: usize,
    clipboard_owner: Window,
    clipboard: Option<String>,
    capacity: Option<interaction::Capacity>,
    recovery: BTreeMap<Window, interaction::RecoveryCard>,
    recovery_press: Option<(Window, u8, bool)>,
    fullscreen: BTreeSet<Output>,
}

impl Display {
    pub fn open(settings: Arc<Settings>) -> Result<Self> {
        let (x, screen) = x11rb::connect(None)?;
        let s = &x.setup().roots[screen];
        let visual = s
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == s.root_visual);
        let format = x
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == s.root_depth);
        if s.root_depth != 24
            || !format.is_some_and(|f| f.bits_per_pixel == 32 && f.scanline_pad == 32)
            || !visual.is_some_and(|v| {
                v.class == VisualClass::TRUE_COLOR
                    && (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)
            })
        {
            return Err(io::Error::other("unsupported X11 visual").into());
        }
        let root = s.root;
        let atom = |name: &[u8]| -> Result<Atom> { Ok(x.intern_atom(false, name)?.reply()?.atom) };
        let atoms = Atoms {
            kind: atom(b"_NET_WM_WINDOW_TYPE")?,
            notification: atom(b"_NET_WM_WINDOW_TYPE_NOTIFICATION")?,
            opacity: atom(b"_NET_WM_WINDOW_OPACITY")?,
            compositor: atom(format!("_NET_WM_CM_S{screen}").as_bytes())?,
            clipboard: atom(b"CLIPBOARD")?,
            utf8: atom(b"UTF8_STRING")?,
            targets: atom(b"TARGETS")?,
            start: atom(b"_NET_STARTUP_INFO_BEGIN")?,
            continue_: atom(b"_NET_STARTUP_INFO")?,
        };
        let shape = x
            .shape_query_version()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 1));
        let xi = xinput::xi_query_version(&x, 2, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|_| {
                xinput::xi_select_events(
                    &x,
                    root,
                    &[xinput::EventMask {
                        deviceid: 1,
                        mask: vec![
                            xinput::XIEventMask::RAW_BUTTON_PRESS | xinput::XIEventMask::RAW_MOTION,
                        ],
                    }],
                )
                .ok()
                .is_some_and(|c| c.check().is_ok())
            });
        let discovery = Discovery::new(&x, root)?;
        let desktop = discovery.read(&x)?;
        let swapped_bytes =
            (x.setup().image_byte_order == ImageOrder::LSB_FIRST) != cfg!(target_endian = "little");
        let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 1, 1)?;
        let _ = pangocairo::functions::create_layout(&cairo::Context::new(&surface)?);
        let clipboard_owner = x.generate_id()?;
        x.create_window(
            0,
            clipboard_owner,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )?
        .check()?;
        let compositor = x.get_selection_owner(atoms.compositor)?.reply()?.owner != 0;
        Ok(Self {
            x,
            root,
            atoms,
            settings,
            discovery,
            published: desktop.clone(),
            fullscreen: desktop.fullscreen.clone(),
            desktop,
            shape,
            xi,
            compositor,
            swapped_bytes,
            windows: BTreeMap::new(),
            retiring: vec![],
            snapshot: vec![],
            last_epoch: 0,
            press: None,
            hovered: None,
            last_pointer: None,
            refresh: false,
            serial: 0,
            screen,
            clipboard_owner,
            clipboard: None,
            capacity: None,
            recovery: BTreeMap::new(),
            recovery_press: None,
        })
    }
    pub fn desktop(&self) -> &Desktop {
        &self.desktop
    }
    pub fn socket(&self) -> io::Result<OwnedFd> {
        self.x.stream().as_fd().try_clone_to_owned()
    }
    pub fn clear(&mut self) {
        let _ = self.suppress();
    }

    pub fn suppress(&mut self) -> Result<()> {
        self.close_capacity()?;
        self.clear_recovery()?;
        self.press = None;
        self.hovered = None;
        self.snapshot.clear();
        self.refresh = false;
        for entry in std::mem::take(&mut self.windows)
            .into_values()
            .chain(std::mem::take(&mut self.retiring))
        {
            self.destroy(entry)?;
        }
        self.x.get_input_focus()?.reply()?;
        Ok(())
    }

    fn fullscreen_held(&self, output: Output, urgency: Urgency) -> bool {
        self.fullscreen.contains(&output)
            && match self.settings.behavior.fullscreen {
                grelot_config::Fullscreen::Show => false,
                grelot_config::Fullscreen::CriticalOnly => urgency != Urgency::Critical,
                grelot_config::Fullscreen::Suppress => true,
            }
    }

    pub fn configure(&mut self, settings: Arc<Settings>, input: &Port<Input>) -> Result<()> {
        self.press = None;
        self.recovery_press = None;
        let links = self.settings.links != settings.links;
        let animation = self.settings.animation != settings.animation;
        let progress = self.settings.progress != settings.progress;
        let at = now();
        for entry in self.windows.values_mut() {
            if links {
                entry.state.preview = None;
                if entry.state.prompt.take().is_some() {
                    if entry.state.keyboard == Some(Target::Open)
                        || entry.state.keyboard == Some(Target::Copy)
                        || entry.state.keyboard == Some(Target::Cancel)
                    {
                        entry.state.keyboard = Some(Target::Body);
                    }
                    if let Some(view) = entry.toast.view {
                        Self::pause(input, view, Pause::Menu, false);
                    }
                }
            }
            if animation {
                let elapsed = at.saturating_sub(entry.motion.start);
                let remaining = if settings.animation.enabled && entry.motion.duration > elapsed {
                    let duration = settings.animation.reposition_duration_ms;
                    duration.saturating_mul(entry.motion.duration - elapsed) / entry.motion.duration
                } else {
                    0
                };
                entry.motion = motion::path(
                    entry.motion.sample(at),
                    entry.motion.to,
                    at,
                    remaining,
                    settings.animation.easing,
                );
            }
            if animation || progress {
                if let Some(tween) = entry.progress.as_mut() {
                    *tween = Tween {
                        from: tween.sample(at),
                        to: tween.to,
                        start: at,
                        duration: if tween.running(at)
                            && settings.progress.animate
                            && settings.animation.enabled
                        {
                            settings.progress.animation_duration_ms
                        } else {
                            0
                        },
                        easing: settings.animation.easing,
                    };
                }
            }
        }
        if animation && !settings.animation.enabled {
            for entry in std::mem::take(&mut self.retiring) {
                self.destroy(entry)?;
            }
        }
        self.settings = settings;
        self.hide_fullscreen(self.fullscreen.clone())
    }

    pub fn hide_fullscreen(&mut self, fullscreen: BTreeSet<Output>) -> Result<()> {
        self.fullscreen = fullscreen;
        let hidden: Vec<_> = self
            .windows
            .iter()
            .filter(|(_, entry)| self.fullscreen_held(entry.toast.output, entry.toast.urgency))
            .map(|(&id, _)| id)
            .collect();
        if self
            .press
            .as_ref()
            .is_some_and(|press| hidden.contains(&id(press.view)))
        {
            self.press = None;
        }
        if self.hovered.is_some_and(|view| hidden.contains(&id(view))) {
            self.hovered = None;
        }
        let mut snapshot = std::mem::take(&mut self.snapshot);
        snapshot.retain(|toast| !self.fullscreen_held(toast.output, toast.urgency));
        self.snapshot = snapshot;
        for id in hidden {
            let entry = self.windows.remove(&id).unwrap();
            self.destroy(entry)?;
        }
        for entry in std::mem::take(&mut self.retiring) {
            if self.fullscreen_held(entry.toast.output, entry.toast.urgency) {
                self.destroy(entry)?;
            } else {
                self.retiring.push(entry);
            }
        }
        self.hide_fullscreen_recovery()?;
        if let Some(capacity) = &self.capacity {
            if self.fullscreen_held(capacity.output, Urgency::Normal) {
                self.close_capacity()?;
            }
        }
        Ok(())
    }

    fn find(&self, window: Window) -> Option<&WindowView> {
        self.windows.values().find(|entry| entry.window == window)
    }
    fn owned(&self, window: Window) -> bool {
        window & !self.x.setup().resource_id_mask == self.x.setup().resource_id_base
    }
    fn destroy(&self, entry: WindowView) -> Result<()> {
        self.x.destroy_window(entry.window)?.check()?;
        self.x.free_gc(entry.gc)?.check()?;
        Ok(())
    }

    fn plans(&self, toasts: &[Toast]) -> Result<(Vec<Plan>, BTreeMap<Output, usize>)> {
        let s = &self.settings;
        let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 1, 1)?;
        let context = cairo::Context::new(&surface)?;
        let mut plans = Vec::new();
        let mut fit = BTreeMap::new();
        for monitor in &self.desktop.monitors {
            let mut candidates: Vec<_> = toasts.iter().filter(|t| t.output == monitor.id).collect();
            // The engine keeps eligible slots. Width and visual order never
            // allow an ordinary waiter to displace an existing ordinary item.
            candidates
                .sort_by_key(|t| (t.urgency != Urgency::Critical, t.view.is_none(), t.lifetime));
            candidates.truncate(s.behavior.max_visible as usize);
            let max = s.layout.max_width as i32;
            let widths: Vec<_> = candidates
                .iter()
                .map(|t| match s.layout.width_mode {
                    Width::Fixed => s.layout.width as i32,
                    Width::Content | Width::Stack => {
                        layout::natural(&context, s, t, monitor.rect.w.min(max))
                            .clamp(s.layout.min_width as i32, max)
                    }
                })
                .collect();
            let desired = widths
                .iter()
                .copied()
                .max()
                .unwrap_or(s.layout.width as i32);
            let Some(lane) = geometry::lane(
                monitor,
                desired,
                s.layout.margin as i32,
                s.layout.position,
                56,
            ) else {
                fit.insert(monitor.id, 0);
                continue;
            };
            let mut used = 0_i32;
            let mut chosen = BTreeMap::new();
            let mut count = 0;
            for (toast, width) in candidates.into_iter().zip(widths) {
                let width = if s.layout.width_mode == Width::Stack {
                    desired
                } else {
                    width
                }
                .min(lane.w);
                let mut state = self
                    .windows
                    .get(&toast.revision.id)
                    .filter(|entry| entry.toast.view == toast.view && toast.view.is_some())
                    .map(|entry| entry.state.clone())
                    .unwrap_or_default();
                if !toast.connected && state.prompt.is_none() {
                    state.menu = false;
                }
                let prepared = layout::prepare(&context, s, toast, &state, width, lane.h);
                state.scroll = state.scroll.clamp(0, prepared.scroll_limit);
                if used + prepared.h > lane.h {
                    break;
                }
                used += prepared.h + s.layout.gap as i32;
                count += 1;
                if toast.view.is_some() {
                    chosen.insert(toast.revision.id, (prepared, state));
                }
            }
            fit.insert(
                monitor.id,
                if count == toasts.iter().filter(|t| t.output == monitor.id).count() {
                    s.behavior.max_visible as usize
                } else {
                    count
                },
            );
            let mut y = if geometry::bottom(s.layout.position) {
                lane.bottom()
            } else {
                lane.y
            };
            for toast in toasts.iter().filter(|t| t.output == monitor.id) {
                let Some((prepared, state)) = chosen.remove(&toast.revision.id) else {
                    continue;
                };
                let x = if geometry::right(s.layout.position) {
                    lane.right() - prepared.w
                } else {
                    lane.x
                };
                let bottom = geometry::bottom(s.layout.position);
                let top = if bottom { y - prepared.h } else { y };
                y = if bottom {
                    top - s.layout.gap as i32
                } else {
                    top + prepared.h + s.layout.gap as i32
                };
                plans.push(Plan {
                    rect: Rect {
                        x,
                        y: top,
                        w: prepared.w,
                        h: prepared.h,
                    },
                    toast: toast.clone(),
                    layout: prepared,
                    state,
                });
            }
        }
        Ok((plans, fit))
    }

    fn create(&self, plan: Plan, inherited: Option<Rect>, at: u64) -> Result<WindowView> {
        let window = self.x.generate_id()?;
        let gc = self.x.generate_id()?;
        let end = Sample {
            rect: plan.rect,
            opacity: 1.0,
        };
        let s = &self.settings;
        let distance = (s.animation.slide_distance.min(4096) as i32)
            * if geometry::right(s.layout.position) {
                1
            } else {
                -1
            };
        let (start, duration) = if let Some(rect) = inherited {
            (
                Sample { rect, opacity: 1.0 },
                if s.animation.enabled {
                    s.animation.reposition_duration_ms
                } else {
                    0
                },
            )
        } else if s.animation.enabled {
            (
                motion::edge(plan.rect, s.animation.appear, self.compositor, distance),
                s.animation.appear_duration_ms,
            )
        } else {
            (end, 0)
        };
        let motion = motion::path(start, end, at, duration, s.animation.easing);
        let sample = motion.sample(at);
        let r = sample.rect;
        self.x
            .create_window(
                24,
                window,
                self.root,
                coordinate(r.x),
                coordinate(r.y),
                r.w as u16,
                r.h as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .background_pixel(0x20242b)
                    .event_mask(
                        EventMask::EXPOSURE
                            | EventMask::BUTTON_PRESS
                            | EventMask::BUTTON_RELEASE
                            | EventMask::POINTER_MOTION
                            | EventMask::ENTER_WINDOW
                            | EventMask::LEAVE_WINDOW,
                    ),
            )?
            .check()?;
        self.x.create_gc(gc, window, &CreateGCAux::new())?.check()?;
        self.x
            .change_property32(
                PropMode::REPLACE,
                window,
                self.atoms.kind,
                AtomEnum::ATOM,
                &[self.atoms.notification],
            )?
            .check()?;
        self.x
            .change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                b"Grelot",
            )?
            .check()?;
        let progress = plan.toast.progress.map(|v| Tween {
            from: v as f64,
            to: v as f64,
            start: at,
            duration: 0,
            easing: s.animation.easing,
        });
        let mut entry = WindowView {
            window,
            gc,
            toast: plan.toast,
            placed_expanded: plan.state.expanded,
            state: plan.state,
            layout: plan.layout,
            placement: plan.rect,
            sample,
            motion,
            progress,
            icon_start: at,
            icon_last: at,
            pixels: vec![],
        };
        self.shape_window(&entry, false)?;
        self.opacity(&entry)?;
        self.raster(&mut entry, at)?;
        Ok(entry)
    }

    fn raster(&self, entry: &mut WindowView, at: u64) -> Result<()> {
        let v = entry.progress.map_or(0.0, |p| p.sample(at));
        entry.pixels = entry.layout.render(
            &self.settings,
            &entry.toast,
            v,
            self.shape,
            at.saturating_sub(entry.icon_start),
        )?;
        entry.icon_last = at;
        if self.swapped_bytes {
            for pixel in entry.pixels.chunks_exact_mut(4) {
                pixel.reverse();
            }
        }
        Ok(())
    }
    fn paint(&self, entry: &WindowView) -> Result<()> {
        let stride = entry.layout.w as usize * 4;
        let rows = (self.x.maximum_request_bytes().saturating_sub(64) / stride).max(1);
        for (i, pixels) in entry.pixels.chunks(stride * rows).enumerate() {
            self.x
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    entry.window,
                    entry.gc,
                    entry.layout.w as u16,
                    (pixels.len() / stride) as u16,
                    0,
                    (i * rows) as i16,
                    0,
                    24,
                    pixels,
                )?
                .check()?;
        }
        Ok(())
    }
    fn shape_window(&self, entry: &WindowView, ghost: bool) -> Result<()> {
        if !self.shape {
            return Ok(());
        }
        let r = entry.sample.rect;
        let mut bands = rounded_bands(r.w, r.h, entry.layout.radius);
        self.x
            .shape_rectangles(
                shape::SO::SET,
                shape::SK::BOUNDING,
                ClipOrdering::YX_BANDED,
                entry.window,
                0,
                0,
                &bands,
            )?
            .check()?;
        if ghost {
            bands.clear();
        }
        self.x
            .shape_rectangles(
                shape::SO::SET,
                shape::SK::INPUT,
                ClipOrdering::YX_BANDED,
                entry.window,
                0,
                0,
                &bands,
            )?
            .check()?;
        Ok(())
    }
    fn opacity(&self, entry: &WindowView) -> Result<()> {
        if self.compositor || entry.sample.opacity < 1.0 {
            let opacity = (entry.sample.opacity * f64::from(u32::MAX)).round() as u32;
            self.x
                .change_property32(
                    PropMode::REPLACE,
                    entry.window,
                    self.atoms.opacity,
                    AtomEnum::CARDINAL,
                    &[opacity],
                )?
                .check()?;
        }
        Ok(())
    }
    fn move_to(&self, entry: &mut WindowView, at: u64, ghost: bool) -> Result<bool> {
        let next = entry.motion.sample(at);
        if next == entry.sample {
            return Ok(false);
        }
        let old = entry.sample;
        entry.sample = next;
        if old.rect != next.rect {
            let r = next.rect;
            self.x
                .configure_window(
                    entry.window,
                    &ConfigureWindowAux::new()
                        .x(i32::from(coordinate(r.x)))
                        .y(i32::from(coordinate(r.y)))
                        .width(r.w as u32)
                        .height(r.h as u32),
                )?
                .check()?;
            if old.rect.w != r.w || old.rect.h != r.h {
                self.shape_window(entry, ghost)?;
            }
        }
        if old.opacity != next.opacity {
            self.opacity(entry)?;
        }
        Ok(true)
    }
    fn retire(&mut self, mut entry: WindowView, at: u64, animate: bool) -> Result<()> {
        let s = &self.settings;
        let distance = s.animation.slide_distance.min(4096) as i32
            * if geometry::right(s.layout.position) {
                1
            } else {
                -1
            };
        let end = motion::edge(
            entry.sample.rect,
            s.animation.dismiss,
            self.compositor,
            distance,
        );
        if !animate
            || !self.shape
            || !s.animation.enabled
            || s.animation.dismiss_duration_ms == 0
            || end == entry.sample
        {
            return self.destroy(entry);
        }
        entry.motion = motion::path(
            entry.sample,
            end,
            at,
            s.animation.dismiss_duration_ms,
            s.animation.easing,
        );
        self.shape_window(&entry, true)?;
        // Exit motion reuses the already painted pixels. Release decoded
        // frames when the backing revision leaves the live payload budget.
        entry.toast.frames = Arc::default();
        entry.layout.release_media();
        // Preserve the exit animation under ordinary load while keeping
        // detached X11 window resources bounded during a closure burst.
        if self.retiring.len() >= 64 {
            let oldest = self.retiring.remove(0);
            self.destroy(oldest)?;
        }
        self.retiring.push(entry);
        Ok(())
    }

    fn update(&self, entry: &mut WindowView, plan: Plan, at: u64) -> Result<()> {
        let s = &self.settings;
        let replaced = entry.toast.view != plan.toast.view;
        let expanding = entry.placed_expanded != plan.state.expanded;
        if (replaced && !Arc::ptr_eq(&entry.toast.frames, &plan.toast.frames))
            || (entry.toast.frames.is_empty() && !plan.toast.frames.is_empty())
        {
            entry.icon_start = at;
        }
        if replaced {
            let from = entry.progress.map(|p| p.sample(at));
            entry.progress = plan.toast.progress.map(|next| Tween {
                from: from.unwrap_or(f64::from(next)),
                to: f64::from(next),
                start: at,
                duration: if s.animation.enabled && s.progress.animate {
                    s.progress.animation_duration_ms
                } else {
                    0
                },
                easing: s.animation.easing,
            });
        }
        if entry.placement != plan.rect {
            let duration = if !s.animation.enabled {
                0
            } else if expanding {
                s.animation.expand_duration_ms
            } else {
                s.animation.reposition_duration_ms
            };
            let goal = Sample {
                rect: plan.rect,
                opacity: 1.0,
            };
            entry.motion = motion::path(entry.sample, goal, at, duration, s.animation.easing);
        }
        entry.placement = plan.rect;
        entry.placed_expanded = plan.state.expanded;
        let radius = entry.layout.radius;
        entry.layout = plan.layout;
        entry.state = plan.state;
        entry.toast = plan.toast;
        self.move_to(entry, at, false)?;
        if radius != entry.layout.radius {
            self.shape_window(entry, false)?;
        }
        self.raster(entry, at)?;
        self.paint(entry)
    }

    pub fn draw(
        &mut self,
        epoch: u64,
        toasts: &[Toast],
        current: impl Fn() -> bool,
    ) -> Result<Input> {
        self.draw_frame(epoch, toasts, current, true)
    }
    fn draw_frame(
        &mut self,
        epoch: u64,
        toasts: &[Toast],
        current: impl Fn() -> bool,
        completes: bool,
    ) -> Result<Input> {
        self.x.get_input_focus()?.reply()?;
        if !current() {
            return Ok(self.feedback(epoch, BTreeMap::new(), completes, Vec::new()));
        }
        self.compositor = self
            .x
            .get_selection_owner(self.atoms.compositor)?
            .reply()?
            .owner
            != 0;
        let (plans, fit) = self.plans(toasts)?;
        self.fit_recovery(&plans)?;
        let at = now();
        // One geometric change invalidates a held control rather than letting
        // another view receive its release at the same coordinates.
        if self.press.as_ref().is_some_and(|p| {
            !plans.iter().any(|plan| {
                plan.toast.view == Some(p.view)
                    && self
                        .windows
                        .get(&id(p.view))
                        .is_some_and(|e| e.placement == plan.rect)
            })
        }) {
            self.press = None;
        }
        if self
            .hovered
            .is_some_and(|hover| !plans.iter().any(|plan| plan.toast.view == Some(hover)))
        {
            self.hovered = None;
        }
        let inherited: BTreeMap<_, _> = plans
            .iter()
            .filter_map(|plan| {
                let previous = plan.toast.media.previous_slot?;
                let old = self.windows.get(&id(previous))?;
                (old.toast.view == Some(previous) && old.toast.output == plan.toast.output)
                    .then_some((plan.toast.revision.id, (id(previous), old.sample.rect)))
            })
            .collect();
        let alive: BTreeSet<_> = plans
            .iter()
            .map(|plan| (plan.toast.revision.id, plan.toast.lifetime))
            .collect();
        let removed: Vec<_> = self
            .windows
            .iter()
            .filter(|(id, entry)| !alive.contains(&(**id, entry.toast.lifetime)))
            .map(|(&id, _)| id)
            .collect();
        for id in removed {
            let entry = self.windows.remove(&id).unwrap();
            let queued = toasts
                .iter()
                .any(|toast| toast.revision.id == id && toast.lifetime == entry.toast.lifetime);
            let transfers = inherited.values().any(|(old, _)| *old == id);
            self.retire(entry, at, !queued && !transfers)?;
        }
        let mut closed_menus = Vec::new();
        for plan in plans {
            if !current() {
                break;
            }
            let id = plan.toast.revision.id;
            if let Some(mut entry) = self.windows.remove(&id) {
                if entry.toast.view == plan.toast.view && entry.state.menu && !plan.state.menu {
                    closed_menus.extend(plan.toast.view);
                }
                self.update(&mut entry, plan, at)?;
                self.windows.insert(id, entry);
            } else {
                let entry = self.create(plan, inherited.get(&id).map(|(_, r)| *r), at)?;
                if !current() {
                    self.destroy(entry)?;
                    break;
                }
                self.x.map_window(entry.window)?.check()?;
                self.paint(&entry)?;
                self.windows.insert(id, entry);
            }
        }
        self.x.get_input_focus()?.reply()?;
        self.last_epoch = epoch;
        self.snapshot = toasts.to_vec();
        self.refresh = false;
        Ok(self.feedback(epoch, fit, completes, closed_menus))
    }

    fn feedback(
        &self,
        epoch: u64,
        fit: BTreeMap<Output, usize>,
        completes: bool,
        closed_menus: Vec<View>,
    ) -> Input {
        Input::Drawn {
            epoch,
            views: self.windows.values().filter_map(|e| e.toast.view).collect(),
            mounted: self.windows.keys().copied().collect(),
            fit,
            completes,
            closed_menus,
            expandable: self
                .windows
                .values()
                .filter_map(|entry| {
                    entry
                        .toast
                        .view
                        .map(|view| (view, entry.layout.clipped || entry.state.expanded))
                })
                .collect(),
        }
    }

    fn redraw_local(&mut self, input: &Port<Input>, epoch: &AtomicU64) -> Result<()> {
        if !self.refresh || epoch.load(Ordering::Acquire) != self.last_epoch {
            return Ok(());
        }
        let Some(reply) = input.reserve(true) else {
            return Ok(());
        };
        let toasts = self.snapshot.clone();
        let current = self.last_epoch;
        let done = self.draw_frame(
            current,
            &toasts,
            || epoch.load(Ordering::Acquire) == current,
            false,
        )?;
        reply.send(done);
        Ok(())
    }
    fn icon_due(&self, w: &WindowView) -> Option<u64> {
        if self.settings.behavior.icon_mode != grelot_config::IconMode::Multi {
            return None;
        }
        let elapsed = w.icon_last.saturating_sub(w.icon_start);
        w.toast
            .frames
            .values()
            .filter_map(|seq| {
                seq.sample(elapsed, true)?
                    .2
                    .map(|t| t.saturating_add(w.icon_start))
            })
            .min()
    }

    fn next_frame(&self) -> Option<u64> {
        let at = now();
        let tick = at.saturating_add(16);
        let mut next = None;
        let mut add = |value: u64| next = Some(next.map_or(value, |d: u64| d.min(value)));
        for entry in self.windows.values() {
            if entry.sample != entry.motion.to {
                add(tick.min(entry.motion.start.saturating_add(entry.motion.duration)));
            }
            if let Some(progress) = entry.progress.filter(|p| p.duration > 0) {
                add(tick.min(progress.start.saturating_add(progress.duration)));
            }
            if let Some(icon) = self.icon_due(entry) {
                add(icon);
            }
        }
        if let Some(capacity) = &self.capacity {
            add(capacity.until);
        }
        for entry in &self.retiring {
            add(tick.min(entry.motion.start.saturating_add(entry.motion.duration)));
        }
        next
    }

    fn animate(&mut self) -> Result<()> {
        let at = now();
        if self.capacity.as_ref().is_some_and(|c| c.until <= at) {
            self.close_capacity()?;
        }
        let mut windows = std::mem::take(&mut self.windows);
        for entry in windows.values_mut() {
            let moved = self.move_to(entry, at, false)?;
            if moved
                && self
                    .press
                    .as_ref()
                    .is_some_and(|p| p.window == entry.window)
            {
                self.press = None;
            }
            let progress_changed = entry
                .progress
                .as_mut()
                .filter(|p| p.duration > 0)
                .is_some_and(|p| {
                    if !p.running(at) {
                        p.duration = 0;
                    }
                    true
                });
            if progress_changed || self.icon_due(entry).is_some_and(|due| due <= at) {
                self.raster(entry, at)?;
                self.paint(entry)?;
            }
        }
        self.windows = windows;
        for mut entry in std::mem::take(&mut self.retiring) {
            if entry.motion.running(at) {
                self.move_to(&mut entry, at, true)?;
                self.retiring.push(entry);
            } else {
                self.destroy(entry)?;
            }
        }
        self.x.flush()?;
        Ok(())
    }

    fn pause(input: &Port<Input>, view: View, reason: Pause, active: bool) {
        if let Some(permit) = input.reserve(true) {
            permit.send(Input::Pause {
                view,
                reason,
                active,
            });
        }
    }

    fn cancel_overlay(&mut self, input: &Port<Input>, outside: Option<(i32, i32)>) {
        for entry in self.windows.values_mut() {
            if !(entry.state.menu || entry.state.prompt.is_some()) {
                continue;
            }
            if outside.is_some_and(|(x, y)| entry.sample.rect.contains(x, y)) {
                continue;
            }
            entry.state.menu = false;
            entry.state.prompt = None;
            Self::pause(input, entry.toast.view.unwrap(), Pause::Menu, false);
            self.refresh = true;
        }
    }

    fn pointer_motion(&mut self, input: &Port<Input>, event: MotionNotifyEvent) {
        if self.last_pointer.replace((event.root_x, event.root_y))
            == Some((event.root_x, event.root_y))
        {
            return;
        }
        let Some((&id, _)) = self
            .windows
            .iter()
            .find(|(_, entry)| entry.window == event.event)
        else {
            return;
        };
        let entry = self.windows.get_mut(&id).unwrap();
        let view = entry.toast.view.unwrap();
        if self.hovered != Some(view) {
            if let Some(old) = self.hovered.replace(view) {
                Self::pause(input, old, Pause::Hover, false);
            }
            Self::pause(input, view, Pause::Hover, true);
        }
        let target = entry.layout.hit(
            event.event_x.into(),
            event.event_y.into(),
            entry.state.menu,
            entry.state.prompt.is_some(),
        );
        let next = match target {
            Target::Link(index) if entry.toast.content.links[index].url.is_some() => Some(index),
            _ => None,
        };
        if next != entry.state.preview {
            entry.state.preview = next;
            self.refresh = true;
        }
    }

    fn press(&mut self, input: &Port<Input>, e: ButtonPressEvent) {
        let Some(entry) = self.find(e.event) else {
            return;
        };
        let view = entry.toast.view.unwrap();
        if matches!(e.detail, 4 | 5) {
            let direction = if e.detail == 5 { 1 } else { -1 };
            let entry = self.windows.get_mut(&id(view)).unwrap();
            if entry.state.menu {
                let max = entry
                    .toast
                    .actions
                    .iter()
                    .filter(|a| a.key != "default")
                    .count()
                    .saturating_sub(entry.layout.visible_menu);
                entry.state.menu_offset = entry
                    .state
                    .menu_offset
                    .saturating_add_signed(direction as isize)
                    .min(max);
            } else if entry.state.prompt.is_some() {
                entry.state.prompt_scroll = entry
                    .state
                    .prompt_scroll
                    .saturating_add(direction * 22)
                    .clamp(0, entry.layout.prompt_limit);
            } else if entry.state.expanded {
                entry.state.scroll = entry
                    .state
                    .scroll
                    .saturating_add(direction * 38)
                    .clamp(0, entry.layout.scroll_limit);
            }
            self.press = None;
            self.refresh = true;
            return;
        }
        let target = match e.detail {
            3 => Target::Dismiss,
            1 => entry.layout.hit(
                e.event_x.into(),
                e.event_y.into(),
                entry.state.menu,
                entry.state.prompt.is_some(),
            ),
            _ => return,
        };
        self.press = input.reserve(true).map(|completion| Press {
            window: e.event,
            view,
            target,
            button: e.detail,
            completion,
            generation: None,
        });
    }

    fn release(&mut self, input: &Port<Input>, e: ButtonReleaseEvent) -> Result<()> {
        if self
            .press
            .as_ref()
            .is_none_or(|press| press.button != e.detail)
        {
            return Ok(());
        }
        let press = self.press.take().unwrap();
        let Some(entry) = self.find(e.event) else {
            return Ok(());
        };
        if entry.toast.view != Some(press.view)
            || press.window != e.event
            || !(Rect {
                x: 0,
                y: 0,
                w: entry.sample.rect.w,
                h: entry.sample.rect.h,
            })
            .contains(e.event_x.into(), e.event_y.into())
        {
            return Ok(());
        }
        let release = if e.detail == 3 {
            Target::Dismiss
        } else {
            entry.layout.hit(
                e.event_x.into(),
                e.event_y.into(),
                entry.state.menu,
                entry.state.prompt.is_some(),
            )
        };
        if press.target != release {
            return Ok(());
        }
        let mut entry = self.windows.remove(&id(press.view)).unwrap();
        let result = self.activate(input, &mut entry, press, e.time);
        self.windows.insert(id(entry.toast.view.unwrap()), entry);
        result
    }

    fn activate(
        &mut self,
        input: &Port<Input>,
        entry: &mut WindowView,
        press: Press,
        time: u32,
    ) -> Result<()> {
        let view = press.view;
        let target = match press.target.clone() {
            Target::Body
                if entry.toast.connected
                    && entry.toast.actions.iter().any(|a| a.key == "default") =>
            {
                Target::Action(
                    entry
                        .toast
                        .actions
                        .iter()
                        .position(|a| a.key == "default")
                        .unwrap(),
                )
            }
            Target::Body => match self.settings.behavior.body_click_fallback {
                Fallback::Expand => Target::Expand,
                Fallback::Dismiss => Target::Dismiss,
                Fallback::None => Target::Inert,
            },
            target => target,
        };
        match target {
            Target::Dismiss => {
                press.send(Input::Dismiss(view));
            }
            Target::Expand if entry.layout.clipped || entry.state.expanded => {
                entry.state.expanded = !entry.state.expanded;
                entry.state.scroll = 0;
                press.send(Input::Pause {
                    view,
                    reason: Pause::Expanded,
                    active: entry.state.expanded,
                });
                self.refresh = true;
            }
            Target::More if entry.toast.connected => {
                entry.state.menu = true;
                entry.state.all_actions = false;
                entry.state.menu_offset = 0;
                press.send(Input::Pause {
                    view,
                    reason: Pause::Menu,
                    active: true,
                });
                self.refresh = true;
            }
            Target::Cancel => {
                entry.state.menu = false;
                entry.state.prompt = None;
                press.send(Input::Pause {
                    view,
                    reason: Pause::Menu,
                    active: false,
                });
                self.refresh = true;
            }
            Target::Action(index) if entry.toast.connected => {
                if let Some(action) = entry.toast.actions.get(index) {
                    let token = self.startup_token(time)?;
                    if std::mem::take(&mut entry.state.menu) {
                        Self::pause(input, view, Pause::Menu, false);
                        self.refresh = true;
                    }
                    press.send(Input::Action {
                        view,
                        key: action.key.clone(),
                        token,
                    });
                }
            }
            Target::Link(index) => {
                let link = &entry.toast.content.links[index];
                let Some(_) = link
                    .url
                    .as_ref()
                    .filter(|url| content::permitted(url, &self.settings.links.allowed_schemes))
                else {
                    return Ok(());
                };
                let displayed = &entry.toast.content.text[link.range.clone()];
                if content::requires_confirmation(
                    link,
                    displayed,
                    entry.layout.fully_visible(index),
                    self.settings.links.confirmation,
                ) {
                    entry.state.prompt = Some(index);
                    entry.state.preview = None;
                    entry.state.prompt_scroll = 0;
                    press.send(Input::Pause {
                        view,
                        reason: Pause::Menu,
                        active: true,
                    });
                    self.refresh = true;
                } else {
                    self.open_link(entry, index, press);
                }
            }
            Target::Open => {
                if let Some(index) = entry.state.prompt {
                    self.open_link(entry, index, press);
                }
            }
            Target::Copy => {
                if let Some(url) = entry
                    .state
                    .prompt
                    .and_then(|i| entry.toast.content.links[i].url.as_ref())
                {
                    if content::permitted(url, &self.settings.links.allowed_schemes) {
                        self.clipboard = Some(url.as_str().to_owned());
                        self.x
                            .set_selection_owner(self.clipboard_owner, self.atoms.clipboard, time)?
                            .check()?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn open_link(&mut self, entry: &mut WindowView, index: usize, press: Press) {
        entry.state.prompt = None;
        entry.state.preview = None;
        self.refresh = true;
        press.send(Input::OpenLink {
            view: entry.toast.view.unwrap(),
            index,
            content: entry.toast.content.clone(),
        });
    }

    fn startup_token(&mut self, time: u32) -> Result<Option<String>> {
        if time == 0 {
            return Ok(None);
        }
        self.serial = self.serial.wrapping_add(1);
        let token = format!(
            "grelot/{}-{}-localhost_TIME{time}",
            std::process::id(),
            self.serial
        );
        let message = format!(
            "new: ID=\"{token}\" NAME=\"Grelot\" SCREEN={} TIMESTAMP={time}\0",
            self.screen
        );
        for (i, chunk) in message.as_bytes().chunks(20).enumerate() {
            let mut bytes = [0; 20];
            bytes[..chunk.len()].copy_from_slice(chunk);
            let atom = if i == 0 {
                self.atoms.start
            } else {
                self.atoms.continue_
            };
            let event = ClientMessageEvent::new(8, self.root, atom, bytes);
            self.x
                .send_event(false, self.root, EventMask::PROPERTY_CHANGE, event)?
                .check()?;
        }
        Ok(Some(token))
    }

    fn selection(&self, e: SelectionRequestEvent) -> Result<()> {
        let property = if e.property == 0 {
            e.target
        } else {
            e.property
        };
        let accepted = if e.selection != self.atoms.clipboard {
            false
        } else if let Some(value) = &self.clipboard {
            if e.target == self.atoms.targets {
                self.x
                    .change_property32(
                        PropMode::REPLACE,
                        e.requestor,
                        property,
                        AtomEnum::ATOM,
                        &[
                            self.atoms.targets,
                            self.atoms.utf8,
                            u32::from(AtomEnum::STRING),
                        ],
                    )?
                    .check()?;
                true
            } else if e.target == self.atoms.utf8 || e.target == u32::from(AtomEnum::STRING) {
                self.x
                    .change_property8(
                        PropMode::REPLACE,
                        e.requestor,
                        property,
                        e.target,
                        value.as_bytes(),
                    )?
                    .check()?;
                true
            } else {
                false
            }
        } else {
            false
        };
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: if accepted { property } else { 0 },
        };
        self.x
            .send_event(false, e.requestor, EventMask::NO_EVENT, reply)?
            .check()?;
        Ok(())
    }

    fn publish(&mut self, input: &Port<Input>) {
        if self.published != self.desktop {
            if let Some(slot) = input.reserve(true) {
                self.published = self.desktop.clone();
                slot.send(Input::Desktop(self.desktop.clone()));
            }
        }
    }
    fn drain(&mut self, input: &Port<Input>, epoch: &AtomicU64) -> Result<bool> {
        let mut more = true;
        let mut topology = false;
        let mut pointer = false;
        for _ in 0..DISPATCH_LIMIT {
            let Some(event) = self.x.poll_for_event()? else {
                more = false;
                break;
            };
            match event {
                XEvent::RandrNotify(_) | XEvent::RandrScreenChangeNotify(_) => topology = true,
                XEvent::MapNotify(e) if !self.owned(e.window) => topology = true,
                XEvent::UnmapNotify(e) if !self.owned(e.window) => topology = true,
                XEvent::DestroyNotify(e) if !self.owned(e.window) => topology = true,
                XEvent::ConfigureNotify(e) if !self.owned(e.window) => topology = true,
                XEvent::PropertyNotify(e) if !self.owned(e.window) => topology = true,
                XEvent::XinputRawMotion(_) => pointer = true,
                XEvent::XinputRawButtonPress(_) => {
                    if self
                        .windows
                        .values()
                        .any(|w| w.state.menu || w.state.prompt.is_some())
                    {
                        let position = self.x.query_pointer(self.root)?.reply();
                        if let Ok(p) = position {
                            self.cancel_overlay(input, Some((p.root_x.into(), p.root_y.into())));
                        }
                    }
                }

                XEvent::ButtonPress(e) if self.recovery.contains_key(&e.event) => {
                    self.recovery_button(e)
                }
                XEvent::ButtonRelease(e) if self.recovery.contains_key(&e.event) => {
                    self.recovery_release(e, input)?
                }
                XEvent::Expose(e) if e.count == 0 && self.recovery.contains_key(&e.window) => {
                    self.paint_recovery(e.window)?
                }
                XEvent::ButtonPress(e)
                    if self.capacity.as_ref().is_some_and(|c| c.window == e.event) => {}
                XEvent::ButtonRelease(e)
                    if e.detail == 1
                        && self.capacity.as_ref().is_some_and(|c| c.window == e.event) =>
                {
                    self.close_capacity()?;
                    if let Some(reply) = input.reserve(true) {
                        reply.send(Input::Interaction(grelot_core::Event::OpenPending {
                            request: 0,
                        }));
                    }
                }
                XEvent::Expose(e)
                    if e.count == 0
                        && self.capacity.as_ref().is_some_and(|c| c.window == e.window) =>
                {
                    self.paint_capacity()?;
                }
                XEvent::Expose(e) if e.count == 0 => {
                    if let Some(entry) = self.find(e.window) {
                        self.paint(entry)?;
                    }
                }
                XEvent::LeaveNotify(e) => {
                    if let Some(view) = self.find(e.event).and_then(|w| w.toast.view) {
                        if self.hovered == Some(view) {
                            self.hovered = None;
                            Self::pause(input, view, Pause::Hover, false);
                        }
                        if let Some(entry) = self.windows.get_mut(&id(view)) {
                            entry.state.preview = None;
                            self.refresh = true;
                        }
                    }
                }
                XEvent::MotionNotify(e) if epoch.load(Ordering::Acquire) == self.last_epoch => {
                    self.pointer_motion(input, e)
                }
                XEvent::ButtonPress(e) if epoch.load(Ordering::Acquire) == self.last_epoch => {
                    self.press(input, e)
                }
                XEvent::ButtonRelease(e) if epoch.load(Ordering::Acquire) == self.last_epoch => {
                    self.release(input, e)?
                }
                XEvent::ButtonRelease(_) => self.press = None,
                XEvent::SelectionRequest(e) => {
                    let _ = self.selection(e);
                }
                XEvent::SelectionClear(_) => self.clipboard = None,
                _ => {}
            }
        }
        if topology {
            let mut next = self.discovery.read(&self.x)?;
            next.preserve_mirrors(&self.desktop);
            self.desktop = next;
        } else if pointer {
            self.discovery.sample(&self.x, &mut self.desktop);
            if let Some((x, y)) = self.desktop.pointer {
                if !self
                    .windows
                    .values()
                    .any(|entry| entry.sample.rect.contains(x, y))
                {
                    self.last_pointer = Some((coordinate(x), coordinate(y)));
                }
            }
        }
        self.publish(input);
        let redraw_pending = self.refresh;
        self.redraw_local(input, epoch)?;
        let redrew = redraw_pending && !self.refresh;
        // Waiting for X11 replies can leave new events in x11rb's queue after
        // the socket stops being readable. Drain that queue on the next turn.
        Ok(more || topology || pointer || redrew)
    }
}

fn coordinate(n: i32) -> i16 {
    n.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}
fn rounded_bands(w: i32, h: i32, r: i32) -> Vec<Rectangle> {
    let r = r.min(w / 2).min(h / 2).max(0);
    if r == 0 {
        return vec![Rectangle {
            x: 0,
            y: 0,
            width: w as u16,
            height: h as u16,
        }];
    }
    (0..h)
        .map(|y| {
            let dy = (r - y - 1).max(r - (h - y)).max(0) as f64;
            let cut = if dy > 0.0 {
                (f64::from(r) - (f64::from(r * r) - dy * dy).max(0.0).sqrt()).ceil() as i32
            } else {
                0
            };
            Rectangle {
                x: cut as i16,
                y: y as i16,
                width: (w - 2 * cut).max(1) as u16,
                height: 1,
            }
        })
        .collect()
}

/// A single, demand-driven wakeup drives all moving surfaces and progress bars.
#[derive(Clone)]
pub struct Events {
    display: Rc<RefCell<Display>>,
    input: Port<Input>,
    epoch: Arc<AtomicU64>,
    stop: Stop,
    context: MainContext,
    pending: Rc<RefCell<Option<Source>>>,
    motion: Rc<RefCell<Option<(u64, Source)>>>,
    fallback: Rc<RefCell<Option<Source>>>,
}
impl Events {
    pub fn attach(
        context: &MainContext,
        display: Rc<RefCell<Display>>,
        input: Port<Input>,
        epoch: Arc<AtomicU64>,
        stop: Stop,
    ) -> (Self, Source) {
        let events = Self {
            display,
            input,
            epoch,
            stop,
            context: context.clone(),
            pending: Rc::default(),
            motion: Rc::default(),
            fallback: Rc::default(),
        };
        let fd = events.display.borrow().x.stream().as_raw_fd();
        let receiver = ThreadGuard::new(events.clone());
        let source = glib::source::unix_fd_source_new(
            fd,
            IOCondition::IN | IOCondition::HUP | IOCondition::ERR,
            Some("grelot-x11"),
            Priority::DEFAULT,
            move |_, condition| {
                let events = receiver.get_ref();
                if events.stop.requested() {
                    return ControlFlow::Break;
                }
                if condition.intersects(IOCondition::HUP | IOCondition::ERR) {
                    events.stop.fail(Event::DisplayUnavailable);
                    return ControlFlow::Break;
                }
                events.process();
                ControlFlow::Continue
            },
        );
        source.attach(Some(context));
        if !events.display.borrow().xi {
            // A server without XI2 cannot give us raw pointer motion over
            // other clients' windows. Sample placement metadata in that case.
            let fallback = ThreadGuard::new(events.clone());
            let timer = glib::source::timeout_source_new(
                Duration::from_millis(125),
                Some("grelot-pointer"),
                Priority::DEFAULT_IDLE,
                move || {
                    let events = fallback.get_ref();
                    if events.stop.requested() {
                        return ControlFlow::Break;
                    }
                    let mut d = events.display.borrow_mut();
                    let mut desktop = d.desktop.clone();
                    d.discovery.sample(&d.x, &mut desktop);
                    d.desktop = desktop;
                    d.publish(&events.input);
                    ControlFlow::Continue
                },
            );
            timer.attach(Some(context));
            *events.fallback.borrow_mut() = Some(timer);
        }
        (events, source)
    }

    fn process(&self) {
        let result = self.display.borrow_mut().drain(&self.input, &self.epoch);
        match result {
            Ok(more) => {
                if more {
                    self.schedule();
                }
                self.animate();
            }
            Err(_) if !self.stop.requested() => self.stop.fail(Event::DisplayUnavailable),
            Err(_) => {}
        }
    }

    pub fn schedule(&self) {
        if self.pending.borrow().is_some() {
            return;
        }
        let events = ThreadGuard::new(self.clone());
        let next = glib::source::idle_source_new(
            Some("grelot-buffered-x11"),
            Priority::DEFAULT_IDLE,
            move || {
                let events = events.get_ref();
                events.pending.borrow_mut().take();
                if !events.stop.requested() {
                    events.process();
                }
                ControlFlow::Break
            },
        );
        next.attach(Some(&self.context));
        *self.pending.borrow_mut() = Some(next);
    }
    pub fn animate(&self) {
        let due = {
            let display = self.display.borrow();
            (self.epoch.load(Ordering::Acquire) == display.last_epoch)
                .then(|| display.next_frame())
                .flatten()
        };
        let mut active = self.motion.borrow_mut();
        if active
            .as_ref()
            .is_some_and(|(current, _)| due.is_some_and(|due| *current <= due))
        {
            return;
        }
        if let Some((_, source)) = active.take() {
            source.destroy();
        }
        let Some(due) = due else {
            return;
        };
        let events = ThreadGuard::new(self.clone());
        let tick = glib::source::timeout_source_new(
            Duration::from_millis(due.saturating_sub(now()).clamp(1, u64::from(u32::MAX))),
            Some("grelot-frames"),
            Priority::DEFAULT_IDLE,
            move || {
                let events = events.get_ref();
                events.motion.borrow_mut().take();
                let mut display = events.display.borrow_mut();
                if events.stop.requested()
                    || events.epoch.load(Ordering::Acquire) != display.last_epoch
                {
                    return ControlFlow::Break;
                }
                let result = display.animate();
                drop(display);
                if result.is_err() {
                    if !events.stop.requested()
                        && events.epoch.load(Ordering::Acquire)
                            == events.display.borrow().last_epoch
                    {
                        events.stop.fail(Event::DisplayUnavailable);
                    }
                } else {
                    events.schedule();
                    events.animate();
                }
                ControlFlow::Break
            },
        );
        tick.attach(Some(&self.context));
        *active = Some((due, tick));
    }

    pub fn cancel(&self) {
        for source in [&self.pending, &self.fallback] {
            if let Some(source) = source.borrow_mut().take() {
                source.destroy();
            }
        }
        if let Some((_, source)) = self.motion.borrow_mut().take() {
            source.destroy();
        }
    }
}
