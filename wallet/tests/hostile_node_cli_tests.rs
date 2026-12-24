//! Runs the real `supernova-wallet` binary against a mock node that lies, or whose chain an
//! attacker has seeded with dust. The wallet signs whatever it is told to sign, so these
//! are the inputs that could cost a user their coins.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use supernova_core::types::transaction::{Transaction, TransactionInput, TransactionOutput};
use supernova_core::types::witness_program::OutputDescriptor;

const SNV: u64 = 100_000_000;
const PASSPHRASE: &str = "correct horse battery staple 42";
/// Largest transaction a node relays (`MempoolDoSConfig::MAX_SINGLE_TX_SIZE`).
const MAX_RELAY_BYTES: usize = 1024 * 1024;

struct Funding {
    tx: Transaction,
    address: String,
    height: u64,
    /// What `getaddressutxos` claims, when it differs from the real output value.
    reported_value: Option<u64>,
}

#[derive(Default)]
struct MockNode {
    tip: u64,
    funding: Vec<Funding>,
    broadcast: Vec<Transaction>,
    /// Replaces the answer to `getaddressutxos`.
    listed: Option<Value>,
    /// Every address the wallet asked about.
    asked: Vec<String>,
    /// Replaces the answer to `sendrawtransaction`.
    txid_reply: Option<String>,
    /// Redirects every request to this address.
    redirect_to: Option<String>,
    /// Requests still answered before the node says "too many requests", once.
    requests_left: Option<usize>,
    /// Refuses every request with "too many requests".
    always_busy: bool,
    /// Keeps a transaction it is sent, but claims that it failed.
    denies_broadcast: bool,
    /// Coins it does not list, although they are unspent.
    hidden: HashSet<[u8; 32]>,
    /// Spaces sent before each answer.
    padding: usize,
}

impl MockNode {
    fn fund(&mut self, address: &str, value: u64, height: u64) {
        // A distinct previous outpoint gives every funding transaction its own txid.
        let mut prev = [7u8; 32];
        prev[..8].copy_from_slice(&(self.funding.len() as u64).to_le_bytes());
        let input = TransactionInput::new(prev, 0, vec![], 0xffff_ffff);
        self.fund_from(input, address, value, height);
    }

    fn fund_block_reward(&mut self, address: &str, value: u64, height: u64) {
        let input = TransactionInput::new_coinbase(height.to_le_bytes().to_vec());
        self.fund_from(input, address, value, height);
    }

