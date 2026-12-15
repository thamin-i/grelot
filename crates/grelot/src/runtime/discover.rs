use super::geometry::{Desktop, Monitor, Rect, struts};
use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};
use x11rb::{
    protocol::{
        randr::{self, ConnectionExt as _},
        xproto::*,
    },
    rust_connection::RustConnection,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const WINDOW_LIMIT: usize = 1024;

pub(super) struct Discovery {
    root: Window,
    active: Atom,
    workarea: Atom,
    current_desktop: Atom,
    list: Atom,
    kind: Atom,
    dock: Atom,
    partial: Atom,
    strut: Atom,
    state: Atom,
    fullscreen: Atom,
    hidden: Atom,
    wm_pid: Atom,
    notification: Atom,
    i3_socket: Atom,
    i3_env: Option<PathBuf>,
    version: Option<(u32, u32)>,
}
impl Discovery {
    pub fn new(x: &RustConnection, root: Window) -> Result<Self> {
        let atom = |n: &[u8]| -> Result<Atom> { Ok(x.intern_atom(false, n)?.reply()?.atom) };
        let version = x
            .randr_query_version(1, 5)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| (r.major_version, r.minor_version));
        if version.is_some() {
            let _ = x
                .randr_select_input(
                    root,
                    randr::NotifyMask::SCREEN_CHANGE
                        | randr::NotifyMask::CRTC_CHANGE
                        | randr::NotifyMask::OUTPUT_CHANGE
                        | randr::NotifyMask::RESOURCE_CHANGE,
                )?
                .check();
        }
        x.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(
                EventMask::PROPERTY_CHANGE
                    | EventMask::STRUCTURE_NOTIFY
                    | EventMask::SUBSTRUCTURE_NOTIFY,
            ),
        )?
        .check()?;
        Ok(Self {
            root,
            active: atom(b"_NET_ACTIVE_WINDOW")?,
            workarea: atom(b"_NET_WORKAREA")?,
            current_desktop: atom(b"_NET_CURRENT_DESKTOP")?,
            list: atom(b"_NET_CLIENT_LIST")?,
            kind: atom(b"_NET_WM_WINDOW_TYPE")?,
            dock: atom(b"_NET_WM_WINDOW_TYPE_DOCK")?,
            partial: atom(b"_NET_WM_STRUT_PARTIAL")?,
            strut: atom(b"_NET_WM_STRUT")?,
            state: atom(b"_NET_WM_STATE")?,
            fullscreen: atom(b"_NET_WM_STATE_FULLSCREEN")?,
            hidden: atom(b"_NET_WM_STATE_HIDDEN")?,
            wm_pid: atom(b"_NET_WM_PID")?,
            notification: atom(b"_NET_WM_WINDOW_TYPE_NOTIFICATION")?,
            i3_socket: atom(b"I3_SOCKET_PATH")?,
            i3_env: std::env::var_os("I3SOCK")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
            version,
        })
    }
    fn name(x: &RustConnection, atom: Atom) -> Option<String> {
        let reply = x.get_atom_name(atom).ok()?.reply().ok()?;
        String::from_utf8(reply.name).ok()
    }
    fn monitors(&self, x: &RustConnection) -> Option<Vec<Monitor>> {
        let version = self.version?;
        if version >= (1, 5) {
            if let Some(reply) = x
                .randr_get_monitors(self.root, true)
                .ok()
                .and_then(|c| c.reply().ok())
            {
                let monitors: Vec<_> = reply
                    .monitors
                    .into_iter()
                    .filter(|m| m.width > 0 && m.height > 0)
                    .map(|m| {
                        let mut names: Vec<_> = Self::name(x, m.name).into_iter().collect();
                        for output in m.outputs {
                            if let Some(info) = x
                                .randr_get_output_info(output, x11rb::CURRENT_TIME)
                                .ok()
                                .and_then(|c| c.reply().ok())
                            {
                                if let Ok(name) = String::from_utf8(info.name) {
                                    names.push(name);
                                }
                            }
                        }
                        names.sort();
                        names.dedup();
                        Monitor {
                            id: u64::from(m.name),
                            names,
                            rect: Rect {
                                x: m.x.into(),
                                y: m.y.into(),
                                w: m.width.into(),
                                h: m.height.into(),
                            },
                            primary: m.primary,
                            reservations: vec![],
                        }
                    })
                    .collect();
                if !monitors.is_empty() {
                    return Some(monitors);
                }
            }
        }
        if version < (1, 2) {
            return None;
        }
        let (config_timestamp, outputs) = if version >= (1, 3) {
            let resources = x
                .randr_get_screen_resources_current(self.root)
                .ok()?
                .reply()
                .ok()?;
            (resources.config_timestamp, resources.outputs)
        } else {
            let resources = x.randr_get_screen_resources(self.root).ok()?.reply().ok()?;
            (resources.config_timestamp, resources.outputs)
        };
        let primary = x
            .randr_get_output_primary(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.output);
        let mut monitors = Vec::new();
        for output in outputs {
            let Some(info) = x
                .randr_get_output_info(output, config_timestamp)
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                continue;
            };
            if info.crtc == 0 || info.connection != randr::Connection::CONNECTED {
                continue;
            }
            let Some(crtc) = x
                .randr_get_crtc_info(info.crtc, config_timestamp)
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                continue;
            };
            if crtc.width == 0 || crtc.height == 0 {
                continue;
            }
            // Connector IDs and logical-monitor atoms occupy separate namespaces.
            monitors.push(Monitor {
                id: (1 << 32) | u64::from(output),
                names: String::from_utf8(info.name).into_iter().collect(),
                rect: Rect {
                    x: crtc.x.into(),
                    y: crtc.y.into(),
                    w: crtc.width.into(),
                    h: crtc.height.into(),
                },
                primary: primary == Some(output),
                reservations: vec![],
            });
        }
        (!monitors.is_empty()).then_some(monitors)
    }

    fn property(
        x: &RustConnection,
        window: Window,
        atom: Atom,
        kind: AtomEnum,
        len: u32,
    ) -> Vec<u32> {
        x.get_property(false, window, atom, kind, 0, len)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| {
                if r.bytes_after == 0 {
                    r.value32().map(|v| v.collect())
                } else {
                    None
                }
            })
            .unwrap_or_default()
    }

    fn window_rect(&self, x: &RustConnection, window: Window) -> Option<Rect> {
        let g = x.get_geometry(window).ok()?.reply().ok()?;
        let pos = x
            .translate_coordinates(window, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        pos.same_screen.then_some(Rect {
            x: pos.dst_x.into(),
            y: pos.dst_y.into(),
            w: g.width.into(),
            h: g.height.into(),
        })
    }

    pub fn sample(&self, x: &RustConnection, desktop: &mut Desktop) {
        desktop.pointer = x
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|reply| reply.same_screen)
            .map(|r| (i32::from(r.root_x), i32::from(r.root_y)));
        let active = Self::property(x, self.root, self.active, AtomEnum::WINDOW, 1)
            .first()
            .copied()
            .filter(|win| *win != 0)
            .or_else(|| x.get_input_focus().ok()?.reply().ok().map(|r| r.focus));
        desktop.focused = active
            .filter(|w| *w > 1 && *w != self.root)
            .and_then(|w| self.window_rect(x, w));
    }

    fn watch_window(x: &RustConnection, window: Window) {
        let _ = x.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
        );
    }

    fn is_viewable(x: &RustConnection, window: Window) -> bool {
        x.get_window_attributes(window)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.map_state == MapState::VIEWABLE)
    }

    fn reserve_dock(&self, x: &RustConnection, window: Window, root: Rect, desktop: &mut Desktop) {
        let Some(geometry) = self.window_rect(x, window) else {
            return;
        };
        let partial = Self::property(x, window, self.partial, AtomEnum::CARDINAL, 12);
        let mut reserved = struts(&partial, root);
        if partial.len() != 12 || reserved.is_empty() {
            reserved = struts(
                &Self::property(x, window, self.strut, AtomEnum::CARDINAL, 4),
                root,
            );
        }
        // An internal-edge bar may report a root-edge reservation far
        // from its window. Use the actual dock bounds in that case.
        reserved.retain(|r| {
            r.overlap(geometry).is_some()
                && if r.w >= r.h {
                    r.y == geometry.y && r.bottom() == geometry.bottom()
                } else {
                    r.x == geometry.x && r.right() == geometry.right()
                }
        });
        for monitor in &mut desktop.monitors {
            let r = monitor.rect;
            for region in &reserved {
                if let Some(local) = region.overlap(r) {
                    monitor.reservations.push(local);
                }
            }
            if let Some(local) = geometry.overlap(r) {
                if local.x == r.x
                    || local.y == r.y
                    || local.right() == r.right()
                    || local.bottom() == r.bottom()
                {
                    monitor.reservations.push(local);
                }
            }
        }
    }

    pub fn read(&self, x: &RustConnection) -> Result<Desktop> {
        let size = x.get_geometry(self.root)?.reply()?;
        let root = Rect {
            x: 0,
            y: 0,
            w: size.width.into(),
            h: size.height.into(),
        };
        let mut desktop = Desktop::root(root);
        if let Some(monitors) = self.monitors(x) {
            desktop.monitors = monitors;
        }
        desktop.normalize();
        desktop.i3_socket = x
            .get_property(false, self.root, self.i3_socket, AtomEnum::ANY, 0, 256)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .filter(|reply| reply.format == 8 && reply.bytes_after == 0)
            .and_then(|reply| {
                let mut path = reply.value;
                if path.last() == Some(&0) {
                    path.pop();
                }
                (!path.contains(&0)).then(|| PathBuf::from(OsString::from_vec(path)))
            })
            .filter(|path| path.is_absolute())
            .or_else(|| self.i3_env.clone());
        let mut candidates = x.query_tree(self.root)?.reply()?.children;
        candidates.sort_unstable();
        let mut windows = Self::property(
            x,
            self.root,
            self.list,
            AtomEnum::WINDOW,
            WINDOW_LIMIT as u32,
        );
        windows.extend_from_slice(&candidates);
        windows.sort_unstable();
        windows.dedup();
        windows.truncate(WINDOW_LIMIT);
        let mut frames = Vec::new();
        for &window in &windows {
            let types = Self::property(x, window, self.kind, AtomEnum::ATOM, 16);
            let own = Self::property(x, window, self.wm_pid, AtomEnum::CARDINAL, 1).first()
                == Some(&std::process::id());
            if own {
                desktop.own_windows.insert(window);
                continue;
            }
            if types.contains(&self.notification) {
                continue;
            }
            Self::watch_window(x, window);
            if !Self::is_viewable(x, window) {
                continue;
            }
            if !types.contains(&self.dock) {
                if types.is_empty() && candidates.binary_search(&window).is_ok() {
                    frames.push(window);
                }
                let state = Self::property(x, window, self.state, AtomEnum::ATOM, 64);
                // i3 keeps one workspace viewable per output, even when
                // another of those workspaces is _NET_CURRENT_DESKTOP.
                if state.contains(&self.fullscreen) && !state.contains(&self.hidden) {
                    if let Some(rect) = self.window_rect(x, window) {
                        desktop.fullscreen.extend(
                            desktop
                                .monitors
                                .iter()
                                .filter(|m| m.rect.overlap(rect).is_some())
                                .map(|m| m.id),
                        );
                    }
                }
                continue;
            }
            self.reserve_dock(x, window, root, &mut desktop);
        }
        // i3 reparents i3bar into a frame without listing the dock in
        // _NET_CLIENT_LIST. Check one level below viewable, untyped frames.
        let mut remaining = WINDOW_LIMIT;
        for frame in frames {
            if remaining == 0 {
                break;
            }
            let Some(tree) = x
                .query_tree(frame)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
            else {
                continue;
            };
            let count = tree.children.len().min(remaining);
            remaining -= count;
            for window in tree.children.into_iter().take(count) {
                if windows.binary_search(&window).is_ok()
                    || !Self::property(x, window, self.kind, AtomEnum::ATOM, 16)
                        .contains(&self.dock)
                {
                    continue;
                }
                Self::watch_window(x, window);
                if Self::is_viewable(x, window) {
                    self.reserve_dock(x, window, root, &mut desktop);
                }
            }
        }
        if let [monitor] = desktop.monitors.as_mut_slice() {
            if monitor.reservations.is_empty() {
                let current =
                    Self::property(x, self.root, self.current_desktop, AtomEnum::CARDINAL, 1)
                        .first()
                        .copied()
                        .unwrap_or(0);
                let areas = Self::property(x, self.root, self.workarea, AtomEnum::CARDINAL, 256);
                if let Ok(index) = usize::try_from(u64::from(current) * 4) {
                    if let Some([x, y, w, h]) = areas.get(index..index.saturating_add(4)) {
                        let (x, y, w, h) = (*x as i32, *y as i32, *w as i32, *h as i32);
                        if w > 0 && h > 0 {
                            if let Some(area) = monitor.rect.overlap(Rect { x, y, w, h }) {
                                let m = monitor.rect;
                                monitor.reservations.extend(
                                    [
                                        Rect {
                                            x: m.x,
                                            y: m.y,
                                            w: m.w,
                                            h: area.y - m.y,
                                        },
                                        Rect {
                                            x: m.x,
                                            y: area.bottom(),
                                            w: m.w,
                                            h: m.bottom() - area.bottom(),
                                        },
                                        Rect {
                                            x: m.x,
                                            y: area.y,
                                            w: area.x - m.x,
                                            h: area.h,
                                        },
                                        Rect {
                                            x: area.right(),
                                            y: area.y,
                                            w: m.right() - area.right(),
                                            h: area.h,
                                        },
                                    ]
                                    .into_iter()
                                    .filter(|r| r.w > 0 && r.h > 0),
                                );
                            }
                        }
                    }
                }
            }
        }
        self.sample(x, &mut desktop);
        Ok(desktop)
    }
}
