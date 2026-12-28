//! Ownership-bearing project records (LM-002; DESIGN.md 5, 7, 11).
//!
//! Ownership model:
//! - A [`ProjectManifest`] owns the project itself.
//! - [`Revision`], [`RunRecord`], [`SceneObject`], [`Reference`] and
//!   [`ActionRecord`] belong to a project via `project_id`.
//! - [`ActionRecord`] additionally belongs to the run that requested it via
//!   `run_id`.
//! - [`ArtifactRecord`] belongs to the revision that produced it via
//!   `revision_id`.
//!
//! Every record carries a `contract_version` that must equal
//! [`CONTRACT_VERSION`]; the `validate` method on each record re-checks all
//! fields for data arriving from untrusted sources, because deserialization
//! alone does not validate record invariants.

use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::ContractError;
use crate::evidence::validate_relative_path;
use crate::id::{ActionId, ArtifactId, ObjectId, ProjectId, ReferenceId, RevisionId, RunId};
use crate::operations::{OperationName, OperationStatus};
use crate::units::Transform;
use serde::{Deserialize, Serialize};

/// The versioned project manifest (DESIGN.md 11.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectManifest {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Identifier of the project this manifest describes.
    pub project_id: ProjectId,
    /// Project name; must be non-empty.
    pub name: String,
}

impl ProjectManifest {
    /// Creates a manifest with the current contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `name` is empty.
    pub fn try_new(project_id: ProjectId, name: impl Into<String>) -> Result<Self, ContractError> {
        let manifest = Self {
            contract_version: CONTRACT_VERSION,
            project_id,
            name: name.into(),
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Re-validates the manifest.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] or
    /// [`ContractError::InvalidField`] for invalid fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("project manifest", self.contract_version)?;
        if self.name.is_empty() {
            return Err(ContractError::invalid_field("name", "must not be empty"));
        }
        Ok(())
    }
}

/// An immutable project revision (DESIGN.md 11.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Revision {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Identifier of this revision.
    pub revision_id: RevisionId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Parent revision, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_revision: Option<RevisionId>,
    /// Backend (adapter) version that produced this revision, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_version: Option<String>,
    /// Artifacts produced by this revision. Each artifact is owned by this
    /// revision via `revision_id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ArtifactRecord>,
}

impl Revision {
    /// Creates a revision record with the current contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `parent_revision` equals
    /// `revision_id`.
    pub fn try_new(
        revision_id: RevisionId,
        project_id: ProjectId,
        parent_revision: Option<RevisionId>,
    ) -> Result<Self, ContractError> {
        Self::try_new_with_artifacts(revision_id, project_id, parent_revision, None, Vec::new())
    }

    /// Creates a revision record with backend version and artifacts.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `parent_revision` equals
    /// `revision_id`, or when any artifact is invalid: not owned by this
    /// revision, carrying an unknown contract version, having an invalid
    /// path/checksum, or duplicating another artifact id.
    pub fn try_new_with_artifacts(
        revision_id: RevisionId,
        project_id: ProjectId,
        parent_revision: Option<RevisionId>,
        backend_version: Option<String>,
        artifacts: Vec<ArtifactRecord>,
    ) -> Result<Self, ContractError> {
        let revision = Self {
            contract_version: CONTRACT_VERSION,
            revision_id,
            project_id,
            parent_revision,
            backend_version,
            artifacts,
        };
        revision.validate()?;
        Ok(revision)
    }

    /// Re-validates the revision.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] or
    /// [`ContractError::InvalidField`] for invalid fields, including invalid
    /// or misowned artifact records.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("revision", self.contract_version)?;
        if self.parent_revision.as_ref() == Some(&self.revision_id) {
            return Err(ContractError::invalid_field(
                "parent_revision",
                "must not be the revision itself",
            ));
        }
        let mut seen: Vec<&crate::id::ArtifactId> = Vec::with_capacity(self.artifacts.len());
        for artifact in &self.artifacts {
            artifact.validate()?;
            if artifact.revision_id != self.revision_id {
                return Err(ContractError::invalid_field(
                    "artifacts",
                    "artifact revision_id must match the owning revision",
                ));
            }
            if seen.contains(&&artifact.artifact_id) {
                return Err(ContractError::invalid_field(
                    "artifacts",
                    "duplicate artifact id",
                ));
            }
            seen.push(&artifact.artifact_id);
        }
        Ok(())
    }
}

