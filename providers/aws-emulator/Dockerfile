# AWS Emulator test image for the AWS providers (CLOACINA-T-1338,
# COLLIERY-I-0697 decision A7, note n-3).
#
# AWS publishes no image. This file follows "Getting started with Docker" of
# the AWS Emulator user guide: it installs the signed Linux package of one
# release on Amazon Linux 2023 minimal. Nothing is built from source.
#
# The pin is here and only here. To move it, change EMULATOR_VERSION and the
# two sha256 values (from the packages on downloads.aws.com, after
# `gpg --verify` of each `.sig` against the key with the fingerprint
# 98BC F336 A3BE 53B7 34E9 67C5 2E5B F49B D940 F624).
FROM public.ecr.aws/amazonlinux/amazonlinux:2023-minimal@sha256:def78a1e7b7c3dc3e6a840ec5b70c94dddcb97099117ae1ba34dc7a39b8ba61d

ARG EMULATOR_VERSION=1.0.1031
ARG SHA256_X86_64=a5fcaf1507749115f8cb29f3fa83d0a5f9ffedc1a449f910892159120b779ec8
ARG SHA256_AARCH64=9b3b8ff133a1f9cf6b99f284dbaf859cb098b79d93febd3b2d625077f1a62ba7
ARG TARGETARCH

RUN set -eu; \
    case "${TARGETARCH:-amd64}" in \
      amd64) arch=x86_64; sum="${SHA256_X86_64}" ;; \
      arm64) arch=aarch64; sum="${SHA256_AARCH64}" ;; \
      *) echo "unsupported architecture: ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    pkg="aws-emulator-${EMULATOR_VERSION}-1-${arch}.rpm"; \
    curl -fsSL --retry 5 --retry-all-errors --retry-connrefused -o "/tmp/${pkg}" \
        "https://downloads.aws.com/aws-emulator/packages/aws-emulator/LTS/${pkg}"; \
    echo "${sum}  /tmp/${pkg}" | sha256sum -c -; \
    rpm -i "/tmp/${pkg}"; \
    rm -f "/tmp/${pkg}"; \
    mkdir -p /home/emulator/.aws/emulator; \
    chmod -R 0777 /home/emulator

USER 1000
ENV HOME=/home/emulator \
    EMULATOR_BIND_ADDRESS=0.0.0.0 \
    EMULATOR_TELEMETRY=off
ENTRYPOINT ["aws-emulator"]
