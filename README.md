# Grelot

A notification daemon for i3 on X11, written in Rust. This early development
build supports offline configuration checks. Desktop notification delivery
is still in development.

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
