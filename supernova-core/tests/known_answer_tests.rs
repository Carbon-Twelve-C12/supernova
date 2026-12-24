//! Published test vectors for the primitives that consensus, wallets and the P2P handshake
//! use. Sources and licences are in `vectors/README.md`.

use sha3::{Digest, Sha3_256, Sha3_512};
use supernova_core::crypto::kem::{decapsulate, encapsulate, KemKeyPair};
use supernova_core::crypto::quantum::{
    MLDSAPrivateKey, MLDSAPublicKey, MLDSASecurityLevel, MLDSASignature, SlhDsaVaultKeyPair,
};

fn bytes(field: &str) -> Vec<u8> {
    if field == "-" {
        return Vec::new();
    }
    hex::decode(field).unwrap()
}

fn level(set: &str) -> MLDSASecurityLevel {
    match set {
        "65" => MLDSASecurityLevel::Level3,
        "87" => MLDSASecurityLevel::Level5,
        other => panic!("unknown parameter set {other}"),
    }
}

/// Field `index` of a line. `@N` stands for that field of line `N`, and `:P=XX` after it for
/// the value `XX` at position `P` instead.
fn resolve(lines: &[Vec<&str>], line: usize, index: usize) -> Vec<u8> {
    let field = lines[line][index];
    let Some(reference) = field.strip_prefix('@') else {
        return bytes(field);
    };
    let mut parts = reference.split(':');
    let mut value = bytes(lines[parts.next().unwrap().parse::<usize>().unwrap()][index]);
    for change in parts {
        let (position, byte) = change.split_once('=').unwrap();
        value[position.parse::<usize>().unwrap()] = u8::from_str_radix(byte, 16).unwrap();
    }
    value
}

/// Keys and signatures at the edges of what FIPS 204 allows: hints out of order, a response at
/// the norm bound, wrong lengths, `t1 = 0`.
#[test]
fn ml_dsa() {
    let lines: Vec<Vec<&str>> =
        include_str!("vectors/ml_dsa.txt").lines().map(|l| l.split(' ').collect()).collect();
    let (mut accepted, mut refused) = (0, 0);
    for (n, line) in lines.iter().enumerate() {
        let security_level = level(line[1]);
        if line[0] == "dsa-keygen" {
            // Only the public key is exposed. The secret key is checked by its signature.
            let key = MLDSAPrivateKey::from_seed(&bytes(line[2]).try_into().unwrap(), security_level);
            assert_eq!(key.public_key().bytes, bytes(line[3]), "line {n}");
            let signature = key.sign(b"message").unwrap();
            assert!(key.public_key().verify(b"message", &signature).unwrap(), "line {n}");
            continue;
        }
        let key = MLDSAPublicKey { bytes: resolve(&lines, n, 3), security_level };
        let signature = MLDSASignature { bytes: resolve(&lines, n, 5) };
        let result = key.verify(&bytes(line[4]), &signature).unwrap_or(false);
        // Anybody can sign for a key with `t1 = 0`, so this code refuses it although FIPS 204
        // does not.
        let degenerate = key.bytes.len() > 32 && key.bytes[32..].iter().all(|&b| b == 0);
        assert_eq!(result, line[2] == "1" && !degenerate, "line {n}");
        if result {
            accepted += 1;
        } else {
            refused += 1;
        }
    }
    assert_eq!((accepted, refused), (11, 71));
}

#[test]
fn ml_kem_1024() {
    let mut cases = 0;
    for line in include_str!("vectors/ml_kem_1024.txt").lines() {
        let line: Vec<&str> = line.split(' ').collect();
        let from_seed = |seed: &[u8]| {
            KemKeyPair::generate_from_seed(seed[..32].try_into().unwrap(), seed[32..].try_into().unwrap())
        };
        match line[0] {
            "kem-keygen" => {
                let pair = from_seed(&bytes(line[1]));
                assert_eq!(pair.public_key, bytes(line[2]));
                assert_eq!(pair.secret_key, bytes(line[3]));
            }
            "kem-check-ek" => {
                assert_eq!(encapsulate(&bytes(line[2])).is_ok(), line[1] == "1");
            }
            "kem-decaps-seed" => {
                let seed = bytes(line[2]);
                if seed.len() != 64 {
                    assert_eq!(line[1], "0");
                    continue;
                }
                let secret = decapsulate(&from_seed(&seed).secret_key, &bytes(line[4]));
                if line[1] == "1" {
                    assert_eq!(secret.unwrap(), bytes(line[5]));
                } else {
                    assert!(secret.is_err());
                }
            }
            other => panic!("unknown case {other}"),
        }
        cases += 1;
    }
    assert!(cases >= 20, "only {cases} cases");
}

