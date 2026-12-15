//! GTK surfaces and keyboard input owned by the presentation context.
use super::{
    Input,
    channel::{Permit, Port},
    layout::Target,
    x11::Display,
};
use grelot_config::{Keyboard, Settings};
use grelot_core::{self as core, Action, ActionSource, Id, Navigation, Revision, View};
use gtk4::{gdk, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub(super) enum Command {
    Selection {
        view: Option<View>,
        generation: u64,
        restore: bool,
        action: Option<String>,
    },
    Picker(View),
    Expand(View, bool),
    Pending {
        generation: Option<u64>,
        rows: Vec<PendingRow>,
        present: bool,
    },
    Capacity,
    Configure {
        settings: Arc<Settings>,
        generation: u64,
        reply: Permit<Input>,
    },
    Recover(Recovery),
    RemoveRecovery {
        rows: Vec<core::Row>,
        empty: bool,
    },
    ClearRecovery {
        generation: u64,
        reply: Permit<Input>,
    },
    Fullscreen(BTreeSet<core::Output>),
    Suppress {
        generation: u64,
        reply: Permit<Input>,
    },
}

pub(super) enum Recovery {
    Summary { total: usize, critical: usize },
    Replay(Vec<core::Recovered>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingTarget {
    Live(Revision),
    Recovered(core::Row),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PendingKey {
    Live(Id),
    Recovered(core::Row),
}

impl PendingTarget {
    fn key(self) -> PendingKey {
        match self {
            Self::Live(revision) => PendingKey::Live(revision.id),
            Self::Recovered(row) => PendingKey::Recovered(row),
        }
    }

    pub fn live(self) -> Option<Revision> {
        match self {
            Self::Live(revision) => Some(revision),
            Self::Recovered(_) => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct PendingRow {
    pub target: PendingTarget,
    pub app: String,
    pub summary: String,
    pub body: String,
    pub category: Option<String>,
    pub connected: bool,
    pub actions: Vec<Action>,
    pub original_timestamp: Option<u64>,
}

impl PendingRow {
    pub fn recovered(row: &core::Recovered) -> Self {
        Self {
            target: PendingTarget::Recovered(row.row),
            app: row.app_name.clone(),
            summary: row.summary.clone(),
            body: row.plain_body.clone(),
            category: row.category.clone(),
            connected: false,
            actions: Vec::new(),
            original_timestamp: Some(row.original_timestamp),
        }
    }
}

struct Panel {
    window: gtk4::Window,
    current: gtk4::Label,
    hints: gtk4::Label,
    xid: u32,
    previous: Option<u32>,
    seen: bool,
    confirmed: Option<u64>,
    theme: gtk4::CssProvider,
}
struct List {
    window: gtk4::Window,
    rows: gtk4::ListBox,
    entries: BTreeMap<PendingKey, (PendingRow, gtk4::ListBoxRow)>,
    dismiss_all: gtk4::Button,
    generation: Rc<Cell<u64>>,
}

#[derive(Clone, Copy)]
enum Key {
    Next,
    Previous,
    Control(bool),
    Activate,
    Expand,
    Dismiss,
    Exit,
}
struct Stroke {
    keycode: u32,
    cmd: Key,
    selection: (View, u64),
    target: Option<Target>,
}
pub(super) struct Controller {
    display: Rc<RefCell<Display>>,
    input: Port<Input>,
    epoch: Arc<AtomicU64>,
    selection_epoch: Arc<AtomicU64>,
    presentation_epoch: Arc<AtomicU64>,
    settings: RefCell<Arc<Settings>>,
    selection: Cell<Option<(View, u64)>>,
    selected_action: RefCell<Option<String>>,
    panel: RefCell<Option<Panel>>,
    pending: RefCell<Option<List>>,
    pressed: RefCell<Option<Stroke>>,
    picker: Cell<Option<View>>,
    gtk_ready: Cell<Option<bool>>,
}
impl Controller {
    pub fn new(
        display: Rc<RefCell<Display>>,
        input: Port<Input>,
        epoch: Arc<AtomicU64>,
        selection_epoch: Arc<AtomicU64>,
        presentation_epoch: Arc<AtomicU64>,
        settings: Arc<Settings>,
    ) -> Rc<Self> {
        Rc::new(Self {
            display,
            input,
            epoch,
            selection_epoch,
            presentation_epoch,
            settings: RefCell::new(settings),
            selection: Cell::new(None),
            selected_action: RefCell::new(None),
            panel: RefCell::new(None),
            pending: RefCell::new(None),
            pressed: RefCell::new(None),
            picker: Cell::new(None),
            gtk_ready: Cell::new(None),
        })
    }

    fn send(&self, event: Input) {
        if let Some(reply) = self.input.reserve(true) {
            reply.send(event);
        }
    }
    fn event(&self, event: core::Event) {
        self.send(Input::Interaction(event));
    }

    fn gtk(&self) -> bool {
        if let Some(ready) = self.gtk_ready.get() {
            return ready;
        }
        gdk::set_allowed_backends("x11");
        let ready = gtk4::init().is_ok();
        self.gtk_ready.set(Some(ready));
        ready
    }

    pub fn command(self: &Rc<Self>, epoch: u64, command: Command) {
        // Odd epochs are locked. Even after an unlock, commands queued in a
        // previous epoch cannot reopen presentation or restore old gestures.
        let current = self.presentation_epoch.load(Ordering::Acquire);
        if current != epoch || current % 2 != 0 {
            match &command {
                Command::Pending {
                    generation: Some(generation),
                    ..
                } => {
                    self.send(Input::PendingDrawn {
                        generation: Some(*generation),
                        opened: false,
                    });
                    return;
                }
                Command::Selection { view: Some(_), .. }
                | Command::Picker(_)
                | Command::Expand(_, _)
                | Command::Capacity
                | Command::Recover(_) => return,
                _ => {}
            }
        }
        match command {
            Command::Selection {
                view,
                generation,
                restore,
                action,
            } => {
                if self.selection_epoch.load(Ordering::Acquire) != generation {
                    return;
                }
                self.pressed.borrow_mut().take();
                *self.selected_action.borrow_mut() = action;
                self.selection.set(view.map(|view| (view, generation)));
                if view.is_none() {
                    self.hide_panel(restore);
                }
                self.refresh();
            }
            Command::Picker(view) => {
                self.picker.set(Some(view));
                self.refresh();
            }
            Command::Expand(view, expanded) => {
                let _ = self.display.borrow_mut().set_expanded(
                    view,
                    expanded,
                    &self.input,
                    &self.epoch,
                );
                self.refresh();
            }
            Command::Pending {
                generation,
                rows,
                present,
            } => {
                let opened = self.update_pending(generation, rows, present);
                self.send(Input::PendingDrawn { generation, opened });
            }
            Command::Capacity => {
                let _ = self.display.borrow_mut().show_capacity();
            }
            Command::Configure {
                settings,
                generation,
                reply,
            } => {
                self.pressed.borrow_mut().take();
                if let Some(panel) = self.panel.borrow().as_ref() {
                    panel.hints.set_text(&binding_hints(&settings.keyboard));
                    panel.theme.load_from_data(&panel_style(&settings));
                }
                *self.settings.borrow_mut() = settings.clone();
                let result = if self
                    .display
                    .borrow_mut()
                    .configure(settings, &self.input)
                    .is_ok()
                {
                    Input::SettingsApplied(generation)
                } else {
                    Input::SuppressionFailed
                };
                reply.send(result);
            }
            Command::Recover(mode) => {
                let _ = self.display.borrow_mut().show_recovery(mode);
            }
            Command::RemoveRecovery { rows, empty } => {
                let mut display = self.display.borrow_mut();
                let _ = if empty {
                    display.clear_recovery()
                } else {
                    display.remove_recovery(&rows)
                };
            }
            Command::ClearRecovery { generation, reply } => {
                self.clear_recovery(generation, reply);
            }
            Command::Fullscreen(outputs) => {
                if self.display.borrow_mut().hide_fullscreen(outputs).is_err() {
                    self.send(Input::SuppressionFailed);
                }
            }
            Command::Suppress { generation, reply } => {
                self.selection.set(None);
                self.shutdown();
                if self.gtk_ready.get() == Some(true) {
                    if let Some(display) = gdk::Display::default() {
                        display.sync();
                    }
                }
                let result = if self.display.borrow_mut().suppress().is_ok() {
                    Input::Interaction(core::Event::UiSuppressed(generation))
                } else {
                    Input::SuppressionFailed
                };
                reply.send(result);
            }
        }
    }

    fn clear_recovery(&self, generation: u64, reply: Permit<Input>) {
        let cleared = self.display.borrow_mut().clear_recovery().is_ok();
        let pending = self.pending.borrow_mut().as_mut().and_then(|list| {
            let previous = list.entries.len();
            list.entries.retain(|key, (_, row)| {
                if matches!(key, PendingKey::Recovered(_)) {
                    list.rows.remove(row);
                    false
                } else {
                    true
                }
            });
            list.dismiss_all.set_sensitive(!list.entries.is_empty());
            (previous != list.entries.len() && list.window.is_mapped()).then(|| list.window.clone())
        });
        let Some((window, clock)) =
            pending.and_then(|window| Some((window.clone(), window.frame_clock()?)))
        else {
            reply.send(Input::RecoveryCleared {
                generation,
                cleared,
            });
            return;
        };
        // GtkListBox removal schedules a redraw. Wait until the updated
        // frame has painted, or the window has been unmapped.
        let painted = Rc::new(Cell::new(false));
        let handler = clock.connect_after_paint({
            let painted = painted.clone();
            move |_| painted.set(true)
        });
        clock.request_phase(gdk::FrameClockPhase::PAINT | gdk::FrameClockPhase::AFTER_PAINT);
        let window = window.downgrade();
        let mut reply = Some((reply, handler));
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        glib::timeout_add_local(Duration::from_millis(8), move || {
            let mapped = window.upgrade().is_some_and(|window| window.is_mapped());
            let removed = painted.get() || !mapped;
            if !removed && std::time::Instant::now() < deadline {
                return glib::ControlFlow::Continue;
            }
            if let Some(window) = window.upgrade() {
                gtk4::prelude::WidgetExt::display(&window).sync();
            }
            if let Some((reply, handler)) = reply.take() {
                clock.disconnect(handler);
                reply.send(Input::RecoveryCleared {
                    generation,
                    cleared: cleared && removed,
                });
            }
            glib::ControlFlow::Break
        });
    }

    fn hide_panel(&self, restore: bool) {
        self.picker.set(None);
        self.pressed.borrow_mut().take();
        let Some(panel) = self.panel.borrow_mut().take() else {
            return;
        };
        if restore && panel.window.is_active() {
            if let Some(previous) = panel.previous {
                self.display.borrow().restore_focus(panel.xid, previous);
            }
        }
        let _ = self
            .display
            .borrow_mut()
            .keyboard_selection(None, None, &self.input, &self.epoch);
        gtk4::style_context_remove_provider_for_display(
            &gtk4::prelude::WidgetExt::display(&panel.window),
            &panel.theme,
        );
        panel.window.destroy();
    }

    fn refused(&self, generation: u64) {
        if self.selection.get().is_some_and(|(_, g)| g == generation) {
            self.selection.set(None);
            self.hide_panel(false);
            self.send(Input::FocusResult {
                generation,
                active: false,
            });
        }
    }

    pub fn refresh(self: &Rc<Self>) {
        let Some((view, generation)) = self.selection.get() else {
            return;
        };
        if self.selection_epoch.load(Ordering::Acquire) != generation {
            return;
        }
        let Some(anchor) = self.display.borrow().keyboard_anchor(view) else {
            return;
        };
        if self.panel.borrow().is_none() && !self.make_panel(anchor, generation) {
            self.refused(generation);
            return;
        }
        if self.picker.get() == Some(view) {
            let _ = self
                .display
                .borrow_mut()
                .keyboard_picker(view, &self.input, &self.epoch);
            self.picker.set(None);
        }
        let _ = self.display.borrow_mut().keyboard_selection(
            Some(view),
            self.selected_action.borrow().as_deref(),
            &self.input,
            &self.epoch,
        );
        let label = self
            .display
            .borrow()
            .keyboard_label(view)
            .unwrap_or_else(|| "Notification".into());
        if let Some(panel) = self.panel.borrow().as_ref() {
            panel.current.set_text(&label);
        }
        self.focus_changed();
    }

    fn make_panel(self: &Rc<Self>, anchor: super::geometry::Rect, generation: u64) -> bool {
        if !self.gtk() {
            return false;
        }
        let previous = self.display.borrow().active_window();
        let window = gtk4::Window::builder()
            .title("Grelot keyboard")
            .resizable(false)
            .default_width(260)
            .build();
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 7);
        for margin in ["margin-top", "margin-bottom", "margin-start", "margin-end"] {
            column.set_property(margin, 12);
        }
        let current = gtk4::Label::new(Some("Notification"));
        current.add_css_class("heading");
        current.set_focusable(true);
        current.set_max_width_chars(32);
        current.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        column.append(&current);
        let settings = self.settings.borrow();
        let hints = gtk4::Label::new(Some(&binding_hints(&settings.keyboard)));
        hints.set_justify(gtk4::Justification::Center);
        hints.set_wrap(true);
        hints.set_max_width_chars(36);
        column.append(&hints);
        window.set_child(Some(&column));
        let theme = gtk4::CssProvider::new();
        theme.load_from_data(&panel_style(&settings));
        window.add_css_class("grelot-keys");
        gtk4::style_context_add_provider_for_display(
            &gtk4::prelude::WidgetExt::display(&window),
            &theme,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let Some(xid) = dialog(&window, &self.display) else {
            return false;
        };
        let controller = gtk4::EventControllerKey::new();
        controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        controller.connect_key_pressed(move |_, key, keycode, mods| {
            weak.upgrade().map_or(glib::Propagation::Proceed, |this| {
                this.key_press(key, keycode, mods)
            })
        });
        let weak = Rc::downgrade(self);
        controller.connect_key_released(move |source, _, keycode, _| {
            if let Some(this) = weak.upgrade() {
                this.key_release(keycode, source.current_event_time());
            }
        });
        window.add_controller(controller);
        let weak = Rc::downgrade(self);
        window.connect_close_request(move |_| {
            if let Some(this) = weak.upgrade() {
                this.event(core::Event::ExitInteraction);
            }
            glib::Propagation::Stop
        });
        let weak = Rc::downgrade(self);
        window.connect_is_active_notify(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.focus_changed();
                }
            });
        });
        *self.panel.borrow_mut() = Some(Panel {
            window: window.clone(),
            current: current.clone(),
            hints,
            xid,
            previous,
            seen: false,
            confirmed: None,
            theme,
        });
        if self.selection_epoch.load(Ordering::Acquire) != generation {
            self.hide_panel(false);
            return false;
        }
        window.present();
        current.grab_focus();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(45), move || {
            if let Some(this) = weak.upgrade() {
                if let Some(panel) = this.panel.borrow().as_ref().filter(|p| p.xid == xid) {
                    this.display.borrow().place_dialog(
                        xid,
                        anchor,
                        panel.window.width().max(260),
                        panel.window.height().max(112),
                    );
                }
            }
        });
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(550), move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let unmapped = this
                .panel
                .borrow()
                .as_ref()
                .is_some_and(|p| p.xid == xid && !p.seen);
            if unmapped {
                let pending = this.selection.get().map_or(generation, |(_, g)| g);
                this.refused(pending);
            }
        });
        true
    }

    fn focus_changed(&self) {
        let Some((_, generation)) = self.selection.get() else {
            return;
        };
        let mut panel = self.panel.borrow_mut();
        let Some(current) = panel.as_mut() else {
            return;
        };
        if current.window.is_active() {
            current.seen = true;
            if current.confirmed != Some(generation) {
                current.confirmed = Some(generation);
                self.send(Input::FocusResult {
                    generation,
                    active: true,
                });
            }
        } else if current.seen {
            drop(panel);
            self.selection.set(None);
            self.hide_panel(false);
            self.event(core::Event::ExitInteraction);
        }
    }

    fn key_press(&self, key: gdk::Key, keycode: u32, mods: gdk::ModifierType) -> glib::Propagation {
        let Some(selection) = self.selection.get() else {
            return glib::Propagation::Proceed;
        };
        let Some(cmd) = key_command(&self.settings.borrow().keyboard, key, mods) else {
            return glib::Propagation::Proceed;
        };
        if self.pressed.borrow().is_none() {
            let target = self.display.borrow().keyboard_target(selection.0);
            *self.pressed.borrow_mut() = Some(Stroke {
                keycode,
                cmd,
                selection,
                target,
            });
        }
        glib::Propagation::Stop
    }

    fn key_release(self: &Rc<Self>, keycode: u32, time: u32) {
        // The key symbol can change when a modifier is released first.
        if self
            .pressed
            .borrow()
            .as_ref()
            .is_none_or(|p| p.keycode != keycode)
        {
            return;
        }
        let stroke = self.pressed.borrow_mut().take().unwrap();
        if self.selection.get() != Some(stroke.selection)
            || self.selection_epoch.load(Ordering::Acquire) != stroke.selection.1
            || !self
                .panel
                .borrow()
                .as_ref()
                .is_some_and(|p| p.window.is_active())
        {
            return;
        }
        let (view, generation) = stroke.selection;
        match stroke.cmd {
            Key::Next | Key::Previous => {
                self.event(core::Event::Navigate {
                    request: 0,
                    output: None,
                    direction: if matches!(stroke.cmd, Key::Next) {
                        Navigation::Next
                    } else {
                        Navigation::Previous
                    },
                });
            }
            Key::Exit => self.event(core::Event::ExitInteraction),
            Key::Dismiss => {
                let _ = self.display.borrow_mut().keyboard_activate(
                    view,
                    generation,
                    Target::Dismiss,
                    time,
                    &self.input,
                    &self.epoch,
                );
            }
            Key::Expand => {
                let _ = self.display.borrow_mut().keyboard_activate(
                    view,
                    generation,
                    Target::Expand,
                    time,
                    &self.input,
                    &self.epoch,
                );
            }
            Key::Activate => {
                let target = stroke.target.unwrap_or(Target::Body);
                let mut display = self.display.borrow_mut();
                if display.keyboard_target(view).unwrap_or(Target::Body) == target {
                    let _ = display.keyboard_activate(
                        view,
                        generation,
                        target,
                        time,
                        &self.input,
                        &self.epoch,
                    );
                }
            }
            Key::Control(backwards) => {
                let key = {
                    let mut display = self.display.borrow_mut();
                    let _ = display.keyboard_traverse(view, backwards, &self.input, &self.epoch);
                    display.keyboard_action(view)
                };
                if *self.selected_action.borrow() != key {
                    self.event(core::Event::SelectAction {
                        view,
                        generation,
                        key,
                    });
                }
            }
        }
        self.refresh();
    }

    fn update_pending(
        self: &Rc<Self>,
        generation: Option<u64>,
        rows: Vec<PendingRow>,
        present: bool,
    ) -> bool {
        let Some(generation) = generation else {
            if let Some(list) = self.pending.borrow_mut().take() {
                list.window.destroy();
            }
            return false;
        };
        if !self.gtk() {
            return false;
        }
        if (present || self.pending.borrow().is_none()) && self.selection.take().is_some() {
            self.hide_panel(false);
        }
        let mut pending = self.pending.borrow_mut();
        let initial = pending.is_none();
        let list = pending.get_or_insert_with(|| make_list(&self.input, generation));
        list.generation.set(generation);
        let live: BTreeMap<_, _> = rows.iter().map(|r| (r.target.key(), r)).collect();
        list.entries.retain(|id, (data, row)| {
            let keep = live.get(id).is_some_and(|current| *current == data);
            if !keep {
                list.rows.remove(row);
            }
            keep
        });
        for (index, data) in rows.into_iter().enumerate() {
            list.entries.entry(data.target.key()).or_insert_with(|| {
                let row = pending_row(&data, &self.input, generation);
                list.rows.insert(&row, index as i32);
                (data, row)
            });
        }
        list.dismiss_all.set_sensitive(!list.entries.is_empty());
        if initial || present {
            list.window.present();
        }
        true
    }

    pub fn shutdown(&self) {
        self.hide_panel(false);
        if let Some(list) = self.pending.borrow_mut().take() {
            list.window.destroy();
        }
    }
}