    fn fund_from(&mut self, input: TransactionInput, address: &str, value: u64, height: u64) {
        let (_, descriptor) = OutputDescriptor::from_bech32m(address).unwrap();
        let tx = Transaction::new(
            2,
            vec![input],
            vec![TransactionOutput::new(value, descriptor.to_script_pubkey())],
            0,
        );
        self.funding.push(Funding {
            tx,
            address: address.to_string(),
            height,
            reported_value: None,
        });
    }

    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "getblockcount" => Ok(json!(self.tip)),
            "getaddressutxos" => {
                let wanted: Vec<&str> = params[0]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                self.asked.extend(wanted.iter().map(|a| a.to_string()));
                if let Some(listed) = &self.listed {
                    return Ok(listed.clone());
                }
                Ok(self
                    .funding
                    .iter()
                    .filter(|f| wanted.contains(&f.address.as_str()))
                    .filter(|f| !self.hidden.contains(&f.tx.hash()))
                    .map(|f| {
                        json!({
                            "address": f.address,
                            "txid": hex::encode(f.tx.hash()),
                            "vout": 0,
                            "value": f.reported_value.unwrap_or(f.tx.outputs()[0].value()),
                            "height": f.height,
                            "confirmations": self.tip.saturating_sub(f.height) + 1,
                            "script_pubkey": hex::encode(f.tx.outputs()[0].script_pubkey()),
                        })
                    })
                    .collect())
            }
            "getrawtransaction" => self
                .funding
                .iter()
                .find(|f| {
                    let txid = hex::encode(f.tx.hash());
                    params[0]
                        .as_str()
                        .is_some_and(|p| p.eq_ignore_ascii_case(&txid))
                })
                .map(|f| json!(hex::encode(bincode::serialize(&f.tx).unwrap())))
                .ok_or_else(|| "not found".to_string()),
            "sendrawtransaction" => {
                let raw = hex::decode(params[0].as_str().unwrap()).unwrap();
                if raw.len() > MAX_RELAY_BYTES {
                    return Err(format!("transaction of {} bytes is too large", raw.len()));
                }
                let tx: Transaction = bincode::deserialize(&raw).unwrap();
                // What a node does with a block reward that is too young, or a coin spent twice.
                let mut spent = HashSet::new();
                for input in tx.inputs() {
                    if !spent.insert((input.prev_tx_hash(), input.prev_output_index())) {
                        return Err("bad-txns-inputs-duplicate".to_string());
                    }
                    let coin = self
                        .funding
                        .iter()
                        .find(|f| f.tx.hash() == input.prev_tx_hash());
                    if coin.is_some_and(|f| f.tx.is_coinbase() && self.tip + 1 < f.height + 100) {
                        return Err("bad-txns-premature-spend-of-coinbase".to_string());
                    }
                }
                let txid = hex::encode(tx.hash());
                self.broadcast.push(tx);
                if self.denies_broadcast {
                    return Err("mempool is full".to_string());
                }
                Ok(json!(self.txid_reply.clone().unwrap_or(txid)))
            }
            other => Err(format!("unexpected method {other}")),
        }
    }

    fn value_of(&self, tx: &Transaction) -> u64 {
        let known: HashMap<[u8; 32], u64> = self
            .funding
            .iter()
            .map(|f| (f.tx.hash(), f.tx.outputs()[0].value()))
            .collect();
        tx.inputs().iter().map(|i| known[&i.prev_tx_hash()]).sum()
    }
}

/// Serve `node` on a loopback port until the test process exits.
fn serve(node: &Arc<Mutex<MockNode>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let node = Arc::clone(node);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; length];
            if reader.read_exact(&mut body).is_err() {
                continue;
            }
            if let Some(target) = &node.lock().unwrap().redirect_to {
                let _ = write!(
                    stream,
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                continue;
            }
            let busy = {
                let mut node = node.lock().unwrap();
                let used_up = node.requests_left == Some(0);
                node.requests_left = node.requests_left.and_then(|n| n.checked_sub(1));
                used_up || node.always_busy
            };
            if busy {
                // What `RateLimiter` of the node answers.
                let reply = r#"{"success":false,"error":"Rate limit exceeded","retry_after":1}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                continue;
            }
            let request: Value = serde_json::from_slice(&body).unwrap();
            let reply = match node
                .lock()
                .unwrap()
                .answer(request["method"].as_str().unwrap(), &request["params"])
            {
                Ok(result) => json!({"jsonrpc": "2.0", "id": 1, "result": result}),
                Err(message) => {
                    json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -1, "message": message}})
                }
            }
            .to_string();
            let padding = node.lock().unwrap().padding;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                padding + reply.len()
            );
            let spaces = vec![b' '; 1 << 20];
            let mut left = padding;
            while left > 0 {
                let part = left.min(spaces.len());
                if stream.write_all(&spaces[..part]).is_err() {
                    break;
                }
                left -= part;
            }
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    url
}

fn cli(dir: &Path, url: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_supernova-wallet"))
        .env("SUPERNOVA_WALLET_PASSPHRASE", PASSPHRASE)
        .env_remove("SUPERNOVA_API_KEY")
        .args(["--wallet-dir", dir.to_str().unwrap()])
        .args(["--network", "regtest", "--rpc-url", url])
        .args(args)
        .output()
        .unwrap()
}

