/**
 * Canonical Supernova protocol constants, validators, OutputDescriptor / v3 Recovery Vault
 * binary parser, and trustless BTC -> SNV HTLC atomic swap quote planner.
 *
 * Byte layouts strictly match `supernova-core/src/types/witness_program.rs`.
 */

export const SATOSHIS_PER_NOVA = 100_000_000n;
export const MAX_SUPPLY_NOVA = 42_000_000n;
export const MAX_SUPPLY_SATOSHIS = MAX_SUPPLY_NOVA * SATOSHIS_PER_NOVA;
export const INITIAL_SUBSIDY_NOVA = 50n;
export const HALVING_INTERVAL_BLOCKS = 420_000;
export const TARGET_BLOCK_TIME_SECONDS = 150;
export const DIFFICULTY_RETARGET_BLOCKS = 2_016;
export const COINBASE_MATURITY_BLOCKS = 100;
export const MAX_BLOCK_WEIGHT = 16_000_000;
export const WITNESS_SCALE_FACTOR = 4;

export interface ProtocolSpecs {
  name: string;
  ticker: string;
  launchModel: {
    preminePercent: number;
    foundationAllocationPercent: number;
    mandatoryProtocolTaxPercent: number;
    minerRewardSharePercent: number;
    stewardship: string;
  };
  monetary: {
    maxSupplyNova: number;
    initialSubsidyNova: number;
    halvingIntervalBlocks: number;
    targetBlockTimeSeconds: number;
    coinbaseMaturityBlocks: number;
    satoshisPerNova: number;
  };
  consensus: {
    algorithm: string;
    forkChoice: string;
    difficultyWindowBlocks: number;
    retargetClamp: string;
    maxBlockWeightUnits: number;
    witnessDiscountFactor: number;
  };
  cryptography: {
    primarySignatures: string;
    highSecuritySignatures: string;
    coldVaultSignatures: string;
    p2pKeyExchange: string;
    hdWalletStandard: string;
    hashFunctions: string[];
    addressEncoding: string;
  };
  witnessPrograms: Record<string, string>;
  interoperability: {
    btcBridge: string;
    layer2: string;
  };
  mcpSecurityModel: {
    custodial: boolean;
    privateKeyAccess: string;
    signingPolicy: string;
  };
}

export const PROTOCOL_SPECS: ProtocolSpecs = {
  name: 'Supernova',
  ticker: 'SNV',
  launchModel: {
    preminePercent: 0,
    foundationAllocationPercent: 0,
    mandatoryProtocolTaxPercent: 0,
    minerRewardSharePercent: 100,
    stewardship: 'Fair launch · Independent Creator & Sole Maintainer · Zero Foundation/VC Reserve',
  },
  monetary: {
    maxSupplyNova: 42_000_000,
    initialSubsidyNova: 50,
    halvingIntervalBlocks: HALVING_INTERVAL_BLOCKS,
    targetBlockTimeSeconds: TARGET_BLOCK_TIME_SECONDS,
    coinbaseMaturityBlocks: COINBASE_MATURITY_BLOCKS,
    satoshisPerNova: 100_000_000,
  },
  consensus: {
    algorithm: 'Nakamoto Proof-of-Work (UTXO)',
    forkChoice: 'Heaviest Cumulative U256 Chainwork (formally verified via ConsensusForkChoice.tla)',
    difficultyWindowBlocks: DIFFICULTY_RETARGET_BLOCKS,
    retargetClamp: '4x integer U512 retarget + strict Median-Time-Past (MTP)',
    maxBlockWeightUnits: MAX_BLOCK_WEIGHT,
    witnessDiscountFactor: WITNESS_SCALE_FACTOR,
  },
  cryptography: {
    primarySignatures: 'NIST FIPS 204 ML-DSA-65 (Level 3 hot spending · 1,952 B pk / 3,309 B sig)',
    highSecuritySignatures: 'NIST FIPS 204 ML-DSA-87 (Level 5, rank k=8 recommended default · 2,592 B pk / 4,627 B sig)',
    coldVaultSignatures: 'NIST FIPS 205 SLH-DSA-SHAKE-256s (Hash-Only · Zero Lattice Assumptions · immune to lattice cryptanalysis)',
    p2pKeyExchange: 'Noise XX (X25519) encrypts the traffic over libp2p 0.57; peers also run a hybrid X25519 + NIST FIPS 203 ML-KEM-1024 (Level 5, rank k=4) handshake, whose keys will encrypt the traffic from v1.1',
    hdWalletStandard: 'Deterministic 24-word BIP39 PQ HD derivation across ML-DSA-65/87 & SLH-DSA-256s',
    hashFunctions: ['SHA3-512', 'SHA3-256', 'SHA-256 (cross-chain HTLC compatibility)'],
    addressEncoding: 'Bech32m (mainnet: nova1..., testnet: tnova1...)',
  },
  witnessPrograms: {
    v0: 'NIST FIPS 204 ML-DSA-65 standard spend (34-byte descriptor)',
    v1: 'NIST FIPS 204 ML-DSA-87 high-security spend (34-byte descriptor)',
    v2: 'NIST FIPS 205 SLH-DSA-SHAKE-256s hash-only cold vault (34-byte descriptor)',
    v3: 'Opt-in Timelocked Recovery Vault (38-byte descriptor: 4-byte LE delay_blocks + 32-byte hot/recovery commitment)',
    'v4..v15': 'Reserved forward-compatible soft-fork upgrade slots (e.g., FIPS 206 FN-DSA, STARK-aggregated witnesses)',
  },
  interoperability: {
    btcBridge: 'Trustless 1-Click BTC -> SNV Atomic Swap Liquidity Router (SHA-256 HTLC, zero bridge custodians)',
    layer2: 'Post-Quantum Lightning Payment Channels with Watchtowers & Green-Weighted Routing',
  },
  mcpSecurityModel: {
    custodial: false,
    privateKeyAccess: 'None — supernova-mcp never reads, stores, or transmits private keys or mnemonics',
    signingPolicy: 'Read-only chain inspection + local ops/config generation + unsigned swap/vault planning only',
  },
};

