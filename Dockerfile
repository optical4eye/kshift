FROM rust:1.100.1-trixie AS base
WORKDIR /src

FROM base AS manifest
COPY Cargo.* ./
# Cargo needs the entry points to discover both targets before fetching.
RUN mkdir src && touch src/lib.rs src/main.rs

FROM manifest AS dependencies
RUN cargo fetch --locked

FROM manifest AS lockfile-update
RUN cargo fetch

FROM scratch AS lockfile
COPY --from=lockfile-update /src/Cargo.lock /Cargo.lock

FROM dependencies AS release
COPY src/ src/
RUN --network=none cargo build --offline --locked --release

FROM scratch AS binary
COPY --from=release /src/target/release/kshift /kshift

FROM base AS test-source
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gpg \
    && curl -fsSL https://download.opensuse.org/repositories/shells:/fish:/release:/4/Debian_13/Release.key -o /etc/apt/keyrings/fish.asc \
    && curl -fsSL https://apt.fury.io/nushell/gpg.key -o /tmp/nushell.asc \
    && gpg --batch --dearmor --output /etc/apt/keyrings/nushell.gpg /tmp/nushell.asc \
    && printf '%s\n' 'deb [signed-by=/etc/apt/keyrings/fish.asc] https://download.opensuse.org/repositories/shells:/fish:/release:/4/Debian_13/ /' > /etc/apt/sources.list.d/fish.list \
    && printf '%s\n' 'deb [signed-by=/etc/apt/keyrings/nushell.gpg] https://apt.fury.io/nushell/ /' > /etc/apt/sources.list.d/nushell.list \
    && apt-get update \
    && apt-get install -y --no-install-recommends fish nushell zsh \
    && fish --version \
    && nu --version \
    && rm -f /tmp/nushell.asc \
    && rm -rf /var/lib/apt/lists/*
RUN rustup component add rustfmt clippy
COPY --from=dependencies /usr/local/cargo/ /usr/local/cargo/
COPY Cargo.* ./
COPY src/ src/
COPY tests/ tests/

FROM test-source AS test
RUN --network=none cargo fmt --all -- --check
RUN --network=none cargo clippy --offline --locked --all-targets --all-features -- -D warnings
RUN --network=none cargo test --offline --locked --all-features

FROM test-source AS coverage-report
RUN rustup component add llvm-tools-preview \
    && cargo install --locked --version 0.9.4 cargo-llvm-cov
RUN --network=none cargo llvm-cov --offline --locked --all-features --html

FROM scratch AS coverage
COPY --from=coverage-report /src/target/llvm-cov/html/ /
