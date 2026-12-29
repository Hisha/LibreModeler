# ADR 0004 — Hashing dependency (sha2)

**Status:** Accepted (LM-003, 2026-12-28)
**Design sections:** 11.1, 11.2, 13.1

## Context

LM-003 implements portable project storage. DESIGN.md 11.1 requires
projects to "preserve source artifacts and record derived file hashes", and
11.2 requires revision records to carry artifact hashes so external edits can
be detected. LM-002 already fixed the checksum format: `EvidenceRef.sha256`
is 64 lowercase hexadecimal characters, validated by
`crate::evidence::validate_sha256`. A SHA-256 implementation is needed to
compute those digests; ADR 0002 permits new dependencies when required, with
license and platform review.

## Decision

- Add **`sha2`** (version `0.10`, resolved `0.10.9`) to
  `[workspace.dependencies]` and consume it from `libremodeler-core`. It is
  the third external dependency of the workspace, after `serde`/`serde_json`.
- **License:** `sha2` is `MIT OR Apache-2.0`, permissive and consistent with
  the project's MIT license. Recorded in `Cargo.lock` as usual.
- **Platform:** pure-Rust implementation (via `sha2`'s default backend,
  `digest` + `cpufeatures`); no C toolchain or OpenSSL requirement, so Linux
  and Windows builds stay identical. Recorded MSRV (stable 1.93.1) is above
  the crate's requirements.
- **Usage:** digests are computed over file contents with
  `storage::sha256_hex` / `storage::hash_file` and stored in the LM-002
  `ArtifactRecord.sha256` optional field using the exact LM-002 format.

## Alternatives considered

- `ring`: rejected. Heavier, C/asm build requirements, and its API targets
  TLS-style usage; SHA-256 file hashing does not need it.
- `openssl` via a crate: rejected. Adds a system dependency and platform
  variance for no benefit at this scale.
- Hand-rolled SHA-256: rejected. Cryptographic code must not be hand-rolled;
  the implementation would need constant-time review and testing anyway.
- Deferring hashing to a future assignment: rejected. LM-003's acceptance
  criteria require recorded artifact hashes across reopen.

## Consequences

- The workspace has three external dependencies (`serde`, `serde_json`,
  `sha2`); `sha2` pulls in `digest`, `block-buffer`, `crypto-common`,
  `generic-array`, `typenum`, `cpufeatures` and `version_check` (all visible
  in `Cargo.lock`).
- Builds remain reproducible from a clean checkout; CI configuration is
  unchanged.
- Hash verification is part of `ProjectStore::validate`; mismatch handling
  (explicit import/reconciliation) is delivered by LM-015's recovery audit
  and `recovery::import_artifact`.