export interface DecodedOutputDescriptor {
  isVersionedDescriptor: boolean;
  version: number | null;
  schemeLabel: string;
  securityClass: string;
  programHex: string;
  programLength: number;
  vault?: {
    delayBlocks: number;
    estimatedDelayHours: number;
    commitmentHex: string;
    hotSpendRule: string;
    recoverySweepRule: string;
  };
}

/**
 * Decode a Supernova `scriptPubKey` hex payload matching
 * `supernova-core/src/types/witness_program.rs`.
 *
 * Wire format: `[version: u8][program_len: u8][program: program_len bytes]`
 */
export function decodeOutputDescriptor(scriptPubKeyHex: string): DecodedOutputDescriptor {
  const clean = scriptPubKeyHex.trim().replace(/^0x/i, '').toLowerCase();
  if (!/^[0-9a-f]+$/.test(clean) || clean.length < 4 || clean.length % 2 !== 0) {
    return {
      isVersionedDescriptor: false,
      version: null,
      schemeLabel: 'legacy_or_custom_script',
      securityClass: 'Unparsed / Legacy Script',
      programHex: clean,
      programLength: Math.floor(clean.length / 2),
    };
  }

  const bytes = Buffer.from(clean, 'hex');
  const version = bytes[0];
  const programLen = bytes[1];

  if (version <= 15 && bytes.length === 2 + programLen) {
    const program = bytes.subarray(2);
    const programHex = program.toString('hex');

    if (version === 0 && programLen === 32) {
      return {
        isVersionedDescriptor: true,
        version: 0,
        schemeLabel: 'v0_mldsa65',
        securityClass: 'NIST FIPS 204 ML-DSA-65 (Level 3 Standard Spend)',
        programHex,
        programLength: programLen,
      };
    }

    if (version === 1 && programLen === 32) {
      return {
        isVersionedDescriptor: true,
        version: 1,
        schemeLabel: 'v1_mldsa87',
        securityClass: 'NIST FIPS 204 ML-DSA-87 (Level 5 High-Security Spend)',
        programHex,
        programLength: programLen,
      };
    }

    if (version === 2 && programLen === 32) {
      return {
        isVersionedDescriptor: true,
        version: 2,
        schemeLabel: 'v2_slhdsa256s_vault',
        securityClass: 'NIST FIPS 205 SLH-DSA-SHAKE-256s (Hash-Only Cold Vault)',
        programHex,
        programLength: programLen,
      };
    }

    if (version === 3 && programLen === 36) {
      const delayBlocks = program.readUInt32LE(0);
      const commitmentHex = program.subarray(4, 36).toString('hex');
      const estimatedDelayHours = Number(((delayBlocks * TARGET_BLOCK_TIME_SECONDS) / 3600).toFixed(2));
      return {
        isVersionedDescriptor: true,
        version: 3,
        schemeLabel: 'v3_recovery_vault',
        securityClass: 'v3 Timelocked Recovery Vault (ML-DSA Hot + 0-Delay SLH-DSA Cold Recovery)',
        programHex,
        programLength: programLen,
        vault: {
          delayBlocks,
          estimatedDelayHours,
          commitmentHex,
          hotSpendRule: `Requires ML-DSA-65/87 signature AND current_height >= confirm_height + ${delayBlocks}`,
          recoverySweepRule: '0-delay immediate sweep via offline SLH-DSA-SHAKE-256s (or ML-DSA-87) recovery key',
        },
      };
    }

    if (version >= 4 && version <= 15 && programLen >= 2 && programLen <= 40) {
      return {
        isVersionedDescriptor: true,
        version,
        schemeLabel: `v${version}_reserved_softfork`,
        securityClass: `Reserved Forward-Compatible Soft-Fork Slot (v${version})`,
        programHex,
        programLength: programLen,
      };
    }
  }

  return {
    isVersionedDescriptor: false,
    version: null,
    schemeLabel: 'legacy_or_custom_script',
    securityClass: 'Legacy / Non-Descriptor Script',
    programHex: clean,
    programLength: bytes.length,
  };
}

