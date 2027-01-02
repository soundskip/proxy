FROM rust:1.98.0-bookworm@sha256:82150a52ec202c1b14d7817e14516c392bb7f5cfebd88f1ed531cb37ebd39922 AS build

WORKDIR /src
ENV CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_BUILD_JOBS=2
COPY Cargo.toml Cargo.lock LICENSE ./
COPY src/ ./src/
RUN cargo build --locked --release --bin soundskip-proxy

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update \
    && apt-get install --no-install-recommends -y ca-certificates curl ffmpeg \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 soundskip \
    && useradd --no-log-init --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin soundskip \
    && install -d -m 0700 -o 65532 -g 65532 /private
COPY --from=build /src/target/release/soundskip-proxy /usr/local/bin/soundskip-proxy
COPY LICENSE /usr/share/licenses/soundskip-proxy/LICENSE
USER 65532:65532
WORKDIR /private
ENV HOME=/private
EXPOSE 8787
ENTRYPOINT ["/usr/local/bin/soundskip-proxy"]
CMD ["serve", "--config", "/private/config.json"]