fn ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// First `rnova1...` address on the line of `text` that contains `marker`.
fn address_after(text: &str, marker: &str) -> String {
    text.lines()
        .filter(|l| l.contains(marker))
        .find_map(|l| {
            l.split(|c: char| !c.is_ascii_alphanumeric())
                .find(|w| w.starts_with("rnova1"))
        })
        .unwrap_or_else(|| panic!("no address after {marker:?} in:\n{text}"))
        .to_string()
}

struct Setup {
    _tmp: tempfile::TempDir,
    dir: std::path::PathBuf,
    node: Arc<Mutex<MockNode>>,
    url: String,
    init_output: String,
}

fn setup(tip: u64) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("wallet");
    let node = Arc::new(Mutex::new(MockNode {
        tip,
        ..Default::default()
    }));
    let url = serve(&node);
    let init_output = ok(cli(&dir, &url, &["init"]));
    Setup {
        _tmp: tmp,
        dir,
        node,
        url,
        init_output,
    }
}

impl Setup {
    fn run(&self, args: &[&str]) -> Output {
        cli(&self.dir, &self.url, args)
    }
}

/// An address that belongs to nobody in these tests.
fn stranger() -> String {
    OutputDescriptor::from_script_pubkey(&[&[1u8, 32][..], &[9u8; 32][..]].concat())
        .unwrap()
        .to_bech32m("rnova")
        .unwrap()
}

/// A node that understates an input makes the signer hand the difference to miners.
#[test]
fn send_never_signs_away_an_understated_input() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    s.node.lock().unwrap().fund(&addr, 100 * SNV, 10);

    // Honest node: the payment goes out with a sane fee.
    ok(s.run(&["send", "--to", &stranger(), "--amount", "0.5"]));
    {
        let node = s.node.lock().unwrap();
        let tx = &node.broadcast[0];
        let out: u64 = tx.outputs().iter().map(|o| o.value()).sum();
        assert!(
            node.value_of(tx) - out < SNV / 10,
            "fee {}",
            node.value_of(tx) - out
        );
    }

    s.node.lock().unwrap().funding[0].reported_value = Some(SNV);
    s.node.lock().unwrap().broadcast.clear();
    let output = s.run(&["send", "--to", &stranger(), "--amount", "0.5"]);
    let node = s.node.lock().unwrap();
    assert!(
        node.broadcast.is_empty() && !output.status.success(),
        "broadcast a transaction paying {} base units in fees",
        node.value_of(&node.broadcast[0])
            - node.broadcast[0]
                .outputs()
                .iter()
                .map(|o| o.value())
                .sum::<u64>()
    );
}

#[test]
fn recovery_sweep_never_signs_away_an_understated_input() {
    let s = setup(500);
    let vault = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&vault, "Vault Address");
    s.node.lock().unwrap().fund(&vault, 100 * SNV, 10);
    s.node.lock().unwrap().funding[0].reported_value = Some(SNV);

    let output = s.run(&["recovery-sweep", "--vault", &vault, "--to", &stranger()]);
    assert!(!output.status.success());
    assert!(s.node.lock().unwrap().broadcast.is_empty());
}

/// List the same coin twice: first as it is but too young to spend, then old enough but
/// with an amount that is too low.
fn listed_twice(funding: &Funding, second_txid: String) -> Value {
    let entry = |txid: String, value: u64, confirmations: u64| {
        json!({
            "address": funding.address,
            "txid": txid,
            "vout": 0,
            "value": value,
            "height": funding.height,
            "confirmations": confirmations,
            "script_pubkey": hex::encode(funding.tx.outputs()[0].script_pubkey()),
        })
    };
    let txid = hex::encode(funding.tx.hash());
    json!([
        entry(txid, funding.tx.outputs()[0].value(), 2),
        entry(second_txid, SNV, 200)
    ])
}

