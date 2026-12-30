set positional-arguments

mod copr

init-hermit:
    hermit init --quiet
    hermit install just
    hermit install rustup
    rustup default stable
    cargo clean
    cargo build

watch +args='test':
  cargo watch --clear --exec '{{args}}'

fmt:
  cargo fmt --all

clippy:
  cargo clippy --workspace --all-targets -- --deny warnings
  cargo clippy -p sv2 --no-default-features --all-targets -- --deny warnings

ci: clippy
  cargo fmt --all -- --check
  cargo test --workspace
  cargo test -p sv2 --no-default-features

ignored:
  cargo test --workspace -- --ignored

all: ci ignored

outdated:
  cargo outdated --root-deps-only --workspace

unused:
  cargo +nightly udeps --workspace

doc:
  cargo doc --package para --open

audit:
  cargo audit

coverage:
  # cargo tarpaulin --engine llvm
  # cargo llvm-cov -- --include-ignored
  cargo llvm-cov --html --open

fuzz:
  #!/usr/bin/env bash
  set -euxo pipefail
  cd fuzz
  while true; do
    cargo +nightly fuzz run message -- -dict=stratum.dict -max_len=32768 -max_total_time=60
    cargo +nightly fuzz run method-from-parts -- -dict=stratum.dict -max_len=32768 -max_total_time=60
    cargo +nightly fuzz run primitives -- -dict=stratum.dict -max_total_time=60
    cargo +nightly fuzz run merkle-root -- -max_total_time=60
    cargo +nightly fuzz run difficulty -- -max_total_time=60
  done

update-submodule submodule='ckpool':
  git submodule update --remote "{{ submodule }}"
  git add "{{ submodule }}"

install:
  git submodule update --init --recursive
  sudo apt-get install --yes \
    autoconf \
    automake \
    build-essential \
    cmake \
    libboost-dev \
    libevent-dev \
    libpq-dev \
    libsodium-dev \
    libsqlite3-dev \
    libtool \
    libzmq3-dev \
    pkgconf \
    python3 \
    wget \
    yasm
  sudo ./bin/install-capnproto-linux

build-bitcoind: install
  #!/usr/bin/env bash
  set -euo pipefail
  cd bitcoin
  cmake -B build -DWITH_ZMQ=ON -DBUILD_TESTS=OFF
  cmake --build build -j"$(nproc)"

build-ckpool flags='--enable-sv2 --with-libpq': install
  #!/usr/bin/env bash
  set -euo pipefail
  cd ckpool
  ./autogen.sh
  ./configure {{flags}}
  make -j"$(nproc)"

build: build-bitcoind build-ckpool

build-ckpool-nodb: (build-ckpool '--without-libpq --enable-sv2')

test-ckpool:
  ./bin/run_tests

openapi:
  cargo run --example openapi > openapi.json

show-api-docs:
  #!/usr/bin/env bash
  set -euo pipefail
  RUST_LOG=info cargo run --features swagger-ui -- server \
    --log-dir copr/logs \
    --address 127.0.0.1 \
    --port 8888 &
  SERVER_PID=$!
  for i in $(seq 1 30); do
    curl -s http://127.0.0.1:8888/swagger-ui/ >/dev/null 2>&1 && break
    sleep 1
  done
  open http://127.0.0.1:8888/swagger-ui/ 2>/dev/null || xdg-open http://127.0.0.1:8888/swagger-ui/ 2>/dev/null || true
  wait $SERVER_PID

prepare-release revision='master':
  #!/usr/bin/env bash
  set -euxo pipefail
  git checkout "{{ revision }}"
  git pull origin "{{ revision }}"
  last_tag=$(git describe --tags --abbrev=0)
  echo >> CHANGELOG.md
  git log --pretty='format:- %s' "$last_tag..HEAD" >> CHANGELOG.md
  $EDITOR CHANGELOG.md
  manifests=(Cargo.toml)
  for crate in crates/stratum crates/sv2; do
    if ! git diff --quiet "$last_tag..HEAD" -- "$crate"; then
      manifests+=("$crate/Cargo.toml")
    fi
  done
  $EDITOR "${manifests[@]}"
  cargo check --workspace
  pkgid=$(cargo pkgid -p para)
  version=${pkgid##*[@#]}
  git checkout -b "release-$version"
  git add -u
  git commit -m "Release $version"
  git push --set-upstream origin "release-$version"
  fj pr create --web

publish-release revision='master':
  #!/usr/bin/env bash
  set -euxo pipefail
  origin=$(git remote get-url origin)
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  git clone "$origin" "$tmp"
  cd "$tmp"
  git checkout "{{ revision }}"
  packages=()
  for pkg in stratum sv2 para; do
    pkgid=$(cargo pkgid -p "$pkg")
    version=${pkgid##*[@#]}
    if ! cargo info --registry crates-io "$pkg@$version" >/dev/null 2>&1; then
      packages+=(-p "$pkg")
    fi
  done
  if [ ${#packages[@]} -eq 0 ]; then
    echo "All packages are already published"
    exit 0
  fi
  cargo publish "${packages[@]}"

pool-mainnet: 
  cargo run --features reload -- \
    pool \
    --chain mainnet \
    --address 0.0.0.0 \
    --port 42069 \
    --start-diff 0.001 \
    --bitcoin-rpc-username satoshi \
    --bitcoin-rpc-password nakamoto \
    --http-port 8080 \
    --zmq-block-notifications tcp://127.0.0.1:28333

proxy-mainnet:
  cargo run --features reload -- \
    proxy \
    --chain mainnet \
    --bitcoin-rpc-username satoshi \
    --bitcoin-rpc-password nakamoto \
    --address 0.0.0.0 \
    --port 42070 \
    --start-diff 0.001 \
    --http-port 8081 \
    --upstream bc1qyr294wemhvcp69dheccp2nat2yemtxfd6sc96e.proxy@parasite.wtf:42069

miner-mainnet stratum_endpoint='127.0.0.1:42069': 
  cargo run --release -- miner \
    {{stratum_endpoint}} \
    --username bc1p4r54k6ju6h92x8rvucsumg06nhl4fmnr9ecg6dzw5nk24r45dzasde25r3.tick \
    --password x \
    --cpu-cores 2 \
    --throttle 500K
