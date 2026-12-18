FROM node:22-alpine AS frontend-builder

WORKDIR /build/frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY frontend/ ./
RUN npm run build

FROM rust:1-alpine AS backend-builder

RUN apk add --no-cache musl-dev
WORKDIR /build
COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
COPY backend/assets ./assets
RUN cargo build --release --locked

FROM alpine:3

RUN addgroup -g 1000 autobuaa \
    && adduser -D -H -u 1000 -G autobuaa -s /sbin/nologin autobuaa \
    && mkdir -p /data \
    && chown autobuaa:autobuaa /data

COPY --from=backend-builder /build/target/release/autobuaa /usr/local/bin/autobuaa
COPY --from=frontend-builder /build/frontend/dist /app/frontend/dist

ENV AUTOBUAA_DATA_DIR=/data \
    AUTOBUAA_FRONTEND_DIST_DIR=/app/frontend/dist \
    AUTOBUAA_BIND=0.0.0.0:8080

VOLUME ["/data"]
EXPOSE 8080

USER autobuaa

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["autobuaa", "healthcheck"]

CMD ["autobuaa"]
