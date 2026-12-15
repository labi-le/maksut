# Pinned Python image for the disposable sandbox supervisor.
#
# Build on the host:
#   docker build -f packaging/python-sandbox.Dockerfile -t maksut-python-sandbox:v1 .
# Pin the base image digest before production rollout and pass that exact ref
# to `python_sandbox_supervisor.py --image`.
FROM python:3.12-slim-bookworm
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
RUN pip install --no-cache-dir --disable-pip-version-check \
    numpy==2.1.3 \
    pandas==2.2.3 \
    sympy==1.13.1
USER 65534:65534
