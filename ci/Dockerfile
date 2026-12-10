# Linux image for local CI. Mirrors the ubuntu-latest job in .github/workflows/ci.yml:
# Python 3.13 + pytest + Django (pytest-django in a side dir, like CI), stable Rust.
FROM python:3.13-bookworm
RUN python -m pip install --no-cache-dir pytest django \
 && python -m pip install --no-cache-dir --no-deps --target /opt/pytest-django pytest-django \
 && curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
ENV PATH=/root/.cargo/bin:$PATH \
    KYTO_TEST_PYTEST_DJANGO_DIR=/opt/pytest-django \
    CARGO_INCREMENTAL=0 \
    CARGO_TERM_COLOR=always \
    CARGO_TARGET_DIR=/cache/target
WORKDIR /src
