#!/usr/bin/env bash
# Verify all Supernova TLA+ formal specifications, broken-mutation proofs,
# and conformance traces using everystate (https://github.com/mattzcarey/everystate).
#
# Usage:
#   ./scripts/verify-specs.sh          # Human-readable summary
#   ./scripts/verify-specs.sh --json   # Machine-readable JSON output for CI & AI agents

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
SPECS_DIR="$ROOT_DIR/specs"
TRACES_DIR="$SPECS_DIR/traces"

JSON_MODE=0
if [[ "${1:-}" == "--json" ]]; then
  JSON_MODE=1
fi

if ! command -v everystate >/dev/null 2>&1; then
  if [[ "$JSON_MODE" -eq 1 ]]; then
    echo '{"status":"error","message":"everystate CLI not found; install with: npm install -g everystate"}'
  else
    echo "ERROR: everystate CLI not found." >&2
    echo "Install with: npm install -g everystate  (or: cargo install everystate)" >&2
  fi
  exit 1
fi

SPECS=(
  "OracleSlashing"
  "KeyRotation"
  "LightningChannel"
  "AtomicSwapHTLC"
  "WalletKeystoreUtxo"
  "MinerLifecycle"
  "GreenOracleRegistry"
  "NodeShutdownAndMEV"
  "NodeLifecyclePeerIdentity"
  "NodeStorageIntegrity"
  "ConsensusForkChoice"
  "MostWorkReorg"
  "MonetarySupplyConservation"
  "RecoveryVault"
  "WalletReservationJournal"
)

# Mutation configs that MUST fail (exit 12 = invariant violation, 13 = liveness violation)
MUTATIONS=(
  "OracleSlashing:OracleSlashingBroken.cfg:12"
  "KeyRotation:KeyRotationBroken.cfg:12"
  "LightningChannel:LightningChannelBroken.cfg:12"
  "AtomicSwapHTLC:AtomicSwapHTLCBroken.cfg:12"
  "AtomicSwapHTLC:AtomicSwapHTLCForgedHeight.cfg:12"
  "AtomicSwapHTLC:AtomicSwapHTLCBadPreimage.cfg:12"
  "WalletKeystoreUtxo:WalletKeystoreUtxoBroken.cfg:12"
  "MinerLifecycle:MinerLifecycleBroken.cfg:12"
  "MinerLifecycle:MinerLifecyclePauseDeadlock.cfg:13"
  "GreenOracleRegistry:GreenOracleRegistryBroken.cfg:12"
  "NodeShutdownAndMEV:NodeShutdownAndMEVBroken.cfg:12"
  "NodeLifecyclePeerIdentity:NodeLifecyclePeerIdentityBroken.cfg:12"
  "NodeStorageIntegrity:NodeStorageIntegrityBroken.cfg:12"
  "ConsensusForkChoice:ConsensusForkChoiceBroken.cfg:12"
  "MostWorkReorg:MostWorkReorgBroken.cfg:12"
  "MostWorkReorg:MostWorkReorgNoReturn.cfg:12"
  "MostWorkReorg:MostWorkReorgNoCheck.cfg:12"
  "MostWorkReorg:MostWorkReorgMixed.cfg:12"
  "MonetarySupplyConservation:MonetarySupplyConservationBroken.cfg:12"
  "MonetarySupplyConservation:MonetarySupplyConservationUncapped.cfg:12"
  "MonetarySupplyConservation:MonetarySupplyConservationImmature.cfg:12"
  "MonetarySupplyConservation:MonetarySupplyConservationDoubleSpend.cfg:12"
  "MonetarySupplyConservation:MonetarySupplyConservationInflated.cfg:12"
  "RecoveryVault:RecoveryVaultBroken.cfg:12"
  "RecoveryVault:RecoveryVaultForgedHeight.cfg:12"
  "RecoveryVault:RecoveryVaultKeySwap.cfg:12"
  "WalletReservationJournal:WalletReservationJournalBroken.cfg:12"
  "WalletReservationJournal:WalletReservationJournalFailedWrite.cfg:12"
  "WalletReservationJournal:WalletReservationJournalUnconfirm.cfg:12"
)

FAILURES=0
RESULTS_JSON="[]"

append_result() {
  local entry="$1"
  RESULTS_JSON="$(jq -c --argjson e "$entry" '. + [$e]' <<<"$RESULTS_JSON")"
}

