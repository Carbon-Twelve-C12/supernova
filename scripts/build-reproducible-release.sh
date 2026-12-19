#!/usr/bin/env bash
# Deterministic, reproducible production release builder for Supernova.
#
# Matches `.github/workflows/release.yml` flags:
#   - Default features only (never `--all-features` / mock-oracle)
#   - Absolute workspace & HOME paths remapped to `/supernova` and `/builder`
#   - Symbols stripped (`-C strip=symbols`)
#   - Runs NIST FIPS 203/204/205 `quantum_validation` smoke check on the built binary
#   - Packages deterministic `.tar.gz`, `SHA256SUMS`, and `release-manifest.json`
#
# Usage:
#   ./scripts/build-reproducible-release.sh [--version v1.0.0-RC5] [--out dist/release]

set -euo pipefail

VERSION="v1.0.0-RC5"
OUT_DIR="dist/release"
RUN_VALIDATION=1

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="${2:?Missing value for --version}"
      shift 2
      ;;
    --out)
      OUT_DIR="${2:?Missing value for --out}"
      shift 2
      ;;
    --skip-validation)
      RUN_VALIDATION=0
      shift
      ;;
    -h|--help)
      sed -n '2,16p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

if ! command -v cargo >/dev/null 2>&1; then
  if [[ -f "$HOME/.cargo/env" ]]; then
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
  fi
fi

TARGET="$(rustc -vV | awk '/^host:/ {print $2}')"
RUSTC_VER="$(rustc --version)"
GIT_SHA="$(git rev-parse HEAD)"
GIT_SHORT="$(git rev-parse --short HEAD)"
SOURCE_DATE_EPOCH="$(git log -1 --pretty=%ct)"

export SOURCE_DATE_EPOCH
export TZ=UTC
export LC_ALL=C
export RUSTFLAGS="--remap-path-prefix=${REPO_ROOT}=/supernova --remap-path-prefix=${HOME}=/builder -C strip=symbols"

echo "=================================================================="
echo "  SUPERNOVA REPRODUCIBLE RELEASE BUILD"
echo "=================================================================="
echo "  Version           : ${VERSION}"
echo "  Target            : ${TARGET}"
echo "  Compiler          : ${RUSTC_VER}"
echo "  Git Commit        : ${GIT_SHA}"
echo "  SOURCE_DATE_EPOCH : ${SOURCE_DATE_EPOCH}"
echo "=================================================================="

# Build production binaries with default features ONLY (never --all-features)
cargo build --release --locked \
  -p supernova-node --bin supernova-node --bin mine_genesis \
  -p supernova-cli --bin supernova-cli \
  -p miner --bin supernova-miner \
  -p wallet --bin wallet \
  -p quantum_validation --bin quantum_validation

if [[ "$RUN_VALIDATION" -eq 1 ]]; then
  echo "==> Running NIST FIPS 203/204/205 quantum_validation binary..."
  ./target/release/quantum_validation
fi

STAGE_NAME="supernova-${VERSION}-${TARGET}"
STAGE_DIR="${OUT_DIR}/${STAGE_NAME}"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/specs"

BINS=(supernova-node supernova-cli supernova-miner mine_genesis wallet quantum_validation)
for bin in "${BINS[@]}"; do
  src="target/release/${bin}"
  if [[ ! -f "$src" ]]; then
    echo "ERROR: expected binary missing: ${src}" >&2
    exit 1
  fi
  cp "$src" "${STAGE_DIR}/${bin}"
done

for doc in LICENSE README.md CHANGELOG.md; do
  if [[ -f "$doc" ]]; then
    cp "$doc" "${STAGE_DIR}/"
  fi
done

for spec_file in specs/conformance_vectors.json specs/registry.json; do
  if [[ -f "$spec_file" ]]; then
    cp "$spec_file" "${STAGE_DIR}/specs/"
  fi
done

ARCHIVE="${STAGE_NAME}.tar.gz"
(
  cd "$OUT_DIR"
  if tar --version 2>/dev/null | grep -qi "GNU tar"; then
    tar --sort=name --mtime="@${SOURCE_DATE_EPOCH}" --owner=0 --group=0 --numeric-owner \
      -cf - "$STAGE_NAME" | gzip -n > "$ARCHIVE"
  else
    tar -czf "$ARCHIVE" "$STAGE_NAME"
  fi

  if command -v sha256sum >/dev/null 2>&1; then
    HASH_CMD=(sha256sum)
  else
    HASH_CMD=(shasum -a 256)
  fi

  {
    "${HASH_CMD[@]}" "$ARCHIVE"
    for bin in "${BINS[@]}"; do
      "${HASH_CMD[@]}" "${STAGE_NAME}/${bin}"
    done
    "${HASH_CMD[@]}" "${STAGE_NAME}/specs/conformance_vectors.json"
  } | LC_ALL=C sort > SHA256SUMS
)

python3 - "$OUT_DIR" "$VERSION" "$TARGET" "$RUSTC_VER" "$GIT_SHA" "$SOURCE_DATE_EPOCH" "$STAGE_NAME" "$ARCHIVE" <<'PY'
import json, pathlib, sys

out_dir, version, target, rustc_ver, git_sha, epoch, stage_name, archive = sys.argv[1:9]
out = pathlib.Path(out_dir)
checksums = {}
for line in (out / "SHA256SUMS").read_text().splitlines():
    if not line.strip():
        continue
    digest, relpath = line.split(None, 1)
    checksums[relpath.strip()] = digest.strip()

manifest = {
    "version": version,
    "target": target,
    "rustc_version": rustc_ver,
    "git_commit": git_sha,
    "source_date_epoch": int(epoch),
    "archive": archive,
    "reproducible_rustflags": "--remap-path-prefix=<workspace>=/supernova --remap-path-prefix=<home>=/builder -C strip=symbols",
    "default_features_only": True,
    "sha256": checksums,
}
(out / f"{stage_name}.manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
PY

echo
echo "==> Reproducible release artifacts written to ${OUT_DIR}:"
cat "${OUT_DIR}/SHA256SUMS"
