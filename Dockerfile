# Oscar Agent in a container: one static binary (musl), a non-root user,
# and a volume for Oscar's home. See docs/docker.md.
#
#   docker build -t oscar-agent .
#   docker run -it --rm -v oscar-home:/home/oscar/.oscar -v "$PWD":/work oscar-agent
#
# compose.yaml runs the chat gateways (and, with `--profile api`, the API)
# from this image: non-root, read-only root filesystem, keys in oscar.env.
#
# The build stage compiles on Alpine, whose Rust target is musl and links
# statically; SQLite and ring build with Alpine's C compiler.

FROM rust:1-alpine AS build
RUN apk add --no-cache build-base perl
WORKDIR /src
COPY . .
# rust-toolchain.toml picks the toolchain (installed here if needed).
RUN cargo build --release --locked -p oscar-cli \
    && strip target/release/oscar \
    && ./target/release/oscar --version

FROM alpine:3
# What the agent's tools need at hand: a shell, git, certificates, and the
# common command-line tools. Add your project's own toolchain on top.
RUN apk add --no-cache bash ca-certificates coreutils curl git grep sed tzdata \
    && addgroup -S -g 10001 oscar \
    && adduser -S -D -u 10001 -G oscar -h /home/oscar -s /bin/bash oscar \
    && mkdir -p /home/oscar/.oscar /work \
    && chown -R oscar:oscar /home/oscar /work
COPY --from=build /src/target/release/oscar /usr/local/bin/oscar
COPY LICENSE THIRD_PARTY_NOTICES.md /usr/share/doc/oscar/

USER oscar
ENV HOME=/home/oscar \
    OSCAR_HOME=/home/oscar/.oscar \
    OSCAR_WORKSPACE=/work
# Keys, sessions, memory, skills and settings live here: keep it.
VOLUME ["/home/oscar/.oscar"]
WORKDIR /work

ENTRYPOINT ["oscar"]
# The interactive chat by default; `gateway serve` for the chat gateways.
CMD ["chat"]
