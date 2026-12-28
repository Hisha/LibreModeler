# Contract compatibility rules

**Applies to:** every persisted or external contract defined in
`libremodeler-core` (LM-002).
**Contract version:** `CONTRACT_VERSION` in `crates/core/src/contracts.rs`
(currently `1`).

These rules govern how contract documents evolve before release. LM-002's
scope boundary allows schemas to evolve through explicit versioning; storage
and migration of old documents is LM-003's scope.

## 1. Versioning

- Every contract document that is persisted or exchanged carries a
  `contract_version` field. The value must equal `CONTRACT_VERSION`.
- Readers **fail closed**: any document whose `contract_version` differs from
  the supported version is rejected with
  `ContractError::UnsupportedVersion` (category `unsupported_version`), which
  reports the contract name, the version found and the version supported.
  There is no silent best-effort parsing of other versions.
- Writers only ever emit the current `CONTRACT_VERSION`.
- `CONTRACT_VERSION` is bumped only by an explicit assignment decision, never
  as a side effect of a code change.

## 2. Wire format

- The serialization format is JSON (`serde_json`).
- Enums serialize as snake-case strings (e.g. `"succeeded"`, `"backend_failure"`).
- `ContractError` serializes as an internally tagged object: the variant name
  becomes the `category` field (e.g.
  `{"category": "backend_failure", "backend": "blender", "detail": "..."}`).
- Typed identifiers (project, run, revision, object, reference, action,
  artifact) and operation names serialize as plain strings. They are validated
  both on construction and on deserialization; a document carrying an invalid
  identifier fails to deserialize.
- Numbers must be finite. Constructors and `validate()` reject NaN and
  infinity with `ContractError::NonFiniteNumber`; JSON additionally cannot
  express them (`1e400`, `NaN` literals are parse errors), so non-finite
  values never reach a deserialized contract.
- Optional fields are **omitted** from the wire form when unset
  (`skip_serializing_if`), never written as explicit `null`. Readers treat a
  missing key as `None`.

## 3. Fixtures

- `fixtures/contracts/v1/` holds one representative fixture per contract
  shape, including success and failure results and a structured error.
- Fixtures are normative examples of the canonical serialized form: the
  integration tests require each fixture to deserialize, pass `validate`, and
  re-serialize to a byte-equal JSON value.
- Fixture changes follow the same rules as contract changes: a fixture may be
  edited only when the contract itself changes compatibly, and every new
  contract shape needs a fixture.

## 4. What may change without a version bump

Within version 1, all of the following are allowed because readers ignore
unknown data and missing optional keys:

- Adding a new **optional** field to a contract (writers may omit it; old
  readers ignore it).
- Adding a new contract type or record.
- Adding new validation that only rejects data that was already invalid under
  the written rules (e.g. tightening path rules to the documented ones).

Unknown JSON fields are ignored by readers (serde default), which keeps
additive changes forward-compatible.

## 5. What requires a version bump

All of the following are breaking and require a new `CONTRACT_VERSION` plus a
migration story (LM-003):

- Removing or renaming a field; changing a field's type or meaning.
- Adding or removing an enum variant. Enum variants are part of the contract:
  an unknown variant fails to deserialize, and exhaustive matching in
  consumers breaks.
- Changing identifier or operation-name rules, unit conventions
  (meters, right-handed Z-up), or the meaning of `contract_version` itself.
- Tightening validation beyond the documented rules, or changing defaults.
- Changing the status/error consistency rule of `OperationResult`
  (`failed` ⇔ structured error present).

## 6. Version bump procedure

1. Land the schema change in a new assignment with an explicit decision to
   bump `CONTRACT_VERSION`.
2. Update every contract type, its `validate()`, and the fixtures (new
   version directory, e.g. `fixtures/contracts/v2/`, keeping v1 fixtures as
   regression material until migration lands).
3. Extend `check_contract_version` support deliberately: a reader may accept
   exactly one version (current) or a documented set; the default for LM-002
   contracts is exactly the current version.
4. Record the change in `docs/adr/` and in the assignment progress file.

## 7. What is not versioned

Internal Rust types that are never serialized (helpers, builders, test
utilities) carry no contract version and may change freely under normal
API-compatibility rules.