export interface VaultEligibilityReport {
  validV3Vault: boolean;
  delayBlocks: number;
  estimatedDelayHours: number;
  commitmentHex: string;
  confirmHeight: number;
  currentHeight: number;
  hotUnlockHeight: number;
  blocksUntilHotSpend: number;
  hotSpendAllowedNow: boolean;
  recoverySweepAllowedNow: boolean;
  formalInvariant: string;
  summary: string;
}

/**
 * Evaluate `v3` Timelocked Recovery Vault spend-path eligibility matching
 * `specs/RecoveryVault.tla` (`HotNeverSpendsBeforeDelay`) and
 * `OutputDescriptor::verify_v3_vault_spend`.
 */
export function inspectRecoveryVault(
  scriptPubKeyHex: string,
  confirmHeight: number,
  currentHeight: number
): VaultEligibilityReport {
  if (!Number.isInteger(confirmHeight) || confirmHeight < 0) {
    throw new Error('confirmHeight must be a non-negative integer');
  }
  if (!Number.isInteger(currentHeight) || currentHeight < 0) {
    throw new Error('currentHeight must be a non-negative integer');
  }

  const decoded = decodeOutputDescriptor(scriptPubKeyHex);
  if (!decoded.isVersionedDescriptor || decoded.version !== 3 || !decoded.vault) {
    throw new Error(
      `Script is not a valid v3 Timelocked Recovery Vault descriptor (parsed as: ${decoded.schemeLabel})`
    );
  }

  const delayBlocks = decoded.vault.delayBlocks;
  const hotUnlockHeight = confirmHeight + delayBlocks;
  const blocksUntilHotSpend = Math.max(0, hotUnlockHeight - currentHeight);
  const hotSpendAllowedNow = currentHeight >= hotUnlockHeight;

  return {
    validV3Vault: true,
    delayBlocks,
    estimatedDelayHours: decoded.vault.estimatedDelayHours,
    commitmentHex: decoded.vault.commitmentHex,
    confirmHeight,
    currentHeight,
    hotUnlockHeight,
    blocksUntilHotSpend,
    hotSpendAllowedNow,
    recoverySweepAllowedNow: true,
    formalInvariant: 'RecoveryVault.tla :: HotNeverSpendsBeforeDelay (current_height >= confirm_height + delay_blocks)',
    summary: hotSpendAllowedNow
      ? `Timelock elapsed at block ${hotUnlockHeight}. Both HotTimelockedSpend (ML-DSA) and 0-delay RecoverySweep (SLH-DSA-256s) are eligible.`
      : `Vault locked for ${blocksUntilHotSpend} more blocks (unlocks at height ${hotUnlockHeight}, ~${Number(((blocksUntilHotSpend * TARGET_BLOCK_TIME_SECONDS) / 3600).toFixed(2))}h). Hot spend is strictly blocked; offline SLH-DSA RecoverySweep is immediately available (0-delay).`,
  };
}

export function isValidSupernovaAddress(address: string): boolean {
  return /^(?:nova1|tnova1|rnova1)[a-z0-9]{36,88}$/.test(address) && address.length >= 42 && address.length <= 93;
}

export function isValidHash(hash: string): boolean {
  return /^(?:[0-9a-fA-F]{64}|[0-9a-fA-F]{128})$/.test(hash);
}

export function calculateBlockRewardSatoshis(height: number): bigint {
  if (!Number.isInteger(height) || height < 0) {
    return 0n;
  }
  const halvings = Math.floor(height / HALVING_INTERVAL_BLOCKS);
  if (halvings >= 64) {
    return 0n;
  }
  return (INITIAL_SUBSIDY_NOVA * SATOSHIS_PER_NOVA) >> BigInt(halvings);
}

