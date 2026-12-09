set shell := ["bash", "-e", "-u", "-o", "pipefail", "-c"]
cross_targets := "x86_64-pc-windows-msvc aarch64-apple-darwin"
my-service := 'vu1'

def: (run)

build:
  cargo build --release

clean:
  cargo clean

install: build
  sudo install -v -D -T -m 0755 -o root -g root target/release/vu1ctl /usr/bin/vu1ctl

follow:
  sudo journalctl -xefu {{ my-service }}.service

restart: stop start

start: install daemon-reload
  sudo systemctl start {{ my-service }}

stop:
  sudo systemctl stop {{ my-service }}

daemon-reload:
  sudo systemctl daemon-reload

test:
  cargo test

test-windows:
  docker build -f windows.Dockerfile --output type=cacheonly .

clippy: fmt
  cargo clippy --offline --locked --frozen

clippy-all: fmt
  cargo clippy --frozen --all-targets

fix: fmt
  cargo clippy --offline --locked --frozen --fix

fmt:
  rumdl fmt --deny-config-warnings --no-cache *.md &>/dev/null
  cargo fmt

fix-all: fmt
  cargo clippy --frozen --fix --all-targets
  cargo fmt

run *args:
  cargo run -- -a sensors run {{ args }}

check-targets:
  for t in {{ cross_targets }}; do \
    cargo check --workspace --all-targets --locked --target "$t"; \
  done

clippy-targets:
  for t in {{ cross_targets }}; do \
    cargo clippy --workspace --all-targets --locked --target "$t" \
      -- -D warnings; \
  done

# Fail on OS-specific Rust code outside the os/ modules (src/os/,
# src/serial/os/, src/control/os/). Exempt: integration tests gated as a whole
# by a line-1 #![cfg(...)], and tests/*_support/, which only gated tests
# include.
os-boundary:
  #!/usr/bin/env bash
  set -euo pipefail
  exempt=()
  for test in tests/*.rs; do
    if head -n 1 "$test" | grep -q '^#!\[cfg('; then
      exempt+=(--glob "!$test")
    fi
  done
  bad=$(rg -n --glob '*.rs' --glob '!**/os/**' \
    --glob '!tests/*_support/**' "${exempt[@]}" \
    -e 'cfg\(.*\b(unix|windows|target_os|target_family)\b' \
    -e 'std::os::' -e '\blibc::' -e '\bwindows_sys::' \
    -e '\bwindows_service::' src tests || true)
  if [[ -n "$bad" ]]; then
    printf 'OS-specific code outside src/os/:\n%s\n' "$bad" >&2
    exit 1
  fi

_quick:
  sudo cp ./arena/vu1.toml /etc/vu1/vu1.toml
quick: install _quick restart follow
alias q := quick
alias _q := _quick
