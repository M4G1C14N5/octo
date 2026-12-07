# Tom's patched Octo: the upstream 2026.12.05 image with /app/octo swapped for this fork's
# build (release tom-2026.12.05.1, see README.md). Built on the server by Coolify from
# https://github.com/M4G1C14N5/octo.git#tom/2026.12.05:deploy/tom
FROM ghcr.io/winters27/octo:2026.12.05@sha256:bd1bc073d0a64b52a9ef9098ebfd6f1e061b2957f1f3ab067656323633a3ed72
ARG OCTO_TOM_RELEASE=tom-2026.12.05.3
ARG OCTO_TOM_SHA256=20cdd4092a00c557ab19e02302375351a4843b80675cd218cd289d0f6f04ba85
ADD --checksum=sha256:${OCTO_TOM_SHA256} \
    https://github.com/M4G1C14N5/octo/releases/download/${OCTO_TOM_RELEASE}/octo-linux-amd64 /app/octo
RUN chmod 0755 /app/octo
LABEL org.opencontainers.image.source="https://github.com/M4G1C14N5/octo" \
      org.opencontainers.image.version="2026.12.05-tom.3"
