//! F05. The driver supplies a private reference window and focuses another
//! window during the second trial. Never grab keys or access i3 IPC.
use gtk4::{gdk, prelude::*};
use std::cell::Cell;
use std::rc::Rc;
use x11rb::{connection::Connection, protocol::xproto::*};

unsafe extern "C" {
    fn gdk_x11_surface_get_xid(surface: *mut gdk::ffi::GdkSurface) -> libc::c_ulong;
}

fn main() {
    gtk4::init().unwrap();
    let (x, n) = x11rb::connect(None).unwrap();
    let root = x.setup().roots[n].root;
    let atom = |name: &[u8]| x.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let active = atom(b"_NET_ACTIVE_WINDOW");
    let desktop = atom(b"_NET_WM_DESKTOP");
    let current = atom(b"_NET_CURRENT_DESKTOP");
    let read = move |id, field| {
        x.get_property(false, id, field, AtomEnum::ANY, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()
    };
    let previous = read(root, active).unwrap();
    let panel = gtk4::Window::builder()
        .title("M01 panel")
        .resizable(false)
        .default_width(260)
        .default_height(90)
        .build();
    panel.set_child(Some(&gtk4::Button::with_label("Dismiss")));
    // A fixed size alone does not make stock i3 float a GTK 4 window.
    gtk4::prelude::WidgetExt::realize(&panel);
    let surface = panel.surface().unwrap();
    let gdk_display = surface.display();
    assert_eq!(gdk_display.type_().name(), "GdkX11Display");
    gdk_display.sync();
    // SAFETY: the realized X11 surface stays alive through the query.
    let xid = unsafe { gdk_x11_surface_get_xid(surface.as_ptr()) } as u32;
    let (wm, _) = x11rb::connect(None).unwrap();
    let property = |s: &[u8]| wm.intern_atom(false, s).unwrap().reply().unwrap().atom;
    x11rb::wrapper::ConnectionExt::change_property32(
        &wm,
        PropMode::REPLACE,
        xid,
        property(b"_NET_WM_WINDOW_TYPE"),
        AtomEnum::ATOM,
        &[property(b"_NET_WM_WINDOW_TYPE_DIALOG")],
    )
    .unwrap()
    .check()
    .unwrap();
    let event_loop = glib::MainLoop::new(None, false);
    let seen = Rc::new(Cell::new(false));
    panel.connect_is_active_notify({
        let seen = seen.clone();
        let done = event_loop.clone();
        move |win| {
            if win.is_active() {
                seen.set(true);
            } else if seen.get() {
                println!("handoff");
                done.quit();
            }
        }
    });
    let keys = gtk4::EventControllerKey::new();
    keys.connect_key_pressed({
        let done = event_loop.clone();
        let weak = panel.downgrade();
        move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            let win = weak.upgrade().unwrap();
            let (display, _) = x11rb::connect(None).unwrap();
            let focused = display.get_input_focus().unwrap().reply().unwrap().focus;
            let visible = display
                .get_window_attributes(previous)
                .unwrap()
                .reply()
                .is_ok_and(|a| a.map_state == MapState::VIEWABLE);
            if win.is_active()
                && read(root, active) == Some(xid)
                && visible
                && read(root, current).is_some_and(|desk| read(previous, desktop) == Some(desk))
            {
                let event = ClientMessageEvent::new(32, previous, active, [1, 0, focused, 0, 0]);
                display
                    .send_event(
                        false,
                        root,
                        EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
                        event,
                    )
                    .unwrap()
                    .check()
                    .unwrap();
                println!("restore requested");
            }
            done.quit();
            glib::Propagation::Stop
        }
    });
    panel.add_controller(keys);
    panel.present();
    event_loop.run();
    assert!(seen.get());
    panel.close();
}