/// "Random" bytes from a test vector.
struct Fixed(Vec<u8>);

impl rand::RngCore for Fixed {
    fn next_u32(&mut self) -> u32 {
        unimplemented!()
    }
    fn next_u64(&mut self) -> u64 {
        unimplemented!()
    }
    fn fill_bytes(&mut self, out: &mut [u8]) {
        out.copy_from_slice(&self.0);
    }
    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), rand::Error> {
        self.fill_bytes(out);
        Ok(())
    }
}

impl rand::CryptoRng for Fixed {}

/// Key generation, signing with and without randomness and the use of the context, by digest of the
/// signature. Then verification through the code that consensus calls.
#[test]
fn slh_dsa_shake_256s() {
    use fips205::slh_dsa_shake_256s::{PrivateKey, KG};
    use fips205::traits::{KeyGen, SerDes, Signer};

    for (message, context, secret, randomness, digest) in [
        (
            "0f",
            "54b272047909b7dd30b1ad83358db3435873cea071a6064dd9d69e4083711f7d09f697ba8e4b16870aa8889c9fa470f5510249e50825caeb6c00508f90c186b84d4c28a6820445a259d7c63c92734d2a652f02092a6cc9319c1abed3ee6f5ed1e41a",
            concat!(
                "8082c742fb4319f681f3840c472eb9eb42d488c77e9d265ee21dab7e15176882",
                "979f2268641e9574fdc902281ac11726041a07ee88b1af0e373b43e981711cd5",
                "ecced624530c7452d25767052bd43efeef926ad25c39f77da7585216aba91da3",
                "e80af00af4b54572bfd881316378573c9b05abaa3107aa6fc19a6aacd7b7aa4b",
            ),
            Some("dad55c9589a5406ed085c009064bf3a2b86a37e19552ca9a56107fd8c68b1cd4"),
            "e7f785381bd7261c051613ba01033c677497f891099f34849604ee99c2758ba1",
        ),
        (
            "",
            "",
            concat!(
                "3a3899c8d76648571a37f1b87e79893d6247234e599766c11bd91e489cd2546e",
                "43ece247f0b9f28690bbadb635934b448a1a0c4f9e6642cddb696a02b246356e",
                "11e678a7d44bc5cc0f8fafadfb610ed160e3c9de63259526ba3841d9ae5121b5",
                "35e6efe8b41db9f78c3867297c44d0a6200190cbeed89b9571e0c3fb48859915",
            ),
            None,
            "3e467db28720761beb434d6d1671ed1c0e19a7f84043aaa02d02ed6be0a93e5a",
        ),
    ] {
        let secret: [u8; 128] = bytes(secret).try_into().unwrap();
        let part = |i: usize| <[u8; 32]>::try_from(&secret[32 * i..32 * (i + 1)]).unwrap();
        let (public, generated) = KG::keygen_from_seed(&part(0), &part(1), &part(2));
        assert_eq!(generated.into_bytes(), secret);

        let (message, context) = (bytes(message), bytes(context));
        let key = PrivateKey::try_from_bytes(secret).unwrap();
        let signature = match randomness {
            Some(value) => key
                .try_sign_with_rng(&mut Fixed(bytes(value)), &message, &context, true)
                .unwrap(),
            None => key.try_sign(&message, &context, false).unwrap(),
        };
        assert_eq!(hex::encode(sha2::Sha256::digest(&signature[..])), digest);

        // Consensus always uses the empty context.
        let public = public.into_bytes();
        let accepted = SlhDsaVaultKeyPair::verify(&public, &message, &signature[..]).unwrap();
        assert_eq!(accepted, context.is_empty());
        let mut changed = signature.to_vec();
        changed[0] ^= 1;
        assert!(!SlhDsaVaultKeyPair::verify(&public, &message, &changed).unwrap());
    }
}

/// The sponge under addresses, sighashes and block hashes (examples of FIPS 202).
#[test]
fn sha3() {
    assert_eq!(
        hex::encode(Sha3_256::digest(b"abc")),
        "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
    );
    assert_eq!(
        hex::encode(Sha3_512::digest(b"abc")),
        "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e\
         10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0"
    );
}
