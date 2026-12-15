# ![Grelot](assets/banner.svg)

A notification daemon for i3 on X11, written in Rust. Grelot places passive
toasts on each output and respects dock reservations. Toasts support images,
sound, markup, web links, sender actions, expansion and progress. Right-click
a toast to dismiss it.

## Run the development build

In an X11 session with a session bus, build the daemon and CLI and start Grelot.

```sh
cargo build --locked -p grelot -p grelotctl
target/debug/grelot
```

From another terminal, send a toast with `target/debug/grelotctl send "Hello"`.
An optional second argument supplies the body. Add `--json` for the
notification ID in a JSON object.

Grelot requires both session-bus names to be available. The development
Control1 name is `io.github.grelot_development.Grelot.Control1`. Set
`GRELOT_CONTROL_OWNER` at build time to change its owner component.

For optional activation, use the standard D-Bus service template under
`support/dbus/`. Substitute a correctly quoted absolute path to the
daemon for `@GRELOT_EXEC@` and install the rendered
`org.freedesktop.Notifications.service` in the session bus's service directory.
The bus must have the X11 session's display and authorization environment.

## Interact with notifications

- Run `grelotctl focus` to open the keyboard panel. Use j/k or Down/Up to
  move between toasts, Tab or Shift+Tab to move between controls, Enter to
  activate, Space to expand, Delete to dismiss and Escape to leave.
- Run `grelotctl pending` to see and act on outstanding notifications,
  including queued and retained items. The list-wide dismissal acts on
  live Pending items. `grelotctl dismiss --all` acts on the visible toasts.
- Run `grelotctl status --json` for a content-free snapshot and its revision.
- Set an application tag and progress on send with `--tag` and `--progress`
  (0–100). Pass `--replaces-id` to update a known live ID.

The example bindings in `support/i3/grelot.conf` are opt-in. Pending in this
development build is in memory.

## Check your configuration

Run `grelotctl config validate` to check `$XDG_CONFIG_HOME/grelot/config.toml`.
With an unset, empty or relative config root, Grelot uses
`$HOME/.config/grelot/config.toml`. Validation leaves the file untouched and
works without a display or session bus.

Success is silent and returns exit code 0. Missing, unreadable or invalid
files return 8 with a diagnostic on stderr. Use `grelotctl --json config validate`
for a single JSON result. The [sample](tests/fixtures/defaults.toml) shows
the default settings.

## Build and test

Start Docker with Linux containers. Run the following from the project root
to prepare Ubuntu 26.04 LTS and Debian 13 and validate both environments.

```sh
scripts/images
scripts/linux debian fetch
scripts/linux ubuntu fetch
scripts/validate
```

The first three commands need network access. Validation runs offline and
stores each attempt in `.local/runs/`. Use `scripts/audit` with cargo-audit
installed to check the lockfile separately. Check the distributions’ SQLite
packages too, since the storage probe links against system SQLite.

## License

[Beerware, revision 42](LICENSE) · Thamin <github@thamin.ovh>
