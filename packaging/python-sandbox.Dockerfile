# Pinned Python image for the disposable sandbox supervisor.
#
# Build on the host, then pass the resulting immutable image ID (digest) to
# the supervisor (`sha256:<id>`), never the mutable build tag:
#   docker build -f packaging/python-sandbox.Dockerfile -t maksut-python-sandbox:v1 .
#   docker image inspect --format '{{.Id}}' maksut-python-sandbox:v1
# The base image is pinned by digest so a tag move cannot change the runtime;
# update the digest and pinned package versions in one deliberate change.
FROM python:3.12-slim-bookworm@sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
RUN pip install --no-cache-dir --disable-pip-version-check \
    numpy==2.1.3 \
    pandas==2.2.3 \
    sympy==1.13.1
USER 65534:65534
