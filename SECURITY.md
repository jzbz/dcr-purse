# Security Policy

## Supported Versions

`dcr-purse` is currently pre-1.0. Once tagged releases begin, only the latest
published release (and `master` for development) receives security fixes.
Pre-release binaries carry no automatic expiry date (`dcroxide` ADR-0014 §5);
operators must track release announcements and upgrade promptly.

## Reporting a Vulnerability

Please report security vulnerabilities privately to the repository maintainer
rather than opening a public GitHub issue. Provide:

- Affected version or commit SHA and platform/architecture
- Minimal reproduction steps or failing test case
- Impact assessment (funds at risk, secret/key leak, DoS, consensus/sync
  divergence)

For defects that also affect upstream `decred/dcrwallet` or `decred/dcrd`,
please follow Decred's responsible disclosure policy at
https://bounty.decred.org/.

## Release Verification

Every official `dcr-purse` release is authorized by **two** offline maintainer
signatures (no signing keys ever enter CI):

1. **Signed Git tag (`v*`)** signed with SSH key:
   - Fingerprint: `SHA256:8wZ4zcZPqtTamgB5/KKoDlcs3oW0kbo6NshvUpRuvcU`
   - Principal: `jz@jz.bz`
2. **Detached OpenPGP signature (`SHA256SUMS.asc`)** over the single
   `SHA256SUMS` manifest covering every release archive:
   - Fingerprint: `252B901C88853CF9F9392559249738C8641C3359`
   - Key ID: `249738C8641C3359`
   - UID: `Jonathan Zeppettini <jz@jz.bz>`

### Verifying a downloaded release

Download the release tarball, `SHA256SUMS`, and `SHA256SUMS.asc` into an empty
directory, then verify the signature **before** verifying checksums:

```bash
gpg --batch --no-auto-key-retrieve --status-fd 1 \
  --verify SHA256SUMS.asc SHA256SUMS 2>/dev/null \
  | grep -E '^\[GNUPG:\] (GOODSIG|BADSIG|ERRSIG|EXPSIG|EXPKEYSIG|REVKEYSIG|VALIDSIG) '
sha256sum -c SHA256SUMS
```

Confirm:
- Exactly one `GOODSIG` and zero error statuses.
- The last field of `VALIDSIG` equals
  `252B901C88853CF9F9392559249738C8641C3359`.
- Every `sha256sum -c` line prints `OK`.

You can additionally verify GitHub Actions build-provenance attestations:

```bash
gh attestation verify dcr-purse-<tag>-x86_64-unknown-linux-gnu.tar.gz \
  --repo jzbz/dcr-purse
```

### Independent reproducible rebuild

Tier 1 (`x86_64-unknown-linux-gnu`) release archives can be independently
rebuilt from any signed tag using `tools/repro-build.sh` in the pinned build
environment and compared byte-for-byte against `SHA256SUMS`.
