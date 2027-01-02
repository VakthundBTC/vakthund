FROM rust:1-slim-trixie AS build

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates cmake g++ git libboost-dev libclang-dev make \

WORKDIR /src

COPY Cargo.toml Cargo.lock ./
COPY crates crates

# The C++ dependencies need a lot of memory per job: set fewer if the build gets killed.
ARG JOBS=default
RUN cargo build --release --locked --bins --jobs "$JOBS"

FROM debian:trixie-slim

# A fixed uid, so that the owner of a mounted data directory can be set to it.
RUN useradd --uid 1000 --no-create-home vakthund \
    && install -d -o vakthund -g vakthund /data \

COPY --from=build /src/target/release/vakthund /src/target/release/vakthund-cli /usr/local/bin/

USER vakthund
VOLUME /data

ENTRYPOINT ["vakthund"]
CMD ["/etc/vakthund.toml"]
