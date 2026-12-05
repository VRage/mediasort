# mediasort container: `mediasort watch` with ffprobe, for Linux x86_64 (QNAP TS-253D) and arm64.
#
#   docker build -t mediasort .
#   docker run --rm -v /share:/share -v ./config:/config mediasort watch /share/Download

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p mediasort-cli

FROM alpine:3.22
# ffmpeg provides ffprobe (media info); tzdata makes TZ work for log time stamps.
RUN apk add --no-cache ffmpeg tzdata ca-certificates
COPY --from=build /src/target/release/mediasort /usr/local/bin/mediasort
ENV MEDIASORT_CONFIG=/config/config.toml \
    TZ=Europe/Berlin
VOLUME ["/config"]
ENTRYPOINT ["mediasort"]
CMD ["watch"]
