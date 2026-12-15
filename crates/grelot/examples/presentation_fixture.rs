//! Synthetic mapped dock or compositor-selection peer for the X11 suite.
use std::io::{self, Write};
use x11rb::{
    COPY_FROM_PARENT, connection::Connection, protocol::xproto::*, wrapper::ConnectionExt as _,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (x, index) = x11rb::connect(None)?;
    let screen = &x.setup().roots[index];
    let (root, depth) = (screen.root, screen.root_depth);
    let atom = |n: &[u8]| -> Result<Atom, Box<dyn std::error::Error>> {
        Ok(x.intern_atom(false, n)?.reply()?.atom)
    };
    let id = x.generate_id()?;
    x.create_window(
        depth,
        id,
        root,
        0,
        0,
        640,
        28,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0x444444),
    )?
    .check()?;
    x.change_property32(
        PropMode::REPLACE,
        id,
        atom(b"_NET_WM_WINDOW_TYPE")?,
        AtomEnum::ATOM,
        &[atom(b"_NET_WM_WINDOW_TYPE_DOCK")?],
    )?
    .check()?;
    x.change_property32(
        PropMode::REPLACE,
        id,
        atom(b"_NET_WM_STRUT_PARTIAL")?,
        AtomEnum::CARDINAL,
        &[0, 0, 28, 0, 0, 0, 0, 0, 0, 639, 0, 0],
    )?
    .check()?;
    x.map_window(id)?.check()?;
    x.flush()?;
    println!("{id}");
    io::stdout().flush()?;
    io::copy(&mut io::stdin().lock(), &mut io::sink())?;
    Ok(())
}
