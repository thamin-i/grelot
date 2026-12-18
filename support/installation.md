# Install and set up Grelot

Grelot runs in **i3 on X11** with a D-Bus session bus. The package targets
are **Debian 13** and **Ubuntu 26.04 LTS**, both on **amd64**. Check your
system in a terminal inside i3.

```sh
cat /etc/os-release
dpkg --print-architecture
```

Choose [prebuilt packages](#install-prebuilt-packages) or
[build from source](#build-from-source). Both install `/usr/bin/grelot` and
`/usr/bin/grelotctl`. Then follow [session setup](#set-up-your-session).
Installing the packages leaves existing providers and user settings alone.
Use `sudo` for package management only.

## Install prebuilt packages

Download both `.deb` files for your distribution and `SHA256SUMS.downloads`
from the same [published Grelot release](https://github.com/thamin-i/grelot/releases).
The examples use **1.0.0** (Debian version `1.0.0-1`). If you
downloaded a different release, use its filenames throughout this guide.
If your distribution has no matching pair, [build from source](#build-from-source).

Run the following from the download directory. Choose `debian-13-amd64` on
Debian or `ubuntu-26.04-amd64` on Ubuntu. The command installs the pair
only after the release checksums match.

```sh
target=debian-13-amd64  # Use ubuntu-26.04-amd64 on Ubuntu.
grep -F "  grelot_1.0.0-1_${target}.deb" SHA256SUMS.downloads | sha256sum -c - &&
grep -F "  grelotctl_1.0.0-1_${target}.deb" SHA256SUMS.downloads | sha256sum -c - &&
  sudo apt install "./grelotctl_1.0.0-1_${target}.deb" "./grelot_1.0.0-1_${target}.deb"
```

The standalone `grelotctl` package can send notifications through an
existing provider and validate configuration offline. The remaining setup
assumes you installed both packages.

## Build from source

Build on the amd64 distribution where you will run Grelot. The following
commands use the distribution's Rust compiler (minimum 1.85.1), Cargo,
Debian packaging tools and development libraries. This build works without
Docker.

```sh
sudo apt update
sudo apt install git ca-certificates build-essential debhelper dpkg-dev fakeroot \
  pkg-config python3 rustc cargo libgtk-4-dev libpulse-dev libsqlite3-dev libseccomp-dev
```

Clone into a new directory, then check the compiler and package dependencies.

```sh
git clone https://github.com/thamin-i/grelot.git
cd grelot
rustc --version
dpkg-checkbuilddeps
```

From the repository root, build as your regular user. Start with a clean
checkout. The source archive includes the Git index, so unstaged edits and
untracked files stay out of the build. Cargo needs network access to fetch
locked dependencies unless they are already cached.

```sh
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

Each run creates a fresh `.local/packages.*` directory containing the
vendored dependencies, source archive, build information and packages.
The script builds both programs in release mode. The installation command
uses the version from `debian/changelog`, so it follows the checkout even
when the default branch and the published packages differ.

### Build the packages offline

Download the attached `grelot-1.0.0.tar.gz` archive and
`SHA256SUMS.downloads` from the same [Grelot release](https://github.com/thamin-i/grelot/releases).
Verify the archive in the download directory before transferring it to the target.

```sh
grep -F '  grelot-1.0.0.tar.gz' SHA256SUMS.downloads | sha256sum -c
```

You can also create a vendored archive from a clean checkout on a connected
machine with the build dependencies above.

```sh
(
  set -e
  mkdir -p .local
  dist=$(mktemp -d "$PWD/.local/source.XXXXXXXX")
  cargo vendor --locked --versioned-dirs "$dist/vendor" >/dev/null
  archive=$(scripts/source-release "$dist/vendor" "$dist")
  printf '%s\n' "$dist/$archive"
)
```

Use the downloaded or locally built archive on the target. It includes `Cargo.lock`,
[vendored dependencies](https://doc.rust-lang.org/cargo/commands/cargo-vendor.html),
Cargo source configuration and dependency notices, including the sources for
Symphonia and its [MPL-2.0 components](https://www.mozilla.org/en-US/MPL/2.0/FAQ/).
GitHub's automatic source archives lack the vendor tree.

Install the build dependencies on the target before disconnecting. Extract
the vendored archive, enter its source directory and run
`dpkg-buildpackage --build=binary -us -uc`. The packaging rules use frozen
Cargo builds. Install the resulting pair from the parent directory using
`sudo apt install` with both local package paths. APT also needs access to
the runtime dependencies.

## Set up your session

### Check the installation

```sh
command -v grelot
command -v grelotctl
grelot --version
grelotctl --version
```

Both commands should resolve under `/usr/bin` and report the same upstream
version. Use the terminal in your own X11 session for the remaining commands.

### Find the examples

Look in `/usr/share/doc/grelot/examples/` for `defaults.toml`, the i3
bindings, the lock wrapper and the optional D-Bus service file. You can
skip this step if the examples are present.

Some minimal installations exclude `/usr/share/doc`. In that case, open
the directory containing the daemon `.deb` for your installed version and
extract a temporary copy as your regular user. Set `daemon_deb` to that file.
The example uses the Debian 13 download filename for 1.0.0. For source builds, use
the daemon package in the new `.local/packages.*` directory.

```sh
daemon_deb=./grelot_1.0.0-1_debian-13-amd64.deb
GRELOT_EXAMPLES=$(mktemp -d)
export GRELOT_EXAMPLES
dpkg-deb --fsys-tarfile "$daemon_deb" | \
  tar -xf - -C "$GRELOT_EXAMPLES" --strip-components=6 ./usr/share/doc/grelot/examples/
ls "$GRELOT_EXAMPLES"
```

Run the remaining examples in that terminal. `GRELOT_EXAMPLES` is a shell
variable for these instructions. Grelot itself uses the standard XDG paths.

### Check for another provider

Only one process can own `org.freedesktop.Notifications` on the session
bus. Check for an owner before starting Grelot. If `gdbus` is missing,
install `libglib2.0-bin`.

```sh
gdbus call --session --dest org.freedesktop.DBus \
  --object-path /org/freedesktop/DBus \
  --method org.freedesktop.DBus.GetNameOwner org.freedesktop.Notifications
```

- `NameHasNoOwner` means the name is free. Check startup and D-Bus
  activation entries too. An inactive provider can still start on demand.
- A unique name such as `:1.42` indicates a running provider. Try
  `grelotctl status`. If it succeeds, Grelot is already running. On systems
  with `busctl`, use `busctl --user status org.freedesktop.Notifications` to
  identify the process.
- To switch from Dunst or another provider, record how it starts, disable
  that startup entry and stop it using its own controls. Check i3's config,
  user services and desktop autostart. Preserve any user activation file
  before moving it aside. Review system entries with your package manager.
  Repeat the owner check to confirm the previous provider has stopped.

Choose **one** startup method below. Using both can start competing daemons.

### Explicit i3 startup

This is the recommended method. Add this line once to your active i3
configuration, usually `~/.config/i3/config`.

```i3
exec --no-startup-id /usr/bin/grelot
```

It runs at the next i3 login. To start immediately in the current session,
run this once from a terminal in i3.

```sh
i3-msg 'exec --no-startup-id /usr/bin/grelot'
```

Continue to [test a notification](#test-a-notification).

### Optional D-Bus activation

Skip the i3 startup line when using activation. Review service files for
`org.freedesktop.Notifications` in the session bus's data directories,
including `~/.local/share/dbus-1/services` and `/usr/share/dbus-1/services`.
Resolve competing entries and save the old setup before proceeding.

The `dbus-update-activation-environment` command comes from `dbus-bin`.
Run it from the target X11 session. Check that `DISPLAY` is set
and `XAUTHORITY` names an absolute, readable file. The environment update
applies to the current session. Repeat it at login if your session does
not supply those variables to the bus. The copy refuses to overwrite an existing
service file.

```sh
(
  set -eC
  dbus-update-activation-environment DISPLAY XAUTHORITY
  case ${XDG_DATA_HOME:-} in
    /*) data=$XDG_DATA_HOME ;;
    *)  data=$HOME/.local/share ;;
  esac
  service_dir="$data/dbus-1/services"
  mkdir -p "$service_dir"
  service=org.freedesktop.Notifications.service
  examples=${GRELOT_EXAMPLES:-/usr/share/doc/grelot/examples}
  if [ ! -r "$examples/$service" ]; then
    echo "Missing $examples/$service" >&2
    exit 1
  fi
  cat "$examples/$service" > "$service_dir/$service"
)
```

Run `grelotctl send "Start Grelot"` to trigger activation. Control commands
such as `status` require an existing daemon.

### Test a notification

Leave fullscreen mode and unlock the session before testing.

```sh
grelotctl status
grelotctl send "Grelot ready" "Right-click to dismiss."
```

Expect a status snapshot, a numeric notification ID and a visible toast.
`send` uses the standard notification service, so an ID alone cannot
confirm which daemon handled it.

### Create your configuration

Grelot works with built-in defaults. To customize them, copy the packaged
sample as your user. This preserves an existing file and follows Grelot's
fallback to `~/.config` when `XDG_CONFIG_HOME` is unset, empty or relative.

```sh
(
  set -e
  case ${XDG_CONFIG_HOME:-} in
    /*) root=$XDG_CONFIG_HOME ;;
    *)  root=$HOME/.config ;;
  esac
  mkdir -p "$root/grelot"
  file="$root/grelot/config.toml"
  if [ ! -e "$file" ] && [ ! -L "$file" ]; then
    examples=${GRELOT_EXAMPLES:-/usr/share/doc/grelot/examples}
    cp "$examples/defaults.toml" "$file"
  fi
  printf 'Configuration file: %s\n' "$file"
  grelotctl config validate
)
```

Edit the printed path. For example, change `default_timeout_ms` under the
existing `[behavior]` heading from `5000` to `8000` to keep new notifications
visible for eight seconds when the sender requests the default timeout.
Validation is silent on success. Grelot normally reloads after 250 ms
without another change. To check and apply edits immediately, run
`grelotctl config validate && grelotctl reload`.

For keyboard shortcuts, review `grelot.conf` in the
[examples directory](#find-the-examples) and copy the bindings you want into
your i3 configuration. Check for conflicts and reload the bindings with
`i3-msg reload`.

### Choose a sound per urgency

With RC5, you can use a different local audio file for each urgency.
Add or update the `[sound]` table in
`config.toml`. Grelot tries the sender's sound first by default and uses
these files as fallbacks.

```toml
[sound]
mode = "urgency"
low_file = "sounds/soft.wav"
normal_file = "sounds/chime.ogg"
critical_file = "sounds/urgent.wav"
```

To prefer your files to sounds requested by apps, set `prefer = "configured"`
in the same table. You can set just one file, for example:

```toml
[sound]
mode = "urgency"
prefer = "configured"
critical_file = "sounds/urgent.wav"
```

Relative paths start in the directory containing `config.toml`. Absolute
paths work as well. Use literal paths and choose a PCM WAV or Ogg Vorbis
clip up to five seconds long. An omitted or empty path skips that file.
If a configured-first file is unusable, Grelot tries the sender's file,
then the sender's sound-theme name. Both preferences can fall back to the
configured urgency theme event (`low`, `normal`, or `critical`). An app's
request for silence, mute, and lock suppression still apply.

Run `grelotctl config validate && grelotctl reload` to apply the settings
for new notifications and replacements. A later notification can use a
newly added file at an existing configured path.

### Foreground locker example

The optional `grelot-lock.py` example uses `python3-gi` and `i3lock`.
Run it via `python3` from the graphical session and keep stderr available.
The locker runs in the foreground and owns its Grelot suppression hold.
The hold token stays within the wrapper. i3lock secures the session.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| APT reports an architecture or dependency error | Check `dpkg --print-architecture`, the distribution and both package versions. Install the two files from the same target together. |
| The example files are missing | [Extract the examples](#find-the-examples) from the installed version's `.deb`. |
| A build dependency or native library is missing | Run `dpkg-checkbuilddeps` at the repository root. Check `rustc --version` and install the listed development packages. |
| Grelot exits at startup | Run `/usr/bin/grelot` in the foreground to see diagnostics. Use Ctrl+C to stop the test process before enabling autostart. |
| `display unavailable` or `bus unavailable` | Use a terminal inside i3 as your normal user. Check `echo "$DISPLAY"` and run the [session bus check](#check-for-another-provider). |
| `name_conflict` or `names_unavailable` | Check for another provider or a second startup entry. Both the notification name and `io.github.thamin_i.Grelot.Control1` must be free at startup. |
| `grelotctl status` exits with 3 | Start Grelot or trigger activation with `send`. Check that both programs come from the same installation. Development builds use a different control name by default. |
| `send` returns an ID but no toast appears | Confirm `grelotctl status` succeeds. Check `Locked` and `Waiting`, leave fullscreen and inspect `grelotctl pending`. Normal notifications are suppressed on fullscreen outputs by default. |
| `config validate` exits with 8 | Check the reported path, permissions and TOML. Create the file if missing. The daemon can run on defaults even when the validator has no file to read. |

## Upgrade and rollback

Upgrading from RC6 to 1.0.0 preserves your configuration, key bindings and
saved Pending items. Install both packages together. The running process
continues serving until you deliberately stop and restart it. Use the same
startup option for the new process. Verify the provider and new version
after the restart.

For rollback, stop the running Grelot process cleanly and install both
earlier package files together with `sudo apt install --allow-downgrades`.
Before rolling back to rc.4, restore the earlier configuration file or
remove `sound.prefer`, `sound.low_file`, `sound.normal_file`, and
`sound.critical_file` from your current file. Validate it with
`grelotctl config validate` where a configuration file exists. Start the
earlier daemon explicitly or use your configured activation route.
An unsupported Pending schema falls back to in-memory delivery while
preserving the database. Use a compatible build to read it. Keep the current
database in place so rollback preserves successful purges and later saved records.

To switch back to another provider, stop Grelot, disable the Grelot i3
startup line or remove the activation entry you installed, then restore the
previous provider's saved startup configuration and start that provider.
Confirm its owner and send a notification with `grelotctl send "Provider restored"`
if the CLI is still installed, or `notify-send "Provider restored"` from
`libnotify-bin`.
Package removal and package-manager purge preserve the user's settings and
Pending data. `grelotctl pending purge --yes` explicitly deletes saved Pending.

## Known limitations

Grelot requires an X11 session. Fullscreen handling is best effort when
i3 IPC is unavailable. Saved Pending can contain sensitive text. The
database has filesystem permissions and lacks application-level encryption.
