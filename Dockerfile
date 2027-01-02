ARG RUST_VERSION=1.100.1

FROM rust:${RUST_VERSION}-slim-trixie AS builder
ARG BIN
RUN test -n "$BIN" || (echo "pass --build-arg BIN=hoku-operator|hoku-server" && exit 1)
WORKDIR /src
COPY ./ ./
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin "$BIN" \
    && cp "target/release/$BIN" /app

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=builder /app /app
USER 65532:65532
ENTRYPOINT ["/app"]
