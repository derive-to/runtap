FROM --platform=$BUILDPLATFORM node:24.22.3-bookworm-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530 AS web-build
WORKDIR /work/web
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --include=dev --ignore-scripts --no-audit --no-fund
COPY web ./
RUN npm run build

FROM rust:1.96-slim-bookworm@sha256:e18a79fc84dfcfc3ab5ba72290398a644c135c97eaa881447fddc354ee4701a3 AS compile
WORKDIR /work
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY --from=web-build /work/web/dist ./web/dist
COPY catalog ./catalog
COPY sdk/src ./sdk/src
COPY sdk/README.md ./sdk/README.md
COPY docs ./docs
COPY tests ./tests
COPY deploy/self-host/runner/witness.c ./
RUN cc -D_GNU_SOURCE -O2 -Wall -Wextra -Werror -static witness.c -o /witness
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/work/target,sharing=locked \
    find build.rs src web catalog sdk tests -type f -exec touch '{}' + \
    && (cargo test --release --locked --lib --test runner --no-run > /test-build.log 2>&1 \
    || { cat /test-build.log; exit 1; }) \
    && cat /test-build.log \
    && cp "$(awk -F '[()]' '/Executable unittests src\/lib.rs / {print $2}' /test-build.log)" /runner-guards \
    && cp "$(awk -F '[()]' '/Executable tests\/runner.rs / {print $2}' /test-build.log)" /runner-test

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN apt-get update -qq \
    && apt-get install -y --no-install-recommends bubblewrap=0.8.0-2+deb12u1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=compile /runner-test /runner-guards /
COPY --from=compile /witness /witness
USER 65534:65534
ENTRYPOINT ["/runner-test"]