/// A recorded execution run (DESIGN.md 11.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Identifier of this run.
    pub run_id: RunId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Revision this run operates on or produces.
    pub revision_id: RevisionId,
}

impl RunRecord {
    /// Creates a run record with the current contract version.
    pub fn try_new(
        run_id: RunId,
        project_id: ProjectId,
        revision_id: RevisionId,
    ) -> Result<Self, ContractError> {
        let record = Self {
            contract_version: CONTRACT_VERSION,
            run_id,
            project_id,
            revision_id,
        };
        record.validate()?;
        Ok(record)
    }

    /// Re-validates the run record.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("run record", self.contract_version)
    }
}

/// An object inside a project scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneObject {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Identifier of this object.
    pub object_id: ObjectId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Object name; must be non-empty.
    pub name: String,
    /// Placement in the scene.
    pub transform: Transform,
}

impl SceneObject {
    /// Creates a scene object with the current contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `name` is empty, or a
    /// non-finite/invalid [`Transform`] error.
    pub fn try_new(
        object_id: ObjectId,
        project_id: ProjectId,
        name: impl Into<String>,
        transform: Transform,
    ) -> Result<Self, ContractError> {
        let object = Self {
            contract_version: CONTRACT_VERSION,
            object_id,
            project_id,
            name: name.into(),
            transform,
        };
        object.validate()?;
        Ok(object)
    }

    /// Re-validates the scene object, including its transform.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`],
    /// [`ContractError::InvalidField`] or
    /// [`ContractError::NonFiniteNumber`] for invalid fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("scene object", self.contract_version)?;
        if self.name.is_empty() {
            return Err(ContractError::invalid_field("name", "must not be empty"));
        }
        self.transform.validate()
    }
}

/// A reference to external content owned by a project (DESIGN.md 11.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Identifier of this reference.
    pub reference_id: ReferenceId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Project-relative URI of the referenced content; must be non-empty.
    pub uri: String,
    /// Optional human-readable label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Reference {
    /// Creates a reference with the current contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `uri` is empty.
    pub fn try_new(
        reference_id: ReferenceId,
        project_id: ProjectId,
        uri: impl Into<String>,
        label: Option<String>,
    ) -> Result<Self, ContractError> {
        let reference = Self {
            contract_version: CONTRACT_VERSION,
            reference_id,
            project_id,
            uri: uri.into(),
            label,
        };
        reference.validate()?;
        Ok(reference)
    }

    /// Re-validates the reference.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] or
    /// [`ContractError::InvalidField`] for invalid fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("reference", self.contract_version)?;
        if self.uri.is_empty() {
            return Err(ContractError::invalid_field("uri", "must not be empty"));
        }
        Ok(())
    }
}

/// A single recorded action, owned by the run that requested it
/// (DESIGN.md 11.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionRecord {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Identifier of this action.
    pub action_id: ActionId,
    /// Run that requested this action (owner).
    pub run_id: RunId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Operation the action records.
    pub operation: OperationName,
    /// Status of the action.
    pub status: OperationStatus,
}

impl ActionRecord {
    /// Creates an action record with the current contract version.
    pub fn try_new(
        action_id: ActionId,
        run_id: RunId,
        project_id: ProjectId,
        operation: OperationName,
        status: OperationStatus,
    ) -> Result<Self, ContractError> {
        let record = Self {
            contract_version: CONTRACT_VERSION,
            action_id,
            run_id,
            project_id,
            operation,
            status,
        };
        record.validate()?;
        Ok(record)
    }

    /// Re-validates the action record.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("action record", self.contract_version)
    }
}

