//! Non-shipping process fixture for the CLI panic and output boundary.
#[path = "../../../support/streams.rs"]
mod streams;
fn main() -> std::process::ExitCode {
    // SAFETY: single-threaded startup before GLib use.
    let (mut out, mut err) = unsafe { streams::isolate() }.unwrap();
    let output = grelotctl::guarded(std::env::args().nth(1).is_some(), || {
        eprintln!("PRIVATE direct");
        println!("PRIVATE stdout");
        glib::g_warning!("Grelot", "PRIVATE native");
        panic!("PRIVATE payload");
    });
    output.write(&mut out, &mut err).into()
}
