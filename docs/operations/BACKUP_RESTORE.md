# Backup and Restore

What has to be backed up, how to do it, and how to get a node running again.

> There is no `supernova-cli backup` or `supernova-cli repair` command. Use the steps below.

## What needs a backup

Everything is stored under `storage.db_path`:

| Path | Contents | If it is lost |
|---|---|---|
| `wallet/` | Encrypted keys, reservation journal | **Coins are lost**, unless you have the 24-word recovery phrase |
| `peer_id.key` | The node's network identity | The node gets a new identity |
| everything else | Blocks, UTXO set, indexes | Downloaded again from peers |

Two things are not in that directory, and a backup of the wallet is useless without them:

- the wallet passphrase (`SUPERNOVA_WALLET_PASSPHRASE`);
- your configuration file.

Also write down the recovery phrase. With the node stopped, `supernova-wallet show-recovery-phrase`
prints it for a wallet directory. Vaults additionally need the three numbers printed when they
were created (hot index, recovery index, delay).

## Automatic backups: keys only

With `backup.enable_automated_backups = true` the node copies `wallet/` and `peer_id.key` at start
and then every `backup.backup_interval` seconds to
`<backup.backup_dir>/supernova_keys_<milliseconds>.db/`, and keeps the newest
`backup.max_backups`. **The blockchain is not included**, because hourly copies of it would fill
the disk and it can be downloaded again.

The directories can be read only by the node's user. The keys in them are encrypted with the
wallet passphrase. Copy them to another machine; a backup on the same disk does not survive the
loss of that disk.

`backup.compress_backups` currently has no effect.

## Full backup

While the node is running, ask it for a copy (the request needs an API key):

```bash
curl -X POST http://127.0.0.1:8332/api/v1/node/backup \
  -H "Authorization: Bearer $SUPERNOVA_API_KEY" -H 'Content-Type: application/json' \
  -d '{"destination": "pre-upgrade", "include_wallet": true, "encrypt": false}'
```

- `destination` is the name of a directory inside `backup.backup_dir`, not a path.
- `include_wallet: false` leaves out `wallet/` and `peer_id.key`.
- `encrypt: true` is refused, because encryption is not implemented. Encrypt the copy yourself.
- The node opens the copy and checks it before it reports success.

Or stop the node and copy the directory. Do not use `rsync` or `tar` on the database of a running
node: the copy can be torn, and nothing would check it. A filesystem snapshot (ZFS, LVM) is fine.

```bash
sudo systemctl stop supernova-node
sudo tar -C /data/supernova -czf /backup/supernova-$(date +%Y%m%d).tar.gz .
sudo systemctl start supernova-node
```

## Restore

Never delete the old directory first. Move it aside, because its `wallet/` may be newer than
your backup.

```bash
sudo systemctl stop supernova-node
sudo mv /data/supernova /data/supernova.old
sudo mkdir -m 700 /data/supernova

# Full backup: copy everything.
sudo cp -a <backup>/. /data/supernova/

# Keys only: copy the keys. The node then downloads the blockchain.
sudo cp -a <backup>/wallet <backup>/peer_id.key /data/supernova/

sudo chown -R supernova:supernova /data/supernova
sudo systemctl start supernova-node
```

If `/data/supernova.old/wallet` is intact, use that one instead of the copy in the backup.

After the node has synchronised:

1. Compare `supernova-cli get-blockchain-info` with another node or the explorer.
2. Call the `rescanwallet` JSON-RPC method. It rebuilds the wallet's coins from the UTXO set.
3. If the wallet came from an older backup, look on the chain before you repeat a payment: the
   old copy does not know about payments made after it.
4. Delete `/data/supernova.old` only when the balance is right.

## The node reports a damaged database

The node refuses to start when its chain metadata is damaged. There is no repair command:

1. Keep the logs and check the disk (`smartctl -a`, `dmesg`).
2. Restore as above. With no full backup, start from an empty directory plus your current
   `wallet/` and `peer_id.key`, and let the node synchronise.

## Practise

Restore a backup on a spare machine every quarter. Do not run the spare as a second node with
the same `wallet/` and `peer_id.key` while the original is online.

Useful checks: `GET /health/live`, `GET /health/ready`, and the age of the newest
`supernova_keys_*` directory.
