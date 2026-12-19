# Giai đoạn build: biên dịch binary musl trên Alpine.
FROM rust:1.100.0-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src

# Tận dụng cache layer: dựng sẵn các phụ thuộc trước khi copy mã nguồn.
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
RUN mkdir src \
    && echo "fn main() {}" > src/main.rs \
    && cargo build --release \
    && rm -rf target/release/deps/zentbase*

COPY . .
RUN touch src/main.rs && cargo build --release

# Giai đoạn chạy: Alpine 3.22 (PH4-9: comment cũ ghi nhầm 3.17.4), user
# không phải root.
FROM alpine:3.22
RUN apk add --no-cache ca-certificates && adduser -D -H zentbase
WORKDIR /app
COPY --from=build /src/target/release/zentbase /usr/local/bin/zentbase
COPY --from=build /src/static /app/static
USER zentbase
EXPOSE 8080
# G11: healthcheck sâu — db + migration + storage (wget của busybox có sẵn).
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=5 \
    CMD wget -qO- http://127.0.0.1:8080/health/ready || exit 1
ENTRYPOINT ["/usr/local/bin/zentbase"]
