# Release process

**Audience:** Supernova maintainers cutting a release, plus end users and
node operators who need to verify what they download.

The chain of trust is:

1. A **signed git tag** (GPG or SSH) proves a maintainer authorised the
   release. The release and Docker image workflows refuse any version tag
   whose signature GitHub does not show as "Verified".
2. The release workflow **builds binaries and an SBOM** from that exact
   tag on a controlled runner.
3. **cosign keyless signatures** (Sigstore / OIDC-federated from GitHub
   Actions) bind every artifact to the workflow that produced it.
4. A **signed `SHA256SUMS` file** lets users verify all artifacts with a
   single cosign check.

If any link in that chain cannot be verified, do not trust the release.

---

## For maintainers — cutting a release

### Set up tag signing

Each maintainer who cuts releases does this once, well before a release.
The workflows ask GitHub whether the tag is "Verified". GitHub says so only
if **all** points for one of the two key types are true.

**GPG key**

- The public key is on the maintainer's GitHub account (Settings → SSH and
  GPG keys → New GPG key).
- The key can sign, and it has not expired or been revoked.
- The email address of the tagger (`git config user.email`) is one of the
  addresses in the key **and** a verified address of that GitHub account.

```bash
git config gpg.format openpgp
git config user.signingkey <your-gpg-key-id>
git config user.email <address-in-the-key>

# Paste the output into GitHub
gpg --armor --export <your-gpg-key-id>
```

**SSH key** (needs Git 2.34 or later — **use ECDSA P-384**, not Ed25519 or P-256)

> **PQC Advisory Alignment (Dec 2026 USG / NSA / CISA / NIST Follow-Up Joint Statement):**
> Prefer **ECDSA P-384** (`ssh-keygen -t ecdsa -b 384`) or **P-521** for GitHub SSH tag
> signing rather than Ed25519 or P-256, and attach a detached **NIST FIPS 204 ML-DSA-87**
> co-signature over `SHA256SUMS` using `supernova-wallet release-sign` before publishing
> mainnet releases.

- The public key is on the maintainer's GitHub account with the key type
  **Signing Key** (Settings → SSH and GPG keys → New SSH key). A key that is
  there as an *Authentication Key* does not count; add the same key again
  as a signing key.
- The email address of the tagger is a verified address of that GitHub
  account.

```bash
# Generate an ECDSA P-384 signing key (outside the Dec 2026 Ed25519/P-256 deprecation list)
ssh-keygen -t ecdsa -b 384 -f ~/.ssh/id_ecdsa_p384 -C "supernova-release-signing"

git config gpg.format ssh
git config user.signingkey ~/.ssh/id_ecdsa_p384.pub
git config user.email <verified-address>

# Lets `git tag -v` check SSH signatures on this computer
mkdir -p ~/.config/git
echo "$(git config user.email) namespaces=\"git\" $(cat ~/.ssh/id_ecdsa_p384.pub)" \
  >> ~/.config/git/allowed_signers
git config gpg.ssh.allowedSignersFile ~/.config/git/allowed_signers
```

**Post-Quantum Detached Co-Signing (NIST FIPS 204 ML-DSA-87)**

Because GitHub SSH tags and Sigstore Cosign Fulcio certificates currently rely on classical
public-key cryptography, maintainers can co-sign `SHA256SUMS` offline with **NIST FIPS 204
ML-DSA-87** (CNSA 2.0 Level 5, zero elliptic curves) and attach `SHA256SUMS.mldsa87.sig` +
`release_mldsa87.pub` to the draft release before publishing:

```bash
# One-time offline keygen (store release_mldsa87.key offline with 0600 permissions)
supernova-wallet release-keygen --out-dir ~/.config/supernova/release-keys

# Sign the downloaded SHA256SUMS for the exact release tag
supernova-wallet release-sign \
  --key ~/.config/supernova/release-keys/release_mldsa87.key \
  --file SHA256SUMS \
  --tag v1.0.0
```

GitHub accepts a verified key of **any** account. Limit who can create
`v*` tags with a tag ruleset (repository Settings → Rules → Rulesets).

### Dry run

Do this before the first release with a new key, and before every mainnet
release. Use the next unused release-candidate number, so that the real
version tag stays free:

```bash
git tag -s v1.0.0-RC<n> -m "Supernova v1.0.0-RC<n>"
git tag -v v1.0.0-RC<n>
git push origin v1.0.0-RC<n>
```

Then check on GitHub:

- [ ] The tag has the "Verified" badge on the Tags page.
- [ ] In the runs of `release.yml` and `docker-image.yml`, the job "Require
  a signed version tag" is green.
- [ ] The draft release passes the checklist in step 5.
- [ ] `cosign verify` accepts the image (see "Verifying the Docker image").

The tag starts the real workflows: they create a **draft** release and
publish a signed image with the tag `1.0.0-RC<n>`. The image tag `latest`
does not change. Delete the draft afterwards if you do not want to publish
the release candidate.

If the tag job fails, its message contains GitHub's reason:

