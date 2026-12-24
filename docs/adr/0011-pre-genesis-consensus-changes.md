# ADR-0011: Consensus changes before the mainnet genesis

**Status:** Accepted
**Date ratified:** 2026-12-23
**Scope:** Consensus / wire format / testnet reset

---

## Context

Pre-genesis consensus finalization establishes seven protocol rules that are clean to lock in
before the mainnet genesis block exists and would require a hard fork afterwards:

1. A node refused for good any chain that split off more than 100 blocks ago, even one with far
   more work. Whoever fed a new node 102 cheap blocks first kept it on their chain, and a split
   in which both sides mined more than 100 blocks could never heal.
2. A signature did not cover the network, nor the amounts and scripts of the coins being spent.
   A testnet signature was valid on mainnet if the same coins existed there, and an offline
   signer that was told a wrong amount signed a wrong fee without noticing.
3. Neither the txid nor the wtxid of a coinbase covers its authorization data. Anyone relaying a
   block could add data to it without changing its hash.
4. Consensus accepted signatures that nothing checks. A miner could make somebody else's
   transaction heavier.
5. Outputs of 32 bytes named a public key hash without a signature scheme, so the spender chose
   the scheme.

## Decision

### 1. Most work wins

- The valid chain with the most accumulated work is active, however far back it splits off. With
  equal work, the chain that was active first stays.
- The only limit is the list of hard-coded checkpoints in
  `node/src/blockchain/checkpoint.rs`.
- A long reorg is processed in steps. Each step moves the tip, UTXO set, undo records and
  indexes in one database transaction and records what is left to do. After a crash, the node
  goes on where it stopped. If the new branch turns out to contain an invalid block, the node
  returns to the valid chain with the most work.
- During sync, a node first downloads the headers of a chain and downloads its blocks only if
  those headers prove more work than its own chain has. While it has less than
  `ChainParams::minimum_chain_work`, they must also reach that value. It is zero until the
  networks have a history and has to be raised in every release
  ([`RELEASE_PROCESS.md`](../RELEASE_PROCESS.md)).
- A reorg deeper than 6 blocks is logged as an error, because payments may have been undone.

This replaces the timing score and the depth limit of
[ADR-0005](0005-fork-resolution-v2.md).

### 2. The signature hash covers the network and the spent outputs

