#!/usr/bin/env python3
"""
Generate the Supernova Whitepaper v2.0 PDF formatted in the classic academic
monograph style of Satoshi Nakamoto's original Bitcoin whitepaper (bitcoin.pdf).

Outputs:
  - docs/supernova_whitepaper_v2.html
  - docs/supernova_whitepaper_v2.0.pdf
  - ../supernova-web/public/docs/nova-docs/whitepaper/supernova_whitepaper_v2.0.pdf (if sibling repo exists)
"""

from pathlib import Path
import shutil
import subprocess
import sys

HTML_CONTENT = r"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<title>Supernova: A Post-Quantum Peer-to-Peer Electronic Cash System</title>
<style>
  @page {
    size: letter;
    margin: 0.74in 0.94in 0.74in 0.94in;
    @bottom-center {
      content: counter(page);
      font-family: "Times New Roman", "STIX Two Text", Georgia, serif;
      font-size: 9.5pt;
      color: #000000;
    }
  }

  * {
    box-sizing: border-box;
  }

  html, body {
    margin: 0;
    padding: 0;
    background: #ffffff;
    color: #000000;
    font-family: "Times New Roman", "STIX Two Text", "Liberation Serif", Georgia, serif;
    font-size: 10pt;
    line-height: 1.38;
    -webkit-print-color-adjust: exact;
    print-color-adjust: exact;
  }

  /* Classic Bitcoin-whitepaper title block */
  .title-block {
    text-align: center;
    margin-top: 0.05in;
    margin-bottom: 18pt;
  }

  .paper-title {
    font-size: 16pt;
    font-weight: 700;
    line-height: 1.24;
    margin: 0 0 10pt 0;
    letter-spacing: -0.01em;
  }

  .paper-author {
    font-size: 10.5pt;
    margin: 0;
    line-height: 1.45;
    text-align: center;
  }

  .paper-meta {
    font-size: 9.5pt;
    margin: 1pt 0 0 0;
    line-height: 1.45;
    color: #111111;
    text-align: center;
  }

  .abstract {
    margin: 14pt 0.42in 18pt 0.42in;
    font-size: 9.4pt;
    line-height: 1.38;
    text-align: justify;
    hyphens: auto;
  }

  .abstract p {
    margin: 0 0 6pt 0;
    text-indent: 0;
  }

  .abstract p:last-child {
    margin-bottom: 0;
  }

  /* Sections — classic numbered bold serif headings */
  h2 {
    font-size: 11.5pt;
    font-weight: 700;
    margin: 13pt 0 5pt 0;
    line-height: 1.25;
    page-break-after: avoid;
    break-after: avoid;
  }

  h3 {
    font-size: 10pt;
    font-weight: 700;
    margin: 10pt 0 4pt 0;
    line-height: 1.25;
    page-break-after: avoid;
    break-after: avoid;
  }

  p {
    margin: 0 0 7.5pt 0;
    text-align: justify;
    hyphens: auto;
    orphans: 3;
    widows: 3;
  }

  ul, ol {
    margin: 4pt 0 8pt 0;
    padding-left: 18pt;
    text-align: justify;
  }

  li {
    margin-bottom: 3.5pt;
    line-height: 1.36;
  }

  code, .mono {
    font-family: "Courier New", "Liberation Mono", Menlo, monospace;
    font-size: 8.7pt;
    background: none;
    padding: 0;
    border: none;
    color: #000000;
  }

  .code-block {
    font-family: "Courier New", "Liberation Mono", Menlo, monospace;
    font-size: 8.4pt;
    line-height: 1.42;
    margin: 8pt 0.25in 10pt 0.25in;
    padding: 6pt 10pt;
    border-left: 1.5pt solid #000000;
    white-space: pre-wrap;
    break-inside: avoid;
  }

  /* Academic typeset mathematics */
  .math-inline {
    font-family: "Times New Roman", "STIX Two Math", Georgia, serif;
    white-space: nowrap;
  }

  .math-var {
    font-style: italic;
  }

  .math-display {
    margin: 9pt 0 10pt 0;
    text-align: center;
    font-size: 10.2pt;
    line-height: 1.4;
    break-inside: avoid;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6pt;
    position: relative;
  }

  .eq-num {
    position: absolute;
    right: 0;
    font-size: 9.5pt;
    font-style: normal;
  }

  .frac {
    display: inline-flex;
    flex-direction: column;
    align-items: center;
    vertical-align: middle;
    margin: 0 2pt;
    line-height: 1.15;
  }

  .frac .num {
    border-bottom: 0.75pt solid #000000;
    padding: 0 3pt 1pt 3pt;
  }

  .frac .den {
    padding: 1pt 3pt 0 3pt;
  }

  .sum-op {
    display: inline-flex;
    flex-direction: column;
    align-items: center;
    vertical-align: middle;
    line-height: 1;
    margin: 0 3pt;
  }

  .sum-op .lim-top {
    font-size: 7.5pt;
    margin-bottom: 2pt;
  }

  .sum-op .sigma {
    font-size: 15pt;
    line-height: 1.05;
  }

  .sum-op .lim-bot {
    font-size: 7.5pt;
    margin-top: 2.5pt;
  }

  .floor-wrap {
    display: inline-flex;
    align-items: stretch;
    gap: 2pt;
    vertical-align: middle;
  }

  .floor-l {
    width: 3.5pt;
    border-left: 0.85pt solid #000000;
    border-bottom: 0.85pt solid #000000;
  }

  .floor-r {
    width: 3.5pt;
    border-right: 0.85pt solid #000000;
    border-bottom: 0.85pt solid #000000;
  }

  .cases-wrap {
    display: inline-flex;
    align-items: center;
    gap: 4pt;
  }

  .cases-brace {
    font-size: 28pt;
    font-weight: 300;
    line-height: 0.9;
    transform: scaleY(1.15);
  }

  .cases-rows {
    display: grid;
    grid-template-columns: auto auto;
    column-gap: 14pt;
    row-gap: 5pt;
    text-align: left;
    align-items: center;
  }

  /* Booktabs academic tables — zero heavy dark fills */
  table.booktabs {
    width: 100%;
    border-collapse: collapse;
    margin: 6pt 0 9pt 0;
    font-size: 8.5pt;
    line-height: 1.26;
    break-inside: avoid;
  }

  table.booktabs caption {
    caption-side: bottom;
    font-size: 8.6pt;
    text-align: left;
    margin-top: 5pt;
    color: #111111;
  }

  table.booktabs thead tr {
    border-top: 1.2pt solid #000000;
    border-bottom: 0.75pt solid #000000;
  }

  table.booktabs th {
    font-weight: 700;
    text-align: left;
    padding: 4.5pt 5pt;
    vertical-align: bottom;
  }

  table.booktabs td {
    padding: 4pt 5pt;
    vertical-align: top;
    text-align: left;
    border-bottom: 0.35pt solid #d4d4d4;
  }

  table.booktabs tbody tr:last-child td {
    border-bottom: 1.2pt solid #000000;
  }

  table.booktabs .num-col {
    text-align: right;
    white-space: nowrap;
  }

  /* Figures — monochrome Bitcoin-whitepaper vector boxes */
  figure {
    margin: 10pt 0 12pt 0;
    text-align: center;
    break-inside: avoid;
  }

  figure svg {
    max-width: 100%;
    height: auto;
    display: block;
    margin: 0 auto;
  }

  figcaption {
    font-size: 8.7pt;
    line-height: 1.32;
    margin-top: 5pt;
    text-align: center;
    color: #111111;
  }

  /* References */
  ol.references {
    list-style: none;
    padding-left: 0;
    margin: 4pt 0 0 0;
    font-size: 8.3pt;
    line-height: 1.26;
  }

  ol.references li {
    padding-left: 20pt;
    text-indent: -20pt;
    margin-bottom: 2pt;
    text-align: left;
  }

  a {
    color: #000000;
    text-decoration: none;
  }

  .tight-table th, .tight-table td {
    padding: 2pt 4pt;
    font-size: 7.9pt;
    line-height: 1.22;
  }