# 1. Verify all clean specifications pass (exit 0)
for spec in "${SPECS[@]}"; do
  tla="$SPECS_DIR/${spec}.tla"
  out="$(everystate -json "$tla" 2>&1)"
  code=$?
  distinct="$(jq -r '.distinct // 0' <<<"$out" 2>/dev/null || echo 0)"
  depth="$(jq -r '.depth // 0' <<<"$out" 2>/dev/null || echo 0)"
  if [[ "$code" -eq 0 ]]; then
    [[ "$JSON_MODE" -eq 0 ]] && echo "PASS  [model]    ${spec}.tla (${distinct} distinct states, depth ${depth})"
    append_result "$(jq -nc --arg k "model" --arg s "$spec" --argjson ok true --argjson d "$distinct" --argjson dp "$depth" '{kind:$k,spec:$s,ok:$ok,distinct:$d,depth:$dp}')"
  else
    FAILURES=$((FAILURES + 1))
    [[ "$JSON_MODE" -eq 0 ]] && echo "FAIL  [model]    ${spec}.tla (exit=${code}): ${out}"
    append_result "$(jq -nc --arg k "model" --arg s "$spec" --argjson ok false --argjson c "$code" '{kind:$k,spec:$s,ok:$ok,exit:$c}')"
  fi
done

# 2. Verify every broken mutation fails with the expected exit code (proving non-vacuous specs)
for entry in "${MUTATIONS[@]}"; do
  IFS=':' read -r spec cfg expected_code <<<"$entry"
  tla="$SPECS_DIR/${spec}.tla"
  cfg_path="$SPECS_DIR/${cfg}"
  out="$(everystate -json -config "$cfg_path" "$tla" 2>&1)"
  code=$?
  violated="$(jq -r '.name // "unknown"' <<<"$out" 2>/dev/null || echo unknown)"
  if [[ "$code" -eq "$expected_code" ]]; then
    [[ "$JSON_MODE" -eq 0 ]] && echo "PASS  [mutation] ${cfg} caught ${violated} (exit=${code})"
    append_result "$(jq -nc --arg k "mutation" --arg s "$spec" --arg cfg "$cfg" --arg v "$violated" --argjson ok true --argjson c "$code" '{kind:$k,spec:$s,config:$cfg,violated:$v,ok:$ok,exit:$c}')"
  else
    FAILURES=$((FAILURES + 1))
    [[ "$JSON_MODE" -eq 0 ]] && echo "FAIL  [mutation] ${cfg} expected exit=${expected_code}, got exit=${code}: ${out}"
    append_result "$(jq -nc --arg k "mutation" --arg s "$spec" --arg cfg "$cfg" --argjson ok false --argjson c "$code" --argjson exp "$expected_code" '{kind:$k,spec:$s,config:$cfg,ok:$ok,exit:$c,expected:$exp}')"
  fi
done

# 3. Verify that all traces conform to their TLA+ specifications (AGENTS.md says which ones a
#    Rust test compares with the code)
if [[ -d "$TRACES_DIR" ]]; then
  shopt -s nullglob
  for trace in "$TRACES_DIR"/*.jsonl; do
    base="$(basename "$trace" .jsonl)"
    # Trace filenames follow <SpecName>.<scenario>.jsonl
    spec="${base%%.*}"
    tla="$SPECS_DIR/${spec}.tla"
    if [[ ! -f "$tla" ]]; then
      continue
    fi
    out="$(everystate conform -json -trace "$trace" "$tla" 2>&1)"
    code=$?
    if [[ "$code" -eq 0 ]]; then
      [[ "$JSON_MODE" -eq 0 ]] && echo "PASS  [conform]  ${base}.jsonl conforms to ${spec}.tla"
      append_result "$(jq -nc --arg k "conform" --arg s "$spec" --arg t "${base}.jsonl" --argjson ok true '{kind:$k,spec:$s,trace:$t,ok:$ok}')"
    else
      FAILURES=$((FAILURES + 1))
      [[ "$JSON_MODE" -eq 0 ]] && echo "FAIL  [conform]  ${base}.jsonl failed ${spec}.tla (exit=${code}): ${out}"
      append_result "$(jq -nc --arg k "conform" --arg s "$spec" --arg t "${base}.jsonl" --argjson ok false --argjson c "$code" '{kind:$k,spec:$s,trace:$t,ok:$ok,exit:$c}')"
    fi
  done
  shopt -u nullglob
fi

if [[ "$JSON_MODE" -eq 1 ]]; then
  status="ok"
  [[ "$FAILURES" -gt 0 ]] && status="failed"
  jq -nc --arg st "$status" --argjson f "$FAILURES" --argjson r "$RESULTS_JSON" \
    '{status:$st,failures:$f,checks:$r}'
else
  echo ""
  if [[ "$FAILURES" -eq 0 ]]; then
    echo "All everystate formal verification checks passed!"
  else
    echo "Formal verification finished with ${FAILURES} failure(s)." >&2
  fi
fi

exit "$FAILURES"