export interface AtomicSwapPlan {
  direction: 'BTC_TO_NOVA';
  btcAmount: number;
  novaPerBtcRate: number;
  grossNovaAmount: number;
  routerSpreadBps: number;
  estimatedNetNovaAmount: number;
  hashAlgorithm: 'SHA-256 (cross-chain Bitcoin OP_SHA256 <-> Supernova HTLC compatible)';
  timelocks: {
    btcUserLockBlocks: number;
    btcUserLockHoursApprox: number;
    novaMakerLockBlocks: number;
    novaMakerLockHoursApprox: number;
    safetyMarginHoursApprox: number;
  };
  custodialRisk: string;
  executionSteps: string[];
}

/**
 * Compute a deterministic, non-custodial BTC -> SNV HTLC atomic swap plan
 * matching `supernova-core/src/atomic_swap/liquidity_router.rs`.
 */
export function planBtcToNovaAtomicSwap(params: {
  btcAmount: number;
  novaPerBtcRate: number;
  routerSpreadBps?: number;
  btcLockHours?: number;
}): AtomicSwapPlan {
  const { btcAmount, novaPerBtcRate } = params;
  const routerSpreadBps = params.routerSpreadBps ?? 25; // 0.25% default maker spread
  const btcLockHours = params.btcLockHours ?? 24;

  if (!Number.isFinite(btcAmount) || btcAmount <= 0) {
    throw new Error('btcAmount must be a positive finite number');
  }
  if (!Number.isFinite(novaPerBtcRate) || novaPerBtcRate <= 0) {
    throw new Error('novaPerBtcRate must be a positive finite number');
  }
  if (routerSpreadBps < 0 || routerSpreadBps > 500) {
    throw new Error('routerSpreadBps must be between 0 and 500 (0% - 5%)');
  }
  if (btcLockHours < 6 || btcLockHours > 168) {
    throw new Error('btcLockHours must be between 6 and 168 hours');
  }

  // Asymmetric timelocks: BTC lock = T, SNV lock = T / 2 so user always has a safe refund/claim window.
  const btcUserLockBlocks = Math.max(36, Math.round(btcLockHours * 6)); // ~10 min/block on BTC
  const novaLockHours = btcLockHours / 2;
  const novaMakerLockBlocks = Math.max(72, Math.round((novaLockHours * 3600) / TARGET_BLOCK_TIME_SECONDS));

  const grossNovaAmount = Number((btcAmount * novaPerBtcRate).toFixed(8));
  const estimatedNetNovaAmount = Number((grossNovaAmount * (1 - routerSpreadBps / 10_000)).toFixed(8));

  return {
    direction: 'BTC_TO_NOVA',
    btcAmount,
    novaPerBtcRate,
    grossNovaAmount,
    routerSpreadBps,
    estimatedNetNovaAmount,
    hashAlgorithm: 'SHA-256 (cross-chain Bitcoin OP_SHA256 <-> Supernova HTLC compatible)',
    timelocks: {
      btcUserLockBlocks,
      btcUserLockHoursApprox: Number((btcUserLockBlocks / 6).toFixed(2)),
      novaMakerLockBlocks,
      novaMakerLockHoursApprox: Number(((novaMakerLockBlocks * TARGET_BLOCK_TIME_SECONDS) / 3600).toFixed(2)),
      safetyMarginHoursApprox: Number((btcLockHours - novaLockHours).toFixed(2)),
    },
    custodialRisk: 'Zero — funds are locked exclusively in deterministic SHA-256 HTLCs verified by AtomicSwapHTLC.tla',
    executionSteps: [
      '1. User generates a 32-byte cryptographic preimage S locally and computes H = SHA256(S) (never shared until claim).',
      `2. User locks ${btcAmount} BTC in a Bitcoin P2WSH HTLC paying Maker with H, or refunding User after ${btcUserLockBlocks} BTC blocks (~${btcLockHours}h).`,
      `3. Liquidity Maker verifies BTC confirmation and locks ${estimatedNetNovaAmount} SNV into a Supernova v0/v1/v3 HTLC with the identical hashlock H and shorter refund timelock of ${novaMakerLockBlocks} SNV blocks (~${novaLockHours}h).`,
      '4. User reveals S on Supernova to claim SNV (optionally sweeping directly into a v2 SLH-DSA-256s Cold Vault or v3 Timelocked Recovery Vault).',
      '5. Maker extracts S from the Supernova chain and claims the BTC HTLC; if Maker stalls, User reclaims BTC after timeout with zero loss.',
    ],
  };
}
