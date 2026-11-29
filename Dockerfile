# syntax=docker/dockerfile:1

# ------------------------------------------------------- build stage
FROM rust:1-slim AS builder
WORKDIR /build

# cache mounts keep dependencies compiled across builds
COPY Cargo.toml ./
COPY crates crates/
COPY ui ui/
COPY config config/
# ui build output is committed (src/ui-assets) — no Node needed in the image

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --workspace && \
    cp target/release/rustllm-proxy /usr/local/bin/rustllm-proxy

# ------------------------------------------------------- runtime stage
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home rustllm

COPY --from=builder /usr/local/bin/rustllm-proxy /usr/local/bin/rustllm-proxy
COPY --from=builder /build/config.yaml /app/config.yaml

WORKDIR /app
USER rustllm
EXPOSE 4000

ENV RUSTLLM_HOST=0.0.0.0
ENV RUSTLLM_PORT=4000
ENV RUSTLLM_CONFIG_FILE_PATH=/app/config.yaml

ENTRYPOINT ["/usr/local/bin/rustllm-proxy"]
CMD ["--config", "/app/config.yaml", "--host", "0.0.0.0", "--port", "4000"]
