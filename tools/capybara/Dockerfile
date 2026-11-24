FROM ubuntu:24.04 AS build

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential ca-certificates curl pkg-config libasound2-dev libudev-dev \
    libwayland-dev libx11-dev libxkbcommon-dev \
    && rm -rf /var/lib/apt/lists/*
ENV PATH="/root/.cargo/bin:${PATH}"
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --default-toolchain none \
    && rustup toolchain install nightly --profile minimal

WORKDIR /opt/oscili
COPY Cargo.toml Cargo.lock rust-toolchain.toml build.rs oscili.toml ./
COPY .cargo/config.toml .cargo/config.toml
COPY src/ src/
COPY assets/animations/anime-dancer.json assets/animations/anime-dancer.json
RUN RUSTFLAGS="-Z threads=22" cargo +nightly build --locked --jobs 5 \
    --features "bevy/dynamic_linking bevy/debug" \
    && mkdir -p /bundle/lib \
    && cp target/debug/oscili-bevy /bundle/ \
    && cp -L "$(find target/debug -name libbevy_dylib.so -print -quit)" /bundle/lib/ \
    && cp "$(rustc +nightly --print target-libdir)"/libstd-*.so /bundle/lib/

FROM ghcr.io/astral-sh/uv:0.13.6 AS uv
FROM ubuntu:24.04 AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential ca-certificates ffmpeg git python3-dev libasound2t64 libudev1 \
    libwayland-client0 libx11-6 libxkbcommon0 libgomp1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=uv /uv /uvx /usr/local/bin/

FROM runtime
COPY --from=build /bundle/ /opt/oscili/
WORKDIR /opt/oscili
COPY tools/inference_device.py tools/mark_song_segments.py tools/predict_stem_velocity.py tools/run_inference.py tools/track_beats.py tools/
COPY tools/tsumugi/ tools/tsumugi/
RUN ln -s /state/tsumugi-venv tools/tsumugi/.venv \
    && ln -s /state/tsumugi-checkpoints tools/tsumugi/checkpoints \
    && ln -s /state/separator /tmp/audio-separator-models
COPY tools/capybara/process_song.py tools/capybara/process_song.py
COPY tools/capybara/analysis-requirements.txt tools/capybara/analysis-requirements.txt
ENV LD_LIBRARY_PATH="/opt/oscili/lib:/usr/local/nvidia/lib:/usr/local/nvidia/lib64" \
    PYTHONUNBUFFERED=1
ENTRYPOINT ["python3", "/opt/oscili/tools/capybara/process_song.py"]