/// Checking one entry of a coin says nothing about another entry of the same coin.
#[test]
fn send_refuses_a_coin_that_is_listed_twice() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    {
        let mut node = s.node.lock().unwrap();
        node.fund_block_reward(&addr, 100 * SNV, 10);
        let txid = hex::encode(node.funding[0].tx.hash());
        node.listed = Some(listed_twice(&node.funding[0], txid));
    }

    let output = s.run(&["send", "--to", &stranger(), "--amount", "0.5"]);
    let node = s.node.lock().unwrap();
    if let Some(tx) = node.broadcast.first() {
        let out: u64 = tx.outputs().iter().map(|o| o.value()).sum();
        panic!(
            "signed away {} base units as a fee",
            node.value_of(tx) - out
        );
    }
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("more than once"), "{error}");
}

#[test]
fn recovery_sweep_refuses_a_coin_that_is_listed_twice() {
    let s = setup(500);
    let vault = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&vault, "Vault Address");
    {
        let mut node = s.node.lock().unwrap();
        node.fund(&vault, 100 * SNV, 10);
        // The same id in capitals is still the same coin.
        let txid = hex::encode(node.funding[0].tx.hash()).to_ascii_uppercase();
        let mut entries = listed_twice(&node.funding[0], txid);
        entries[1]["value"] = entries[0]["value"].clone();
        node.listed = Some(entries);
    }
    let output = s.run(&["recovery-sweep", "--vault", &vault, "--to", &stranger()]);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("more than once"), "{error}");
}

/// A wallet directory can hold the addresses of one key on two networks. An honest node
/// must not look hostile because the wallet asked for the same coin twice.
#[test]
fn a_script_is_asked_for_only_once() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    let (_, descriptor) = OutputDescriptor::from_bech32m(&addr).unwrap();
    s.node.lock().unwrap().fund(&addr, 10 * SNV, 10);
    let phrase = s.init_output.lines().last().unwrap().trim().to_string();

    // The same seed, restored for another network into the same directory.
    let other = descriptor.to_bech32m("tnova").unwrap();
    {
        let mut storage = wallet::quantum_wallet::WalletStorage::open(&s.dir).unwrap();
        storage.unlock(PASSPHRASE).unwrap();
        let mut keystore = wallet::quantum_wallet::Keystore::new();
        keystore
            .initialize_from_mnemonic(PASSPHRASE, &phrase, "")
            .unwrap();
        let key = keystore
            .derive_hd_address_for_hrp(0, wallet::quantum_wallet::KeyScheme::MlDsa87, None, "tnova")
            .unwrap()
            .to_string();
        assert_eq!(key, other);
        storage
            .store_keypair(&key, &keystore.get_keypair(&key).unwrap())
            .unwrap();
        storage.flush().unwrap();
    }
    ok(s.run(&["balance"]));
    let asked = s.node.lock().unwrap().asked.clone();
    let scripts: Vec<Vec<u8>> = asked
        .iter()
        .map(|a| {
            OutputDescriptor::from_bech32m(a)
                .unwrap()
                .1
                .to_script_pubkey()
        })
        .collect();
    assert_eq!(
        scripts,
        [descriptor.to_script_pubkey()],
        "asked for {asked:?}"
    );
}

/// Whatever a node claims about the age of a coin, it can only delay the payment.
#[test]
fn wrong_confirmations_never_cost_money() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    s.node
        .lock()
        .unwrap()
        .fund_block_reward(&addr, 100 * SNV, 450);
    let mut listed = listed_twice(&s.node.lock().unwrap().funding[0], String::new());
    listed.as_array_mut().unwrap().truncate(1);
    for confirmations in [99u64, u64::MAX] {
        listed[0]["confirmations"] = json!(confirmations);
        s.node.lock().unwrap().listed = Some(listed.clone());
        let output = s.run(&["send", "--to", &stranger(), "--amount", "0.5"]);
        assert!(!output.status.success(), "{confirmations}");
        assert!(
            s.node.lock().unwrap().broadcast.is_empty(),
            "{confirmations}"
        );
    }
}

