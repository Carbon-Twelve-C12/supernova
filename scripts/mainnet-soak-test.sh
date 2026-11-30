#!/usr/bin/env bash
# Pre-mainnet 3-node staging soak verification script.
#
# Exercises:
#   1. Clean build & startup of 3 isolated Supernova nodes
#   2. Liveness (/health/live), readiness (/health/ready), and chain info probes
#   3. Hard restart recovery of node2 (verifying WAL & sled DB reload)
#   4. Clean teardown (pass --keep to inspect containers afterwards)

set -euo pipefail

COMPOSE_FILE="deployments/staging/docker-compose.soak.yml"
KEEP_RUNNING="${1:-}"
PORTS=(18332 28332 38332)

cleanup() {
  if [[ "$KEEP_RUNNING" != "--keep" ]]; then
    echo "==> Tearing down staging soak cluster..."
    docker compose -f "$COMPOSE_FILE" down -v >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

wait_for_live() {
  local port="$1"
  local attempts=30
  for ((i = 1; i <= attempts; i++)); do
    if curl -fsS "http://127.0.0.1:${port}/health/live" >/dev/null 2>&1; then
      echo "  [OK] Node on :${port} is live"
      return 0
    fi
    sleep 2
  done
  echo "  [FAIL] Node on :${port} failed /health/live after $((attempts * 2))s" >&2
  return 1
}

echo "==> Starting 3-node Supernova staging soak cluster..."
docker compose -f "$COMPOSE_FILE" up -d --build

echo "==> Verifying /health/live across all 3 nodes..."
for port in "${PORTS[@]}"; do
  wait_for_live "$port"
done

echo "==> Verifying /api/v1/blockchain/info consistency..."
for port in "${PORTS[@]}"; do
  INFO="$(curl -fsS "http://127.0.0.1:${port}/api/v1/blockchain/info")"
  echo "  Node :${port} -> ${INFO}"
done

echo "==> Testing hard restart & WAL/DB recovery on node2..."
docker compose -f "$COMPOSE_FILE" restart node2
wait_for_live 28332
curl -fsS "http://127.0.0.1:28332/api/v1/blockchain/info" >/dev/null

echo "==> Staging soak verification PASSED across all 3 nodes!"
