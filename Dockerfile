FROM rust:1.100.1-bookworm AS dependencies
WORKDIR /src
COPY Cargo.* ./
COPY src/ src/
RUN rustup component add rustfmt clippy
RUN cargo fetch

FROM scratch AS lockfile
COPY --from=dependencies /src/Cargo.lock /Cargo.lock

FROM dependencies AS release
RUN --network=none cargo build --offline --locked --release

FROM scratch AS binary
COPY --from=release /src/target/release/kshift /kshift

FROM dependencies AS test
RUN apt-get update \
    && apt-get install -y --no-install-recommends fish zsh \
    && rm -rf /var/lib/apt/lists/*
COPY tests/fixtures/ tests/fixtures/
COPY tests/*.rs tests/
RUN --network=none cargo fmt --all -- --check
RUN --network=none cargo clippy --offline --locked --all-targets --all-features -- -D warnings
RUN --network=none cargo test --offline --locked --all-features
