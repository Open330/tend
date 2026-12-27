# A newcomer's computer: Ubuntu, tmux, a signed-in Claude Code, a small
# project, and no Tend. Nothing in it belongs to a real person or account.
FROM ubuntu:24.04
ARG CLAUDE_VERSION=2.1.358
RUN apt-get update -qq && apt-get install -y -qq curl ca-certificates git tmux python3 make nodejs npm >/dev/null \
 && npm install -g --silent @anthropic-ai/claude-code@$CLAUDE_VERSION && claude --version
RUN useradd -m -s /bin/bash dev
COPY model.py setup.sh capture-dialogs.sh /opt/
RUN chmod 755 /opt/*
USER dev
WORKDIR /home/dev
ENV LANG=C.UTF-8 USER=dev DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    ANTHROPIC_BASE_URL=http://127.0.0.1:8399 ANTHROPIC_API_KEY=sk-ant-local-stand-in-0000000000000000
RUN mkdir shop && cd shop && git init -q && git config user.email dev@example.com && git config user.name dev \
 && printf 'migrate-test:\n\t@echo applied 1 migration\n' > Makefile && git add . && git commit -qm init