/// The id a payment is tracked by is computed here, not taken from the node.
#[test]
fn the_printed_txid_is_the_one_that_was_signed() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    s.node.lock().unwrap().fund(&addr, 10 * SNV, 10);
    s.node.lock().unwrap().txid_reply = Some("ab".repeat(32));
    let printed = ok(s.run(&["send", "--to", &stranger(), "--amount", "1"]));
    let txid = hex::encode(s.node.lock().unwrap().broadcast[0].hash());
    assert!(printed.contains(&txid), "{printed}");
}

/// A miner can pay part of a block reward into someone else's vault. Nodes refuse every
/// transaction that spends it in the next 100 blocks.
fn immature_block_reward_does_not_block(command: &str) {
    let s = setup(500);
    let vault = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&vault, "Vault Address");
    s.node
        .lock()
        .unwrap()
        .fund_block_reward(&vault, 2 * SNV, 402);

    // Alone it cannot be moved, and the user learns when it can.
    let output = s.run(&[command, "--vault", &vault, "--to", &stranger()]);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("matures at height 501"), "{error}");

    // Coins next to it move at once. A reward with 100 confirmations is one of them.
    s.node.lock().unwrap().fund(&vault, 100 * SNV, 10);
    s.node
        .lock()
        .unwrap()
        .fund_block_reward(&vault, 30 * SNV, 401);
    let printed = ok(s.run(&[command, "--vault", &vault, "--to", &stranger()]));
    assert!(
        printed.contains("1 coin(s), 2.00000000 SNV: can be moved from height 501"),
        "{printed}"
    );
    assert!(!printed.contains("costs more than"), "{printed}");
    let node = s.node.lock().unwrap();
    assert_eq!(node.broadcast.len(), 1);
    assert_eq!(node.value_of(&node.broadcast[0]), 130 * SNV);
}

#[test]
fn immature_block_reward_does_not_block_the_emergency_sweep() {
    immature_block_reward_does_not_block("recovery-sweep");
}

#[test]
fn immature_block_reward_does_not_block_a_hot_vault_spend() {
    immature_block_reward_does_not_block("spend-vault");
}

/// A redirect would send the request, and on the same host the API key, somewhere the user
/// did not choose.
#[test]
fn redirects_are_reported_and_not_followed() {
    let s = setup(500);
    let redirecting = serve(&Arc::new(Mutex::new(MockNode {
        redirect_to: Some(s.url.clone()),
        ..Default::default()
    })));
    let output = cli(&s.dir, &redirecting, &["balance"]);
    assert!(
        s.node.lock().unwrap().asked.is_empty(),
        "the redirect was followed"
    );
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("redirect") && error.contains(&s.url),
        "{error}"
    );
}

/// Anyone can send dust to a vault, and it is always younger than the timelock.
#[test]
fn fresh_dust_does_not_freeze_a_matured_vault() {
    let s = setup(500);
    let vault = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&vault, "Vault Address");
    s.node.lock().unwrap().fund(&vault, 546, 499);
    s.node.lock().unwrap().fund(&vault, 100 * SNV, 10);

    ok(s.run(&["spend-vault", "--vault", &vault, "--to", &stranger()]));
    let node = s.node.lock().unwrap();
    assert_eq!(node.broadcast.len(), 1);
    assert_eq!(node.value_of(&node.broadcast[0]), 100 * SNV);
}

