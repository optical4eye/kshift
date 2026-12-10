FROM rust:1.100.1-trixie AS dependencies
WORKDIR /src
COPY Cargo.* ./
COPY src/ src/
RUN cargo fetch

FROM scratch AS lockfile
COPY --from=dependencies /src/Cargo.lock /Cargo.lock

FROM dependencies AS release
RUN --network=none cargo build --offline --locked --release

FROM scratch AS binary
COPY --from=release /src/target/release/kshift /kshift

FROM dependencies AS test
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
COPY tests/fixtures/ tests/fixtures/
COPY tests/*.rs tests/
RUN --network=none cargo fmt --all -- --check
RUN --network=none cargo clippy --offline --locked --all-targets --all-features -- -D warnings
RUN --network=none cargo test --offline --locked --all-features
