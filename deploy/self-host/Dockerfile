FROM --platform=$BUILDPLATFORM node:24.22.3-bookworm-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530 AS web-build
WORKDIR /work/web
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --include=dev --ignore-scripts --no-audit --no-fund
COPY web ./
RUN npm run build

FROM --platform=$BUILDPLATFORM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS asset-base
FROM asset-base AS archives-arm64
ADD --checksum=sha256:a96dbfa41d3ef5dbd1ef22b1c10d5187be9267e86093a870f06402a7ec931596 https://registry.npmjs.org/@esbuild/linux-arm64/-/linux-arm64-0.28.2.tgz /esbuild.tgz
ADD --checksum=sha256:951f850f8889f21abb1c6f4f695e2e5e25b397996941257d00b9f02759ff54bf https://registry.npmjs.org/@cloudflare/workerd-linux-arm64/-/workerd-linux-arm64-1.20261117.1.tgz /workerd.tgz

FROM asset-base AS archives-amd64
ADD --checksum=sha256:9573bb2233aab0f9ea7647d5cca9726113cc1768de61d66b17267f4db84488f6 https://registry.npmjs.org/@esbuild/linux-x64/-/linux-x64-0.28.2.tgz /esbuild.tgz
ADD --checksum=sha256:b7fa7bcbde8fc42e97cab6e6e72967b518e71f787e74d1599ee36c0f1c019bb9 https://registry.npmjs.org/@cloudflare/workerd-linux-64/-/workerd-linux-64-1.20261117.1.tgz /workerd.tgz

FROM archives-${TARGETARCH} AS assets
RUN mkdir /runner \
    && tar -xOf /esbuild.tgz package/bin/esbuild > /runner/esbuild \
    && tar -xOf /workerd.tgz package/bin/workerd > /runner/workerd \
    && chmod 0555 /runner/esbuild /runner/workerd

FROM rust:1.96-slim-bookworm@sha256:e18a79fc84dfcfc3ab5ba72290398a644c135c97eaa881447fddc354ee4701a3 AS build
WORKDIR /work
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY sdk/src ./sdk/src
COPY sdk/README.md ./sdk/README.md
COPY docs ./docs
COPY --from=web-build /work/web/dist ./web/dist
COPY catalog ./catalog
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/work/target,sharing=locked \
    find build.rs src sdk web catalog -type f -exec touch {} + \
    && cargo build --release --locked --bin runtap \
    && cp /work/target/release/runtap /runtap

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime
RUN apt-get update -qq \
    && apt-get install -y --no-install-recommends bubblewrap=0.8.0-2+deb12u1 ca-certificates \
    && apt-get clean \
    && find /var/lib/apt/lists -type f -delete
COPY --from=assets /runner /opt/runtap/runner
USER 65534:65534
ENTRYPOINT ["/usr/local/bin/runtap"]

FROM runtime AS with-catalog
COPY catalog-release/ /opt/runtap/catalog/
ENV RUNTAP_CATALOG_DIR=/opt/runtap/catalog
COPY --from=build /runtap /usr/local/bin/runtap

FROM runtime AS standalone
COPY --from=build /runtap /usr/local/bin/runtap
