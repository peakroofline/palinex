FROM python:3.12-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends docker.io ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY server.py /app/server.py

ENV SANDBOX_HOST=0.0.0.0 \
    SANDBOX_PORT=8787

EXPOSE 8787

CMD ["python", "/app/server.py"]