/// A thief with the hot key can add dust until the emergency sweep no longer fits in a
/// transaction, then wait out the timelock.
#[test]
fn dust_flood_cannot_block_the_emergency_sweep() {
    let s = setup(500);
    let vault = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&vault, "Vault Address");
    for _ in 0..40 {
        s.node.lock().unwrap().fund(&vault, 546, 499);
    }
    s.node.lock().unwrap().fund(&vault, 100 * SNV, 498);

    ok(s.run(&["recovery-sweep", "--vault", &vault, "--to", &stranger()]));
    let node = s.node.lock().unwrap();
    let tx = &node.broadcast[0];
    let received: u64 = tx.outputs().iter().map(|o| o.value()).sum();
    assert_eq!(
        node.value_of(tx),
        100 * SNV,
        "dust costs more to sweep than it is worth"
    );
    assert!(received > 99 * SNV);
}

/// More worthwhile deposits than fit in one transaction are swept in several.
#[test]
fn large_sweep_is_split_into_relayable_transactions() {
    let s = setup(500);
    let vault = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&vault, "Vault Address");
    for i in 0..40 {
        s.node.lock().unwrap().fund(&vault, (i + 1) * SNV, 10);
    }

    ok(s.run(&["recovery-sweep", "--vault", &vault, "--to", &stranger()]));
    let node = s.node.lock().unwrap();
    let swept: u64 = node.broadcast.iter().map(|tx| node.value_of(tx)).sum();
    assert_eq!(swept, (1..=40).sum::<u64>() * SNV);
    assert!(
        node.value_of(&node.broadcast[0]) > swept / 2,
        "largest deposits go first"
    );
}

/// The 24 words are advertised as the backup, so they must find every address type.
#[test]
fn recovery_phrase_restores_every_scheme_and_the_vault() {
    let s = setup(500);
    let phrase = s.init_output.lines().last().unwrap().trim().to_string();
    let level3 = ok(s.run(&["new-address", "--scheme", "mldsa65"]));
    let level3 = address_after(&level3, "rnova1");
    let created = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&created, "Vault Address");
    let (hot, recovery) = (
        address_after(&created, "Hot Key"),
        address_after(&created, "Recovery"),
    );

    let restored = s.dir.with_file_name("restored");
    ok(cli(
        &restored,
        &s.url,
        &["restore", "--mnemonic", &phrase, "--count", "4"],
    ));
    let listed = ok(cli(&restored, &s.url, &["list"]));
    for (what, addr) in [
        ("ML-DSA-65", &level3),
        ("vault hot", &hot),
        ("vault recovery", &recovery),
    ] {
        assert!(
            listed.contains(addr.as_str()),
            "{what} address missing after restore:\n{listed}"
        );
    }

    ok(cli(
        &restored,
        &s.url,
        &[
            "restore-vault",
            "--hot-index",
            "2",
            "--recovery-index",
            "3",
            "--delay-blocks",
            "10",
        ],
    ));
    assert!(ok(cli(&restored, &s.url, &["list"])).contains(&vault));
}

/// Change used to go to whichever address sorted first, which could be a vault key.
#[test]
fn change_goes_to_a_fresh_hot_address() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    let mut known = vec![addr.clone()];
    for _ in 0..3 {
        let created = ok(s.run(&["create-vault"]));
        known.push(address_after(&created, "Hot Key"));
        known.push(address_after(&created, "Recovery"));
    }
    s.node.lock().unwrap().fund(&addr, 10 * SNV, 10);
    ok(s.run(&["send", "--to", &stranger(), "--amount", "1"]));

    let change = s.node.lock().unwrap().broadcast[0].outputs()[1]
        .script_pubkey()
        .to_vec();
    let change = OutputDescriptor::from_script_pubkey(&change)
        .unwrap()
        .to_bech32m("rnova")
        .unwrap();
    assert!(!known.contains(&change), "change reused {change}");
    // The key must be on disk, or the change would be lost.
    assert!(ok(s.run(&["list"])).contains(&change));
}

#[test]
fn help_does_not_print_secrets_from_the_environment() {
    let output = Command::new(env!("CARGO_BIN_EXE_supernova-wallet"))
        .env("SUPERNOVA_WALLET_PASSPHRASE", "hunter2-passphrase")
        .env("SUPERNOVA_API_KEY", "hunter2-api-key")
        .arg("--help")
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("--passphrase"));
    assert!(!text.contains("hunter2"), "{text}");
}

