FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends dbus-daemon python3-dbus python3-gi \
    && rm -rf /var/lib/apt/lists/* && install -d -o nobody /data
COPY --from=duplo-probe:offline /usr/local/bin/duplo-probe /usr/local/bin/
COPY test_probe.py /
USER nobody
ENTRYPOINT ["dbus-run-session", "--", "python3", "-u", "/test_probe.py", "-v"]
