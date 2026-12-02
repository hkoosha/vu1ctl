FROM archlinux:base-devel AS toolchain

# Matches RUST_TOOLCHAIN in .gitlab-ci.yml.
ARG RUST_TOOLCHAIN=1.100.0
ARG CARGO_XWIN_VERSION=0.24.2

RUN pacman -Syu --noconfirm --needed clang lld llvm rustup wine \
 && rm -rf /var/cache/pacman/pkg/*

ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:$PATH

RUN rustup toolchain install "$RUST_TOOLCHAIN" --profile minimal \
      --target x86_64-pc-windows-msvc \
 && rustup default "$RUST_TOOLCHAIN"

RUN cargo install --locked --version "$CARGO_XWIN_VERSION" cargo-xwin
 # && rm -rf "$CARGO_HOME/registry" "$CARGO_HOME/git"

ENV XWIN_CACHE_DIR=/opt/xwin \
    XWIN_ARCH=x86_64
RUN cargo xwin cache xwin

# A ready Wine prefix, so tests don't pay for its first-run setup. Mono and
# Gecko are disabled: nothing here needs .NET or HTML rendering.
# `wineserver --wait` flushes the prefix's registry to disk before the layer
# is committed.
ENV WINEPREFIX=/opt/wine \
    WINEDEBUG=-all \
    WINEDLLOVERRIDES=mscoree,mshtml=
RUN wineboot --init && wineserver --wait

FROM toolchain AS test

WORKDIR /src
COPY . .

# cargo-xwin sets CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER=wine for `test`.
# The cache mounts keep the registry and build output between builds.
RUN --mount=type=cache,target=/opt/cargo/registry \
    --mount=type=cache,target=/opt/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo xwin test --locked --target x86_64-pc-windows-msvc \
 && cargo xwin test --locked --target x86_64-pc-windows-msvc --features tls \
 && touch /tests-passed

# The exported image: only an empty marker file. Copying it makes the test
# stage run while keeping its toolchain, sources and Wine prefix out of the
# export.
FROM scratch
COPY --from=test /tests-passed /
