use super::{
    Input, Stop, Toast,
    channel::{Permit, Port},
    id,
};
use crate::diagnostics::Event;
use glib::{ControlFlow, IOCondition, MainContext, Priority, Source, thread_guard::ThreadGuard};
use grelot_config::{Layout, Position};
use grelot_core::{DISPATCH_LIMIT, Id, View};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io,
    os::fd::{AsFd, AsRawFd, OwnedFd},
    rc::Rc,
};
use x11rb::{
    COPY_FROM_PARENT,
    connection::{Connection, RequestConnection},
    protocol::{Event as XEvent, xproto::*},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct WindowView {
    window: Window,
    gc: Gcontext,
    view: View,
    lifetime: u64,
    pixels: Vec<u8>,
}
struct Press {
    window: Window,
    view: View,
    completion: Permit<Input>,
}
pub struct Display {
    x: RustConnection,
    root: Window,
    kind_atom: Atom,
    notification_atom: Atom,
    screen_width: u16,
    screen_height: u16,
    width: u16,
    height: u16,
    margin: u16,
    gap: u16,
    position: Position,
    swapped_bytes: bool,
    windows: BTreeMap<Id, WindowView>,
    press: Option<Press>,
}

impl Display {
    pub fn open(layout: &Layout) -> Result<Self> {
        let (x, index) = x11rb::connect(None)?;
        let screen = &x.setup().roots[index];
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == screen.root_visual);
        let format = x
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == screen.root_depth);
        if screen.root_depth != 24
            || !format.is_some_and(|f| f.bits_per_pixel == 32 && f.scanline_pad == 32)
            || !visual.is_some_and(|v| {
                v.class == VisualClass::TRUE_COLOR
                    && (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)
            })
        {
            return Err(io::Error::other("unsupported X11 visual").into());
        }
        let atom = |name: &[u8]| -> Result<Atom> { Ok(x.intern_atom(false, name)?.reply()?.atom) };
        let kind_atom = atom(b"_NET_WM_WINDOW_TYPE")?;
        let notification_atom = atom(b"_NET_WM_WINDOW_TYPE_NOTIFICATION")?;
        let screen_width = screen.width_in_pixels;
        let screen_height = screen.height_in_pixels;
        let root = screen.root;
        let margin = layout
            .margin
            .min(u64::from(screen_width.min(screen_height) / 4)) as u16;
        let gap = layout.gap as u16;
        let width = (layout.width as u16)
            .min(screen_width.saturating_sub(2 * margin))
            .max(1);
        let height = 96.min(screen_height.saturating_sub(2 * margin)).max(1);
        let swapped_bytes =
            (x.setup().image_byte_order == ImageOrder::LSB_FIRST) != cfg!(target_endian = "little");
        // Verify that the production text stack can create a Cairo/Pango layout.
        let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 1, 1)?;
        let context = cairo::Context::new(&surface)?;
        let _ = pangocairo::functions::create_layout(&context);
        Ok(Self {
            x,
            root,
            kind_atom,
            notification_atom,
            screen_width,
            screen_height,
            width,
            height,
            margin,
            gap,
            position: layout.position,
            swapped_bytes,
            windows: BTreeMap::new(),
            press: None,
        })
    }

    pub fn socket(&self) -> io::Result<OwnedFd> {
        self.x.stream().as_fd().try_clone_to_owned()
    }

    pub fn clear(&mut self) {
        self.press = None;
        for entry in std::mem::take(&mut self.windows).into_values() {
            let _ = self.x.destroy_window(entry.window);
            let _ = self.x.free_gc(entry.gc);
        }
        let _ = self.x.flush();
    }

    pub fn slots(&self) -> usize {
        let available = u32::from(self.screen_height.saturating_sub(2 * self.margin));
        ((available + u32::from(self.gap)) / u32::from(self.height + self.gap)).max(1) as usize
    }

    fn location(&self, index: usize) -> (i16, i16) {
        let right = matches!(self.position, Position::TopRight | Position::BottomRight);
        let bottom = matches!(self.position, Position::BottomLeft | Position::BottomRight);
        let x = if right {
            self.screen_width.saturating_sub(self.width + self.margin)
        } else {
            self.margin
        };
        let offset = self
            .margin
            .saturating_add((index as u16).saturating_mul(self.height + self.gap));
        let y = if bottom {
            self.screen_height
                .saturating_sub(self.height.saturating_add(offset))
        } else {
            offset
        };
        (x.min(i16::MAX as u16) as i16, y.min(i16::MAX as u16) as i16)
    }

    fn create(&self, toast: &Toast, x: i16, y: i16) -> Result<WindowView> {
        let window = self.x.generate_id()?;
        let gc = self.x.generate_id()?;
        self.x
            .create_window(
                24,
                window,
                self.root,
                x,
                y,
                self.width,
                self.height,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .background_pixel(0x20242b)
                    .event_mask(
                        EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                    ),
            )?
            .check()?;
        self.x.create_gc(gc, window, &CreateGCAux::new())?.check()?;
        self.x
            .change_property32(
                PropMode::REPLACE,
                window,
                self.kind_atom,
                AtomEnum::ATOM,
                &[self.notification_atom],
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
        Ok(WindowView {
            window,
            gc,
            view: toast.view,
            lifetime: toast.lifetime,
            pixels: self.render(toast)?,
        })
    }

    fn render(&self, toast: &Toast) -> Result<Vec<u8>> {
        use pangocairo::pango::{self, FontDescription};
        let mut surface = cairo::ImageSurface::create(
            cairo::Format::Rgb24,
            self.width.into(),
            self.height.into(),
        )?;
        {
            let context = cairo::Context::new(&surface)?;
            context.set_source_rgb(0.125, 0.141, 0.169);
            context.paint()?;
            context.set_source_rgb(0.54, 0.70, 0.98);
            context.rectangle(0.0, 0.0, 4.0, f64::from(self.height));
            context.fill()?;
            let label = pangocairo::functions::create_layout(&context);
            label.set_width(i32::from(self.width.saturating_sub(28)).max(1) * pango::SCALE);
            label.set_wrap(pango::WrapMode::WordChar);
            label.set_ellipsize(pango::EllipsizeMode::End);
            let mut y = 8.0;
            for (text, font, max_lines, gap) in [
                (&toast.app, "sans-serif 9", 1, 2.0),
                (&toast.summary, "sans-serif Bold 11", 2, 3.0),
                (&toast.body, "sans-serif 10", 2, 0.0),
            ] {
                if text.is_empty() || y >= f64::from(self.height) {
                    continue;
                }
                label.set_font_description(Some(&FontDescription::from_string(font)));
                label.set_height(-max_lines);
                label.set_text(text);
                context.set_source_rgb(0.90, 0.91, 0.93);
                context.move_to(16.0, y);
                pangocairo::functions::show_layout(&context, &label);
                y += f64::from(label.pixel_size().1) + gap;
            }
        }
        let mut pixels = surface.data()?.to_vec();
        if self.swapped_bytes {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.reverse();
            }
        }
        Ok(pixels)
    }

    fn paint(&self, entry: &WindowView) -> Result<()> {
        let stride = usize::from(self.width) * 4;
        let rows = (self.x.maximum_request_bytes().saturating_sub(64) / stride).max(1);
        for (i, pixels) in entry.pixels.chunks(stride * rows).enumerate() {
            self.x
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    entry.window,
                    entry.gc,
                    self.width,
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

    pub fn draw(&mut self, toasts: &[Toast], current: impl Fn() -> bool) -> Result<Vec<View>> {
        // Check for a newer revision after the initial X11 round trip. A
        // server grab or delayed X11 reply can make a queued frame obsolete.
        self.x.get_input_focus()?.reply()?;
        if !current() {
            return Ok(self.mapped());
        }
        let removed: Vec<_> = self
            .windows
            .iter()
            .filter(|(id, entry)| {
                !toasts
                    .iter()
                    .any(|t| super::id(t.view) == **id && t.lifetime == entry.lifetime)
            })
            .map(|(&id, _)| id)
            .collect();
        for id in removed {
            let entry = self.windows.remove(&id).unwrap();
            self.x.destroy_window(entry.window)?.check()?;
            self.x.free_gc(entry.gc)?.check()?;
        }
        if self
            .press
            .as_ref()
            .is_some_and(|p| !toasts.iter().any(|t| t.view == p.view))
        {
            self.press = None;
        }
        for (index, toast) in toasts.iter().enumerate() {
            if !current() {
                break;
            }
            let (x, y) = self.location(index);
            let id = id(toast.view);
            if let Some(mut entry) = self.windows.remove(&id) {
                if entry.view != toast.view {
                    let pixels = self.render(toast)?;
                    if !current() {
                        self.windows.insert(id, entry);
                        break;
                    }
                    entry.view = toast.view;
                    entry.pixels = pixels;
                    self.paint(&entry)?;
                }
                self.x
                    .configure_window(
                        entry.window,
                        &ConfigureWindowAux::new().x(i32::from(x)).y(i32::from(y)),
                    )?
                    .check()?;
                self.windows.insert(id, entry);
            } else {
                let entry = self.create(toast, x, y)?;
                if !current() {
                    self.x.destroy_window(entry.window)?.check()?;
                    self.x.free_gc(entry.gc)?.check()?;
                    break;
                }
                self.x.map_window(entry.window)?.check()?;
                self.paint(&entry)?;
                self.windows.insert(id, entry);
            }
        }
        // Fence the map and paint requests before reporting visibility.
        self.x.get_input_focus()?.reply()?;
        Ok(self.mapped())
    }

    fn mapped(&self) -> Vec<View> {
        self.windows.values().map(|entry| entry.view).collect()
    }

    fn window_view(&self, window: Window) -> Option<&WindowView> {
        self.windows.values().find(|entry| entry.window == window)
    }
    fn drain(&mut self, input: &Port<Input>) -> Result<bool> {
        for _ in 0..DISPATCH_LIMIT {
            let Some(event) = self.x.poll_for_event()? else {
                return Ok(false);
            };
            match event {
                XEvent::Expose(e) if e.count == 0 => {
                    if let Some(entry) = self.window_view(e.window) {
                        self.paint(entry)?;
                    }
                }
                XEvent::ButtonPress(e) if e.detail == 3 => {
                    self.press = self.window_view(e.event).and_then(|entry| {
                        Some(Press {
                            window: entry.window,
                            view: entry.view,
                            completion: input.reserve(true)?,
                        })
                    });
                }
                XEvent::ButtonRelease(e) if e.detail == 3 => {
                    if let Some(press) = self.press.take().filter(|press| {
                        press.window == e.event
                            && self
                                .window_view(e.event)
                                .is_some_and(|entry| entry.view == press.view)
                            && (0..i32::from(self.width)).contains(&i32::from(e.event_x))
                            && (0..i32::from(self.height)).contains(&i32::from(e.event_y))
                    }) {
                        press.completion.send(Input::Dismiss(press.view));
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    }
}

/// A checked request may buffer X events internally and drain the socket.
#[derive(Clone)]
pub struct Events {
    display: Rc<RefCell<Display>>,
    input: Port<Input>,
    stop: Stop,
    context: MainContext,
    pending: Rc<RefCell<Option<Source>>>,
}
impl Events {
    pub fn attach(
        context: &MainContext,
        display: Rc<RefCell<Display>>,
        input: Port<Input>,
        stop: Stop,
    ) -> (Self, Source) {
        let events = Self {
            display,
            input,
            stop,
            context: context.clone(),
            pending: Rc::new(RefCell::new(None)),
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
        (events, source)
    }

    pub fn process(&self) {
        match self.display.borrow_mut().drain(&self.input) {
            Ok(false) => {}
            Ok(true) => self.schedule(),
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

    pub fn cancel(&self) {
        if let Some(source) = self.pending.borrow_mut().take() {
            source.destroy();
        }
    }
}
