# Pinned Python image for the disposable sandbox supervisor.
#
# Build on the host, then pass the resulting immutable image ID (digest) to
# the supervisor (`sha256:<id>`), never the mutable build tag:
#   docker build -f packaging/python-sandbox.Dockerfile -t maksut-python-sandbox:v1 .
#   docker image inspect --format '{{.Id}}' maksut-python-sandbox:v1
# The base image is pinned by digest so a tag move cannot change the runtime;
# update the digest and pinned package versions in one deliberate change.
FROM python:3.12-slim-bookworm@sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64
LABEL keep=true
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 HOME=/tmp MPLCONFIGDIR=/tmp/matplotlib MPLBACKEND=Agg
RUN apt-get update \
    && apt-get install -y --no-install-recommends fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*
RUN pip install --no-cache-dir --disable-pip-version-check \
    numpy==2.1.3 \
    pandas==2.2.3 \
    sympy==1.13.1 \
    scipy==1.14.1 \
    matplotlib==3.9.2 \
    pillow==11.0.0 \
    qrcode==8.0 \
    openpyxl==3.1.5 \
    reportlab==4.2.5 \
    pypdf==5.1.0 \
    beautifulsoup4==4.12.3 \
    lxml==5.3.0 \
    pyyaml==6.0.2 \
    tabulate==0.9.0 \
    requests==2.32.3
COPY packaging/python-sandbox-runner.py /opt/maksut/runner.py
RUN chmod 0444 /opt/maksut/runner.py
USER 65534:65534
