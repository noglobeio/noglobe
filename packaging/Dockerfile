# The published image: the programs of a release, see build.sh. The Dockerfile
# at the top of the repository builds everything from source instead.

# A throwaway stage only to make the data directories with the right owner; the
# final image has no shell or package manager to create them itself.
FROM debian:trixie-slim AS prep
RUN install -d -o 10001 -g 10001 -m 0700 /data /etc/noglobe

# distroless carries glibc, libgcc and the CA certificates the binary needs for
# identity providers, web hooks, other sites and a KMS, but no shell, package
# manager, perl or coreutils, so the base brings almost no vulnerabilities of
# its own. The Debian 13 variant is used: on Debian 12 the same image still
# carried fixed glibc and openssl advisories. Pulling the tag again picks up
# its patched rebuilds.
FROM gcr.io/distroless/cc-debian13
ARG TARGETARCH
ARG VERSION
LABEL org.opencontainers.image.title="noglobe" \
      org.opencontainers.image.description="Self-hosted object storage with an S3-compatible API" \
      org.opencontainers.image.version="$VERSION" \
      org.opencontainers.image.licenses="AGPL-3.0-only" \
      org.opencontainers.image.source="https://github.com/noglobeio/noglobe" \
      org.opencontainers.image.url="https://noglobe.io" \
      org.opencontainers.image.documentation="https://noglobe.io/docs/"
# Numeric user, so orchestrators can verify it is not root.
COPY --from=prep --chown=10001:10001 --chmod=0700 /data /data
COPY --from=prep --chown=10001:10001 --chmod=0700 /etc/noglobe /etc/noglobe
COPY linux-${TARGETARCH}/noglobed linux-${TARGETARCH}/noglobe /usr/local/bin/
COPY linux-${TARGETARCH}/LICENSE linux-${TARGETARCH}/THIRD-PARTY-LICENSES.txt /usr/share/doc/noglobe/
USER 10001:10001
# For `--try`: a published port does not reach localhost of the container.
ENV NOGLOBE_TRY_LISTEN=0.0.0.0:9000
EXPOSE 9000 9100
HEALTHCHECK --interval=10s --timeout=4s --start-period=20s CMD ["noglobe", "admin", "ready"]
ENTRYPOINT ["noglobed"]
CMD ["--config", "/etc/noglobe/noglobe.toml"]
