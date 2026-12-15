use super::{super::interaction::Recovery, *};
use grelot_core::{Event as CoreEvent, Row};

pub(super) struct Capacity {
    pub window: Window,
    pub output: Output,
    gc: Gcontext,
    width: u16,
    height: u16,
    pixels: Vec<u8>,
    pub until: u64,
}

pub(super) struct RecoveryCard {
    pub window: Window,
    gc: Gcontext,
    pub row: Option<Row>,
    pub output: Output,
    pub rect: Rect,
    pixels: Vec<u8>,
}

impl Display {
    fn atom(&self, name: &[u8]) -> Result<Atom> {
        Ok(self.x.intern_atom(false, name)?.reply()?.atom)
    }
    fn property(&self, window: Window, name: &[u8]) -> Option<u32> {
        let atom = self.atom(name).ok()?;
        self.x
            .get_property(false, window, atom, AtomEnum::ANY, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()
    }
    pub fn active_window(&self) -> Option<Window> {
        self.property(self.root, b"_NET_ACTIVE_WINDOW")
            .filter(|id| *id != 0)
    }
    pub fn restore_focus(&self, panel: Window, previous: Window) {
        let allowed = self.active_window() == Some(panel)
            && self
                .x
                .get_window_attributes(previous)
                .ok()
                .and_then(|r| r.reply().ok())
                .is_some_and(|a| a.map_state == MapState::VIEWABLE)
            && self
                .property(self.root, b"_NET_CURRENT_DESKTOP")
                .is_some_and(|d| self.property(previous, b"_NET_WM_DESKTOP") == Some(d));
        if allowed {
            if let Ok(atom) = self.atom(b"_NET_ACTIVE_WINDOW") {
                let request = ClientMessageEvent::new(32, previous, atom, [1, 0, panel, 0, 0]);
                let _ = self.x.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
                    request,
                );
                let _ = self.x.flush();
            }
        }
    }
    pub fn mark_dialog(&self, window: Window) -> Result<()> {
        self.x
            .change_property32(
                PropMode::REPLACE,
                window,
                self.atoms.kind,
                AtomEnum::ATOM,
                &[self.atom(b"_NET_WM_WINDOW_TYPE_DIALOG")?],
            )?
            .check()?;
        Ok(())
    }
    pub fn place_dialog(&self, window: Window, anchor: Rect, width: i32, height: i32) {
        let Some(monitor) = self
            .desktop
            .monitors
            .iter()
            .filter(|m| m.rect.overlap(anchor).is_some())
            .max_by_key(|m| m.rect.overlap(anchor).map_or(0, Rect::area))
        else {
            return;
        };
        let m = monitor.rect;
        let width = (width + 12).min(m.w);
        let height = (height + 32).min(m.h);
        let edge = 10;
        let candidates = [
            (anchor.x - width - edge, anchor.y),
            (anchor.right() + edge, anchor.y),
            (anchor.x, anchor.bottom() + edge),
            (anchor.x, anchor.y - height - edge),
            (m.x + edge, m.y + edge),
            (m.right() - width - edge, m.bottom() - height - edge),
        ];
        let Some((x, y)) = candidates
            .into_iter()
            .map(|(x, y)| {
                (
                    x.clamp(m.x, m.right() - width),
                    y.clamp(m.y, m.bottom() - height),
                )
            })
            .find(|&(x, y)| {
                anchor
                    .overlap(Rect {
                        x,
                        y,
                        w: width,
                        h: height,
                    })
                    .is_none()
            })
        else {
            return;
        };
        let _ = self
            .x
            .configure_window(window, &ConfigureWindowAux::new().x(x).y(y));
        let _ = self.x.flush();
    }
    fn keyboard_entry(&self, view: View) -> Option<&WindowView> {
        self.windows
            .get(&id(view))
            .filter(|entry| entry.toast.view == Some(view))
    }
    fn keyboard_entry_mut(&mut self, view: View) -> Option<&mut WindowView> {
        self.windows
            .get_mut(&id(view))
            .filter(|entry| entry.toast.view == Some(view))
    }
    pub fn keyboard_anchor(&self, view: View) -> Option<Rect> {
        Some(self.keyboard_entry(view)?.placement)
    }
    pub fn keyboard_target(&self, view: View) -> Option<Target> {
        self.keyboard_entry(view)?.state.keyboard.clone()
    }
    pub fn keyboard_action(&self, view: View) -> Option<String> {
        let entry = self.keyboard_entry(view)?;
        let Target::Action(index) = entry.state.keyboard.as_ref()? else {
            return None;
        };
        Some(entry.toast.actions.get(*index)?.key.clone())
    }
    pub fn keyboard_label(&self, view: View) -> Option<String> {
        let entry = self.keyboard_entry(view)?;
        let target = entry.state.keyboard.as_ref()?;
        if let Target::Link(index) = target {
            return entry
                .toast
                .content
                .links
                .get(*index)
                .and_then(|link| entry.toast.content.text.get(link.range.clone()))
                .map(String::from);
        }
        if *target == Target::Body {
            return Some(
                entry
                    .toast
                    .actions
                    .iter()
                    .find(|action| action.key == "default" && entry.toast.connected)
                    .map_or_else(|| "Notification".into(), |action| action.label.clone()),
            );
        }
        entry.layout.control_label(target).map(String::from)
    }
    pub fn keyboard_selection(
        &mut self,
        view: Option<View>,
        action: Option<&str>,
        input: &Port<Input>,
        epoch: &AtomicU64,
    ) -> Result<()> {
        for entry in self.windows.values_mut() {
            let this = entry.toast.view;
            if view.is_some() && this == view && entry.state.keyboard.is_none() {
                let control = action
                    .and_then(|key| entry.toast.actions.iter().position(|a| a.key == key))
                    .map(Target::Action)
                    .filter(|target| entry.layout.control_label(target).is_some());
                entry.state.keyboard = Some(control.unwrap_or(Target::Body));
                self.refresh = true;
            } else if this != view && entry.state.keyboard.take().is_some() {
                if entry.state.menu || entry.state.prompt.is_some() {
                    entry.state.menu = false;
                    entry.state.prompt = None;
                    if let Some(view) = this {
                        Self::pause(input, view, Pause::Menu, false);
                    }
                }
                entry.state.preview = None;
                self.refresh = true;
            }
        }
        self.redraw_local(input, epoch)
    }
    pub fn set_expanded(
        &mut self,
        view: View,
        expanded: bool,
        input: &Port<Input>,
        epoch: &AtomicU64,
    ) -> Result<()> {
        if let Some(entry) = self.keyboard_entry_mut(view) {
            entry.state.expanded = expanded;
            entry.state.scroll = 0;
            self.refresh = true;
        }
        self.redraw_local(input, epoch)
    }
    pub fn keyboard_picker(
        &mut self,
        view: View,
        input: &Port<Input>,
        epoch: &AtomicU64,
    ) -> Result<()> {
        if let Some(entry) = self.keyboard_entry_mut(view) {
            if entry.toast.connected && !entry.toast.actions.is_empty() {
                entry.state.menu = true;
                entry.state.all_actions = true;
                entry.state.menu_offset = 0;
                entry.state.prompt = None;
                entry.state.keyboard = Some(Target::Action(0));
                Self::pause(input, view, Pause::Menu, true);
                self.refresh = true;
            }
        }
        self.redraw_local(input, epoch)
    }
    pub fn keyboard_traverse(
        &mut self,
        view: View,
        backwards: bool,
        input: &Port<Input>,
        epoch: &AtomicU64,
    ) -> Result<()> {
        let allowed = &self.settings.links.allowed_schemes;
        let Some(entry) = self.keyboard_entry(view) else {
            return Ok(());
        };
        let mut targets = if entry.state.menu {
            let mut list: Vec<_> = entry
                .toast
                .actions
                .iter()
                .enumerate()
                .filter(|(_, a)| entry.state.all_actions || a.key != "default")
                .map(|(i, _)| Target::Action(i))
                .collect();
            list.push(Target::Dismiss);
            list
        } else if entry.state.prompt.is_some() {
            vec![Target::Open, Target::Copy, Target::Cancel, Target::Dismiss]
        } else {
            let mut list = vec![Target::Body];
            list.extend(entry.layout.control_targets());
            list.extend(
                entry
                    .toast
                    .content
                    .links
                    .iter()
                    .enumerate()
                    .filter(|(i, l)| {
                        l.url
                            .as_ref()
                            .is_some_and(|url| content::permitted(url, allowed))
                            && (entry.state.expanded || entry.layout.fully_visible(*i))
                    })
                    .map(|(i, _)| Target::Link(i)),
            );
            list
        };
        if backwards {
            targets.reverse();
        }
        let index = targets
            .iter()
            .position(|t| entry.state.keyboard.as_ref() == Some(t));
        let target = targets[index.map_or(0, |i| (i + 1) % targets.len())].clone();
        let entry = self.keyboard_entry_mut(view).unwrap();
        if let Target::Action(_) = target {
            if entry.state.menu && entry.layout.control_label(&target).is_none() {
                entry.state.menu_offset = entry
                    .toast
                    .actions
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| entry.state.all_actions || a.key != "default")
                    .position(|(index, _)| target == Target::Action(index))
                    .unwrap_or(0);
            }
        }
        if let Target::Link(index) = target {
            entry.state.preview = Some(index);
            if let Some(scroll) = entry.layout.scroll_to_link(index) {
                entry.state.scroll = scroll;
            }
        } else {
            entry.state.preview = None;
        }
        entry.state.keyboard = Some(target);
        self.refresh = true;
        self.redraw_local(input, epoch)
    }
    pub fn keyboard_activate(
        &mut self,
        view: View,
        generation: u64,
        target: Target,
        time: u32,
        input: &Port<Input>,
        epoch: &AtomicU64,
    ) -> Result<()> {
        if epoch.load(Ordering::Acquire) != self.last_epoch || self.keyboard_entry(view).is_none() {
            return Ok(());
        }
        let Some(completion) = input.reserve(true) else {
            return Ok(());
        };
        let mut entry = self.windows.remove(&id(view)).unwrap();
        let previous_prompt = entry.state.prompt;
        let previous_menu = entry.state.menu;
        let press = Press {
            window: entry.window,
            view,
            target,
            button: 0,
            completion,
            generation: Some(generation),
        };
        let result = self.activate(input, &mut entry, press, time);
        if entry.state.prompt != previous_prompt {
            entry.state.keyboard = Some(if entry.state.prompt.is_some() {
                Target::Open
            } else {
                Target::Body
            });
        } else if entry.state.menu && !previous_menu {
            entry.state.keyboard = entry
                .toast
                .actions
                .iter()
                .position(|a| a.key != "default")
                .map(Target::Action);
        } else if !entry.state.menu && previous_menu {
            entry.state.keyboard = Some(Target::Body);
        }
        self.windows.insert(id(view), entry);
        result?;
        self.redraw_local(input, epoch)
    }

    pub fn show_recovery(&mut self, mode: Recovery) -> Result<()> {
        self.clear_recovery()?;
        let output = self.desktop.route(&self.settings.layout.output, None);
        let urgency = if matches!(&mode, Recovery::Summary { .. }) {
            Urgency::Normal
        } else {
            Urgency::Critical
        };
        if self.fullscreen_held(output, urgency) {
            return Ok(());
        }
        let Some(monitor) = self
            .desktop
            .monitors
            .iter()
            .find(|monitor| monitor.id == output)
        else {
            return Ok(());
        };
        let height = 94;
        let position = self.settings.layout.position;
        let gap = self.settings.layout.gap as i32;
        let Some(lane) = geometry::lane(
            monitor,
            320,
            self.settings.layout.margin as i32,
            position,
            height,
        ) else {
            return Ok(());
        };
        let occupied: Vec<_> = self
            .windows
            .values()
            .filter(|w| w.toast.output == output)
            .map(|w| w.placement)
            .collect();
        let limit = (self.settings.behavior.max_visible as usize).saturating_sub(occupied.len());
        let cards: Vec<_> = match mode {
            Recovery::Summary { total, critical } => vec![(
                None,
                "Saved Pending notifications".to_owned(),
                format!("{total} recovered · {critical} critical"),
            )],
            Recovery::Replay(rows) => rows
                .into_iter()
                .take(limit)
                .map(|row| (Some(row.row), row.summary, row.plain_body))
                .collect(),
        };
        let mut offset = 0;
        for (row, title, text) in cards {
            let rect = loop {
                if offset + height > lane.h {
                    return Ok(());
                }
                let rect = Rect {
                    x: lane.x,
                    y: if geometry::bottom(position) {
                        lane.bottom() - height - offset
                    } else {
                        lane.y + offset
                    },
                    w: lane.w,
                    h: height,
                };
                offset += height + gap;
                if !occupied.iter().any(|other| other.overlap(rect).is_some()) {
                    break rect;
                }
            };
            let mut pixels = layout::recovery_card(
                &self.settings,
                rect.w as u16,
                rect.h as u16,
                &title,
                &text,
                row.is_some(),
            )?;
            if self.swapped_bytes {
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.reverse();
                }
            }
            let window = self.x.generate_id()?;
            let gc = self.x.generate_id()?;
            self.x
                .create_window(
                    COPY_FROM_PARENT as u8,
                    window,
                    self.root,
                    coordinate(rect.x),
                    coordinate(rect.y),
                    rect.w as u16,
                    rect.h as u16,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    0,
                    &CreateWindowAux::new().override_redirect(1).event_mask(
                        EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                    ),
                )?
                .check()?;
            self.x.create_gc(gc, window, &CreateGCAux::new())?.check()?;
            let name: &[u8] = if row.is_some() {
                b"Grelot recovered critical"
            } else {
                b"Grelot recovery"
            };
            self.x
                .change_property8(
                    PropMode::REPLACE,
                    window,
                    AtomEnum::WM_NAME,
                    AtomEnum::STRING,
                    name,
                )?
                .check()?;
            self.x
                .change_property32(
                    PropMode::REPLACE,
                    window,
                    self.atoms.kind,
                    AtomEnum::ATOM,
                    &[self.atoms.notification],
                )?
                .check()?;
            self.recovery.insert(
                window,
                RecoveryCard {
                    window,
                    gc,
                    row,
                    output,
                    rect,
                    pixels,
                },
            );
            self.x.map_window(window)?.check()?;
            self.paint_recovery(window)?;
        }
        Ok(())
    }

    pub(super) fn paint_recovery(&self, window: Window) -> Result<()> {
        if let Some(card) = self.recovery.get(&window) {
            let stride = card.rect.w as usize * 4;
            let rows = (self.x.maximum_request_bytes().saturating_sub(64) / stride).max(1);
            for (index, chunk) in card.pixels.chunks(stride * rows).enumerate() {
                self.x
                    .put_image(
                        ImageFormat::Z_PIXMAP,
                        card.window,
                        card.gc,
                        card.rect.w as u16,
                        (chunk.len() / stride) as u16,
                        0,
                        (index * rows) as i16,
                        0,
                        24,
                        chunk,
                    )?
                    .check()?;
            }
        }
        Ok(())
    }

    pub(super) fn hide_fullscreen_recovery(&mut self) -> Result<()> {
        let cards: Vec<_> = self
            .recovery
            .values()
            .filter(|card| {
                self.fullscreen_held(
                    card.output,
                    if card.row.is_some() {
                        Urgency::Critical
                    } else {
                        Urgency::Normal
                    },
                )
            })
            .map(|card| card.window)
            .collect();
        for window in cards {
            self.remove_card(window)?;
        }
        Ok(())
    }

    fn remove_card(&mut self, window: Window) -> Result<()> {
        if let Some(card) = self.recovery.get(&window) {
            self.x.destroy_window(window)?.check()?;
            let _ = self.x.free_gc(card.gc)?.check();
            self.recovery.remove(&window);
        }
        Ok(())
    }

    pub fn clear_recovery(&mut self) -> Result<()> {
        self.recovery_press = None;
        for window in self.recovery.keys().copied().collect::<Vec<_>>() {
            self.remove_card(window)?;
        }
        Ok(())
    }

    pub fn remove_recovery(&mut self, rows: &[Row]) -> Result<()> {
        let windows: Vec<_> = self
            .recovery
            .values()
            .filter(|card| card.row.is_some_and(|row| rows.contains(&row)))
            .map(|card| card.window)
            .collect();
        for window in windows {
            self.remove_card(window)?;
        }
        Ok(())
    }

    pub(super) fn fit_recovery(&mut self, plans: &[Plan]) -> Result<()> {
        let mut shown = BTreeMap::<Output, usize>::new();
        let mut remove = Vec::new();
        for card in self.recovery.values() {
            let live = plans.iter().filter(|plan| plan.toast.output == card.output);
            let overlaps = live
                .clone()
                .any(|plan| plan.rect.overlap(card.rect).is_some());
            let monitor = self.desktop.monitors.iter().any(|monitor| {
                monitor.id == card.output && monitor.rect.overlap(card.rect) == Some(card.rect)
            });
            let count = shown.entry(card.output).or_default();
            if !monitor
                || overlaps
                || (card.row.is_some()
                    && live.count() + *count >= self.settings.behavior.max_visible as usize)
            {
                remove.push(card.window);
            } else if card.row.is_some() {
                *count += 1;
            }
        }
        for window in remove {
            self.remove_card(window)?;
        }
        Ok(())
    }

    pub(super) fn recovery_button(&mut self, e: ButtonPressEvent) {
        let Some(card) = self.recovery.get(&e.event) else {
            return;
        };
        let above_buttons = e.event_y < 58;
        let open = card.row.is_none() && e.detail == 1 && e.event_x < card.rect.w as i16 / 2;
        self.recovery_press = match (card.row, e.detail) {
            (Some(_), 3) | (None, 3) => Some((card.window, e.detail, false)),
            (None, 1) if !above_buttons => Some((card.window, e.detail, open)),
            _ => None,
        };
    }

    pub(super) fn recovery_release(
        &mut self,
        e: ButtonReleaseEvent,
        input: &Port<Input>,
    ) -> Result<()> {
        let Some((window, button, open)) = self.recovery_press.take() else {
            return Ok(());
        };
        let Some(card) = self.recovery.get(&window) else {
            return Ok(());
        };
        if (window, button) != (e.event, e.detail)
            || e.event_x < 0
            || e.event_y < 0
            || e.event_x >= card.rect.w as i16
            || e.event_y >= card.rect.h as i16
            || (button == 1 && (e.event_y < 58 || open != (e.event_x < card.rect.w as i16 / 2)))
        {
            return Ok(());
        }
        let event = match card.row {
            Some(row) => Some(CoreEvent::DismissReplay(row)),
            None if open => Some(CoreEvent::OpenPending { request: 0 }),
            None => None,
        };
        if card.row.is_none() {
            self.remove_card(window)?;
        }
        if let Some(event) = event {
            if let Some(reply) = input.reserve(true) {
                reply.send(Input::Interaction(event));
            }
        }
        Ok(())
    }
    pub fn show_capacity(&mut self) -> Result<()> {
        if let Some(capacity) = &mut self.capacity {
            capacity.until = now() + 5000;
            return Ok(());
        }
        let Some(monitor) = self
            .desktop
            .fallback()
            .and_then(|id| self.desktop.monitors.iter().find(|m| m.id == id))
        else {
            return Ok(());
        };
        if self.fullscreen_held(monitor.id, Urgency::Normal) {
            return Ok(());
        }
        let width = monitor.rect.w.clamp(1, 320) as u16;
        let height = 74;
        let at = monitor.rect.bottom().saturating_sub(i32::from(height) + 12);
        let window = self.x.generate_id()?;
        self.x
            .create_window(
                COPY_FROM_PARENT as u8,
                window,
                self.root,
                coordinate(monitor.rect.x + 12),
                coordinate(at),
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().override_redirect(1).event_mask(
                    EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                ),
            )?
            .check()?;
        self.x
            .change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                b"Grelot capacity",
            )?
            .check()?;
        self.x
            .change_property32(
                PropMode::REPLACE,
                window,
                self.atoms.kind,
                AtomEnum::ATOM,
                &[self.atoms.notification],
            )?
            .check()?;
        let gc = self.x.generate_id()?;
        self.x.create_gc(gc, window, &CreateGCAux::new())?.check()?;
        let mut pixels = layout::capacity(&self.settings, width, height)?;
        if self.swapped_bytes {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.reverse();
            }
        }
        self.capacity = Some(Capacity {
            window,
            output: monitor.id,
            gc,
            width,
            height,
            pixels,
            until: now() + 5000,
        });
        self.x.map_window(window)?.check()?;
        self.paint_capacity()?;
        Ok(())
    }

    pub(super) fn paint_capacity(&self) -> Result<()> {
        if let Some(capacity) = &self.capacity {
            self.x
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    capacity.window,
                    capacity.gc,
                    capacity.width,
                    capacity.height,
                    0,
                    0,
                    0,
                    24,
                    &capacity.pixels,
                )?
                .check()?;
        }
        Ok(())
    }

    pub(super) fn close_capacity(&mut self) -> Result<()> {
        if let Some(capacity) = self.capacity.take() {
            self.x.destroy_window(capacity.window)?.check()?;
            self.x.free_gc(capacity.gc)?.check()?;
        }
        Ok(())
    }
}
