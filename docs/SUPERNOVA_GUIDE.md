# Supernova Complete Guide
## 🚀 **PRODUCTION READY - VERSION 1.0.0-RC2**

This guide provides detailed instructions for setting up a **production-ready** Supernova blockchain node, participating in mining, and conducting transactions on the network. 

**Supernova v1.0.0-RC4** combines quantum-resistant cryptography with environmental consciousness for a secure, sustainable blockchain that is now **ready for production deployment**.

### **Key Features - All Operational:**
- ✅ **Quantum-Resistant Security**: Post-quantum cryptographic protection
- ✅ **Environmental Leadership**: Complete ESG compliance and green mining incentives
- ✅ **Lightning Network**: Layer-2 scaling solution fully operational
- ✅ **Advanced Security**: Multi-vector attack protection systems
- ✅ **Enterprise Monitoring**: Production-grade observability and disaster recovery

## Table of Contents
- [System Requirements](#system-requirements)
- [Quick Start Guide](#quick-start-guide)
- [Detailed Installation](#detailed-installation)
  - [From Source](#from-source)
  - [Using Docker](#using-docker)
- [Node Configuration](#node-configuration)
  - [Basic Configuration](#basic-configuration)
  - [Networking Options](#networking-options)
  - [Storage Settings](#storage-settings)
  - [Advanced Options](#advanced-options)
- [Running Your Node](#running-your-node)
  - [Command Line Options](#command-line-options)
  - [Using Systemd Service](#using-systemd-service)
  - [Node Monitoring](#node-monitoring)
- [Mining Setup](#mining-setup)
  - [Built-in Mining](#built-in-mining)
  - [External Miner Setup](#external-miner-setup)
  - [Mining Pool Configuration](#mining-pool-configuration)
  - [Environmental Reporting](#environmental-reporting)
- [Wallet Operations](#wallet-operations)
  - [Creating a Wallet](#creating-a-wallet)
  - [Securing Your Wallet](#securing-your-wallet)
  - [Quantum-Resistant Addresses](#quantum-resistant-addresses)
- [Transactions](#transactions)
  - [Creating Transactions](#creating-transactions)
  - [Monitoring Transaction Status](#monitoring-transaction-status)
  - [Fee Optimization](#fee-optimization)
- [Lightning Network](#lightning-network)
  - [Setting Up Lightning](#setting-up-lightning)
  - [Opening Channels](#opening-channels)
  - [Lightning Payments](#lightning-payments)
- [Security Best Practices](#security-best-practices)
- [Maintenance and Troubleshooting](#maintenance-and-troubleshooting)
- [Appendix: API Reference](#appendix-api-reference)

## System Requirements

### Minimum Requirements (Development/Testing)
- **CPU**: 4 cores
- **RAM**: 8 GB
- **Storage**: 100 GB SSD
- **Network**: 10 Mbps, stable connection
- **Operating System**: Ubuntu 20.04+, Debian 11+, or CentOS 8+

### Recommended Requirements (Production)
- **CPU**: 16+ cores
- **RAM**: 32+ GB
- **Storage**: 1+ TB NVMe SSD
- **Network**: 100+ Mbps, low-latency connection
- **Operating System**: Ubuntu 22.04 LTS

### Mining Node Requirements
- **CPU**: 16+ cores optimized for mining
- **RAM**: 16+ GB
- **Storage**: 500+ GB NVMe SSD
- **GPU**: Optional but beneficial for mining performance
- **Network**: 100+ Mbps, low-latency connection

## Quick Start Guide

For those familiar with blockchain node operation who want to get started quickly with **production-ready supernova v1.0.0-BETA**:

```bash
# Clone repository
git clone https://github.com/Carbon-Twelve-C12/supernova.git
cd supernova

# Build production-ready version
cargo build --release

# Verify build success (should show v1.0.0-RC4)
./target/release/supernova --version

# Create configuration
mkdir -p ~/.supernova/config
cp config/node.example.toml ~/.supernova/config/node.toml

# Edit configuration (update reward_address for mining)
nano ~/.supernova/config/node.toml

# Start the production-ready node
./target/release/supernova
```

## Detailed Installation

### From Source

Building Supernova from source code provides the most flexibility and ensures you're running the exact code you expect.

1. **Install Dependencies**

```bash
# Ubuntu/Debian
sudo apt update
sudo apt install -y build-essential pkg-config libssl-dev git curl

# CentOS/RHEL
sudo dnf install -y gcc make openssl-devel git curl
```

2. **Install Rust**

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source $HOME/.cargo/env
```

3. **Clone and Build Supernova**

```bash
git clone https://github.com/Carbon-Twelve-C12/supernova.git
cd supernova
cargo build --release
```

4. **Create Required Directories**

```bash
mkdir -p ~/.supernova/{config,data,backups}
```

5. **Configure Your Node**

```bash
cp config/node.example.toml ~/.supernova/config/node.toml
nano ~/.supernova/config/node.toml
```

### Using Docker

Docker simplifies deployment and ensures consistent environments across different systems.

1. **Install Docker**

```bash
curl -fsSL https://get.docker.com -o get-docker.sh
sudo sh get-docker.sh
sudo usermod -aG docker $USER
```

2. **Get Supernova Docker Image**

```bash
docker pull ghcr.io/carbon-twelve-c12/supernova:latest
```

3. **Create Configuration Directory**

```bash
mkdir -p ~/supernova/{config,data,backups}
curl -o ~/supernova/config/node.toml https://raw.githubusercontent.com/username/supernova/main/config/node.example.toml
```

4. **Edit Configuration**

```bash
nano ~/supernova/config/node.toml
```

5. **Run Supernova Node**

```bash
docker run -d --name supernova-node \
  -p 8000:8000 -p 9000:9000 \
  -v ~/supernova/config:/app/config \
  -v ~/supernova/data:/app/data \
  -v ~/supernova/backups:/app/backups \
  ghcr.io/carbon-twelve-c12/supernova:latest
```

## Node Configuration

### Basic Configuration

Edit `~/.supernova/config/node.toml` with the following essential settings:

```toml
[node]
chain_id = "supernova-mainnet"  # Network to join (mainnet, testnet, etc.)
environment = "Production"      # Development, Testnet, or Production
log_level = "info"              # Logging verbosity (debug, info, warn, error)

[network]
listen_addr = "/ip4/0.0.0.0/tcp/8000"  # Network listening address
max_peers = 50                         # Maximum peer connections

[storage]
db_path = "~/.supernova/data"          # Blockchain database location
```

### Networking Options

For optimal network connectivity:

```toml
[network]
# Add well-known bootstrap nodes
bootstrap_nodes = [
    "/ip4/203.0.113.1/tcp/8000/p2p/QmRZf8wnY2HbQP4h6jtKnHBuEF3V59uCnYx9winHcwUwNX",
    "/ip4/203.0.113.2/tcp/8000/p2p/QmP7HvWHJwJmPWGHH1XtKuKCrFCbjCSRHZ6bA8n5QkRfzC"
]
# For servers behind NAT
external_addr = "/ip4/your.public.ip/tcp/8000"
# For better peer selection
prefer_ipv6 = false
enable_upnp = true
```

### Storage Settings

Optimize storage for performance:

```toml
[storage]
enable_compression = true     # Compress blockchain data
cache_size = 1073741824       # Cache size (1 GB)
max_open_files = 1000         # Database file handles
block_cache_size = 268435456  # Block cache size (256 MB)
```

### Advanced Options

For experienced operators:

```toml
[advanced]
# Enable quantum signature verification
quantum_resistant_verification = true
# Quantum signature scheme (Dilithium, Falcon, Sphincs)
quantum_signature_scheme = "Dilithium"
# Security level (1-5, higher is more secure but slower)
quantum_security_level = 3
```

## Running Your Node

### Command Line Options

Start your node with appropriate options:

```bash
# Basic node start
./target/release/node

# With custom config location
./target/release/node --config /path/to/config.toml

# With block import
./target/release/node --import-blocks /path/to/blocks.dat

# With log level override
./target/release/node --log-level debug

# Start with mining enabled
./target/release/node --mine
```

### Using Systemd Service

For production environments, create a systemd service:

1. **Create Service File**

```bash
sudo nano /etc/systemd/system/supernova.service
```

2. **Add Configuration**

```ini
[Unit]
Description=Supernova Blockchain Node
After=network.target

[Service]
Type=simple
User=YOUR_USERNAME
ExecStart=/path/to/supernova/target/release/node
WorkingDirectory=/home/YOUR_USERNAME
Restart=on-failure
LimitNOFILE=65535

[Install]
WantedBy=multi-user.target
```

3. **Enable and Start Service**

```bash
sudo systemctl daemon-reload
sudo systemctl enable supernova
sudo systemctl start supernova
```

4. **Check Status**

```bash
sudo systemctl status supernova
```

### Node Monitoring

Monitor your node's health and performance:

```bash
# View logs
sudo journalctl -u supernova -f

# Check sync status through API
curl -s http://localhost:9000/api/v1/status | jq

# Monitor system resources
htop -p $(pgrep node)

# Set up Prometheus monitoring
# Access metrics at http://your-node-ip:9000/metrics
```

## Mining Setup

### Built-in Mining

Enable the built-in miner for solo mining:

1. **Update Configuration**

```toml
[mining]
enable = true                     # Enable built-in mining
threads = 8                       # Number of mining threads
reward_address = "nova1..."       # Your Supernova Bech32m payout address
```

2. **Restart Node**

```bash
sudo systemctl restart supernova
```

3. **Monitor Mining**

```bash
# Check mining status
curl -s http://localhost:9000/api/v1/mining/status | jq

# View mining stats
curl -s http://localhost:9000/api/v1/mining/stats | jq
```

### Standalone Solo Miner (`supernova-miner`)

Supernova v1.0 launches with fair-launch SHA3-512 Proof-of-Work solo mining via the bundled `supernova-miner` binary:

1. **Build `supernova-miner` from the workspace**

```bash
git clone https://github.com/Carbon-Twelve-C12/supernova.git
cd supernova
cargo build --release -p miner --bin supernova-miner
```

2. **Generate a Mainnet (`nova1...`) Payout Address**

```bash
./target/release/supernova-wallet --network mainnet init
```

3. **Start Solo Mining Against Your Node RPC**

The miner reads the node API key from the environment. Do not pass it with `--api-key`: other users of the machine can read the arguments of a running program.

```bash
export SUPERNOVA_API_KEY=<your-node-api-key>
./target/release/supernova-miner \
  --rpc-url http://127.0.0.1:8332 \
  --address nova1... \
  --threads 8
```

`supernova-miner` automatically polls `getbestblockhash` every 2 seconds to abort stale templates immediately when a new network block arrives, and rolls header timestamps safely if fast hardware exhausts a 32-bit nonce slice.

### Pool Mining (Stratum V2)

Dedicated Stratum pool software (`supernova-pool` + `--pool` worker mode) is under active testing alongside solo `getblocktemplate` mining ahead of Mainnet Genesis so launch-day mining is open and permissionless for both solo and pool miners.

### Environmental Reporting

Configure your environmental settings for green mining incentives:

1. **Enable Environmental Reporting**

```toml
[environmental]
reporting_enabled = true            # Enable environmental reporting
energy_source = "mixed"             # Energy source type
renewable_percentage = 75           # Percentage from renewable sources
carbon_offset = true                # Whether you use carbon offsets
region = "US-CA"                    # Your region code

# Optional verification details
[environmental.verification]
provider = "GreenCertProvider"      # Verification provider
certificate_id = "GCP-123456"       # Energy certificate ID
verification_url = "https://example.com/verify/GCP-123456"
```

2. **Get Fee Discounts**

Verified green miners may receive fee discounts on the network.

## Wallet Operations

### Creating a Wallet

```bash
./target/release/supernova-wallet --network mainnet init
```

`init` prints a 24-word recovery phrase and stores the wallet, encrypted with your passphrase, in
`~/.supernova/pq-wallet`. Set the passphrase with `SUPERNOVA_WALLET_PASSPHRASE` rather than on the
command line, where other users of the machine can read it.

Write the 24 words down on paper and keep them offline. Anyone who has them can spend your funds.
`supernova-wallet show-recovery-phrase` prints them again.

### Securing Your Wallet

1. **Back up the encrypted wallet directory**

```bash
./target/release/supernova-wallet backup --output ~/wallet-backup-$(date +%Y%m%d)
```

2. **Restore from the recovery phrase**

```bash
# Asks for the words, then finds every address that holds coins on your node
./target/release/supernova-wallet --wallet-dir ~/restored-wallet restore --scan
```

Your node lists only coins that are still unspent, and every payment uses up one address index for
its change. The scan looks 1,000 unused indexes ahead for change. If coins are missing, restore into a
fresh directory with a larger `--count`; `show-recovery-phrase` prints how many indexes a wallet uses.

3. **Restore a v3 Recovery Vault**

The 24 words are not enough for a vault. You also need the three numbers that `create-vault`
prints, so write them down with the words:

```bash
./target/release/supernova-wallet restore-vault \
  --hot-index <n> --recovery-index <n> --delay-blocks <n>
```

Try a restore with a small amount before you rely on it. There is no hardware wallet support.

### Quantum-Resistant Addresses

1. **Generate Address**

```bash
# ML-DSA-87 (default)
./target/release/supernova-wallet new-address

# SLH-DSA-256s, for cold storage
./target/release/supernova-wallet new-address --scheme slhdsa256s
```

2. **List Addresses**

```bash
./target/release/supernova-wallet list
```

## Transactions

### Creating Transactions

Send `SNV` on the Supernova network using post-quantum NIST ML-DSA / SLH-DSA signatures:

1. **Check Balance & UTXOs**

```bash
./target/release/supernova-wallet --rpc-url http://127.0.0.1:8332 balance
./target/release/supernova-wallet --rpc-url http://127.0.0.1:8332 list-unspent
```

2. **Send SNV**

```bash
./target/release/supernova-wallet \
  --rpc-url http://127.0.0.1:8332 \
  send --to nova1... --amount 5.0 --fee-rate 1000
```

3. **Create & Spend a `v3` Timelocked Recovery Vault**

```bash
# Create vault (576 blocks ~ 24h hot-key delay, 0-delay SLH-DSA-256s recovery sweep)
./target/release/supernova-wallet create-vault --delay-blocks 576 --label treasury

# Spend via hot ML-DSA-87 key after timelock matures
./target/release/supernova-wallet spend-vault --vault nova1... --to nova1...

# Emergency 0-delay sweep via the SLH-DSA-256s recovery key. This wallet keeps the recovery key
# in the same directory as the hot key, so it does not protect against theft of the wallet itself
./target/release/supernova-wallet recovery-sweep --vault nova1... --to nova1...
```

### Monitoring Transaction Status

Inspect confirmations, witness descriptors, and UTXO status in the live block explorer at `https://supernovanetwork.xyz/testnet/explorer` (or query `gettransaction` / `getrawtransaction` via node JSON-RPC).

### Fee Optimization

Pass `--fee-rate <base_units_per_vbyte>` to `send`, `spend-vault`, or `recovery-sweep`:

```bash
./target/release/supernova-wallet send --to nova1... --amount 5.0 --fee-rate 1500
```

### If a Payment Is Reported as Failed

A node can take a payment although its answer is an error or never arrives. Repeat the same `send`
command: the new payment spends the same coin, so only one of the two can confirm. If that coin is
gone, `send` stops: the first payment was paid after all, or another payment used its coin. Look up
the TxID it prints, and add `--pay-again` only if a new payment is still wanted.

## Lightning Network

### Setting Up Lightning

Enable fast, off-chain transactions with Lightning:

1. **Initialize Lightning**

```bash
./target/release/lightning init
```

2. **Configure Lightning Node**

```bash
nano ~/.supernova/lightning/config.toml
```

```toml
[lightning]
listen_addr = "0.0.0.0:9735"
announce_addr = "your.public.ip:9735"
alias = "My Supernova LN Node"
color = "008000" # Green color for node visualization

[fees]
base_fee_msat = 1000            # Base fee in millisatoshis
fee_rate = 10                   # Fee rate in parts per million
```

3. **Start Lightning Node**

```bash
./target/release/lightning daemon
```

### Opening Channels

Create payment channels with other nodes:

1. **Connect to Peer**

```bash
./target/release/lightning connect <NODE_ID>@<IP_ADDRESS>:9735
```

2. **Open Channel**

```bash
./target/release/lightning open-channel <NODE_ID> --capacity 0.1 --push-amount 0.02
```

3. **List Channels**

```bash
./target/release/lightning list-channels
```

### Lightning Payments

Make fast, low-fee payments:

1. **Create Invoice**

```bash
./target/release/lightning create-invoice --amount 0.001 --description "Coffee payment"
```

2. **Pay Invoice**

```bash
./target/release/lightning pay <INVOICE>
```

3. **Send Payment**

```bash
./target/release/lightning send-payment <NODE_ID> --amount 0.001 --description "Direct payment"
```

## Security Best Practices

Implement these security measures:

1. **Firewall Configuration**

```bash
# Allow only necessary ports
sudo ufw default deny incoming
sudo ufw default allow outgoing
sudo ufw allow ssh
sudo ufw allow 8000/tcp  # P2P port
sudo ufw allow 9735/tcp  # Lightning (if enabled)
sudo ufw enable
```

2. **Regular Updates**

```bash
# Pull latest updates
cd ~/supernova
git pull
cargo build --release
sudo systemctl restart supernova
```

3. **Secure RPC**

```toml
[rpc]
enabled = true
bind_addr = "127.0.0.1:8545"  # Bind to localhost only
auth_required = true
username = "your_username"
password = "your_strong_password"
```

4. **Use SSL for API Access**

Set up an Nginx reverse proxy with SSL for secure API access.

## Maintenance and Troubleshooting

### Regular Maintenance

Perform these tasks regularly:

1. **Check for Updates**

```bash
cd ~/supernova
git fetch
git log HEAD..origin/main --oneline
```

2. **Backup Data**

```bash
# Stop the node first: a copy of a running database can be unusable
rsync -av ~/.supernova/data/ ~/backups/supernova-data-$(date +%Y%m%d)/

# Backup wallet
./target/release/supernova-wallet backup --output ~/backups/wallet-$(date +%Y%m%d)
```

3. **Check the Database**

The node has no verification command. It refuses to start when the stored chain tip is damaged;
other damage shows up as read errors in the log. If you see either, restore from a backup or sync again
from an empty data directory.

### Common Issues and Solutions

1. **Node Won't Start**

Check logs:
```bash
sudo journalctl -u supernova -n 100
```

2. **Sync Issues**

Check that the node has peers, and add one if it has none:
```bash
curl -s -H "Authorization: Bearer $SUPERNOVA_API_KEY" http://127.0.0.1:8332/api/v1/network/peers
```

3. **Performance Problems**

Adjust cache settings:
```toml
[storage]
cache_size = 2147483648  # Increase to 2 GB
```

4. **Mining Not Working**

Verify reward address:
```bash
./target/release/supernova-wallet decode <YOUR_REWARD_ADDRESS>
```

## Appendix: API Reference

### Node API

- **Status**: `GET /api/v1/status`
- **Peers**: `GET /api/v1/network/peers`
- **Block Info**: `GET /api/v1/blocks/{height}`
- **Transaction Info**: `GET /api/v1/transactions/{txid}`

### Wallet API

- **Balance**: `GET /api/v1/wallet/balance`
- **New Address**: JSON-RPC `getnewaddress`
- **Send Transaction**: JSON-RPC `sendtoaddress`

### Mining API

- **Mining Status**: `GET /api/v1/mining/status`
- **Submit Work**: `POST /api/v1/mining/submit`. `"accepted": true` means the block is now part of
  the active chain. A block the node already has, or one on a weaker branch, gets
  `"accepted": false` with the reason `duplicate-or-inconclusive`
- **Environmental Report**: `POST /api/v1/mining/environmental`

### Lightning API

- **Node Info**: `GET /api/v1/lightning/info`
- **Channels**: `GET /api/v1/lightning/channels`
- **Create Invoice**: `POST /api/v1/lightning/invoice`
- **Pay Invoice**: `POST /api/v1/lightning/pay`

---

For more information, visit the [Supernova Documentation](https://docs.supernovanetwork.xyz) or join the community on [Discord](https://discord.gg/4pyVBSGuk). 