`Transaction::signature_hash` commits to the network, version, locktime, every input with the
amount and script it spends, and every output. It uses `DomainHasher` with the tag
`TxSighash`. The exact encoding is in the documentation of that function and in
[`WALLET_INTEGRATION.md`](../WALLET_INTEGRATION.md#4-signing-flow).

### 3. Coinbase data must be committed to

A coinbase has no `signature_data`. It has a witness only together with a witness commitment.

### 4. Unused authorization data is refused

Every signature and witness item in a transaction must be needed to authorize an input, and
`signature_script` must be empty.

### 5. Only versioned outputs

Outputs are versioned witness programs (`v0`–`v3`, or reserved `v4`–`v15`), whose version fixes
the signature scheme and security level: `v0` ML-DSA-65, `v1` ML-DSA-87, `v2` SLH-DSA cold
vault, `v3` deposit-relative timelocked recovery vault. Bare 32-byte scripts cannot be spent.

The delay of a `v3` output counts from the block that confirmed it. Nothing on the chain announces
a hot spend, so once the output is `delay_blocks` old, the hot key alone can spend it at once.

### 6. Mandatory coinbase block height (BIP-34)

Every non-genesis block (`height >= 1`) MUST commit to its exact consensus block height at the
start of its coinbase `signature_script` using canonical minimal little-endian push encoding
(`[len: 1..=8][le_bytes...]`, with `2 <= script_sig.len() <= 100` and no trailing zero byte
when `len > 1`). Both `supernova-core` (`types::coinbase::{encode_height, extract_height}`)
and `node` (`mining::coinbase`, `storage::persistence::ChainState::validate_block`) enforce
this rule, and `supernova-miner` verifies it before hashing templates.

### 7. Soft-fork witness semantics for reserved versions `v4`–`v15`

For inputs spending a reserved soft-fork witness version (`v4`–`v15`), consensus matches
`InputAuthorization::ReservedSoftFork` **before** legacy `SNIG` or 1-item witness checks,
allowing arbitrary witness stacks (`0..=N` items, bounded only by transaction/block weight and
size) without requiring legacy `transaction.signature_data` while preserving empty
`signature_script` (txid non-malleability) and rejecting unused `signature_data`. Mempool,
template, and wallet relay policies (`spends_reserved_soft_fork` / `check_authorization_format`)
continue to reject `v4`–`v15` until activated by a future soft fork.

### 8. Fixed security level for `SLH-DSA` vault signatures

Consensus requires `security_level == 5` on all `SlhDsaVault` spends (`v2` cold vaults and `v3`
`RecoverySweep` witnesses) in `OutputDescriptor::verify_spend_binding` and
`verify_vault_witness_signature_only`, closing third-party `wtxid` relabelling at consensus as well
as relay policy.

### 9. BIP-54 period-end timestamp floor

For the last block of every non-regtest difficulty retarget period (`height % interval == interval - 1`,
with `interval >= 2`), consensus requires `block.timestamp() >= period_first_block.timestamp()`,
paired with the existing BIP-94 period-start grace rule (`TIME_WARP_GRACE_SECS`) to neutralize both
halves of retarget time-warp manipulation.

### Testnet

These rules make the existing testnet chain invalid. It starts again with a new genesis block:

| Field | Value |
|---|---|
| Timestamp | `1797984000` (2026-12-23 00:00:00 UTC) |
| Coinbase message | `Supernova testnet 2026-12-23: most work wins` |
| Bits / nonce | `0x1e0fffff` / `37297` |
| Merkle root | `225883cce83876f144a0b9268aab6d2de5ecb78037a1320eba22d6ca1124e2a8` |
| Hash | `57f2fcdaaf25dcd38304c2e5d84df549340ba3dfb4aa4609895e8dbdd7020000` |

All nodes have to update together and delete their chain data. Indexers and explorers have to
start with an empty database.

The mainnet genesis constants stay unset until the ceremony.

## Consequences

### Positive

- New nodes find the chain with the most work, whatever their first peers send them.
- Splits heal by themselves.
- Signatures cannot be replayed on another Supernova network, and offline signers can trust the
  amounts they show.
- Third parties cannot change the size of blocks and transactions.

### Negative

- Whoever has more computing power than all honest miners together can undo any number of
  blocks. The old limit protected only nodes that were already online, but it did protect those.
  The risk is highest in the first weeks, while the difficulty is low. Exchanges should wait
  longer then, and compare block hashes instead of counting on a maximum depth.
- A deep reorg takes time, and the node answers no chain queries while it lasts.
- Hardware and offline signers need the outputs being spent, not only the transaction.

### Alternatives considered

- **No limit during sync, 100 blocks afterwards.** Rejected: splits stay permanent, and an
  attacker can influence what a node regards as "syncing".
- **Keep the limit and publish checkpoints.** Rejected: every new node would depend on a recent
  checkpoint from the maintainers.
- **Lower hash wins with equal work.** Rejected: miners could discard an existing tip by finding
  a block with a lower hash at the same height.

## Verification

- `specs/MostWorkReorg.tla` models the reorg with crashes and invalid blocks. Its trace is
  compared with the real steps by `long_reorg_takes_the_steps_of_the_formal_model`
  (`node/src/storage/persistence.rs`).
- `node_switches_from_its_own_long_chain_to_the_one_with_more_work` (`node/src/node.rs`) syncs
  two nodes whose chains split 110 blocks ago.
- The tests of `supernova-core/src/types/transaction.rs` and `block.rs` cover sections 2 to 5.
