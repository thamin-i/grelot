# ![Grelot](assets/banner.svg)

[![Latest release, including pre-releases][version-badge]][version] [![Grelot CI status for pushes to main][ci-badge]][ci] [![Install on Debian 13][debian-badge]][debian] [![Install on Ubuntu 26.04 LTS][ubuntu-badge]][ubuntu] [![Beerware license, revision 42][license-badge]][license]

Grelot is a Rust notification daemon for **i3 on X11**. Act on notifications from the keyboard, track a download in a single toast and revisit missed alerts in **Pending**.

**[Try Grelot in your browser](https://thamin-i.github.io/grelot/)** · [Install the .deb packages](https://github.com/thamin-i/grelot/wiki/Install-the-packages) (amd64) · [Start Grelot in i3](https://github.com/thamin-i/grelot/wiki/Start-Grelot-in-i3) · [Browse the wiki](https://github.com/thamin-i/grelot/wiki)

<a href="https://raw.githubusercontent.com/thamin-i/grelot/main/assets/grelot-nightfall.mp4">
  <picture>
    <source media="(prefers-reduced-motion: no-preference)" srcset="assets/nightfall-demo.webp">
    <img src="assets/nightfall.webp" alt="Download the Nightfall demo with sound. Grelot shows message actions, an export at 72% and a critical meteor shower alert on i3.">
  </picture>
</a>

[**Download Nightfall with sound**](https://raw.githubusercontent.com/thamin-i/grelot/main/assets/grelot-nightfall.mp4) (MP4, 32.5 s) · [Still image](assets/nightfall.webp) · [Try the theme and per-urgency sounds](https://github.com/thamin-i/grelot/wiki/Nightfall-and-sound)

## Documentation

- **Use Grelot** · [Keyboard shortcuts](https://github.com/thamin-i/grelot/wiki/Everyday-use) · [Configuration](https://github.com/thamin-i/grelot/wiki/Configuration) · [Troubleshooting](https://github.com/thamin-i/grelot/wiki/Troubleshooting)
- **Automate** · [Settings reference](https://github.com/thamin-i/grelot/wiki/Settings-reference) · [CLI and JSON](https://github.com/thamin-i/grelot/wiki/Command-line) · [D-Bus](https://github.com/thamin-i/grelot/wiki/D-Bus-integration)
- **[Community](https://github.com/thamin-i/grelot/discussions/9)** · [Ask a question](https://github.com/thamin-i/grelot/discussions/categories/q-a) · [Share your setup](https://github.com/thamin-i/grelot/discussions/categories/show-and-tell) · [Roadmap](https://github.com/thamin-i/grelot/wiki/Roadmap)

## Contributing

[First contribution](https://github.com/thamin-i/grelot/wiki/Contributing) · [Build from source](https://github.com/thamin-i/grelot/wiki/Build-from-source) · [Tests and packaging](https://github.com/thamin-i/grelot/wiki/Testing-and-packaging) · [Issue tracker](https://github.com/thamin-i/grelot/issues)

[Beerware, revision 42](LICENSE) · Thamin <github@thamin.ovh>

[version]: https://github.com/thamin-i/grelot/releases
[ci]: https://github.com/thamin-i/grelot/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush
[debian]: https://github.com/thamin-i/grelot/wiki/Install-the-packages#debian-13
[ubuntu]: https://github.com/thamin-i/grelot/wiki/Install-the-packages#ubuntu-2604-lts
[license]: LICENSE

[version-badge]: https://img.shields.io/github/v/release/thamin-i/grelot?include_prereleases&sort=semver&label=release&labelColor=101836&color=4254ed
[ci-badge]: https://img.shields.io/github/actions/workflow/status/thamin-i/grelot/ci.yml?branch=main&event=push&label=CI&labelColor=101836&color=4254ed
[debian-badge]: https://img.shields.io/badge/Debian-13-4254ed?labelColor=101836
[ubuntu-badge]: https://img.shields.io/badge/Ubuntu-26.04%20LTS-4254ed?labelColor=101836
[license-badge]: https://img.shields.io/badge/license-Beerware-4254ed?labelColor=101836