</style>
</head>
<body>

<div class="title-block">
  <h1 class="paper-title">Supernova: A Post-Quantum Peer-to-Peer Electronic Cash System</h1>
  <p class="paper-author">Supernova Network</p>
  <p class="paper-meta">https://supernovanetwork.xyz &middot; github.com/Carbon-Twelve-C12/supernova</p>
  <p class="paper-meta">Version 2.0 &mdash; December 2026</p>
</div>

<div class="abstract">
  <p><strong>Abstract.</strong> A long-horizon electronic store of value cannot rely indefinitely on elliptic-curve digital signatures, which fall in polynomial time to quantum computers running Shor&rsquo;s algorithm, nor should it stake multi-decade custody on a single structured algebraic assumption. We present Supernova (<code>NOVA</code>), a pure-Rust UTXO Proof-of-Work network engineered from genesis with finalized NIST post-quantum cryptography (FIPS 202, 203, 204, and 205). Transactions separate post-quantum witnesses from non-witness transaction identifiers under a 4:1 witness weight discount, enabling sustained base-layer throughput of 13.7&ndash;18.4 transactions per second while permitting full nodes to prune over 97% of historical witness bytes after verification. Versioned output descriptors (<code>v0</code>&ndash;<code>v15</code>) combine lattice-based <code>ML-DSA-87</code> hot spending with hash-only, zero-lattice <code>SLH-DSA-SHAKE-256s</code> cold vaults and consensus-enforced <code>v3</code> timelocked recovery vaults. Supply is strictly capped at 42,000,000 NOVA distributed solely through SHA3-512 Proof-of-Work with zero premine and zero mandatory protocol tax, complemented by trustless Bitcoin-to-Supernova atomic swaps, post-quantum payment channels, voluntary verifiable clean-energy accounting, and executable TLA+ state-machine proofs.</p>
</div>

<h2>1. Introduction</h2>
<p>Existing Proof-of-Work and Proof-of-Stake networks derive spend authorization from elliptic-curve cryptography (<code>secp256k1</code>, <code>Ed25519</code>, <code>BLS12-381</code>, or custom extension-field curves) whose security rests on the Elliptic Curve Discrete Logarithm Problem (ECDLP). A cryptographically relevant quantum computer running Shor&rsquo;s algorithm solves ECDLP in polynomial time <span class="math-inline"><em>O</em>((log <em>q</em>)<sup>3</sup>)</span>. Even where unspent outputs commit only to public-key hashes, every spend exposes the raw public key in the mempool prior to confirmation, permitting a fast quantum adversary to recover the private key and replace the transaction with a higher fee before block inclusion. Retrofitting a live classical ledger to post-quantum signatures requires contentious hard forks, forced migration deadlines, or the confiscation of dormant coins.</p>