/// Every coin costs a request to check. A node answers 100 requests a minute by default, so
/// checking dust would leave none for the coins that matter.
#[test]
fn dust_does_not_use_up_the_requests_of_an_emergency_sweep() {
    let s = setup(500);
    let vault = ok(s.run(&["create-vault", "--delay-blocks", "10"]));
    let vault = address_after(&vault, "Vault Address");
    for _ in 0..150 {
        s.node.lock().unwrap().fund(&vault, 546, 499);
    }
    s.node.lock().unwrap().fund(&vault, 100 * SNV, 498);

    s.node.lock().unwrap().requests_left = Some(100);
    let printed = ok(s.run(&["recovery-sweep", "--vault", &vault, "--to", &stranger()]));
    assert!(printed.contains("Leaving 150 coin(s) behind"), "{printed}");
    let node = s.node.lock().unwrap();
    assert!(node.requests_left.is_some(), "the request limit was reached");
    assert_eq!(node.value_of(&node.broadcast[0]), 100 * SNV);
}

/// More coins than requests in a minute: the wallet waits as long as the node asks it to.
#[test]
fn a_busy_node_delays_a_spend_but_does_not_fail_it() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    for _ in 0..6 {
        s.node.lock().unwrap().fund(&addr, SNV, 10);
    }
    s.node.lock().unwrap().requests_left = Some(4);
    ok(s.run(&["send", "--to", &stranger(), "--amount", "5.5"]));
    assert_eq!(s.node.lock().unwrap().broadcast.len(), 1);

    s.node.lock().unwrap().always_busy = true;
    let output = s.run(&["balance"]);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("Rate limit exceeded"), "{error}");
}

#[test]
fn an_oversized_answer_is_not_read_into_memory() {
    let s = setup(500);
    s.node.lock().unwrap().padding = 80 << 20;
    let output = s.run(&["balance"]);
    assert!(!output.status.success(), "read an answer of 80 MiB");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("too large"), "{error}");
}

/// The addresses of an answer reach the terminal and the balance.
#[test]
fn coins_of_addresses_that_were_not_asked_for_are_refused() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    s.node.lock().unwrap().fund(&addr, SNV, 10);
    let mut listed = listed_twice(&s.node.lock().unwrap().funding[0], String::new());
    listed.as_array_mut().unwrap().truncate(1);
    listed[0]["address"] = json!("\u{1b}[2Jrnova1fake");
    s.node.lock().unwrap().listed = Some(listed);
    for command in ["balance", "list-unspent"] {
        let output = s.run(&[command]);
        assert!(!output.status.success(), "{command}");
        assert!(!output.stdout.contains(&0x1b) && !output.stderr.contains(&0x1b));
    }
}

fn inputs(tx: &Transaction) -> HashSet<([u8; 32], u32)> {
    tx.inputs()
        .iter()
        .map(|i| (i.prev_tx_hash(), i.prev_output_index()))
        .collect()
}

/// A node can take a payment and call it failed. When the user tries again, only one of the
/// two may confirm.
#[test]
fn a_retry_cannot_pay_twice() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    s.node.lock().unwrap().fund(&addr, 20 * SNV, 10);
    let pay = ["send", "--to", &stranger(), "--amount", "1"];

    s.node.lock().unwrap().denies_broadcast = true;
    let output = s.run(&pay);
    assert!(!output.status.success());
    let first = s.node.lock().unwrap().broadcast[0].clone();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(&hex::encode(first.hash())), "{error}");

    // A larger coin would now be chosen instead.
    s.node.lock().unwrap().fund(&addr, 50 * SNV, 11);
    s.node.lock().unwrap().denies_broadcast = false;
    ok(s.run(&pay));
    let second = s.node.lock().unwrap().broadcast[1].clone();
    assert!(
        !inputs(&first).is_disjoint(&inputs(&second)),
        "both payments can confirm"
    );

    // Once a payment went out, the next one is free to use any coin.
    ok(s.run(&pay));
    let third = s.node.lock().unwrap().broadcast[2].clone();
    assert!(inputs(&first).is_disjoint(&inputs(&third)));
}

