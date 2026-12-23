# pbtb-rec image: the market data recorder (src/main.rs has the container
# contract). Built by pbtb-rust's `recorder-image` workflow on a native arm64
# runner with `engine/` as the context. By hand, from engine/:
#   docker buildx build --platform linux/arm64 -t pbtb-rec:dev \
#     --build-context runner=../runner \
#     -f crates/engine-recorder/Dockerfile .

FROM public.ecr.aws/docker/library/rust:1.98-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# engine-live's path dependency, ../../../runner from its crate; cargo reads
# its manifest whichever crate it builds.
COPY --from=runner Cargo.toml /runner/Cargo.toml
COPY --from=runner crates /runner/crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p engine-recorder --bin pbtb-rec \
    && cp target/release/pbtb-rec /pbtb-rec

FROM gcr.io/distroless/cc-debian12:nonroot
# The commit this image was built from: the task definition points at a
# moving tag, so the binary logs this on its first line.
ARG GIT_SHA=unknown
ENV PBTB_REC_BUILD=${GIT_SHA}
COPY --from=builder /pbtb-rec /usr/local/bin/pbtb-rec
USER nonroot
ENTRYPOINT ["/usr/local/bin/pbtb-rec"]
