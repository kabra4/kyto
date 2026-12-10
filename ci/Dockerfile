# Linux image for local CI. Mirrors the ubuntu-latest job in .github/workflows/ci.yml:
# Python 3.13 + pytest + Django + vcrpy (pytest-django, pytest-recording, pytest-vcr and the HTTP /
# time mocking plugins in side dirs, like CI), stable Rust.
FROM python:3.13-bookworm
RUN python -m pip install --no-cache-dir pytest django vcrpy \
 && python -m pip install --no-cache-dir --no-deps --target /opt/pytest-django pytest-django \
 && python -m pip install --no-cache-dir --no-deps --target /opt/vcr-plugins/pytest-recording pytest-recording \
 && python -m pip install --no-cache-dir --no-deps --target /opt/vcr-plugins/pytest-vcr pytest-vcr \
 && python -m pip install --no-cache-dir --target /opt/mock-plugins/libs responses requests-mock respx httpx time-machine freezegun \
 && for p in pytest-responses pytest-freezer pytest-freezegun; do \
      python -m pip install --no-cache-dir --no-deps --target "/opt/mock-plugins/$p" "$p"; done \
 && curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
ENV PATH=/root/.cargo/bin:$PATH \
    KYTO_TEST_PYTEST_DJANGO_DIR=/opt/pytest-django \
    KYTO_TEST_VCR_PLUGINS_DIR=/opt/vcr-plugins \
    KYTO_TEST_MOCK_PLUGINS_DIR=/opt/mock-plugins \
    CARGO_INCREMENTAL=0 \
    CARGO_TERM_COLOR=always \
    CARGO_TARGET_DIR=/cache/target
WORKDIR /src