| Reason | What to do |
|---|---|
| `unsigned` | Create the tag with `git tag -s` |
| `unknown_key` | Add the public key to the GitHub account (SSH: as a *Signing Key*) |
| `no_user`, `unverified_email`, `bad_email` | Use a tagger email address that is verified on the account and, for GPG, is in the key |
| `expired_key`, `not_signing_key` | Extend or replace the GPG key, and upload it again |
| `gpgverify_unavailable`, `gpgverify_error` | GitHub had a problem; run the job again |

Fix the cause and use a new release-candidate number. Never move a version
tag that has been pushed.

### 1. Prepare the working tree

```bash
git fetch --all
git checkout main
git pull --ff-only

cargo fmt --all --check
cargo clippy --workspace --all-features -- -D warnings
cargo test --workspace --release
cargo audit
```

Every check must pass before proceeding. If anything fails, fix it in a
separate PR and restart.

**Raise the minimum chain work.** Take the total work of the main chain about two weeks before
the release, and set `MAINNET_MINIMUM_CHAIN_WORK` and `TESTNET_MINIMUM_CHAIN_WORK` in
`supernova-core/src/consensus/chain_params.rs` to it. A new node then downloads no blocks of
chains with less work, so nobody can keep it busy with a long but cheap chain. Never use a value
above the work of the real chain: new nodes would then not sync at all. It stays zero until the
network has run for a few weeks.

### 2. Promote the CHANGELOG `Unreleased` section

Edit `CHANGELOG.md`:

- Add a new dated heading under the version number.
- Move every `Unreleased` entry under it.
- Leave `Unreleased` in place but empty — it reopens for the next cycle.

Commit that edit directly; do not wait for the tag.

### 3. Create a signed tag

Supernova tags are **always** signed, with a GPG or an SSH key. Unsigned
tags are treated as untrusted and will not be released. If you have not
signed a release with this key before, start with "Set up tag signing" and
"Dry run" above.

```bash
# Sign and tag (the same command for GPG and SSH keys)
git tag -s v1.0.0-RC5 -m "Supernova v1.0.0-RC5"

# Verify your own tag locally before pushing
git tag -v v1.0.0-RC5
```

If the verify step does not print `Good signature from ...` (GPG) or
`Good "git" signature for ...` (SSH), **stop**. Pushing
an unsigned or badly-signed tag pollutes the history and creates
recovery work.

### 4. Push the tag

```bash
git push origin v1.0.0-RC5
```

This triggers `.github/workflows/release.yml`. The workflow:

- Refuses to run unless it was started on a version tag whose signature GitHub shows as
  **Verified** (see "Set up tag signing").
- Generates a CycloneDX SBOM of the full workspace.
- Builds release archives for four targets in a matrix:
  - `x86_64-unknown-linux-gnu`
  - `aarch64-unknown-linux-gnu`
  - `x86_64-apple-darwin`
  - `aarch64-apple-darwin`
- Signs each archive with cosign keyless.
- Aggregates a `SHA256SUMS` file, signs that too.
- Opens a **draft** GitHub Release containing every artifact and the
  verification snippet.

Build flags for reproducibility are pinned in the workflow
(`--remap-path-prefix` to stabilise paths; `-C strip=symbols` to drop
debug symbols). The rust toolchain version is pinned in
`.github/workflows/release.yml` (`env.RUST_VERSION`).

The tag also triggers `.github/workflows/docker-image.yml`, which makes the
same signature check and then publishes and signs the container image.

### 5. Review and publish the draft

Open the draft release. Verify:

- [ ] Every expected archive is present (one per target).
- [ ] Each archive has a matching `.sha256`, `.sig`, and `.pem`.
- [ ] `SHA256SUMS` / `SHA256SUMS.sig` / `SHA256SUMS.pem` are present.
- [ ] `supernova-sbom.json` is present.
- [ ] The workflow's own "Verify signatures (self-check)" step succeeded.

If anything is missing, investigate the workflow run before publishing.
Delete the draft before you re-run the workflow; it does not overwrite an
existing release. To run it by hand, choose the tag under "Use workflow from".

Publish the draft when the checklist is green.

### 6. Tag-specific post-release

- Announce in the channels documented in `docs/operations/runbooks/`.
- Update `docker/README.md` if container entrypoints changed.
- For mainnet tags only (`v1.0.0` and above): the external audit report
  reference in the release notes must be filled in before publishing.

---

## For end users — verifying a downloaded release

### Prerequisites

Install `cosign` (v2+):

```bash
# macOS
brew install cosign

# Linux
# see https://docs.sigstore.dev/cosign/system_config/installation/
```

### One-shot verification of every archive

From the release page, download:

- `SHA256SUMS`
- `SHA256SUMS.sig`
- `SHA256SUMS.pem`
- The archive(s) you want for your platform.

Then:

```bash
# 1. Verify the aggregate checksum file was signed by this project's
#    release workflow on GitHub Actions.
cosign verify-blob \
  --certificate SHA256SUMS.pem \
  --signature  SHA256SUMS.sig \
  --certificate-identity 'https://github.com/Carbon-Twelve-C12/supernova/.github/workflows/release.yml@refs/tags/<version>' \
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \
  SHA256SUMS

# 2. Verify that each archive you downloaded matches the signed sums.
sha256sum -c --ignore-missing SHA256SUMS

# 3. (Post-quantum verification — zero elliptic curves) If the release attaches
#    `SHA256SUMS.mldsa87.sig` and the pinned maintainer `release_mldsa87.pub`:
supernova-wallet release-verify \
  --pubkey release_mldsa87.pub \
  --file SHA256SUMS \
  --sig SHA256SUMS.mldsa87.sig \
  --tag <version>
```

Both steps must print `OK` / `Verified OK`. If either fails, **do not
install the binary.**

The `certificate-identity` ties the signature to this repository's
release workflow; anyone who obtains an OIDC token from elsewhere cannot
produce a signature that satisfies it.

### Optional: verify a single archive directly

```bash
cosign verify-blob \
  --certificate supernova-<version>-<target>.tar.gz.pem \
  --signature  supernova-<version>-<target>.tar.gz.sig \
  --certificate-identity 'https://github.com/Carbon-Twelve-C12/supernova/.github/workflows/release.yml@refs/tags/<version>' \
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \
  supernova-<version>-<target>.tar.gz
```

### Verifying the git tag

```bash
git fetch --tags
git tag -v v1.0.0-RC5
```

Maintainers sign with a GPG or an SSH key. The signature block at the end
of `git cat-file tag v1.0.0-RC5` shows which: `BEGIN PGP SIGNATURE` or
`BEGIN SSH SIGNATURE`. GitHub also shows a "Verified" badge next to the tag.

**GPG.** The output should contain `Good signature from "<maintainer>"` and
the key fingerprint should match the one published in the project's
communications. If the key is not yet in your keyring, fetch it from a
public keyserver or from `https://github.com/<maintainer>.gpg`, and
cross-check the fingerprint via an out-of-band channel before trusting the
tag.

**SSH.** Git must know which key belongs to the maintainer, otherwise it
reports `gpg.ssh.allowedSignersFile needs to be configured`. Put the
maintainer's public signing key into a file, and cross-check its
fingerprint via an out-of-band channel first:

```bash
echo 'ecdsa-sha2-nistp384 AAAA...' > maintainer.pub
ssh-keygen -lf maintainer.pub   # the fingerprint to compare

# <tagger email> namespaces="git" <public key>
echo "<maintainer-email> namespaces=\"git\" $(cat maintainer.pub)" > supernova_signers
git -c gpg.ssh.allowedSignersFile="$PWD/supernova_signers" tag -v v1.0.0-RC5
```

The output should contain `Good "git" signature for <maintainer-email>` with
the same fingerprint.

### Verifying the Docker image

Release images on the GitHub Container Registry are also cosign-signed.
Image tags have no `v` in front of the version: the image for the git tag
`v1.0.0-RC5` is `1.0.0-RC5`. To verify:

```bash
cosign verify \
  --certificate-identity-regexp 'https://github.com/Carbon-Twelve-C12/supernova/\.github/workflows/docker-image\.yml@refs/tags/v.*' \
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \
  ghcr.io/carbon-twelve-c12/supernova:<version-without-v>
```

Image signatures bind to the image's content-addressable digest, so a
tag substitution attack between `docker pull` and verification is
detectable.

---

## Distribution channels

| Channel | Purpose | Signed? |
|---|---|---|
| **GitHub Releases** | Canonical source for binaries, SBOM, signatures | Yes (cosign) |
| **GitHub Container Registry** (`ghcr.io/carbon-twelve-c12/supernova`) | Container images | Yes (cosign) |
| Homebrew tap | Convenience for macOS operators | Planned |
| Linux packages (`.deb`, `.rpm`) | Convenience for server operators | Planned |

Everything outside the Signed column requires an out-of-band trust
decision; operators running mainnet infrastructure should stick to
channels whose signatures can be verified.

---

## Recovery from a bad release

If a published release turns out to be broken or compromised:

1. **Delete the draft** if it has not been published.
2. **Do not delete a published release.** Instead, publish an advisory
   in `docs/security/` and cut a new release with the fix. Deleting
   published artifacts breaks verification for every user who already
   downloaded them.
3. **Rotate the cosign OIDC context is not necessary** — Sigstore logs
   every signature in a public transparency log. If an unauthorised
   signature somehow existed, the transparency log would be the
   authoritative record for audit.
4. **Compromise of a tag-signing key** (GPG or SSH): remove the key from the
   GitHub account at once, so that new tags signed with it are refused. It also requires a coordinated key-rotation and
   re-sign of unaffected recent tags. See the incident-response runbook
   in `docs/operations/runbooks/`.

---

## References

- Cosign / Sigstore: https://docs.sigstore.dev/
- CycloneDX SBOM: https://cyclonedx.org/specification/overview/
- `.github/workflows/release.yml` — the canonical workflow this document
  describes.
- `.github/workflows/docker-image.yml` — image-signing pipeline.
- [`CHANGELOG.md`](../CHANGELOG.md) — release checklist is also mirrored
  there for convenience.
