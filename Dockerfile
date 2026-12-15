# Build: a static-enough release binary of the API gateway.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY src ./src
COPY assets ./assets
RUN cargo build --release --locked

# Run: glibc, CA certificates and nothing else, as an unprivileged user.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/kmerhosting-api /usr/local/bin/kmerhosting-api
ENV NODE_ENV=production
ENV HOST=0.0.0.0
EXPOSE 8787
USER nonroot
CMD ["/usr/local/bin/kmerhosting-api"]
