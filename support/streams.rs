//! Process startup only. Both binaries own private, close-on-exec output
//! handles. Foreign code and inherited child descriptors go to /dev/null.
use std::{
    fs::File,
    io,
    os::fd::{AsFd, AsRawFd},
};

/// # Safety
/// Caller must be at single-threaded startup, before any GLib or bus use.
pub unsafe fn isolate() -> io::Result<(File, File)> {
    std::panic::set_hook(Box::new(|_| {}));
    let out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let err = File::from(io::stderr().as_fd().try_clone_to_owned()?);
    let sink = File::options().write(true).open("/dev/null")?;
    for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        // SAFETY: sink remains open, and no threads use the descriptors yet.
        if unsafe { libc::dup2(sink.as_raw_fd(), fd) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    for key in [
        "G_DBUS_DEBUG",
        "G_MESSAGES_DEBUG",
        "G_DEBUG",
        "GTK_DEBUG",
        "GDK_DEBUG",
    ] {
        // SAFETY: the single-threaded caller has not initialized native libraries.
        unsafe { std::env::remove_var(key) };
    }
    glib::log_set_writer_func(|_, _| glib::LogWriterOutput::Handled);
    Ok((out, err))
}
