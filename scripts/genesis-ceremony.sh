#!/usr/bin/env bash
# Supernova Fair-Launch Mainnet Genesis Ceremony Helper
#
# Cryptographically anchors Mainnet Block 0 to a live/future Bitcoin mainnet
# block hash (proving zero pre-mining occurred prior to the announced launch time).
#
# Usage:
#   # Dry-run / staging ceremony with explicit Bitcoin anchor:
#   ./scripts/genesis-ceremony.sh \
#     --btc-height 940000 \
#     --btc-hash 0000000000000000000... \
#     --timestamp 1797000000
#
#   # Launch-day mode: fetch the latest Bitcoin mainnet block tip live from mempool.space:
#   ./scripts/genesis-ceremony.sh --fetch-btc-anchor
#
# Optional flags:
#   --bits 0x1d0fffff          Override initial mainnet genesis difficulty bits
#   --activation-delay-hours N Hours between Block 0 lock and Block 1 activation (default: 72)
#   --headline "..."           Append an optional same-day public news headline
#   --skip-specs          Skip local everystate check (e.g. on Linux build hosts)
#   --docker              Run cargo inside cached supernova-dev:rust1.90 Docker image

set -euo pipefail

BTC_HEIGHT=""
BTC_HASH=""
TIMESTAMP=""
BITS="0x1d0fffff"
ACTIVATION_DELAY_HOURS="72"
HEADLINE=""
FETCH_BTC=0
SKIP_SPECS=0
USE_DOCKER=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --btc-height)
      BTC_HEIGHT="${2:?Missing value for --btc-height}"
      shift 2
      ;;
    --btc-hash)
      BTC_HASH="${2:?Missing value for --btc-hash}"
      shift 2
      ;;
    --timestamp)
      TIMESTAMP="${2:?Missing value for --timestamp}"
      shift 2
      ;;
    --bits)
      BITS="${2:?Missing value for --bits}"
      shift 2
      ;;
    --activation-delay-hours)
      ACTIVATION_DELAY_HOURS="${2:?Missing value for --activation-delay-hours}"
      shift 2
      ;;
    --headline)
      HEADLINE="${2:?Missing value for --headline}"
      shift 2
      ;;
    --fetch-btc-anchor)
      FETCH_BTC=1
      shift
      ;;
    --skip-specs)
      SKIP_SPECS=1
      shift
      ;;
    --docker)
      USE_DOCKER=1
      shift
      ;;
    -h|--help)
      sed -n '2,22p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if [[ "$FETCH_BTC" -eq 1 ]]; then
  echo "Fetching deterministic Bitcoin mainnet tip anchor from 2 independent HTTPS sources..."
  CURL_OPTS=(--fail --silent --show-error --proto "=https" --tlsv1.2 --connect-timeout 10 --max-time 20)
  BTC_HEIGHT="$(curl "${CURL_OPTS[@]}" "https://mempool.space/api/blocks/tip/height")"
  if ! [[ "$BTC_HEIGHT" =~ ^[0-9]+$ ]]; then
    echo "Error: Invalid tip height from mempool.space: '$BTC_HEIGHT'" >&2
    exit 2
  fi
  HASH_MEMPOOL="$(curl "${CURL_OPTS[@]}" "https://mempool.space/api/block-height/${BTC_HEIGHT}")"
  HASH_BLOCKSTREAM="$(curl "${CURL_OPTS[@]}" "https://blockstream.info/api/block-height/${BTC_HEIGHT}")"
  if [[ "$HASH_MEMPOOL" != "$HASH_BLOCKSTREAM" ]]; then
    echo "Error: Bitcoin anchor mismatch at height ${BTC_HEIGHT}!" >&2
    echo "  mempool.space    : ${HASH_MEMPOOL}" >&2
    echo "  blockstream.info : ${HASH_BLOCKSTREAM}" >&2
    exit 1
  fi
  BTC_HASH="$HASH_MEMPOOL"
  echo "✓ Verified BTC#${BTC_HEIGHT} (${BTC_HASH}) matches across mempool.space and blockstream.info."
