FROM rust:1.93-alpine AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY assets ./assets
COPY docs/openapi.json ./docs/openapi.json
RUN --mount=type=cache,id=coozy-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=coozy-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=coozy-target,sharing=locked,target=/app/target \
    cargo build --release --locked \
    && cp target/release/coozy_backend /tmp/coozy_backend

FROM alpine:3.23 AS runtime
RUN addgroup -S -g 10001 coozy \
    && adduser -S -D -H -u 10001 -G coozy -s /sbin/nologin coozy
WORKDIR /app
COPY --from=builder --chown=10001:10001 /tmp/coozy_backend ./coozy_backend
COPY --chown=10001:10001 config ./config
COPY --chown=10001:10001 --chmod=0755 scripts/docker-entrypoint.sh ./entrypoint.sh
ENV HOME=/tmp
USER 10001:10001
EXPOSE 8080
STOPSIGNAL SIGTERM
ENTRYPOINT ["/app/entrypoint.sh"]
