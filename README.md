# ![Grelot](assets/banner.svg)

A notification daemon for i3 on X11, written in Rust. Grelot places passive
toasts on each output and respects dock reservations. Toasts support images,
sound, markup, web links, sender actions, expansion and progress. Right-click
a toast to dismiss it.

For the amd64 release candidate on Debian 13 or Ubuntu 26.04 LTS, see
the [installation and rollback guide](support/installation.md).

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
  all listed items. `grelotctl dismiss --all` acts on the visible toasts.
- Run `grelotctl status --json` for a content-free snapshot and its revision.
- Set an application tag and progress on send with `--tag` and `--progress`
  (0–100). Pass `--replaces-id` to update a known live ID.

The example bindings in `support/i3/grelot.conf` are opt-in.

## Save Pending across restarts

Pending stays in memory by default. To save outstanding nontransient messages,
set `pending.persistent = true` in `grelot/config.toml` under your XDG
configuration root. At startup, recovery defaults to a summary. Set
`pending.recovery` to `silent` to restore directly into Pending, or to
`replay-critical` for silent toasts for saved critical messages. Recovered
messages are read-only and can be dismissed individually.

Grelot keeps up to 1,000 saved entries for 168 hours by default. Set either
`pending.max_age_hours` or `pending.max_saved_items` to `0` to disable that
limit. The private database lives in `$XDG_STATE_HOME/grelot/pending.sqlite3`
or `$HOME/.local/state/grelot/pending.sqlite3`. It can contain sensitive
text and has no application-level encryption.

Run `grelotctl pending purge` and confirm to delete saved entries. Scripts use
`grelotctl pending purge --yes`. Purge preserves live notifications. SQLite
secure deletion cannot erase copies in backups or guarantee physical erasure.

## Locking and fullscreen

Fullscreen handling follows each toast`s output. Set `behavior.fullscreen` to
`critical-only` (default), `show`, or `suppress`. Grelot uses visible X11
fullscreen windows and also observes i3`s read-only IPC when available.
An X11-only session may miss fullscreen split containers. Fullscreen handling offers best-effort notification suppression during
screen sharing.

When available, systemd-logind supplies automatic lock state for the matching
X11 session. Authorized `grelotctl lock` returns an opaque hold ID once
notification windows and audio are suppressed. Keep that ID private and pass
it to `grelotctl unlock` through a private, nonterminal pipe after successful
screen unlock. Close the writer so the CLI receives EOF. Each hold is released
separately. If the reply is lost, the operation may have taken effect.

[The foreground i3lock example](support/i3/grelot-lock.py) uses Python 3 and
PyGObject. It generates an ID privately, requests `LockWithId`, and checks
uncertain outcomes using `CheckHold` on the original verified daemon. It
runs `i3lock --nofork` even when notification suppression cannot be confirmed.
It releases its hold only after successful foreground locker exit. Keep the
example`s standard error available for reports. If you built Grelot with a
custom `GRELOT_CONTROL_OWNER`, supply the same owner to the example.

Grelot controls only its notification surfaces and audio. i3lock secures the
session. See the [i3lock manual](https://manpages.debian.org/trixie/i3lock/i3lock.1.en.html)
and the [logind session interface](https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html).

## Check your configuration

Run `grelotctl config validate` to check `$XDG_CONFIG_HOME/grelot/config.toml`.
With an unset, empty or relative config root, Grelot uses
`$HOME/.config/grelot/config.toml`. Validation leaves the file untouched and
works without a display or session bus.

Success is silent and returns exit code 0. Missing, unreadable or invalid
files return 8 with a diagnostic on stderr. Use `grelotctl --json config validate`
for a single JSON result. The [sample](tests/fixtures/defaults.toml) shows
the default settings.

Grelot checks changes to the configuration file automatically after 250 ms
without another change. Set `config.auto_reload = false` to use manual
reloads, or change the delay with `config.reload_debounce_ms`. Run
`grelotctl reload` to validate and apply the current file immediately.
An invalid, missing, or unreadable file leaves the active configuration in place.
`grelotctl reload --json` reports changed setting paths and any pending restart.

Existing toasts keep their assigned output and timeout. Routing and timeout
defaults apply to new notifications and replacements. Changes to toast
appearance and limits apply immediately. Changes to `pending.recovery`
apply at the next startup. A change to `behavior.icon_mode` appears in
`grelotctl status --json` until you restart or revert it.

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
packages too, since saved Pending uses system SQLite.

## License

[Beerware, revision 42](LICENSE) · Thamin <github@thamin.ovh>
