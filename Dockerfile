# syntax=docker/dockerfile:1
FROM rust:1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p dxcore --bin dxcore --features redis \
    && strip target/release/dxcore \
    && cp target/release/dxcore /dxcore

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=build /dxcore /usr/local/bin/dxcore
EXPOSE 8080
# Flags (--backend, --ttl, --health-check, --port) are passed as the container command.
ENTRYPOINT ["dxcore", "mesh", "start", "--host", "0.0.0.0"]
