# Ambiente Linux para rodar scripts/check.sh do Octryx (scripts/linux/check.sh).
FROM rust:1.100-bookworm
RUN apt-get update \
    && apt-get install -y --no-install-recommends git python3 procps zsh \
    && rm -rf /var/lib/apt/lists/*
RUN rustup component add rustfmt clippy
# Usuário comum: vários testes conferem permissões (0600/0700) que o root ignora.
RUN useradd -m -u 1000 octryx
USER octryx
RUN git config --global user.name "Octryx Linux" \
    && git config --global user.email "linux@example.com" \
    && git config --global init.defaultBranch main
USER root
RUN mkdir -p /octryx/target /octryx/src /octryx/cargo && chown -R octryx /octryx
USER octryx
WORKDIR /octryx/src
