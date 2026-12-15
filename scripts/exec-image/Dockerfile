# Remote execution image for omp ADW (ADR 0040, Part G).
#
# Every tool needed by `just test-pkg omp-envd` must be baked in: the remote
# action runs with networking disabled (REMOTE_POSTURE.network = Disabled), so
# nothing may be fetched at run time.
#
# Build and pin workflow (run when rust-toolchain.toml, fetch-python.sh TAG/VER,
# or the nextest or buf pin changes). The build context MUST be the repository root,
# because the CPython layer copies crates/py:
#
#   docker build -f scripts/exec-image/Dockerfile -t omp-exec-remote:candidate .
#
# Then push the tag and read the registry digest; see scripts/exec-image/README.md.

FROM rust:1-bookworm@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6

# ── System packages ─────────────────────────────────────────────────────────
# Required packages and why:
#   build-essential   C toolchain (cc, ar) for crates with C build scripts
#   cmake             audiopus_sys: builds vendored Opus via cmake::build();
#                     .cargo/config.toml forces CMAKE_GENERATOR=Ninja
#   ninja-build       the Ninja generator cmake uses (CMAKE_GENERATOR=Ninja)
#   pkg-config        audiopus_sys: pkg-config probe for system libopus first
#   ca-certificates   curl TLS verification (fetch-python.sh, uv install)
#   git               cargo build scripts, workspace discovery
#   python3           fetch-python.sh interpreter and pack-pymodules.py
#   curl              fetch-python.sh downloads python-build-standalone archive
#   zstd              fetch-python.sh: `zstd -d` decompresses the .tar.zst
#   rsync             remote-verify-runner.sh: rsync input root into workspace
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        cmake \
        curl \
        git \
        ninja-build \
        pkg-config \
        python3 \
        rsync \
        zstd \
    && rm -rf /var/lib/apt/lists/*

# ── Rust tooling ─────────────────────────────────────────────────────────────
# just and cargo-nextest are installed from crates.io so their versions match
# the repo pins.  nextest is the prebuilt binary (avoids building aws-lc-sys
# which fails on older gcc, per the comment in remote-verify-runner.sh).
RUN cargo install --locked just \
    && ln -sf /usr/local/cargo/bin/just /usr/local/bin/just

# The pinned toolchain. The remote action has no network, so rustup cannot fetch it
# on first use. Channel and components come from rust-toolchain.toml so the image
# cannot drift from the repository pin.
COPY rust-toolchain.toml /tmp/rust-toolchain.toml
RUN channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' /tmp/rust-toolchain.toml) \
    && components=$(sed -n 's/^components *= *\[\(.*\)\]/\1/p' /tmp/rust-toolchain.toml | tr -d '" ' | tr ',' ' ') \
    && args="" && for c in $components; do args="$args -c $c"; done \
    && rustup toolchain install "$channel" --profile minimal $args \
    && rm /tmp/rust-toolchain.toml

RUN curl -LsSf https://get.nexte.st/0.9.146/linux \
        | tar zxf - -C /usr/local/cargo/bin \
    && ln -sf /usr/local/cargo/bin/cargo-nextest /usr/local/bin/cargo-nextest

# ── uv ───────────────────────────────────────────────────────────────────────
# fetch-python.sh calls `uv pip install` to populate the bundled Python
# packages from requirements.txt.  Install uv before running the script.
RUN curl -LsSf https://astral.sh/uv/install.sh | sh \
    && ln -sf /root/.local/bin/uv /usr/local/bin/uv

# ── CPython bundle ────────────────────────────────────────────────────────────
# omp-envd links CPython statically.  PYO3_CONFIG_FILE must point at a
# pyo3-config.txt produced by fetch-python.sh before cargo begins linking.
#
# The remote action runs with networking disabled (REMOTE_POSTURE.network =
# Disabled), so the bundle cannot be downloaded at run time.  It must be
# baked here.  fetch-python.sh is idempotent: re-running it only refetches
# when the .archive.stamp name does not match (fetch-python.sh:56-64).
#
# The script needs the crates/py subtree and a writable destination.  We
# copy only the subtree needed to avoid a full git clone in the image layer.
COPY crates/py /build/crates/py
RUN /build/crates/py/scripts/fetch-python.sh /opt/omp-python \
    && rm -rf /build

# ── buf ───────────────────────────────────────────────────────────────────────
# `just lint` and `just fmt-check` run buf over crates/proto, and the remote
# action cannot fetch it at run time, so it is baked here. Same release asset and
# sha256 as the "Install pinned buf" step of .github/workflows/ci.yml (the
# Linux x86_64 entry of buf's sha256.txt): bump the two together. The asset is
# x86_64-only, which is the only platform this image is built for.
ARG BUF_VERSION=1.73.0
ARG BUF_SHA256=8f2986298ad08f0cc1bf999b9797b7c383adf32d7edf0f73d6f1e1a701baeac1
RUN curl --fail --location --silent --show-error \
        "https://github.com/bufbuild/buf/releases/download/v${BUF_VERSION}/buf-Linux-x86_64" \
        --output /tmp/buf \
    && printf '%s  %s\n' "${BUF_SHA256}" /tmp/buf | sha256sum --check --status \
    && install -m 0755 /tmp/buf /usr/local/bin/buf \
    && rm /tmp/buf

# ── Runner user ──────────────────────────────────────────────────────────────
# bb remote runs scripts/remote-verify-runner.sh as the non-root `buildbuddy` user.
# BuildBuddy fails with "unknown user buildbuddy" when the image has none.
# The script checks $HOME/.cargo/bin/rustup and sources $HOME/.cargo/env, so the
# image's toolchain is linked into that home. The toolchain stays root-owned under
# /usr/local/cargo and /usr/local/rustup; only the cargo home is writable.
# sudo is limited to apt-get: remote-plain-test and the runner install bubblewrap
# and build tools at run time when missing. bwrap and cargo-deny are NOT baked in.
# uv was installed under /root, which buildbuddy cannot enter, so it is copied out.
RUN apt-get update \
    && apt-get install -y --no-install-recommends sudo \
    && rm -rf /var/lib/apt/lists/* \
    && rm /usr/local/bin/uv \
    && cp -L /root/.local/bin/uv /usr/local/bin/uv \
    && chmod 0755 /usr/local/bin/uv \
    && groupadd --gid 1000 buildbuddy \
    && useradd --uid 1000 --gid 1000 --create-home --home-dir /home/buildbuddy --shell /bin/bash buildbuddy \
    && echo 'buildbuddy ALL=(root) NOPASSWD: /usr/bin/apt-get' > /etc/sudoers.d/buildbuddy \
    && chmod 0440 /etc/sudoers.d/buildbuddy \
    && mkdir -p /home/buildbuddy/.cargo/bin \
    && ln -s /usr/local/cargo/bin/rustup /home/buildbuddy/.cargo/bin/rustup \
    && echo 'case ":$PATH:" in' > /home/buildbuddy/.cargo/env \
    && echo '    *:"$HOME/.cargo/bin":*) ;;' >> /home/buildbuddy/.cargo/env \
    && echo '    *) export PATH="$HOME/.cargo/bin:$PATH" ;;' >> /home/buildbuddy/.cargo/env \
    && echo 'esac' >> /home/buildbuddy/.cargo/env \
    && install -d -o buildbuddy -g buildbuddy /workspace \
    && chown -R buildbuddy:buildbuddy /home/buildbuddy

# ── Action environment ────────────────────────────────────────────────────────
# PATH makes just/cargo/rustup findable by REAPI without shell sourcing.
# PYO3_CONFIG_FILE overrides the workspace [env] relative value; the absolute
# path survives rsync into any working directory.
ENV PATH=/usr/local/cargo/bin:/usr/local/rustup/bin:/usr/local/bin:/usr/bin:/bin
ENV PYO3_CONFIG_FILE=/opt/omp-python/python/pyo3-config.txt
ENV HOME=/home/buildbuddy
ENV CARGO_HOME=/home/buildbuddy/.cargo
USER buildbuddy

WORKDIR /workspace
CMD ["just", "--version"]
