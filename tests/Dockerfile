# Image for everything around the service under test: the fixture web server,
# the contract test suite and the load benchmark. Never shipped.
FROM python:slim

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1

RUN pip install --no-cache-dir pytest httpx pypdf cryptography

WORKDIR /suite
COPY . .
