# Linux image for local CI. Mirrors the ubuntu-latest job in .github/workflows/ci.yml:
# Python 3.13 + pytest, stable Rust.
FROM python:3.13-bookworm
RUN python -m pip install --no-cache-dir pytest \
 && curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
ENV PATH=/root/.cargo/bin:$PATH \
    CARGO_INCREMENTAL=0 \
    CARGO_TERM_COLOR=always \
    CARGO_TARGET_DIR=/cache/target
WORKDIR /src
