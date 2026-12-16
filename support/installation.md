# Install, upgrade and switch notification providers

Grelot 1.0 release candidate 2 targets amd64 builds of Debian 13 and
Ubuntu 26.04 LTS. Select both packages from the same distribution directory.
The CLI alone can send standard notifications and check configuration.

```sh
sudo apt install ./grelotctl_1.0.0~rc.3-1_amd64.deb ./grelot_1.0.0~rc.3-1_amd64.deb
grelot --version
grelotctl --version
```

The optional examples are in `/usr/share/doc/grelot/examples/`. Review
settings and key conflicts before including an example. Start the daemon
from one chosen path in each user session.

## Explicit i3 startup

Check the owner of `org.freedesktop.Notifications` from the graphical session.

```sh
gdbus call --session --dest org.freedesktop.DBus \
  --object-path /org/freedesktop/DBus \
  --method org.freedesktop.DBus.GetNameOwner org.freedesktop.Notifications
```

An existing owner needs to be stopped using its own controls after you have
recorded its startup configuration. Disable its startup entry and
temporarily move aside any activation entry you own. System-provided
activation entries also need review if you choose D-Bus activation.

Add `exec --no-startup-id /usr/bin/grelot` to your i3 configuration and
start a new session, or launch `/usr/bin/grelot` directly for the current
session. Confirm with `grelotctl status` and `grelotctl send "Grelot ready"`.

## Optional D-Bus activation

Use this route in place of explicit i3 startup. Review service files for
`org.freedesktop.Notifications` in the session bus's data directories.
If a competing entry is present, resolve that choice before adding Grelot.
Keep a record of the previous entry and avoid overwriting it.

Run from the target X11 session. Check that `DISPLAY` and the session's
absolute readable `XAUTHORITY` are set first.

```sh
dbus-update-activation-environment DISPLAY XAUTHORITY
service_dir="${XDG_DATA_HOME:-$HOME/.local/share}/dbus-1/services"
mkdir -p "$service_dir"
(
    set -C
    cat /usr/share/doc/grelot/examples/org.freedesktop.Notifications.service \
      > "$service_dir/org.freedesktop.Notifications.service"
)
```

`grelotctl send` requests the standard service and can activate it.
`grelotctl status` requires the existing Grelot control owner. Activate
Grelot only after verifying the startup path and X11 environment.

## Foreground locker example

The optional `grelot-lock.py` example uses `python3-gi` and `i3lock`.
Run it via `python3` from the graphical session and keep stderr available.
The locker runs in the foreground and owns its Grelot suppression hold.
The hold token stays within the wrapper. i3lock secures the session.

## Upgrade and rollback

Install each new pair together. The running process continues serving
until you deliberately stop and restart it. Use the same startup option for
the new process. Verify the provider and new version after the restart.

For rollback, stop the running Grelot process cleanly and install both
earlier package files together with `sudo apt install --allow-downgrades`.
Start the earlier daemon explicitly or use your configured activation route.
Check the configuration with `grelotctl config validate`. An unsupported
Pending schema falls back to in-memory delivery while preserving the database.
Use a compatible build to read it. Keep the current database in place so
rollback preserves successful purges and later saved records.

To switch back to another provider, stop Grelot, disable the Grelot i3
startup line or remove the activation entry you installed, then restore the
previous provider's saved startup configuration and start that provider.
Confirm its owner and send a notification with `notify-send "Provider restored"`.
Package removal and package-manager purge preserve the user's settings and
Pending data. `grelotctl pending purge --yes` explicitly deletes saved Pending.

## Known limitations

Grelot requires an X11 session. Fullscreen handling is best effort when
i3 IPC is unavailable. Saved Pending can contain sensitive text. The
database has filesystem permissions and lacks application-level encryption.

## Build the packages offline

Prepare the locked sources with `cargo vendor --locked --versioned-dirs vendor`
while registry access is available. The release archive already contains
that vendor tree and Cargo source configuration. Each dependency's recorded
checksum comes from `Cargo.lock`. The archive also contains the original
notices and source for Symphonia and its MPL-2.0 components.

Build separately in each amd64 target. Install the `debian/control`
build dependencies before disconnecting the build environment. Extract the
versioned archive and run `dpkg-buildpackage --build=binary -us -uc`
from its source directory. The packaging rules use Cargo frozen mode and
derive runtime library dependencies from the installed binaries. Review
both binary package hashes against the candidate manifest. [Cargo vendoring](https://doc.rust-lang.org/cargo/commands/cargo-vendor.html) · [Mozilla MPL guidance](https://www.mozilla.org/en-US/MPL/2.0/FAQ/)