/// The coin of the first payment is gone, so that payment may have confirmed. Only the user
/// can tell whether another one is wanted.
#[test]
fn paying_again_needs_consent_when_the_first_payment_may_have_confirmed() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    s.node.lock().unwrap().fund(&addr, 20 * SNV, 10);
    s.node.lock().unwrap().fund(&addr, 10 * SNV, 10);
    let to = stranger();
    let pay = ["send", "--to", &to, "--amount", "1"];

    s.node.lock().unwrap().denies_broadcast = true;
    assert!(!s.run(&pay).status.success());
    let first = s.node.lock().unwrap().broadcast[0].clone();
    s.node.lock().unwrap().hidden = inputs(&first).into_iter().map(|(txid, _)| txid).collect();
    s.node.lock().unwrap().denies_broadcast = false;

    for _ in 0..2 {
        let output = s.run(&pay);
        assert_eq!(s.node.lock().unwrap().broadcast.len(), 1, "paid twice");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(&hex::encode(first.hash())), "{error}");
        assert!(error.contains("--pay-again"), "{error}");
    }
    ok(s.run(&["send", "--to", &to, "--amount", "1", "--pay-again"]));
    assert_eq!(s.node.lock().unwrap().broadcast.len(), 2);
    ok(s.run(&["send", "--to", &to, "--amount", "1"]));
}

/// Every payment uses up an index for its change, and only unspent coins can be seen.
#[test]
fn restore_finds_coins_behind_many_spent_addresses() {
    let s = setup(500);
    let phrase = s.init_output.lines().last().unwrap().trim().to_string();
    let far = {
        let mut keystore = wallet::quantum_wallet::Keystore::new();
        keystore
            .initialize_from_mnemonic(PASSPHRASE, &phrase, "")
            .unwrap();
        keystore
            .derive_hd_address_for_hrp(30, wallet::quantum_wallet::KeyScheme::MlDsa87, None, "rnova")
            .unwrap()
            .to_string()
    };
    s.node.lock().unwrap().fund(&far, 10 * SNV, 10);

    let restored = s.dir.with_file_name("restored");
    let args = ["restore", "--mnemonic", &phrase, "--count", "2", "--scan"];
    ok(cli(&restored, &s.url, &args));
    let balance = ok(cli(&restored, &s.url, &["balance"]));
    assert!(balance.contains("10.00000000"), "{balance}");
    // New addresses continue after the last one in use.
    let next = ok(cli(&restored, &s.url, &["new-address"]));
    let index: u32 = next.rsplit('#').next().unwrap().trim().trim_end_matches(')').parse().unwrap();
    assert!(index > 30, "{next}");
}

/// A payment that fails before it is signed must not use up a change address.
#[test]
fn a_failed_payment_does_not_use_up_an_index() {
    let s = setup(500);
    let addr = address_after(&s.init_output, "Address 0");
    s.node.lock().unwrap().fund(&addr, SNV, 10);
    for _ in 0..3 {
        assert!(!s.run(&["send", "--to", &stranger(), "--amount", "5"]).status.success());
    }
    let next = ok(s.run(&["new-address"]));
    assert!(next.contains("index #1)"), "{next}");
}

/// The copy would contain itself, and grow until the disk is full.
#[test]
fn backup_into_the_wallet_itself_is_refused() {
    let s = setup(500);
    let inside = s.dir.join("backup");
    let output = s.run(&["backup", "--output", inside.to_str().unwrap()]);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("inside the wallet directory"), "{error}");
    assert!(!inside.exists());
}
