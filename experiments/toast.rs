//! F04. The fixture uses a 24-bit TrueColor Xvfb screen, no compositor.
use x11rb::{
    COPY_FROM_PARENT,
    connection::Connection,
    protocol::{shape, xproto::*},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (x, n) = x11rb::connect(None)?;
    let screen = &x.setup().roots[n];
    assert_eq!(screen.root_depth, 24);
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual_id == screen.root_visual)
        .unwrap();
    assert_eq!(
        (visual.red_mask, visual.green_mask, visual.blue_mask),
        (0xff0000, 0xff00, 0xff)
    );
    assert_eq!(
        x.setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == 24)
            .unwrap()
            .bits_per_pixel,
        32
    );
    let prior = x.get_input_focus()?.reply()?.focus;
    let id = x.generate_id()?;
    let gc = x.generate_id()?;
    let (w, h) = (320u16, 66u16);
    x.create_window(
        screen.root_depth,
        id,
        screen.root,
        80,
        40,
        w,
        h,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new().override_redirect(1),
    )?
    .check()?;
    x.create_gc(gc, id, &CreateGCAux::new())?.check()?;
    let atom = |name: &[u8]| x.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let kind = atom(b"_NET_WM_WINDOW_TYPE_NOTIFICATION");
    x11rb::wrapper::ConnectionExt::change_property32(
        &x,
        PropMode::REPLACE,
        id,
        atom(b"_NET_WM_WINDOW_TYPE"),
        AtomEnum::ATOM,
        &[kind],
    )?
    .check()?;
    assert_eq!(
        x.get_selection_owner(atom(b"_NET_WM_CM_S0"))?
            .reply()?
            .owner,
        0
    );
    let rect = Rectangle {
        x: 2,
        y: 2,
        width: w - 4,
        height: h - 4,
    };
    shape::rectangles(
        &x,
        shape::SO::SET,
        shape::SK::INPUT,
        ClipOrdering::UNSORTED,
        id,
        0,
        0,
        &[rect],
    )?
    .check()?;
    let input = shape::get_rectangles(&x, id, shape::SK::INPUT)?
        .reply()?
        .rectangles;
    assert_eq!(input.len(), 1);
    let r = input[0];
    assert_eq!((r.x, r.y, r.width, r.height), (2, 2, w - 4, h - 4));
    let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, w.into(), h.into())?;
    {
        let c = cairo::Context::new(&surface)?;
        c.set_source_rgb(0.1, 0.2, 0.3);
        c.paint()?;
        let label = pangocairo::functions::create_layout(&c);
        label.set_font_description(Some(&pangocairo::pango::FontDescription::from_string(
            "DejaVu Sans Bold 14",
        )));
        label.set_text("M01 · passive toast");
        c.set_source_rgb(1., 1., 1.);
        c.move_to(16., 12.);
        pangocairo::functions::show_layout(&c, &label);
    }
    let pixels = surface.data()?;
    // Antialiasing can leave no fully white samples. Check visible ink
    // against the background, then compare every RGB pixel with X below.
    let ink = pixels
        .chunks_exact(4)
        .filter(|p| p[..3].iter().all(|&v| v > 160))
        .count();
    assert!(
        ink > 100 && ink < usize::from(w) * usize::from(h) / 2,
        "unexpected ink coverage: {ink}"
    );
    x.map_window(id)?.check()?;
    x.put_image(
        ImageFormat::Z_PIXMAP,
        id,
        gc,
        w,
        h,
        0,
        0,
        0,
        screen.root_depth,
        &pixels,
    )?
    .check()?;
    let readback = x
        .get_image(ImageFormat::Z_PIXMAP, id, 0, 0, w, h, u32::MAX)?
        .reply()?;
    assert_eq!(readback.data.len(), pixels.len());
    assert!(
        readback
            .data
            .chunks_exact(4)
            .zip(pixels.chunks_exact(4))
            .all(|(a, b)| a[..3] == b[..3])
    );
    assert_eq!(x.get_input_focus()?.reply()?.focus, prior);
    println!("passive window mapped, Pango pixels and input shape verified");
    Ok(())
}
