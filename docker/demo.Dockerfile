# Builds Pandora for Linux and runs the demo for real in an isolated container:
#   docker build -f docker/demo.Dockerfile -t pandora-demo .
#   docker run --rm --network none pandora-demo
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates libssl3 python3 git \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/pandora /usr/local/bin/pandora
COPY docker/demo.sh docker/demo.json /demo/
RUN useradd --create-home demo
USER demo
WORKDIR /home/demo
ENTRYPOINT ["sh", "/demo/demo.sh"]