fn panel_style(settings: &Settings) -> String {
    let style = &settings.theme.normal;
    format!(
        "window.grelot-keys {{background-color: {};color: {};}}",
        style.background, style.text
    )
}

fn binding_hints(keys: &Keyboard) -> String {
    let key = |bindings: &[String]| bindings.first().map_or("—", String::as_str).to_owned();
    format!(
        "{} / {}  Move    {} / {}  Controls\n{}  Activate    {}  Expand\n{}  Dismiss    {}  Exit",
        key(&keys.next),
        key(&keys.previous),
        key(&keys.next_control),
        key(&keys.previous_control),
        key(&keys.activate),
        key(&keys.expand),
        key(&keys.dismiss),
        key(&keys.exit),
    )
}

fn key_command(settings: &Keyboard, key: gdk::Key, mods: gdk::ModifierType) -> Option<Key> {
    let key = if key == gdk::Key::ISO_Left_Tab {
        gdk::Key::Tab
    } else {
        key
    };
    let mut name = String::new();
    if mods.contains(gdk::ModifierType::CONTROL_MASK) {
        name.push_str("Ctrl+");
    }
    if mods.contains(gdk::ModifierType::ALT_MASK) {
        name.push_str("Alt+");
    }
    if mods.contains(gdk::ModifierType::SUPER_MASK) {
        name.push_str("Super+");
    }
    if mods.contains(gdk::ModifierType::SHIFT_MASK) {
        name.push_str("Shift+");
    }
    let key_name = key.name()?;
    name.push_str(match key_name.as_str() {
        "Return" | "KP_Enter" => "Enter",
        "KP_Up" => "Up",
        "KP_Down" => "Down",
        "KP_Delete" => "Delete",
        "plus" => "+",
        text => text,
    });
    [
        (&settings.next, Key::Next),
        (&settings.previous, Key::Previous),
        (&settings.next_control, Key::Control(false)),
        (&settings.previous_control, Key::Control(true)),
        (&settings.activate, Key::Activate),
        (&settings.expand, Key::Expand),
        (&settings.dismiss, Key::Dismiss),
        (&settings.exit, Key::Exit),
    ]
    .into_iter()
    .find(|(keys, _)| {
        keys.iter()
            .any(|binding| binding.eq_ignore_ascii_case(&name))
    })
    .map(|(_, cmd)| cmd)
}

