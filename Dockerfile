# Console (static files embedded into the server binary)
FROM node:24-alpine AS console
WORKDIR /web
COPY crates/noglobe-console/web/package.json crates/noglobe-console/web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY crates/noglobe-console/web ./
RUN npm run build

FROM rust:1-slim-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends gcc g++ cmake make pkg-config && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
COPY --from=console /web/dist crates/noglobe-console/web/dist
RUN cargo build --release --locked -p noglobe-server -p noglobe-cli \
    && install -Dt /out target/release/noglobed target/release/noglobe

FROM debian:trixie-slim
# Certificate authorities, for identity providers, web hooks, other sites, a KMS.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
# Numeric user, so orchestrators can verify it is not root.
RUN install -d -o 10001 -g 10001 -m 0700 /data /etc/noglobe
COPY --from=build /out/ /usr/local/bin/
USER 10001:10001
# For `--try`: a published port does not reach localhost of the container.
ENV NOGLOBE_TRY_LISTEN=0.0.0.0:9000
EXPOSE 9000 9100
HEALTHCHECK --interval=10s --timeout=4s --start-period=20s CMD ["noglobe", "admin", "ready"]
ENTRYPOINT ["noglobed"]
CMD ["--config", "/etc/noglobe/noglobe.toml"]
