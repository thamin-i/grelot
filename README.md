# Grelot

A notification daemon for i3 on X11, written in Rust. This early development
build provides the workspace and test harness. It does not yet handle
desktop notifications.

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