/// A produced artifact file, owned by the revision that produced it
/// (DESIGN.md 11.1, 11.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Identifier of this artifact.
    pub artifact_id: ArtifactId,
    /// Revision that produced this artifact (owner).
    pub revision_id: RevisionId,
    /// Artifact kind label, e.g. `mesh`, `render`, `report`; must be
    /// non-empty.
    pub kind: String,
    /// Project-relative path to the artifact file.
    pub path: String,
    /// Optional SHA-256 checksum (64 lowercase hex characters) of the file
    /// contents, recorded so external edits can be detected (DESIGN.md 11.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl ArtifactRecord {
    /// Creates an artifact record with the current contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty `kind` or an
    /// invalid `path`.
    pub fn try_new(
        artifact_id: ArtifactId,
        revision_id: RevisionId,
        kind: impl Into<String>,
        path: impl Into<String>,
    ) -> Result<Self, ContractError> {
        Self::try_new_with_hash(artifact_id, revision_id, kind, path, None)
    }

    /// Creates an artifact record with a recorded SHA-256 checksum.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty `kind`, an
    /// invalid `path`, or a `sha256` that is not 64 lowercase hexadecimal
    /// characters.
    pub fn try_new_with_hash(
        artifact_id: ArtifactId,
        revision_id: RevisionId,
        kind: impl Into<String>,
        path: impl Into<String>,
        sha256: Option<String>,
    ) -> Result<Self, ContractError> {
        let record = Self {
            contract_version: CONTRACT_VERSION,
            artifact_id,
            revision_id,
            kind: kind.into(),
            path: path.into(),
            sha256,
        };
        record.validate()?;
        Ok(record)
    }

    /// Re-validates the artifact record.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] or
    /// [`ContractError::InvalidField`] for invalid fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("artifact record", self.contract_version)?;
        if self.kind.is_empty() {
            return Err(ContractError::invalid_field("kind", "must not be empty"));
        }
        validate_relative_path(&self.path)?;
        if let Some(checksum) = &self.sha256 {
            crate::evidence::validate_sha256(checksum)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;
    use crate::units::Vector3;

    fn project() -> ProjectId {
        ProjectId::new("demo-project").unwrap()
    }
    fn run() -> RunId {
        RunId::new("run-1").unwrap()
    }
    fn revision() -> RevisionId {
        RevisionId::new("rev-1").unwrap()
    }
    fn object() -> ObjectId {
        ObjectId::new("obj-1").unwrap()
    }
    fn reference_id() -> ReferenceId {
        ReferenceId::new("ref-1").unwrap()
    }
    fn action() -> ActionId {
        ActionId::new("act-1").unwrap()
    }
    fn artifact() -> ArtifactId {
        ArtifactId::new("art-1").unwrap()
    }
    fn operation() -> OperationName {
        OperationName::new("mesh.extrude_face").unwrap()
    }
    fn transform() -> Transform {
        Transform::try_new(Vector3::ZERO, [0.0, 0.0, 0.785], 1.0).unwrap()
    }

    fn manifest() -> ProjectManifest {
        ProjectManifest::try_new(project(), "Demo project").unwrap()
    }
    fn revision_record() -> Revision {
        Revision::try_new(revision(), project(), None).unwrap()
    }
    fn run_record() -> RunRecord {
        RunRecord::try_new(run(), project(), revision()).unwrap()
    }
    fn scene_object() -> SceneObject {
        SceneObject::try_new(object(), project(), "Bracket body", transform()).unwrap()
    }
    fn reference_record() -> Reference {
        Reference::try_new(reference_id(), project(), "references/spec.png", None).unwrap()
    }
    fn action_record() -> ActionRecord {
        ActionRecord::try_new(
            action(),
            run(),
            project(),
            operation(),
            OperationStatus::Succeeded,
        )
        .unwrap()
    }
    fn artifact_record() -> ArtifactRecord {
        ArtifactRecord::try_new(
            artifact(),
            revision(),
            "mesh",
            "revisions/rev-1/bracket.blend",
        )
        .unwrap()
    }

    fn assert_unsupported(err: ContractError) {
        assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
        match err {
            ContractError::UnsupportedVersion {
                found, supported, ..
            } => {
                assert_eq!(found, CONTRACT_VERSION + 1);
                assert_eq!(supported, CONTRACT_VERSION);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn records_round_trip_through_json() {
        let records: Vec<serde_json::Value> = vec![
            serde_json::to_value(manifest()).unwrap(),
            serde_json::to_value(revision_record()).unwrap(),
            serde_json::to_value(run_record()).unwrap(),
            serde_json::to_value(scene_object()).unwrap(),
            serde_json::to_value(reference_record()).unwrap(),
            serde_json::to_value(action_record()).unwrap(),
            serde_json::to_value(artifact_record()).unwrap(),
        ];
        assert_eq!(records.len(), 7);
        for value in &records {
            assert_eq!(
                value
                    .get("contract_version")
                    .and_then(serde_json::Value::as_u64),
                Some(u64::from(CONTRACT_VERSION))
            );
        }

        // Typed deserialization proves ownership fields keep their ID kinds.
        let back: ProjectManifest = serde_json::from_value(records[0].clone()).unwrap();
        back.validate().unwrap();
        let back: Revision = serde_json::from_value(records[1].clone()).unwrap();
        back.validate().unwrap();
        let back: RunRecord = serde_json::from_value(records[2].clone()).unwrap();
        back.validate().unwrap();
        let back: SceneObject = serde_json::from_value(records[3].clone()).unwrap();
        back.validate().unwrap();
        let back: Reference = serde_json::from_value(records[4].clone()).unwrap();
        back.validate().unwrap();
        let back: ActionRecord = serde_json::from_value(records[5].clone()).unwrap();
        back.validate().unwrap();
        let back: ArtifactRecord = serde_json::from_value(records[6].clone()).unwrap();
        back.validate().unwrap();
    }

    #[test]
    fn unsupported_contract_versions_are_rejected_for_every_record() {
        assert_unsupported(
            ProjectManifest {
                contract_version: CONTRACT_VERSION + 1,
                ..manifest()
            }
            .validate()
            .unwrap_err(),
        );
        assert_unsupported(
            Revision {
                contract_version: CONTRACT_VERSION + 1,
                ..revision_record()
            }
            .validate()
            .unwrap_err(),
        );
        assert_unsupported(
            RunRecord {
                contract_version: CONTRACT_VERSION + 1,
                ..run_record()
            }
            .validate()
            .unwrap_err(),
        );
        assert_unsupported(
            SceneObject {
                contract_version: CONTRACT_VERSION + 1,
                ..scene_object()
            }
            .validate()
            .unwrap_err(),
        );
        assert_unsupported(
            Reference {
                contract_version: CONTRACT_VERSION + 1,
                ..reference_record()
            }
            .validate()
            .unwrap_err(),
        );
        assert_unsupported(
            ActionRecord {
                contract_version: CONTRACT_VERSION + 1,
                ..action_record()
            }
            .validate()
            .unwrap_err(),
        );
        assert_unsupported(
            ArtifactRecord {
                contract_version: CONTRACT_VERSION + 1,
                ..artifact_record()
            }
            .validate()
            .unwrap_err(),
        );
    }

    #[test]
    fn scene_object_validates_name_and_transform() {
        let nameless = SceneObject {
            name: String::new(),
            ..scene_object()
        };
        assert!(matches!(
            nameless.validate(),
            Err(ContractError::InvalidField { field, .. }) if field == "name"
        ));

        let broken = SceneObject {
            transform: Transform {
                translation: Vector3 {
                    x: f64::NAN,
                    y: 0.0,
                    z: 0.0,
                },
                ..transform()
            },
            ..scene_object()
        };
        assert!(matches!(
            broken.validate(),
            Err(ContractError::NonFiniteNumber { .. })
        ));
    }

    #[test]
    fn revision_rejects_self_parent() {
        let id = revision();
        let bad = Revision {
            contract_version: CONTRACT_VERSION,
            revision_id: id.clone(),
            project_id: project(),
            parent_revision: Some(id),
            backend_version: None,
            artifacts: Vec::new(),
        };
        assert!(matches!(
            bad.validate(),
            Err(ContractError::InvalidField { field, .. }) if field == "parent_revision"
        ));
    }

    #[test]
    fn revision_validates_artifact_ownership_and_uniqueness() {
        // Artifact owned by a different revision is rejected.
        let foreign = ArtifactRecord::try_new(
            ArtifactId::new("art-other").unwrap(),
            RevisionId::new("rev-other").unwrap(),
            "mesh",
            "revisions/rev-other/x.blend",
        )
        .unwrap();
        let bad =
            Revision::try_new_with_artifacts(revision(), project(), None, None, vec![foreign]);
        assert!(matches!(
            bad.unwrap_err(),
            ContractError::InvalidField { field, .. } if field == "artifacts"
        ));

        // Duplicate artifact ids are rejected.
        let first = artifact_record();
        let duplicate = ArtifactRecord::try_new(
            first.artifact_id.clone(),
            revision(),
            "render",
            "exports/rev-1/preview.png",
        )
        .unwrap();
        let bad = Revision::try_new_with_artifacts(
            revision(),
            project(),
            None,
            None,
            vec![first, duplicate],
        );
        assert!(matches!(
            bad.unwrap_err(),
            ContractError::InvalidField { field, .. } if field == "artifacts"
        ));
    }

    #[test]
    fn artifact_rejects_malformed_sha256() {
        let err = ArtifactRecord::try_new_with_hash(
            artifact(),
            revision(),
            "mesh",
            "revisions/rev-1/bracket.blend",
            Some("not-a-checksum".into()),
        )
        .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "sha256"),
            "unexpected error: {err:?}"
        );

        // A valid lowercase checksum is accepted and round-trips.
        let record = ArtifactRecord::try_new_with_hash(
            artifact(),
            revision(),
            "mesh",
            "revisions/rev-1/bracket.blend",
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()),
        )
        .unwrap();
        let json = serde_json::to_value(&record).unwrap();
        let back: ArtifactRecord = serde_json::from_value(json).unwrap();
        assert_eq!(back, record);
    }

    #[test]
    fn optional_record_fields_omit_on_the_wire_when_unset() {
        // Revision without backend version/artifacts omits both keys.
        let json = serde_json::to_value(revision_record()).unwrap();
        assert!(json.get("backend_version").is_none());
        assert!(json.get("artifacts").is_none());

        // Artifact without a checksum omits the key.
        let json = serde_json::to_value(artifact_record()).unwrap();
        assert!(json.get("sha256").is_none());

        // Old wire forms without the new fields still deserialize.
        let legacy: Revision = serde_json::from_str(
            r#"{"contract_version":1,"revision_id":"rev-1","project_id":"demo-project"}"#,
        )
        .unwrap();
        legacy.validate().unwrap();
        assert_eq!(legacy.backend_version, None);
        assert!(legacy.artifacts.is_empty());
    }

    #[test]
    fn reference_rejects_empty_uri() {
        let bad = Reference {
            uri: String::new(),
            ..reference_record()
        };
        assert!(matches!(
            bad.validate(),
            Err(ContractError::InvalidField { field, .. }) if field == "uri"
        ));
    }

    #[test]
    fn artifact_rejects_empty_kind_and_bad_paths() {
        let bad = ArtifactRecord {
            kind: String::new(),
            ..artifact_record()
        };
        assert!(matches!(
            bad.validate(),
            Err(ContractError::InvalidField { field, .. }) if field == "kind"
        ));

        for path in ["/etc/passwd", "revisions/../secret", "a//b"] {
            let bad = ArtifactRecord {
                path: path.into(),
                ..artifact_record()
            };
            assert!(
                matches!(bad.validate(), Err(ContractError::InvalidField { .. })),
                "path should be rejected: {path}"
            );
        }
    }
}
