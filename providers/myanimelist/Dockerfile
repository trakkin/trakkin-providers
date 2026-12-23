# syntax=docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183

FROM rust:1.100.1-alpine@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS build

WORKDIR /provider
COPY providers/myanimelist/ ./

RUN --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/provider/target,sharing=locked \
    cargo build --locked --release --bin trakkin-provider-myanimelist && \
    install -Dm755 target/release/trakkin-provider-myanimelist /artifact/provider && \
    install -Dm644 provider.toml /artifact/provider.toml

FROM scratch AS artifact

COPY --from=build /artifact/ /
