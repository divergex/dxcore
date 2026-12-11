# act's runner image plus the stable Rust toolchain that GitHub's ubuntu-latest
# runners preinstall. Used by scripts/act.sh.
FROM catthehacker/ubuntu:act-latest

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH

RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