fn dialog(window: &gtk4::Window, display: &RefCell<Display>) -> Option<u32> {
    gtk4::prelude::WidgetExt::realize(window);
    let surface = window.surface()?;
    let xid = xid::get(&surface)?;
    surface.display().sync();
    display.borrow().mark_dialog(xid).ok()?;
    Some(xid)
}

#[allow(unsafe_code)]
mod xid {
    use gtk4::{gdk, prelude::*};
    unsafe extern "C" {
        fn gdk_x11_surface_get_xid(surface: *mut gdk::ffi::GdkSurface) -> libc::c_ulong;
    }
    pub(super) fn get(surface: &gdk::Surface) -> Option<u32> {
        if surface.display().type_().name() != "GdkX11Display" {
            return None;
        }
        // SAFETY: the realized X11 surface stays alive through the query.
        let id = unsafe { gdk_x11_surface_get_xid(surface.as_ptr()) };
        u32::try_from(id).ok().filter(|id| *id != 0)
    }
}

fn emit(input: &Port<Input>, event: core::Event) {
    if let Some(reply) = input.reserve(true) {
        reply.send(Input::Interaction(event));
    }
}

fn make_list(input: &Port<Input>, generation: u64) -> List {
    let window = gtk4::Window::builder()
        .title("Grelot Pending")
        .default_width(580)
        .default_height(530)
        .build();
    let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let toolbar = gtk4::HeaderBar::new();
    let dismiss_all = gtk4::Button::with_label("Dismiss all");
    dismiss_all.add_css_class("destructive-action");
    toolbar.pack_start(&dismiss_all);
    window.set_titlebar(Some(&toolbar));
    let rows = gtk4::ListBox::new();
    rows.set_selection_mode(gtk4::SelectionMode::None);
    rows.set_placeholder(Some(&gtk4::Label::new(Some("No pending notifications"))));
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&rows)
        .build();
    column.append(&scroll);
    window.set_child(Some(&column));
    let current = Rc::new(Cell::new(generation));
    dismiss_all.connect_clicked({
        let input = input.clone();
        let current = current.clone();
        move |_| {
            emit(
                &input,
                core::Event::DismissAllPending {
                    generation: current.get(),
                },
            )
        }
    });
    window.connect_close_request({
        let input = input.clone();
        move |_| {
            emit(&input, core::Event::ClosePending);
            glib::Propagation::Stop
        }
    });
    let keyboard = gtk4::EventControllerKey::new();
    keyboard.connect_key_pressed({
        let input = input.clone();
        move |_, key, _, _| {
            if key == gdk::Key::Escape {
                emit(&input, core::Event::ClosePending);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
    });
    window.add_controller(keyboard);
    List {
        window,
        rows,
        entries: BTreeMap::new(),
        dismiss_all,
        generation: current,
    }
}

fn pending_row(data: &PendingRow, input: &Port<Input>, generation: u64) -> gtk4::ListBoxRow {
    let column = gtk4::Box::new(gtk4::Orientation::Vertical, 5);
    for margin in ["margin-top", "margin-bottom", "margin-start", "margin-end"] {
        column.set_property(margin, 10);
    }
    let heading = gtk4::Label::new(Some(&data.summary));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    heading.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    heading.add_css_class("heading");
    column.append(&heading);
    let timestamp = data.original_timestamp.and_then(|ts| {
        glib::DateTime::from_unix_local(i64::try_from(ts).ok()?)
            .ok()?
            .format("%x %X")
            .ok()
    });
    let details = [
        Some(data.app.as_str()),
        data.category.as_deref(),
        timestamp.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|value| !value.is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    if !details.is_empty() {
        let label = gtk4::Label::new(Some(&details));
        label.set_xalign(0.0);
        label.set_wrap(true);
        column.append(&label);
    }
    if !data.body.is_empty() {
        let expander = gtk4::Expander::new(Some("Message"));
        let body = data.body.clone();
        let recovered = data.target.live().is_none();
        expander.connect_expanded_notify(move |details| {
            if details.is_expanded() && details.child().is_none() {
                let view;
                let text = if recovered {
                    body.as_str()
                } else {
                    view = super::content::parse(&body, false, false);
                    &view.text
                };
                let label = gtk4::Label::new(Some(text));
                label.set_xalign(0.0);
                label.set_selectable(true);
                label.set_wrap(true);
                label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                details.set_child(Some(&label));
            }
        });
        column.append(&expander);
    }
    let buttons = gtk4::FlowBox::new();
    buttons.set_selection_mode(gtk4::SelectionMode::None);
    buttons.set_max_children_per_line(4);
    buttons.set_column_spacing(6);
    buttons.set_row_spacing(4);
    let dismiss = gtk4::Button::with_label("Dismiss");
    let target = data.target;
    dismiss.connect_clicked({
        let input = input.clone();
        move |_| {
            let event = match target {
                PendingTarget::Live(revision) => core::Event::DismissPending {
                    revision,
                    generation,
                },
                PendingTarget::Recovered(row) => core::Event::DismissRecovered { row, generation },
            };
            emit(&input, event);
        }
    });
    buttons.insert(&dismiss, -1);
    for (revision, action) in target
        .live()
        .into_iter()
        .flat_map(|revision| data.actions.iter().map(move |action| (revision, action)))
    {
        let label = if action.label.is_empty() && action.key == "default" {
            "Open"
        } else {
            &action.label
        };
        let button = gtk4::Button::with_label(label);
        button.set_sensitive(data.connected);
        button.connect_clicked({
            let input = input.clone();
            let key = action.key.clone();
            move |_| {
                emit(
                    &input,
                    core::Event::Action {
                        source: ActionSource::Pending {
                            revision,
                            generation,
                        },
                        key: key.clone(),
                        token: None,
                    },
                )
            }
        });
        buttons.insert(&button, -1);
    }
    column.append(&buttons);
    gtk4::ListBoxRow::builder()
        .child(&column)
        .activatable(false)
        .selectable(false)
        .build()
}