fi

if [[ -z "$BTC_HEIGHT" || -z "$BTC_HASH" ]]; then
  echo "Error: Provide --btc-height and --btc-hash, or pass --fetch-btc-anchor." >&2
  exit 2
fi

if ! [[ "$BTC_HEIGHT" =~ ^[0-9]+$ ]]; then
  echo "Error: --btc-height must be a non-negative integer (got '$BTC_HEIGHT')." >&2
  exit 2
fi

if ! [[ "$BTC_HASH" =~ ^[0-9a-fA-F]{64}$ ]]; then
  echo "Error: --btc-hash must be a 64-character hex Bitcoin block hash." >&2
  exit 2
fi

if [[ -z "$TIMESTAMP" ]]; then
  TIMESTAMP="$(date -u +%s)"
fi

DATE_UTC="$(date -u -r "$TIMESTAMP" +"%Y-%m-%dT%H:%M:%SZ" 2>/dev/null || date -u -d "@$TIMESTAMP" +"%Y-%m-%dT%H:%M:%SZ")"

MESSAGE="Supernova Mainnet Fair Launch | BTC#${BTC_HEIGHT} ${BTC_HASH} | ${DATE_UTC} | 0% Premine"
if [[ -n "$HEADLINE" ]]; then
  MESSAGE="${MESSAGE} | ${HEADLINE}"
fi

echo "=================================================================="
echo "  SUPERNOVA MAINNET FAIR-LAUNCH GENESIS CEREMONY"
echo "=================================================================="
echo "  UTC Timestamp    : ${TIMESTAMP} (${DATE_UTC})"
echo "  Bitcoin Anchor   : Block #${BTC_HEIGHT}"
echo "  Bitcoin Hash     : ${BTC_HASH}"
echo "  Difficulty Bits  : ${BITS}"
echo "  Coinbase Message : ${MESSAGE}"
echo "=================================================================="
echo

if [[ "$SKIP_SPECS" -eq 0 && -x "./scripts/verify-specs.sh" ]]; then
  if command -v everystate >/dev/null 2>&1; then
    echo "[1/2] Running the everystate TLA+ formal verification suite..."
    ./scripts/verify-specs.sh >/dev/null
    echo "✓ All formal proofs passed."
    echo
  else
    echo "[1/2] Note: everystate CLI not installed on this host; skipping local TLA+ check (run ./scripts/verify-specs.sh on workstation/CI)."
    echo
  fi
fi

echo "[2/2] Mining deterministic mainnet genesis block..."
if [[ "$USE_DOCKER" -eq 1 ]]; then
  docker run --rm \
    -v "$(pwd):/workspace" \
    -v supernova_cargo_registry:/usr/local/cargo/registry \
    -v supernova_cargo_git:/usr/local/cargo/git \
    -v supernova_cargo_target:/workspace/target \
    -w /workspace \
    supernova-dev:rust1.90 \
    cargo run --release --package supernova-node --bin mine_genesis -- \
      --network mainnet \
      --timestamp "$TIMESTAMP" \
      --activation-delay-hours "$ACTIVATION_DELAY_HOURS" \
      --bits "$BITS" \
      --message "$MESSAGE"
else
  cargo run --release --package supernova-node --bin mine_genesis -- \
    --network mainnet \
    --timestamp "$TIMESTAMP" \
    --activation-delay-hours "$ACTIVATION_DELAY_HOURS" \
    --bits "$BITS" \
    --message "$MESSAGE"
fi

echo
echo "Next steps after locking constants into node/src/blockchain/genesis.rs:"
echo "  1. Commit the locked constants and tag release v1.0.0"
echo "  2. Build reproducible release binaries and publish SHA-256SUMS (docs/REPRODUCIBLE_BUILDS.md)"
echo "  3. Start mainnet seed nodes and announce genesis hash publicly"
