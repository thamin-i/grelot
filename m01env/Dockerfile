ARG BASE=debian:13
FROM ${BASE}
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get -o Acquire::Retries=3 update && apt-get install -y --no-install-recommends \
    ca-certificates curl git build-essential pkg-config rustc cargo rustfmt rust-clippy \
    libgtk-4-dev libpulse-dev libsqlite3-dev libseccomp-dev libxcb-shape0-dev \
    i3-wm xvfb xauth xdotool xcompmgr x11-utils x11-xserver-utils fonts-dejavu-core dbus-daemon dbus-x11 \
    python3-pytest python3-dbus-next python3-gi python3-pil libnotify-bin \
    pulseaudio pulseaudio-utils pipewire-bin pipewire-pulse wireplumber \
    && rm -rf /var/lib/apt/lists/*
RUN useradd -m -u 1870 -s /bin/bash probe
USER probe
WORKDIR /home/probe
ENV CARGO_HOME=/home/probe/.cargo CARGO_BUILD_JOBS=3 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0

