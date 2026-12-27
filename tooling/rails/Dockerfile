FROM ruby:3.4.13-slim

ARG RAILS_VERSION=8.1.4.1

RUN apt-get update \
    && apt-get install --yes --no-install-recommends build-essential git libpq-dev \
    && rm -rf /var/lib/apt/lists/* \
    && gem install rails --version "${RAILS_VERSION}" --no-document

WORKDIR /workspace

ENTRYPOINT ["rails"]
