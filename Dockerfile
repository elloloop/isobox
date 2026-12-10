# =============================================================================
# BUILDER STAGE - Build the Rust application
# =============================================================================
FROM rust:latest AS builder

ARG TARGETARCH

# Install build dependencies
RUN apt-get update && apt-get install -y \
    protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY proto ./proto
COPY build.rs .

# Build with BuildKit cargo + target cache mounts, copying the final binary
# out of the cache-mounted directory so COPY --from=builder sees it.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,id=isobox-target-${TARGETARCH},target=/app/target \
    cargo build --release && \
    cp /app/target/release/isobox /usr/local/bin/isobox

# =============================================================================
# RUNTIME STAGE - Final lightweight image
# =============================================================================
FROM debian:unstable-slim AS runtime

# Install only runtime dependencies
RUN apt-get update && apt-get install -y \
    gnupg \
    docker.io \
    ca-certificates \
    curl \
    && rm -rf /var/lib/apt/lists/*

# Create a non-root user and add to docker group
RUN useradd -r -s /bin/false isobox && \
    groupadd -g 997 docker || true && \
    usermod -aG docker isobox

WORKDIR /app

# Copy the binary from builder stage
COPY --from=builder /usr/local/bin/isobox /app/isobox

# Change ownership
RUN chown isobox:isobox /app/isobox

# Expose ports
EXPOSE 8000 9000

# Health check
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -f http://localhost:8000/health || exit 1

# Run the binary
CMD ["./isobox"]
