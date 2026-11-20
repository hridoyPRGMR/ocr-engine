# syntax=docker/dockerfile:1
# --- build stage ---
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY config ./config
RUN cargo build --release -p ocr-server

# --- model download stage (kept separate so it caches independently of code changes) ---
FROM debian:bookworm-slim AS models
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /models
COPY scripts/download-models.sh /scripts/download-models.sh
RUN mkdir -p /app && cd /app && mkdir scripts && cp /scripts/download-models.sh scripts/ && bash scripts/download-models.sh && cp -r models /models-out

# --- runtime ---
FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home ocr
WORKDIR /app
COPY --from=build /src/target/release/ocr-server /app/ocr-server
COPY --from=models /models-out /app/models
ENV OCR_MODELS_DIR=/app/models \
    OCR_BIND=0.0.0.0:8080 \
    RUST_LOG=info
USER ocr
EXPOSE 8080
ENTRYPOINT ["/app/ocr-server"]
