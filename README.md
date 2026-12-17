# ![Grelot](assets/banner.svg)

Grelot is a notification daemon for **i3 on X11**, written in Rust.
It places toasts on each output, respects dock reservations and supports
images, sound, markup, links, actions, expansion and progress. Right-click a
toast to dismiss it.

<a href="https://raw.githubusercontent.com/thamin-i/grelot/main/assets/grelot-nightfall.mp4">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" srcset="assets/nightfall-demo.webp">
    <img src="assets/nightfall.webp" alt="Grelot on i3 with a message and quick replies, an export at 72% and a critical meteor shower alert">
  </picture>
</a>

[**Download Nightfall with sound**](https://raw.githubusercontent.com/thamin-i/grelot/main/assets/grelot-nightfall.mp4) · 32.5 seconds, MP4 ·
[Still screenshot](assets/nightfall.webp) · [Try the theme and chimes](#try-nightfall)

## Install

Grelot targets **Debian 13** and **Ubuntu 26.04 LTS** on **amd64**. You
need an X11 session with i3 and a D-Bus session bus. Choose one installation
path, then [set up Grelot](#set-up-grelot) as your desktop user.

[Prebuilt packages](#prebuilt-packages) · [Build from source](#build-from-source) ·
[Configuration](#check-your-configuration) · [Troubleshooting](#troubleshooting)

### Prebuilt packages

Download the `grelot` and `grelotctl` packages for your distribution and
`SHA256SUMS.downloads` from the [1.0.0-rc.4 release](https://github.com/thamin-i/grelot/releases/tag/v1.0.0-rc.4).
Follow the [package verification and installation steps](support/installation.md#install-prebuilt-packages).
If the pair is unavailable, [build from source](#build-from-source).

### Build from source

Build on the target distribution with Rust 1.85.1 or newer. The following
commands build and install both packages from a fresh checkout.

```sh
sudo apt update
sudo apt install git ca-certificates build-essential debhelper dpkg-dev fakeroot \
  pkg-config python3 rustc cargo libgtk-4-dev libpulse-dev libsqlite3-dev libseccomp-dev
```

Then clone the repository and build as your regular user. The last step
uses APT to install the new packages.

```sh
git clone https://github.com/thamin-i/grelot.git && cd grelot &&
(
  set -e
  mkdir -p .local
  dist=$(mktemp -d "$PWD/.local/packages.XXXXXXXX")
  cargo vendor --locked --versioned-dirs "$dist/vendor" >/dev/null
  archive=$(scripts/source-release "$dist/vendor" "$dist")
  scripts/package "$dist/$archive" "$dist"
  version=$(dpkg-parsechangelog --show-field Version)
  sudo apt install "$dist/grelotctl_${version}_amd64.deb" "$dist/grelot_${version}_amd64.deb"
)
```

The build uses the checked-out version and leaves the packages under
`.local/packages.*`. See the [installation guide](support/installation.md#build-from-source)
for build checks and offline packaging.

## Set up Grelot

Use **one** startup method. The steps below use i3. For on-demand startup,
follow [D-Bus activation](support/installation.md#optional-d-bus-activation)
after step 2.

1. Run `grelot --version` and `grelotctl --version`. Both should report the
   same version.
2. [Check for another notification provider](support/installation.md#check-for-another-provider).
   If Dunst or another provider is active, save its startup configuration,
   disable its autostart and stop it before starting Grelot.
3. Add this line to your i3 configuration, usually `~/.config/i3/config`.

   ```i3
   exec --no-startup-id /usr/bin/grelot
   ```

4. Log in again or run `i3-msg 'exec --no-startup-id /usr/bin/grelot'` once
   in your current i3 session. Check the daemon and send a notification.

   ```sh
   grelotctl status
   grelotctl send "Grelot ready" "Right-click to dismiss."
   ```

You should see a status snapshot, a notification ID and a toast.

Grelot works with the built-in defaults. To customize them,
[create your first configuration file](support/installation.md#create-your-configuration)
from the installed sample. The usual path is `~/.config/grelot/config.toml`.
After editing, run `grelotctl config validate && grelotctl reload`.
The [example i3 bindings](support/i3/grelot.conf) provide optional shortcuts.

## Troubleshooting

- **Grelot exits immediately.** Run `/usr/bin/grelot` in a terminal inside
  i3 to see the diagnostic. Check for a second notification daemon.
- **A notification ID appears but no toast is visible.** Run
  `grelotctl status` to confirm Grelot is serving the session. Leave
  fullscreen and check `grelotctl pending`.
- **Configuration validation fails.** Check the path in the diagnostic.
  `grelotctl config validate` requires a file even when the daemon can use
  built-in defaults.

See [troubleshooting](support/installation.md#troubleshooting) for build,
display and D-Bus errors, or [upgrade and rollback](support/installation.md#upgrade-and-rollback)
to restore a previous version or provider.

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

Add `--json` to `grelotctl send` to receive the notification ID as JSON.

### Try Nightfall

The [Nightfall preset](support/themes/nightfall/) pairs a color and a chime
with each urgency. [Build from source](#build-from-source) to use the full preset.
With the 1.0.0-rc.4 packages, omit the `[sound]` table to use the colors
and layout on their own.

| Urgency | Color | Download WAV |
| --- | --- | --- |
| Low | Mint | [Droplet](https://raw.githubusercontent.com/thamin-i/grelot/main/support/themes/nightfall/sounds/droplet.wav) |
| Normal | Lilac | [Halo](https://raw.githubusercontent.com/thamin-i/grelot/main/support/themes/nightfall/sounds/halo.wav) |
| Critical | Coral | [Meteor](https://raw.githubusercontent.com/thamin-i/grelot/main/support/themes/nightfall/sounds/meteor.wav) |

Copy the preset’s `config.toml` and `sounds/` directory together into
`${XDG_CONFIG_HOME:-$HOME/.config}/grelot/`. If you already have a configuration,
merge the settings you want and keep the WAV files in `sounds/` beside it.
Run `grelotctl config validate && grelotctl reload` to apply the preset.

For more options, see [Choose a sound per urgency](support/installation.md#choose-a-sound-per-urgency).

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

Fullscreen handling follows each toast’s output. Set `behavior.fullscreen` to
`critical-only` (default), `show`, or `suppress`. Grelot uses visible X11
fullscreen windows and also observes i3’s read-only IPC when available.
Without i3 IPC, Grelot may miss fullscreen split containers. Fullscreen
suppression during screen sharing is best effort.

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
example’s standard error available for reports. If you built Grelot with a
custom `GRELOT_CONTROL_OWNER`, supply the same owner to the example. For a
package installation, use `/usr/share/doc/grelot/examples/grelot-lock.py`
so the control name matches.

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

## Development

### Run from the checkout

With the [build dependencies](support/installation.md#build-from-source)
installed, run the following in an X11 session with both service names free.

```sh
cargo build --locked -p grelot -p grelotctl
target/debug/grelot
```

From a second terminal in the checkout, run `target/debug/grelotctl status`
and `target/debug/grelotctl send "Hello"`. Use the CLI from the same build.
By default, the development control name is
`io.github.grelot_development.Grelot.Control1`. Packages use
`io.github.thamin_i.Grelot.Control1`. To override the owner component, set
`GRELOT_CONTROL_OWNER` when building both binaries.

For optional activation of a development build, replace `@GRELOT_EXEC@`
in the [service template](support/dbus/org.freedesktop.Notifications.service.in)
with the correctly quoted absolute path to the daemon. Follow the
[activation instructions](support/installation.md#optional-d-bus-activation)
using your rendered file in place of the packaged example.

### Build and test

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