<p>A second, complementary consideration emerged in November 2026, when formal machine-verified lattice mathematics papers published by Anthropic and evaluated by the Cryptography Incident Review Group (CIRG Statement #1) demonstrated a theoretical quantum quasi-polynomial-time algorithm targeting structured Ring- and Module-LWE lattices [8, 9]. Although CIRG confirmed the algorithm is galactic&mdash;requiring vastly more computation than existing attacks at NIST production parameters and offering zero classical speedups&mdash;a multi-decade monetary ledger should not depend exclusively on a single structured algebraic family. Supernova addresses both horizons from block zero: every transaction is post-quantum from genesis, lattice primitives use maximum NIST Level 5 module rank (<code>ML-DSA-87</code>, <span class="math-inline"><em>k</em> = 8</span>; hybrid <code>X25519 + ML-KEM-1024</code>, <span class="math-inline"><em>k</em> = 4</span>), and sovereign cold custody is anchored in strictly hash-based <code>SLH-DSA-SHAKE-256s</code> outputs with zero lattice assumptions.</p>

<p>Finally, a neutral monetary base layer should avoid forkless on-chain runtime governance or privileged administrative keys. Supernova is implemented as a self-contained, panic-free Rust UTXO node with zero on-chain sudo authority and Bitcoin-style voluntary node-operator consensus.</p>

<h2>2. Transactions and Segregated Witness</h2>
<p>We define an electronic coin as an unspent transaction output (UTXO) locked to a versioned witness program. Because post-quantum signatures are 50&times;&ndash;465&times; larger than classical Schnorr signatures, Supernova separates authorization witnesses from the core transaction graph from genesis.</p>

<p>Each transaction carries two distinct SHA3-512-derived identifiers: a non-witness identifier <code>txid</code> computed solely over version, inputs, outputs, and locktime, and a full witness identifier <code>wtxid</code> committing to the transaction body together with its post-quantum public keys and signatures. Separating <code>txid</code> from signature data eliminates third-party transaction malleability, which is essential for payment channels and cross-chain Hash Time-Locked Contracts (HTLCs). All <code>wtxid</code> leaves in a block are aggregated into a BIP-141-style Witness Merkle Root committed inside the coinbase transaction.</p>

<figure>
  <svg width="590" height="190" viewBox="0 0 590 190" xmlns="http://www.w3.org/2000/svg">
    <defs>
      <marker id="arr" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="#000000" />
      </marker>
    </defs>
    <!-- Tx n-1 -->
    <rect x="8" y="16" width="166" height="114" fill="#ffffff" stroke="#000000" stroke-width="1.1" />
    <text x="91" y="32" font-family="Times New Roman, serif" font-size="10.5" font-weight="bold" text-anchor="middle">Transaction (Prev)</text>
    <line x1="8" y1="38" x2="174" y2="38" stroke="#000000" stroke-width="0.8" />
    <rect x="18" y="46" width="146" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.8" />
    <text x="91" y="61" font-family="Courier New, monospace" font-size="8.5" text-anchor="middle">Prev Outpoint (txid)</text>
    <rect x="18" y="76" width="146" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.8" />
    <text x="91" y="91" font-family="Courier New, monospace" font-size="8.5" text-anchor="middle">Out: [v1][32B H(pk)]</text>
    <text x="91" y="120" font-family="Times New Roman, serif" font-size="8.5" font-style="italic" text-anchor="middle">txid = H(base body only)</text>

    <!-- Arrow Prev -> Current -->
    <line x1="174" y1="88" x2="210" y2="88" stroke="#000000" stroke-width="1" marker-end="url(#arr)" />

    <!-- Current Tx Base -->
    <rect x="212" y="16" width="172" height="114" fill="#ffffff" stroke="#000000" stroke-width="1.1" />
    <text x="298" y="32" font-family="Times New Roman, serif" font-size="10.5" font-weight="bold" text-anchor="middle">Transaction (Spend)</text>
    <line x1="212" y1="38" x2="384" y2="38" stroke="#000000" stroke-width="0.8" />
    <rect x="222" y="46" width="152" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.8" />
    <text x="298" y="61" font-family="Courier New, monospace" font-size="8.5" text-anchor="middle">In: Prev txid : vout</text>
    <rect x="222" y="76" width="152" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.8" />
    <text x="298" y="91" font-family="Courier New, monospace" font-size="8.5" text-anchor="middle">Out: [v2/v3][program]</text>
    <text x="298" y="120" font-family="Times New Roman, serif" font-size="8.5" font-style="italic" text-anchor="middle">Base ~137 B (retained)</text>

    <!-- Dashed link to Witness -->
    <line x1="384" y1="68" x2="418" y2="68" stroke="#000000" stroke-width="1" stroke-dasharray="4,3" marker-end="url(#arr)" />

    <!-- Segregated Witness Box -->
    <rect x="420" y="16" width="162" height="114" fill="#ffffff" stroke="#000000" stroke-width="1.1" stroke-dasharray="4,3" />
    <text x="501" y="32" font-family="Times New Roman, serif" font-size="10.5" font-weight="bold" text-anchor="middle">Segregated Witness</text>
    <line x1="420" y1="38" x2="582" y2="38" stroke="#000000" stroke-width="0.8" stroke-dasharray="4,3" />
    <rect x="430" y="46" width="142" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.8" />
    <text x="501" y="61" font-family="Courier New, monospace" font-size="8.3" text-anchor="middle">PQ Public Key (pk)</text>
    <rect x="430" y="76" width="142" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.8" />
    <text x="501" y="91" font-family="Courier New, monospace" font-size="8.3" text-anchor="middle">ML-DSA / SLH-DSA Sig</text>
    <text x="501" y="120" font-family="Times New Roman, serif" font-size="8.5" font-style="italic" text-anchor="middle">97.5%&ndash;99.5% prunable</text>

    <!-- Bottom commitment bar -->
    <line x1="298" y1="130" x2="298" y2="152" stroke="#000000" stroke-width="0.9" marker-end="url(#arr)" />
    <line x1="501" y1="130" x2="501" y2="152" stroke="#000000" stroke-width="0.9" marker-end="url(#arr)" />
    <rect x="212" y="154" width="172" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.9" />
    <text x="298" y="169" font-family="Times New Roman, serif" font-size="9" text-anchor="middle">Header Tx Merkle Root (txid)</text>
    <rect x="420" y="154" width="162" height="24" fill="#ffffff" stroke="#000000" stroke-width="0.9" />
    <text x="501" y="169" font-family="Times New Roman, serif" font-size="9" text-anchor="middle">Coinbase Witness Root (wtxid)</text>
  </svg>
  <figcaption><strong>Figure 1.</strong> Separation of non-witness UTXO state (<code>txid</code>) from post-quantum signatures (<code>wtxid</code>). After deep confirmation, historical witnesses can be pruned while preserving the full verifiable UTXO graph.</figcaption>
</figure>

<p>To prevent UTXO-set bloat while accommodating post-quantum signatures, consensus meters block capacity using a 4:1 witness weight formula with <code>MAX_BLOCK_WEIGHT = 16,000,000</code> weight units (WU) and a 4,000,000-byte ceiling on non-witness base data:</p>

<div class="math-display">
  <span>Weight(<span class="math-var">tx</span>) = 4 &middot; BaseBytes(<span class="math-var">tx</span>) + WitnessBytes(<span class="math-var">tx</span>)</span>
  <span class="eq-num">(1)</span>
</div>

<p>Because 97.5%&ndash;99.5% of a post-quantum transaction&rsquo;s serialized footprint resides in its witness, full nodes that have validated historical blocks past a configured confirmation depth may invoke <code>Block::prune_witnesses()</code>, reducing archival per-transaction storage from 5.4&ndash;30.0 KB down to approximately 137 bytes (&gt;80% disk reduction, roughly 30&ndash;40 GB/year at 50% block utilization).</p>

<h2>3. Post-Quantum Signatures and Versioned Output Descriptors</h2>
<p>Every output script carries an explicit 1-byte version tag followed by a length-prefixed witness program: <code>[version: u8][program_len: u8][program: program_len bytes]</code>. Consensus enforces strict anti-downgrade verification: the spending witness&rsquo;s cryptographic scheme and security level must match the referenced UTXO&rsquo;s version tag and 32-byte public-key commitment <code>SHA3-512(pk)[..32]</code>.</p>

<table class="booktabs">
  <thead>
    <tr>
      <th>Ver.</th>
      <th>Prefix</th>
      <th>Program</th>
      <th>Cryptographic Primitive</th>
      <th>Security Basis &amp; Sizes</th>
      <th>Intended Role</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td><code>v0</code></td>
      <td><code>0x00 0x20</code></td>
      <td>32 B hash</td>
      <td>FIPS 204 <code>ML-DSA-65</code></td>
      <td>NIST L3 (1,952 B pk / 3,309 B sig)</td>
      <td>Lightweight everyday spending</td>
    </tr>
    <tr>
      <td><code>v1</code></td>
      <td><code>0x01 0x20</code></td>
      <td>32 B hash</td>
      <td>FIPS 204 <code>ML-DSA-87</code></td>
      <td>NIST L5, rank <span class="math-var">k</span>=8 (2,592 / 4,627 B)</td>
      <td>Default standard receive &amp; hot custody</td>
    </tr>
    <tr>
      <td><code>v2</code></td>
      <td><code>0x02 0x20</code></td>
      <td>32 B hash</td>
      <td>FIPS 205 <code>SLH-DSA-256s</code></td>
      <td>Hash-only, zero lattices (64 / 29,792 B)</td>
      <td>Multi-decade sovereign cold vaults</td>
    </tr>
    <tr>
      <td><code>v3</code></td>
      <td><code>0x03 0x24</code></td>
      <td>36 B vault</td>
      <td><code>ML-DSA</code> + <code>SLH-DSA</code></td>
      <td>Timelocked hot + 0-delay hash sweep</td>
      <td>Anti-coercion &amp; agent-safe vaults</td>
    </tr>
    <tr>
      <td><code>v4</code>&ndash;<code>v15</code></td>
      <td><code>0x04..0x0F</code></td>
      <td>2&ndash;40 B</td>
      <td>Reserved soft-fork slots</td>
      <td>Forward crypto-agility (e.g. FN-DSA)</td>
      <td>Non-disruptive future upgrades</td>
    </tr>
  </tbody>
  <caption><strong>Table 1.</strong> Versioned output descriptor registry enforced in <code>witness_program.rs</code>.</caption>
</table>

<p>Pure-Rust implementations of <code>fips204::KeyGen_internal</code> and <code>fips205::slh_keygen_internal</code> allow deterministic hierarchical key derivation from a single 24-word BIP39 mnemonic, isolating independent key trees for <code>ML-DSA-65</code>, <code>ML-DSA-87</code>, and <code>SLH-DSA-SHAKE-256s</code> encoded as Bech32m addresses (<code>nova1...</code> on mainnet, <code>tnova1...</code> on testnet). All secret key material implements <code>ZeroizeOnDrop</code> with redacted diagnostic formatting.</p>

<h2>4. Proof-of-Work and Consensus</h2>
<p>Rather than adopting recent algebraic hash functions (such as Poseidon2 or Tip5) whose long-term resistance to Gr&ouml;bner-basis or interpolation attacks remains under active cryptanalysis, Supernova uses NIST FIPS 202 <code>SHA3-512</code> (Keccak) for block-header hashing and Proof-of-Work [4]. SHA3-512 provides two decades of public scrutiny and 256-bit post-quantum security against Grover&rsquo;s search algorithm.</p>

<figure>
  <svg width="590" height="118" viewBox="0 0 590 118" xmlns="http://www.w3.org/2000/svg">
    <defs>
      <marker id="arr2" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="#000000" />
      </marker>
    </defs>
    <!-- Block h-1 -->
    <rect x="8" y="10" width="168" height="98" fill="#ffffff" stroke="#000000" stroke-width="1.1" />
    <text x="92" y="25" font-family="Times New Roman, serif" font-size="10" font-weight="bold" text-anchor="middle">Block h&minus;1 (SHA3-512)</text>
    <line x1="8" y1="30" x2="176" y2="30" stroke="#000000" stroke-width="0.8" />
    <rect x="16" y="36" width="72" height="20" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="52" y="49" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Prev Hash</text>
    <rect x="96" y="36" width="72" height="20" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="132" y="49" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Nonce</text>
    <rect x="16" y="61" width="152" height="18" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="92" y="73" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Tx Root | Witness Root</text>
    <text x="92" y="96" font-family="Times New Roman, serif" font-size="8.2" font-style="italic" text-anchor="middle">Work: U256 cumulative</text>

    <line x1="176" y1="46" x2="210" y2="46" stroke="#000000" stroke-width="1" marker-end="url(#arr2)" />

    <!-- Block h -->
    <rect x="212" y="10" width="168" height="98" fill="#ffffff" stroke="#000000" stroke-width="1.1" />
    <text x="296" y="25" font-family="Times New Roman, serif" font-size="10" font-weight="bold" text-anchor="middle">Block h (SHA3-512)</text>
    <line x1="212" y1="30" x2="380" y2="30" stroke="#000000" stroke-width="0.8" />
    <rect x="220" y="36" width="72" height="20" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="256" y="49" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Prev Hash</text>
    <rect x="300" y="36" width="72" height="20" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="336" y="49" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Nonce</text>
    <rect x="220" y="61" width="152" height="18" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="296" y="73" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Tx Root | Witness Root</text>
    <text x="296" y="96" font-family="Times New Roman, serif" font-size="8.2" font-style="italic" text-anchor="middle">t &gt; MTP(11), t &le; now + drift</text>

    <line x1="380" y1="46" x2="414" y2="46" stroke="#000000" stroke-width="1" marker-end="url(#arr2)" />

    <!-- Block h+1 -->
    <rect x="416" y="10" width="166" height="98" fill="#ffffff" stroke="#000000" stroke-width="1.1" />
    <text x="499" y="25" font-family="Times New Roman, serif" font-size="10" font-weight="bold" text-anchor="middle">Block h+1 (SHA3-512)</text>
    <line x1="416" y1="30" x2="582" y2="30" stroke="#000000" stroke-width="0.8" />
    <rect x="424" y="36" width="70" height="20" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="459" y="49" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Prev Hash</text>
    <rect x="502" y="36" width="72" height="20" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="538" y="49" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Nonce</text>
    <rect x="424" y="61" width="150" height="18" fill="#ffffff" stroke="#000000" stroke-width="0.75" />
    <text x="499" y="73" font-family="Courier New, monospace" font-size="8" text-anchor="middle">Tx Root | Witness Root</text>
    <text x="499" y="96" font-family="Times New Roman, serif" font-size="8.2" font-style="italic" text-anchor="middle">Retarget / 2,016 blk (U512)</text>
  </svg>
  <figcaption><strong>Figure 2.</strong> SHA3-512 Proof-of-Work block chain with deterministic integer difficulty retargeting and Median-Time-Past monotonicity.</figcaption>
</figure>

<p>Target block spacing is 150 seconds (2.5 minutes). Every 2,016 blocks (approximately 3.5 days), difficulty adjusts via pure integer <code>U512</code> arithmetic&mdash;eliminating cross-architecture floating-point drift&mdash;clamped within <span class="math-inline">[0.25&times;, 4.0&times;]</span> per retarget epoch. Every block timestamp must strictly exceed the Median-Time-Past (MTP) of the preceding 11 blocks and stay within the maximum future drift bound, preventing time-warp manipulation. Competing valid forks resolve strictly by heaviest cumulative <code>U256</code> chainwork with bounded atomic reorganizations.</p>

<h2>5. Network and Hybrid Post-Quantum Transport</h2>
<p>To prevent &ldquo;Harvest Now, Decrypt Later&rdquo; network surveillance while adhering to hybrid defense-in-depth, Supernova layers <code>HybridPqSession</code> (protocol v2) atop <code>libp2p 0.57</code>:</p>

<ol>
  <li><strong>Authenticated Hybrid Key Exchange:</strong> Both peers authenticate ephemeral <code>X25519</code> keys together with a NIST FIPS 203 <code>ML-KEM-1024</code> (NIST Level 5, <span class="math-inline"><em>k</em> = 4</span>; 1,568-byte encapsulation key and ciphertext) exchange under their long-term <code>ML-DSA-87</code> node identities [5].</li>
  <li><strong>Transcript-Bound Derivation:</strong> Classical and post-quantum shared secrets are combined with the full signed handshake transcript through domain-separated <code>SHA3-512</code> (<code>supernova-p2p-hybrid-x25519-mlkem1024-v2</code>), preserving confidentiality if either primitive remains unbroken.</li>
  <li><strong>Replay &amp; Eclipse Hardening:</strong> Directional <code>ChaCha20-Poly1305</code> AEAD session keys with strictly monotonic 64-bit sequence numbers reject replay and reflection, reinforced by ASN/IP-subnet peer diversity caps, bounded compact-block reconstruction, and commit-reveal mempool MEV protection.</li>
</ol>

<h2>6. Incentive and Supply Conservation</h2>
<p>Every coin enters circulation exclusively through open Proof-of-Work mining. The genesis block coinbase is unspendable, there is zero premine, zero foundation or investor allocation, and zero mandatory protocol tax: 100% of every block subsidy and transaction fee accrues directly to the block miner.</p>

<p>Let <span class="math-inline"><span class="math-var">h</span> &ge; 0</span> denote block height, <span class="math-inline"><span class="math-var">S</span><sub>0</sub> = 50 &times; 10<sup>8</sup></span> base units (50 NOVA, where <span class="math-inline">1 NOVA = 10<sup>8</sup></span> base units), and <span class="math-inline"><span class="math-var">H</span> = 420,000</span> blocks (&approx;2.0 years at <span class="math-inline"><span class="math-var">T</span><sub>block</sub> = 150 s</span>). The consensus block subsidy is:</p>

<div class="math-display">
  <span class="math-inline"><span class="math-var">R</span>(<span class="math-var">h</span>) =</span>
  <span class="cases-wrap">
    <span class="cases-brace">{</span>
    <span class="cases-rows">
      <span class="floor-wrap">
        <span class="floor-l"></span>
        <span class="frac">
          <span class="num"><span class="math-var">S</span><sub>0</sub></span>
          <span class="den">2<sup>&lfloor;<span class="math-var">h</span> / <span class="math-var">H</span>&rfloor;</sup></span>
        </span>
        <span class="floor-r"></span>
      </span>
      <span>if &lfloor;<span class="math-var">h</span> / <span class="math-var">H</span>&rfloor; &lt; 64</span>
      <span>0</span>
      <span>otherwise</span>
    </span>
  </span>
  <span class="eq-num">(2)</span>
</div>

<p>Summing across all halving eras produces an exact asymptotic supply ceiling strictly bounded by:</p>

<div class="math-display">
  <span class="sum-op">
    <span class="lim-top">&infin;</span>
    <span class="sigma">&sum;</span>
    <span class="lim-bot"><span class="math-var">h</span>=0</span>
  </span>
  <span><span class="math-var">R</span>(<span class="math-var">h</span>) &le; <span class="math-var">H</span> &middot; <span class="math-var">S</span><sub>0</sub></span>
  <span class="sum-op">
    <span class="lim-top">63</span>
    <span class="sigma">&sum;</span>
    <span class="lim-bot"><span class="math-var">e</span>=0</span>
  </span>
  <span>2<sup>&minus;<span class="math-var">e</span></sup> &lt; 2 &middot; 420,000 &middot; 50 NOVA = 42,000,000 NOVA</span>
  <span class="eq-num">(3)</span>
</div>

<table class="booktabs">
  <thead>
    <tr>
      <th>Parameter</th>
      <th>Consensus Value</th>
      <th>Enforcement Mechanism</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td>Maximum Supply Cap</td>
      <td>42,000,000 NOVA (4.2 &times; 10<sup>15</sup> units)</td>
      <td>Checked <code>u64</code>/<code>u128</code> math + <code>MonetarySupplyConservation.tla</code></td>
    </tr>
    <tr>
      <td>Initial Block Subsidy</td>
      <td>50 NOVA</td>
      <td>Coinbase validation (<code>coinbase.rs</code>)</td>
    </tr>
    <tr>
      <td>Halving Interval</td>
      <td>420,000 blocks (&approx;2.0 years)</td>
      <td>Integer bit-shift schedule (<code>units.rs</code>)</td>
    </tr>
    <tr>
      <td>Target Block Time</td>
      <td>150 seconds (2.5 minutes)</td>
      <td>2,016-block <code>U512</code> difficulty retarget</td>
    </tr>
    <tr>
      <td>Coinbase Maturity</td>
      <td>100 blocks (&approx;4.17 hours)</td>
      <td><code>CoinbaseMaturityEnforced</code> invariant</td>
    </tr>
    <tr>
      <td>Non-Miner / Tax Issuance</td>
      <td>0 NOVA (0% premine, 0% tax)</td>
      <td><code>ZeroNonMinerIssuance</code> invariant</td>
    </tr>
  </tbody>
  <caption><strong>Table 2.</strong> Canonical monetary policy parameters. Zero floating-point arithmetic is used in consensus accounting.</caption>
</table>

<h2>7. Timelocked Recovery Vaults</h2>
<p>Self-custody theft, physical coercion, and compromised automated signing agents threaten individual holders without justifying global reversible transactions that weaken base-layer settlement finality. Supernova provides opt-in <code>v3</code> Timelocked Recovery Vaults inspired by BIP-345 (<code>OP_VAULT</code>) [3]. A <code>v3</code> output script commits 38 bytes:</p>

<div class="code-block">[0x03][0x24][delay_blocks: u32 LE][vault_commitment: 32 bytes]
vault_commitment = SHA3-512("supernova-vault-v3" || SHA3-512(hot_pk)[..32] || SHA3-512(recovery_pk)[..32])[..32]</div>

<p>Consensus enforces two mutually exclusive spend paths on any confirmed <code>v3</code> UTXO:</p>
<ol>
  <li><strong>Path A &mdash; <code>HotTimelockedSpend</code> (<code>ML-DSA-65</code> or <code>ML-DSA-87</code>):</strong> Reveals <code>(hot_pk, recovery_pk_hash, signature)</code>, verifies the commitment and <code>vault_hot_sighash</code>, and enforces the block-height delay inequality:</li>
</ol>

<div class="math-display">
  <span>height<sub>current</sub> &ge; height<sub>confirm</sub> + delay<sub>blocks</sub></span>
  <span class="eq-num">(4)</span>
</div>

<ol start="2">
  <li><strong>Path B &mdash; <code>RecoverySweep</code> (0-Delay Offline <code>SLH-DSA-SHAKE-256s</code> or <code>ML-DSA-87</code>):</strong> Reveals <code>(hot_pk_hash, recovery_pk, signature)</code>, verifies the commitment and <code>vault_recovery_sighash</code>, and executes immediately with zero delay&mdash;sweeping funds to a fresh offline cold vault before an attacker&rsquo;s timelock can elapse.</li>
</ol>

<figure>
  <svg width="590" height="136" viewBox="0 0 590 136" xmlns="http://www.w3.org/2000/svg">
    <defs>
      <marker id="arr3" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="#000000" />
      </marker>
    </defs>
    <!-- Vault UTXO -->
    <rect x="8" y="34" width="166" height="68" fill="#ffffff" stroke="#000000" stroke-width="1.2" />
    <text x="91" y="51" font-family="Times New Roman, serif" font-size="10.2" font-weight="bold" text-anchor="middle">v3 Recovery Vault UTXO</text>
    <line x1="8" y1="57" x2="174" y2="57" stroke="#000000" stroke-width="0.75" />
    <text x="91" y="72" font-family="Courier New, monospace" font-size="8.2" text-anchor="middle">delay_blocks (u32 LE)</text>
    <text x="91" y="88" font-family="Courier New, monospace" font-size="8.2" text-anchor="middle">H(hot_pk || recovery_pk)</text>

    <!-- Upper Path A -->
    <path d="M 174 52 L 220 52 L 220 30 L 254 30" fill="none" stroke="#000000" stroke-width="1" marker-end="url(#arr3)" />
    <rect x="256" y="8" width="174" height="44" fill="#ffffff" stroke="#000000" stroke-width="1" />
    <text x="343" y="24" font-family="Times New Roman, serif" font-size="9.5" font-weight="bold" text-anchor="middle">Path A: HotTimelockedSpend</text>
    <text x="343" y="39" font-family="Courier New, monospace" font-size="7.9" text-anchor="middle">ML-DSA &middot; h &ge; confirm + delay</text>
    <line x1="430" y1="30" x2="462" y2="30" stroke="#000000" stroke-width="1" marker-end="url(#arr3)" />
    <rect x="464" y="12" width="118" height="36" fill="#ffffff" stroke="#000000" stroke-width="0.9" />
    <text x="523" y="28" font-family="Times New Roman, serif" font-size="9.2" text-anchor="middle">Normal Spend</text>
    <text x="523" y="40" font-family="Times New Roman, serif" font-size="8" font-style="italic" text-anchor="middle">(after timelock)</text>

    <!-- Lower Path B -->
    <path d="M 174 84 L 220 84 L 220 106 L 254 106" fill="none" stroke="#000000" stroke-width="1.2" marker-end="url(#arr3)" />
    <rect x="256" y="84" width="174" height="44" fill="#ffffff" stroke="#000000" stroke-width="1.2" />
    <text x="343" y="100" font-family="Times New Roman, serif" font-size="9.5" font-weight="bold" text-anchor="middle">Path B: RecoverySweep</text>
    <text x="343" y="115" font-family="Courier New, monospace" font-size="7.9" text-anchor="middle">SLH-DSA-256s &middot; 0-block delay</text>
    <line x1="430" y1="106" x2="462" y2="106" stroke="#000000" stroke-width="1.2" marker-end="url(#arr3)" />
    <rect x="464" y="88" width="118" height="36" fill="#ffffff" stroke="#000000" stroke-width="1.2" />
    <text x="523" y="104" font-family="Times New Roman, serif" font-size="9.2" font-weight="bold" text-anchor="middle">Cold Vault Sweep</text>
    <text x="523" y="116" font-family="Times New Roman, serif" font-size="8" font-style="italic" text-anchor="middle">(instant clawback)</text>
  </svg>
  <figcaption><strong>Figure 3.</strong> Consensus-enforced <code>v3</code> Timelocked Recovery Vault. Owners may delegate a bounded <code>ML-DSA</code> hot key (including to autonomous agents) while retaining an offline hash-only <code>SLH-DSA</code> recovery key.</figcaption>
</figure>

<h2>8. Cross-Chain Atomic Swaps and Payment Channels</h2>
<p>To eliminate custodial bridge risk when migrating from Bitcoin to post-quantum custody, Supernova implements a SHA-256 Hash Time-Locked Contract (HTLC) Liquidity Router natively compatible with Bitcoin <code>OP_SHA256</code> P2WSH scripts. The Bitcoin holder generates a 32-byte secret preimage <span class="math-var">S</span> locally, computes <span class="math-inline"><span class="math-var">H</span> = SHA-256(<span class="math-var">S</span>)</span>, and locks BTC under hashlock <span class="math-var">H</span> with refund timelock <span class="math-inline"><span class="math-var">T</span><sub>BTC</sub></span> (e.g., 144 Bitcoin blocks, &approx;24 hours). A liquidity maker locks quoted NOVA under identical hashlock <span class="math-var">H</span> with an asymmetric shorter timelock <span class="math-inline"><span class="math-var">T</span><sub>NOVA</sub> = <span class="math-var">T</span><sub>BTC</sub> / 2</span> (e.g., 288 Supernova blocks, &approx;12 hours). Claiming NOVA reveals <span class="math-var">S</span> on-chain&mdash;optionally settling directly into a <code>v2</code> cold vault or <code>v3</code> recovery vault&mdash;enabling the maker to atomically claim BTC. If either party stalls, both legs refund cleanly after timeout.</p>

<figure>
  <svg width="590" height="128" viewBox="0 0 590 128" xmlns="http://www.w3.org/2000/svg">
    <defs>
      <marker id="arr4" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="#000000" />
      </marker>
    </defs>
    <!-- Column headers -->
    <rect x="8" y="6" width="128" height="24" fill="#ffffff" stroke="#000000" stroke-width="1" />
    <text x="72" y="21" font-family="Times New Roman, serif" font-size="9.5" font-weight="bold" text-anchor="middle">BTC Holder (secret S)</text>
    <rect x="230" y="6" width="130" height="24" fill="#ffffff" stroke="#000000" stroke-width="1" />
    <text x="295" y="21" font-family="Times New Roman, serif" font-size="9.5" font-weight="bold" text-anchor="middle">Bitcoin / Supernova L1</text>
    <rect x="454" y="6" width="128" height="24" fill="#ffffff" stroke="#000000" stroke-width="1" />
    <text x="518" y="21" font-family="Times New Roman, serif" font-size="9.5" font-weight="bold" text-anchor="middle">Liquidity Maker</text>

    <!-- Lifelines -->
    <line x1="72" y1="30" x2="72" y2="122" stroke="#000000" stroke-width="0.7" stroke-dasharray="3,3" />
    <line x1="295" y1="30" x2="295" y2="122" stroke="#000000" stroke-width="0.7" stroke-dasharray="3,3" />
    <line x1="518" y1="30" x2="518" y2="122" stroke="#000000" stroke-width="0.7" stroke-dasharray="3,3" />

    <!-- Step 1 -->
    <line x1="72" y1="48" x2="291" y2="48" stroke="#000000" stroke-width="1" marker-end="url(#arr4)" />
    <text x="182" y="44" font-family="Courier New, monospace" font-size="8" text-anchor="middle">1. Lock BTC (H=SHA256(S), T_BTC)</text>

    <!-- Step 2 -->
    <line x1="518" y1="70" x2="299" y2="70" stroke="#000000" stroke-width="1" marker-end="url(#arr4)" />
    <text x="408" y="66" font-family="Courier New, monospace" font-size="8" text-anchor="middle">2. Lock NOVA (H, T_NOVA=T_BTC/2)</text>

    <!-- Step 3 -->
    <line x1="295" y1="92" x2="76" y2="92" stroke="#000000" stroke-width="1.1" marker-end="url(#arr4)" />
    <text x="182" y="88" font-family="Courier New, monospace" font-size="8" text-anchor="middle">3. Reveal S &rarr; Claim NOVA (v2/v3)</text>

    <!-- Step 4 -->
    <line x1="295" y1="114" x2="514" y2="114" stroke="#000000" stroke-width="1.1" marker-end="url(#arr4)" />
    <text x="408" y="110" font-family="Courier New, monospace" font-size="8" text-anchor="middle">4. Use revealed S &rarr; Claim BTC</text>
  </svg>
  <figcaption><strong>Figure 4.</strong> Non-custodial cross-chain BTC &rarr; NOVA SHA-256 HTLC atomic swap with asymmetric refund timelocks.</figcaption>
</figure>

<p>For high-frequency retail payments, Supernova integrates a native Post-Quantum Lightning Network built atop malleability-free SegWit UTXOs, supporting bi-directional channels, post-quantum HTLCs, onion-routed multi-hop forwarding, and watchtower breach remediation with sub-500 ms settlement and horizontal capacity exceeding 10,000&ndash;100,000+ TPS.</p>

<h2>9. Verifiable Clean-Energy Accounting</h2>
<p>Supernova decouples environmental accountability from monetary issuance. Rather than imposing a consensus-level tax or inflationary reward bonus&mdash;either of which would distort Proof-of-Work neutrality&mdash;Supernova provides three voluntary, cryptographically auditable layers: (i) regional hardware-efficiency (J/TH) and grid carbon-intensity telemetry mapped to WattTime, IFI, and IEA datasets; (ii) decentralized bonded <code>ML-DSA</code> green oracle committees that verify Renewable Energy Certificates (RECs) and carbon-credit retirements using epoch-bound attestations, certificate nullifier sets preventing double counting, and provable slashing; and (iii) opt-in offset retirement receipts allowing miners, pools, and applications to prove a net carbon-negative footprint while 100% of block subsidies remain strictly miner-directed.</p>

<h2>10. Formal Verification, Implementation and Performance</h2>
<p>Supernova catalogs 85 state machines across consensus, cryptography, Lightning, atomic swaps, wallet, miner, and node modules in <code>specs/registry.json</code>, backed by 13 executable TLA+ specifications checked via zero-Java Rust-native <code>everystate</code> (40/40 automated proofs, broken-mutation counterexamples, and Rust execution conformance traces). Both <code>supernova-core</code> and <code>supernova-node</code> strictly deny <code>clippy::unwrap_used</code>, <code>expect_used</code>, <code>panic</code>, <code>unreachable</code>, <code>todo</code>, and <code>unimplemented</code> outside tests (ADR-0009), preventing remote crash-DoS vulnerabilities from malformed network frames. Release builds follow deterministic reproducible build instructions, and a read-only Model Context Protocol server (<code>supernova-mcp</code>) enables non-custodial inspection by AI agents with zero private-key access.</p>

<table class="booktabs tight-table">
  <thead>
    <tr>
      <th>TLA+ Specification</th>
      <th>Key Safety / Liveness Invariants Verified</th>
      <th>Proof Artifacts</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td><code>ConsensusForkChoice.tla</code></td>
      <td><code>HeaviestWorkWins</code>, <code>NoUnboundedReorg</code>, <code>DifficultyWithinBounds</code>, <code>TimestampsMonotonicMTP</code></td>
      <td>Spec + Broken + Trace</td>
    </tr>
    <tr>
      <td><code>MonetarySupplyConservation.tla</code></td>
      <td><code>HardCapNeverExceeded</code>, <code>ZeroNonMinerIssuance</code>, <code>CoinbaseMaturityEnforced</code>, <code>NoUtxoDoubleSpend</code></td>
      <td>Spec + Broken + Trace</td>
    </tr>
    <tr>
      <td><code>RecoveryVault.tla</code></td>
      <td><code>HotNeverSpendsBeforeDelay</code>, <code>MutualExclusionTerminal</code>, <code>RecoveryKeyImmutable</code></td>
      <td>Spec + Broken + Trace</td>
    </tr>
    <tr>
      <td><code>LightningChannel</code> &amp; <code>AtomicSwapHTLC</code></td>
      <td><code>FundsConserved</code>, <code>NoSplitBrain</code>, <code>MutualExclusionOutcome</code>, <code>ExpiredIsRefundable</code></td>
      <td>2 Specs + Broken + Traces</td>
    </tr>
    <tr>
      <td><code>WalletKeystoreUtxo</code> &amp; <code>KeyRotation</code></td>
      <td><code>NoAuthBypassReinit</code>, <code>SpentIsTerminal</code>, <code>RevokedNeverVerifies</code>, <code>NoActiveInHistory</code></td>
      <td>2 Specs + Broken + Traces</td>
    </tr>
    <tr>
      <td><code>OracleSlashing</code> &amp; <code>GreenOracleRegistry</code></td>
      <td><code>SlashedAtMostOnce</code>, <code>NeverSlashedBeforeGrace</code>, <code>OverturnedNeverSlashes</code>, <code>EpochBoundAttestation</code></td>
      <td>2 Specs + Broken + Traces</td>
    </tr>
    <tr>
      <td><code>Miner</code> &amp; <code>Node*</code> (4 specs)</td>
      <td><code>SingleActiveSession</code>, <code>StoppingEventuallyExits</code>, <code>NoMetricsStopDeadlock</code>, <code>NoLostDirtyOnSaveError</code></td>
      <td>4 Specs + 5 Broken + Traces</td>
    </tr>
  </tbody>
  <caption><strong>Table 3.</strong> Summary of formally verified state machines checked continuously via <code>./scripts/verify-specs.sh</code> (40/40 checks).</caption>
</table>

<p>From Equation (1) with <code>MAX_BLOCK_WEIGHT = 16,000,000 WU</code> and 150-second block spacing, Table 4 summarizes sustained base-layer throughput, prunable witness share, and 8-core full-block verification latency across all spend tiers, followed by a structural comparison in Table 5.</p>

<table class="booktabs tight-table">
  <thead>
    <tr>
      <th>Spend Tier (1-in-2-out Tx)</th>
      <th class="num-col">Weight</th>
      <th class="num-col">Wire Size</th>
      <th class="num-col">Prunable</th>
      <th class="num-col">Tx / Block</th>
      <th class="num-col">Sustained TPS</th>
      <th class="num-col">8-Core Verify</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td><code>v0</code> ML-DSA-65 (NIST L3 hot)</td>
      <td class="num-col">5,813 WU</td>
      <td class="num-col">5,402 B</td>
      <td class="num-col">97.5%</td>
      <td class="num-col">2,752</td>
      <td class="num-col">18.35 TPS</td>
      <td class="num-col">~0.09 s</td>
    </tr>
    <tr>
      <td><code>v1</code> ML-DSA-87 (NIST L5 default)</td>
      <td class="num-col">7,771 WU</td>
      <td class="num-col">7,360 B</td>
      <td class="num-col">98.1%</td>
      <td class="num-col">2,058</td>
      <td class="num-col">13.72 TPS</td>
      <td class="num-col">~0.11 s</td>
    </tr>
    <tr>
      <td><code>v2</code> SLH-DSA-256s (zero-lattice)</td>
      <td class="num-col">30,408 WU</td>
      <td class="num-col">29,997 B</td>
      <td class="num-col">99.5%</td>
      <td class="num-col">526</td>
      <td class="num-col">3.51 TPS</td>
      <td class="num-col">~0.22 s</td>
    </tr>
    <tr>
      <td><code>v3</code> Recovery Vault (Hot / Sweep)</td>
      <td class="num-col">7,867 / 30,504</td>
      <td class="num-col">7.4 / 30.1 KB</td>
      <td class="num-col">98.0 / 99.5%</td>
      <td class="num-col">2,033 / 524</td>
      <td class="num-col">13.55 / 3.50</td>
      <td class="num-col">~0.11 / 0.22 s</td>
    </tr>
    <tr>
      <td>Batched Payout (1 <code>v1</code> &rarr; 50 outs)</td>
      <td class="num-col">16,027 WU</td>
      <td class="num-col">9,424 B</td>
      <td class="num-col">76.6%</td>
      <td class="num-col">998 (49,900)</td>
      <td class="num-col">332.7 pays/s</td>
      <td class="num-col">~0.06 s</td>
    </tr>
    <tr>
      <td>Post-Quantum Lightning L2</td>
      <td class="num-col">Off-chain</td>
      <td class="num-col">P2P channel</td>
      <td class="num-col">N/A</td>
      <td class="num-col">Unbounded</td>
      <td class="num-col">10k&ndash;100k+ TPS</td>
      <td class="num-col">&lt;500 ms</td>
    </tr>
  </tbody>
  <caption><strong>Table 4.</strong> Base-layer weight, witness prunability, throughput, and parallel verification performance.</caption>
</table>

<table class="booktabs tight-table">
  <thead>
    <tr>
      <th>Dimension</th>
      <th>Supernova (NOVA)</th>
      <th>Bitcoin (BTC)</th>
      <th>Ethereum (ETH)</th>
      <th>Quantus (QTC)</th>
      <th>Nockchain (NOCK)</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td>Consensus &amp; State</td>
      <td>SHA3-512 PoW &middot; UTXO</td>
      <td>SHA-256 PoW &middot; UTXO</td>
      <td>PoS &middot; Account</td>
      <td>Poseidon2 PoW &middot; Acct</td>
      <td>Tip5 ZK-PoW &middot; eUTXO</td>
    </tr>
    <tr>
      <td>PQ Signatures</td>
      <td>ML-DSA + SLH-DSA</td>
      <td>None (ECDSA/Schnorr)</td>
      <td>None (ECDSA/BLS)</td>
      <td>ML-DSA (lattice only)</td>
      <td>Cheetah EC (classical)</td>
    </tr>
    <tr>
      <td>Zero-Lattice Vault</td>
      <td>Yes (<code>v2</code>/<code>v3</code> SLH-DSA)</td>
      <td>No</td>
      <td>No</td>
      <td>No</td>
      <td>No (v1)</td>
    </tr>
    <tr>
      <td>P2P Encryption</td>
      <td>X25519 + ML-KEM-1024</td>
      <td>Classical BIP324</td>
      <td>Classical</td>
      <td>ML-KEM P2P</td>
      <td>Classical libp2p</td>
    </tr>
    <tr>
      <td>Upgrade Model</td>
      <td>Bitcoin-style forks</td>
      <td>Bitcoin-style forks</td>
      <td>Social PoS</td>
      <td>Substrate Wasm</td>
      <td>Bitcoin-style forks</td>
    </tr>
    <tr>
      <td>Sustained L1 TPS</td>
      <td>13.7&ndash;18.4 TPS</td>
      <td>~4&ndash;7 TPS</td>
      <td>~15&ndash;30 TPS</td>
      <td>~430 TPS (test)</td>
      <td>~5&ndash;20 TPS</td>
    </tr>
  </tbody>
  <caption><strong>Table 5.</strong> Architectural comparison across Layer-1 consensus, post-quantum custody, and upgrade governance.</caption>
</table>

<p><em>Pre-Mainnet Disclosures.</em> Supernova is undergoing multi-node staging soak testing ahead of Mainnet Genesis (scheduled for January 3, 2027, 18:15 UTC). Real-world hashrate decentralization and liquidity begin at genesis. At launch, open-source software development is stewarded by its independent creator with zero foundation or VC reserve; independent third-party cryptography and consensus audits remain a planned post-soak milestone.</p>

<h2>11. Conclusion</h2>
<p>We have proposed and implemented a peer-to-peer electronic cash system engineered for multi-decade post-quantum security without sacrificing UTXO simplicity, home full-node verifiability, or monetary neutrality. Starting from genesis with SHA3-512 Proof-of-Work, Segregated Witness pruning, versioned NIST <code>ML-DSA</code> and zero-lattice <code>SLH-DSA</code> descriptors, consensus-enforced <code>v3</code> timelocked recovery vaults, and hybrid <code>X25519 + ML-KEM-1024</code> transport, Supernova preserves verifiable hard money across both quantum and cryptanalytic transitions. All rules are enforced solely by independent nodes running reproducible, formally verified open-source software.</p>

<h2>References</h2>
<ol class="references">
  <li>[1] S. Nakamoto, &ldquo;Bitcoin: A Peer-to-Peer Electronic Cash System,&rdquo; 2008.</li>
  <li>[2] E. Lombrozo, J. Lau, and P. Wuille, &ldquo;BIP-141: Segregated Witness (Consensus Layer),&rdquo; 2015.</li>
  <li>[3] J. O&rsquo;Beirne, &ldquo;BIP-345: OP_VAULT,&rdquo; 2023.</li>
  <li>[4] NIST, &ldquo;FIPS 202: SHA-3 Standard (Permutation-Based Hash and Extendable-Output Functions),&rdquo; 2015.</li>
  <li>[5] NIST, &ldquo;FIPS 203: Module-Lattice-Based Key-Encapsulation Mechanism Standard (ML-KEM),&rdquo; 2024.</li>
  <li>[6] NIST, &ldquo;FIPS 204: Module-Lattice-Based Digital Signature Standard (ML-DSA),&rdquo; 2024.</li>
  <li>[7] NIST, &ldquo;FIPS 205: Stateless Hash-Based Digital Signature Standard (SLH-DSA),&rdquo; 2024.</li>
  <li>[8] CIRG, &ldquo;Statement #1: Initial Assessment of Anthropic&rsquo;s Findings on Lattice Cryptography,&rdquo; cirg.org/statements/1/, Nov. 2026.</li>
  <li>[9] Anthropic, &ldquo;Formal Math: Lattice Cryptography Papers and Lean 4 Formalizations,&rdquo; github.com/anthropics/formal-math, Nov. 2026.</li>
</ol>

</body>
</html>
"""


def find_chrome() -> str:
    candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        shutil.which("google-chrome"),
        shutil.which("chromium"),
        shutil.which("chromium-browser"),
    ]
    for c in candidates:
        if c and Path(c).exists():
            return c
    raise RuntimeError("No Chrome/Chromium executable found to render PDF.")


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    docs_dir = repo_root / "docs"
    html_path = docs_dir / "supernova_whitepaper_v2.html"
    pdf_path = docs_dir / "supernova_whitepaper_v2.0.pdf"

    html_path.write_text(HTML_CONTENT, encoding="utf-8")
    chrome = find_chrome()

    cmd = [
        chrome,
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--no-pdf-header-footer",
        f"--print-to-pdf={pdf_path}",
        html_path.as_uri(),
    ]
    result = subprocess.run(cmd, capture_output=True, text=True)
    if result.returncode != 0 or not pdf_path.exists():
        print("Chrome PDF export failed:", result.stderr, file=sys.stderr)
        return 1

    print(f"Generated {pdf_path} ({pdf_path.stat().st_size:,} bytes)")

    web_pdf = (
        repo_root.parent
        / "supernova-web"
        / "public"
        / "docs"
        / "nova-docs"
        / "whitepaper"
        / "supernova_whitepaper_v2.0.pdf"
    )
    if web_pdf.parent.exists():
        shutil.copy2(pdf_path, web_pdf)
        print(f"Copied to {web_pdf} ({web_pdf.stat().st_size:,} bytes)")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
