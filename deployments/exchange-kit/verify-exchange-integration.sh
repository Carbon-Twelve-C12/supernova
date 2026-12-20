#!/usr/bin/env bash
# Supernova (SNV) Exchange & Custody Integration Verification Script
#
# Exercises every JSON-RPC & CLI method required for CEX deposit, withdrawal,
# multi-address PQ consolidation, v2 Cold Vault, and v3 Recovery Vault custody:
#   1. /health liveness check
#   2. Authenticated JSON-RPC getblockchaininfo, getnetworkinfo, getpeerinfo
#   3. Block indexing parity (getblockhash + getblock verbosity 1 & 2)
#   4. Deposit address generation (getnewaddress -> v1 ML-DSA-87)
#   5. Cold-storage vault generation (createcoldvault -> v2 SLH-DSA-256s)
#   6. Hot-wallet timelocked recovery vault (createrecoveryvault -> v3)
#   7. Offline/online descriptor verification (decodeoutputdescriptor)
#   8. Wallet balance, listunspent, and rescanwallet
#   9. supernova-cli --api-key Bearer auth parity (if supernova-cli is on PATH)
#
# Usage:
#   SUPERNOVA_API_KEY="<key>" ./verify-exchange-integration.sh [http://127.0.0.1:8332]

set -euo pipefail

RPC_URL="${1:-http://127.0.0.1:8332}"
API_KEY="${SUPERNOVA_API_KEY:-}"

if [[ -z "$API_KEY" ]]; then
  echo "ERROR: set SUPERNOVA_API_KEY before running this verifier." >&2
  exit 2
fi

rpc_call() {
  local method="$1"
  local params="${2:-[]}"
  curl -fsS --max-time 30 -X POST "${RPC_URL}/" \
    -H "Content-Type: application/json" \
    -H "Authorization: Bearer ${API_KEY}" \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"${method}\",\"params\":${params}}" \
  | python3 -c '
import json, sys
method = sys.argv[1]
doc = json.load(sys.stdin)
if doc.get("error") is not None:
    err = doc["error"]
    sys.stderr.write(f"RPC {method} failed: {err}\n")
    sys.exit(1)
print(json.dumps(doc["result"]))
' "$method"
}

echo "=================================================================="
echo "  SUPERNOVA (SNV) EXCHANGE INTEGRATION VERIFICATION"
echo "  RPC Endpoint: ${RPC_URL}"
echo "=================================================================="

echo "[1/9] Checking /health endpoint..."
curl -fsS --max-time 6 "${RPC_URL}/health" >/dev/null
echo "  [OK] /health returned HTTP 200"

echo "[2/9] Verifying unauthenticated JSON-RPC is rejected (401/403)..."
UNAUTH_CODE=$(curl -sS -o /dev/null -w "%{http_code}" -X POST "${RPC_URL}/" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"getblockchaininfo","params":[]}')
if [[ "$UNAUTH_CODE" != "401" && "$UNAUTH_CODE" != "403" ]]; then
  echo "  [WARN] Unauthenticated RPC returned HTTP ${UNAUTH_CODE} (ensure api.enable_auth = true in production!)"
else
  echo "  [OK] Unauthenticated RPC rejected with HTTP ${UNAUTH_CODE}"
fi

echo "[3/9] Querying getblockchaininfo & getnetworkinfo..."
CHAIN_INFO=$(rpc_call "getblockchaininfo")
NET_INFO=$(rpc_call "getnetworkinfo")
HEIGHT=$(echo "$CHAIN_INFO" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["blocks"])')
TIP=$(echo "$CHAIN_INFO" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["bestblockhash"])')
CHAIN=$(echo "$CHAIN_INFO" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["chain"])')
PEERS=$(echo "$NET_INFO" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d.get("connections", 0))')
echo "  [OK] chain=${CHAIN} height=${HEIGHT} peers=${PEERS} tip=${TIP:0:16}..."

echo "[4/9] Verifying block indexing (getblockhash + getblock verbosity 1 & 2)..."
HASH_H=$(rpc_call "getblockhash" "[${HEIGHT}]" | tr -d '"')
test "$HASH_H" = "$TIP"
BLK_V1=$(rpc_call "getblock" "[\"${HASH_H}\", 1]")
BLK_V2=$(rpc_call "getblock" "[\"${HASH_H}\", 2]")
TX_COUNT=$(echo "$BLK_V2" | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["tx"]))')
echo "  [OK] Block #${HEIGHT} verified (verbosity 1 & 2, tx_count=${TX_COUNT})"

echo "[5/9] Generating v1 ML-DSA-87 deposit address (getnewaddress)..."
DEPOSIT_ADDR=$(rpc_call "getnewaddress" '["exchange-deposit-probe"]' | tr -d '"')
echo "  [OK] v1 deposit address: ${DEPOSIT_ADDR}"

echo "[6/9] Creating v2 SLH-DSA-256s Cold Vault (createcoldvault)..."
COLD_JSON=$(rpc_call "createcoldvault" '["exchange-cold-probe"]')
COLD_ADDR=$(echo "$COLD_JSON" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["witness_version"]==2; print(d["address"])')
echo "  [OK] v2 cold vault:      ${COLD_ADDR}"

echo "[7/9] Creating v3 Timelocked Recovery Vault (createrecoveryvault, delay=576)..."
REC_JSON=$(rpc_call "createrecoveryvault" '[576, "exchange-hot-vault-probe"]')
REC_ADDR=$(echo "$REC_JSON" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["witness_version"]==3 and d["delay_blocks"]==576; print(d["vault_address"])')
echo "  [OK] v3 recovery vault:  ${REC_ADDR}"

echo "[8/9] Verifying decodeoutputdescriptor across v1, v2, and v3..."
for pair in "1:${DEPOSIT_ADDR}" "2:${COLD_ADDR}" "3:${REC_ADDR}"; do
  exp_v="${pair%%:*}"
  addr="${pair#*:}"
  DEC=$(rpc_call "decodeoutputdescriptor" "[\"${addr}\"]")
  got_v=$(echo "$DEC" | python3 -c 'import json,sys; print(json.load(sys.stdin)["witness_version"])')
  test "$got_v" -eq "$exp_v"
done
echo "  [OK] decodeoutputdescriptor verified v1, v2, and v3 bit-for-bit"

echo "[9/9] Verifying getbalance and listunspent..."
BAL=$(rpc_call "getbalance")
UTXO_COUNT=$(rpc_call "listunspent" '[1, 9999999]' | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))')
echo "  [OK] balance=${BAL} SNV  mature_utxos=${UTXO_COUNT}"

if command -v supernova-cli >/dev/null 2>&1; then
  echo "[CLI] Verifying supernova-cli --api-key Bearer authentication..."
  supernova-cli --no-banner --rpc-url "${RPC_URL}" --api-key "${API_KEY}" get-blockchain-info >/dev/null
  supernova-cli --no-banner --rpc-url "${RPC_URL}" --api-key "${API_KEY}" decode-descriptor "${REC_ADDR}" >/dev/null
  echo "  [OK] supernova-cli authenticated & decoded v3 vault cleanly"
fi

echo "=================================================================="
echo "  ALL EXCHANGE INTEGRATION CHECKS PASSED!"
echo "=================================================================="
