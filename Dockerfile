FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends espeak-ng libstdc++6 \
    && rm -rf /var/lib/apt/lists/* && install -d -m 700 -o 10001 -g 10001 /data
ENV ORT_DYLIB_PATH=/opt/onnxruntime/capi/libonnxruntime.so.1.30.0 \
    OMP_NUM_THREADS=1 MALLOC_ARENA_MAX=2 MALLOC_TRIM_THRESHOLD_=131072
COPY native/vendor/onnxruntime /opt/onnxruntime
COPY native/vendor/chibi/LICENSE /opt/chibi/LICENSE
COPY tiny-voca/models /models
COPY chibi-tts/models/chibi-runtime /models/chibi-runtime
COPY chibi-tts/models/chibi-yomi /models/chibi-yomi
COPY chibi-tts/models/LICENSE chibi-tts/models/NOTICE /opt/chibi/

FROM rust:1.95-slim-bookworm AS build
WORKDIR /work/native
COPY native/Cargo.* ./
COPY native/vendor/chibi /work/native/vendor/chibi
COPY native/src src
COPY static ../static
COPY templates ../templates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/work/native/target \
    cargo build --locked --release && cp target/release/k2-studio /usr/local/bin/ \
    && cargo test --locked --release --no-run --message-format=json-render-diagnostics > /tmp/tests.json \
    && cp "$(sed -n 's/.*"executable":"\([^"]*\/deps\/k2_studio-[a-f0-9]*\)".*/\1/p' /tmp/tests.json)" /usr/local/bin/k2-tests

FROM runtime AS tests
COPY --from=build /usr/local/bin/k2-tests /usr/local/bin/
ENV MODEL_ROOT=/models
USER 10001:10001
CMD ["k2-tests", "--test-threads=1"]

FROM runtime AS studio
COPY --from=build /usr/local/bin/k2-studio /usr/local/bin/
USER 10001:10001
EXPOSE 8000
HEALTHCHECK --interval=30s --start-period=10s --timeout=5s CMD ["bash", "-ec", "exec 3<>/dev/tcp/127.0.0.1/8000; printf 'GET /health HTTP/1.0\r\n\r\n' >&3; read -r line <&3; [[ $line == *' 200 '* ]]"]
CMD ["k2-studio"]
