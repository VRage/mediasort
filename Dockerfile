# mediasort container: `mediasort watch` with ffprobe, for Linux x86_64 (QNAP TS-253D) and arm64.
#
#   docker build -t mediasort .
#   docker run -p 8080:8080 -v /share:/share -v ./config:/config mediasort    (web UI + watcher)
#   docker run -v /share:/share -v ./config:/config mediasort watch /share/Download    (no UI)

FROM rust:1-alpine AS build
# g++: the built-in unrar library (RAR archives) is C++.
RUN apk add --no-cache musl-dev g++
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p mediasort-cli

FROM alpine:3.22
# ffmpeg provides ffprobe (media info); tzdata makes TZ work for log time stamps.
RUN apk add --no-cache ffmpeg tzdata ca-certificates libstdc++
COPY --from=build /src/target/release/mediasort /usr/local/bin/mediasort
ENV MEDIASORT_CONFIG=/config/config.toml \
    TZ=Europe/Berlin
VOLUME ["/config"]
EXPOSE 8080
ENTRYPOINT ["mediasort"]
CMD ["serve", "--listen", "0.0.0.0:8080", "--watch"]
