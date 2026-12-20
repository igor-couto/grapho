# Release image. The static musl binary is copied in, never built here, so this
# Dockerfile works for any architecture without emulation.
FROM scratch

# Give the unprivileged user writable /data, /config and /tmp directories.
ADD rootfs.tar /

COPY grapho /grapho
COPY LICENSE /LICENSE

ENV GRAPHO_ADDR=0.0.0.0:25265 \
    GRAPHO_DATA_DIR=/data \
    XDG_CONFIG_HOME=/config

EXPOSE 25265
USER 65534:65534
ENTRYPOINT ["/grapho"]
