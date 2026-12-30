//! Material intent: portable, backend-neutral material descriptions
//! (LM-019; DESIGN.md 9.1, 7.2, 7.4).
//!
//! DESIGN.md 9.1: "Represent material intent separately from
//! backend-specific shader graphs. Start with base color, roughness,
//! metallic, normal maps, and image references where supported. Track
//! color space, texture paths, provenance, and missing resources."
//!
//! This module models that intent layer only — no engine code (ADR
//! 0005 direction). Realization lives in the backend (the Blender
//! bridge's `material.assign` / `material.inspect` operations), and
//! material revisions are persisted through
//! [`crate::storage::ProjectStore`] under `materials/`.
//!
//! Design decisions (LM-019 register):
//!
//! - Every image reference carries an **explicit color space**
//!   ([`ColorSpace`]); there is no implicit default, so a texture can
//!   never be silently misinterpreted as color or non-color data.
//! - Image paths are **project-relative** and validated lexically
//!   ([`crate::evidence::validate_relative_path`]); resolution against
//!   a project root additionally checks existence, canonical
//!   containment (symlink escapes are rejected) and the optional
//!   SHA-256 integrity checksum, reporting every problem as an
//!   [`ImageDependencyIssue`] instead of failing on the first one
//!   (DESIGN.md 9.1 "missing resources"; 8.1 fail clearly or report).
//! - Material revisions own their **lineage** ([`MaterialRevisionRecord::parent_revision`])
//!   independently of base-geometry revisions; the geometry link is
//!   optional metadata, so a clean base asset can gain paint, markings
//!   and wear stages without touching geometry history (DESIGN.md 9.1
//!   manufactured-asset note).
//!
//! Out of scope (deferred by the assignment): advanced shader graphs
//! and automatic texture creation.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::ContractError;
use crate::evidence::validate_relative_path;
use crate::id::{MaterialId, MaterialRevisionId, ObjectId, ProjectId, RevisionId};
use crate::storage;

// ---------------------------------------------------------------------------
// Color spaces
// ---------------------------------------------------------------------------

/// The color space of an image reference (DESIGN.md 9.1: "Track color
/// space").
///
/// The distinction is semantic: color data (e.g. a base-color texture)
/// is sRGB-encoded and must be decoded to linear light before shading,
/// while non-color data (normal maps, roughness maps, masks) is raw
/// data that must not be transformed. Backends realize this as the
/// engine's image color space (e.g. Blender `sRGB` / `Non-Color`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorSpace {
    /// sRGB-encoded color data.
    Srgb,
    /// Non-color (raw) data such as normal or roughness maps.
    NonColor,
}

impl ColorSpace {
    /// The wire token used in bridge payloads (mirrored by the schema
    /// and the bridge's color-space table).
    #[must_use]
    pub fn wire(&self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::NonColor => "non_color",
        }
    }
}

// ---------------------------------------------------------------------------
// Image references
// ---------------------------------------------------------------------------

/// The role an image plays inside a [`MaterialIntent`].
///
/// LM-019 supports image references for the base color, roughness and
/// normal channels; metallic is modeled as a constant (DESIGN.md 9.1
/// lists "base color, roughness, metallic, normal maps" — the map is
/// the normal channel here).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageRole {
    /// Base-color (albedo) texture.
    BaseColor,
    /// Roughness texture.
    Roughness,
    /// Tangent-space normal map.
    Normal,
}

impl ImageRole {
    /// The wire token used in bridge payloads and dependency reports.
    #[must_use]
    pub fn wire(&self) -> &'static str {
        match self {
            Self::BaseColor => "base_color",
            Self::Roughness => "roughness",
            Self::Normal => "normal",
        }
    }
}

/// A safely-resolvable reference to an image file inside a project.
///
/// `path` is project-relative and passes the same lexical safety rules
/// as evidence paths (relative, normalized, no `..`, no drive/UNC
/// prefix, no backslashes); `color_space` is always explicit;
/// `sha256`, when present, is an optional integrity checksum (64
/// lowercase hex characters) verified at resolution time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureReference {
    /// Project-relative path to the image file (`/` separators).
    pub path: String,
    /// Explicit color space of the image data.
    pub color_space: ColorSpace,
    /// Optional SHA-256 checksum (64 lowercase hex characters) of the
    /// file contents, recorded so external edits can be detected
    /// (DESIGN.md 11.2 pattern).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl TextureReference {
    /// Creates a texture reference with the given path, color space and
    /// optional checksum, validating all of them.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `path` is not a
    /// safe project-relative path or `sha256` is not 64 lowercase hex
    /// characters.
    pub fn try_new(
        path: impl Into<String>,
        color_space: ColorSpace,
        sha256: Option<String>,
    ) -> Result<Self, ContractError> {
        let reference = Self {
            path: path.into(),
            color_space,
            sha256,
        };
        reference.validate()?;
        Ok(reference)
    }

    /// Re-validates the reference (also enforced on deserialized
    /// values, which bypass [`TextureReference::try_new`]).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an unsafe path or a
    /// malformed checksum.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.path.contains('\0') {
            return Err(ContractError::invalid_field(
                "path",
                "must not contain null bytes",
            ));
        }
        validate_relative_path(&self.path)?;
        if let Some(checksum) = &self.sha256 {
            crate::evidence::validate_sha256(checksum)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Material intent
// ---------------------------------------------------------------------------

/// A backend-neutral description of one material's appearance
/// (DESIGN.md 9.1: base color, roughness, metallic, normal maps and
/// image references).
///
/// Constants are plain numbers in `[0.0, 1.0]`; backends interpret
/// them as linear shader values. Alpha below 1.0 is allowed at this
/// layer (the intent records the requested color) — realizing
/// transparency is a backend concern, and LM-019 records it as an
/// unsupported feature instead of changing blend settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialIntent {
    /// Base color as RGBA components, each in `[0.0, 1.0]`.
    pub base_color: [f64; 4],
    /// Roughness constant in `[0.0, 1.0]`.
    pub roughness: f64,
    /// Metallic constant in `[0.0, 1.0]`.
    pub metallic: f64,
    /// Optional base-color texture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color_image: Option<TextureReference>,
    /// Optional roughness texture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roughness_image: Option<TextureReference>,
    /// Optional tangent-space normal-map texture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_image: Option<TextureReference>,
}

impl MaterialIntent {
    /// Creates an intent with constant base color, roughness and
    /// metallic, validating every component.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::NonFiniteNumber`] for non-finite
    /// components and [`ContractError::InvalidField`] for components
    /// outside `[0.0, 1.0]`.
    pub fn try_new(
        base_color: [f64; 4],
        roughness: f64,
        metallic: f64,
    ) -> Result<Self, ContractError> {
        let intent = Self {
            base_color,
            roughness,
            metallic,
            base_color_image: None,
            roughness_image: None,
            normal_image: None,
        };
        intent.validate()?;
        Ok(intent)
    }

    /// Sets the base-color texture.
    #[must_use]
    pub fn with_base_color_image(mut self, image: TextureReference) -> Self {
        self.base_color_image = Some(image);
        self
    }

    /// Sets the roughness texture.
    #[must_use]
    pub fn with_roughness_image(mut self, image: TextureReference) -> Self {
        self.roughness_image = Some(image);
        self
    }

    /// Sets the normal-map texture.
    #[must_use]
    pub fn with_normal_image(mut self, image: TextureReference) -> Self {
        self.normal_image = Some(image);
        self
    }

    /// Re-validates the intent (also enforced on deserialized values).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::NonFiniteNumber`] for non-finite
    /// components, [`ContractError::InvalidField`] for components
    /// outside `[0.0, 1.0]` and for any invalid image reference.
    pub fn validate(&self) -> Result<(), ContractError> {
        for (index, component) in self.base_color.iter().enumerate() {
            check_unit("base_color", index, *component)?;
        }
        check_unit_scalar("roughness", self.roughness)?;
        check_unit_scalar("metallic", self.metallic)?;
        for image in self.images() {
            image.validate()?;
        }
        Ok(())
    }

    /// Every image reference of the intent, in role order
    /// (base color, roughness, normal).
    pub fn images(&self) -> impl Iterator<Item = &TextureReference> {
        [
            self.base_color_image.as_ref(),
            self.roughness_image.as_ref(),
            self.normal_image.as_ref(),
        ]
        .into_iter()
        .flatten()
    }

    /// Every image reference paired with its role, in role order.
    pub fn image_references(&self) -> impl Iterator<Item = (ImageRole, &TextureReference)> {
        [
            (ImageRole::BaseColor, self.base_color_image.as_ref()),
            (ImageRole::Roughness, self.roughness_image.as_ref()),
            (ImageRole::Normal, self.normal_image.as_ref()),
        ]
        .into_iter()
        .filter_map(|(role, image)| image.map(|image| (role, image)))
    }
}

fn check_unit(field: &str, index: usize, value: f64) -> Result<(), ContractError> {
    let field = format!("{field}[{index}]");
    if !value.is_finite() {
        return Err(ContractError::non_finite(field));
    }
    if !(0.0..=1.0).contains(&value) {
        return Err(ContractError::invalid_field(
            field,
            format!("must be within [0, 1], got {value}"),
        ));
    }
    Ok(())
}

fn check_unit_scalar(field: &str, value: f64) -> Result<(), ContractError> {
    if !value.is_finite() {
        return Err(ContractError::non_finite(field.to_owned()));
    }
    if !(0.0..=1.0).contains(&value) {
        return Err(ContractError::invalid_field(
            field,
            format!("must be within [0, 1], got {value}"),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Assignments
// ---------------------------------------------------------------------------

/// Links one object to one material (DESIGN.md 7.2: assigning a
/// material is a general operation; 9.1: material assignments are
/// validated).
///
/// Both identifiers are already token-validated by their typed-ID
/// constructors, so pairing is infallible. Scene-level validation
/// (the object and material must exist) is enforced by the backend at
/// assignment time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterialAssignment {
    /// The object receiving the material.
    pub object_id: ObjectId,
    /// The material assigned to it.
    pub material_id: MaterialId,
}

impl MaterialAssignment {
    /// Pairs an object with a material.
    #[must_use]
    pub fn new(object_id: ObjectId, material_id: MaterialId) -> Self {
        Self {
            object_id,
            material_id,
        }
    }
}

// ---------------------------------------------------------------------------
// Material revisions
// ---------------------------------------------------------------------------

/// An immutable material revision: one version of a material's intent
/// with its own lineage (LM-019; DESIGN.md 9.1: "Keep base geometry
/// and material revisions independently traceable").
///
/// `parent_revision` chains revisions of the *same material* (the
/// material's own history); `geometry_revision`, when present, records
/// which base-geometry revision this material was developed against —
/// optional metadata, never a requirement, so material stages evolve
/// independently of geometry revisions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialRevisionRecord {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Owning project.
    pub project_id: ProjectId,
    /// The material this revision belongs to.
    pub material_id: MaterialId,
    /// Identifier of this revision.
    pub revision_id: MaterialRevisionId,
    /// Parent material revision, if any (the material's own lineage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_revision: Option<MaterialRevisionId>,
    /// The base-geometry revision this material was developed against,
    /// if known (optional; independence from geometry history).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_revision: Option<RevisionId>,
    /// The material intent this revision records.
    pub intent: MaterialIntent,
}

impl MaterialRevisionRecord {
    /// Creates a material revision record with the current contract
    /// version, validating the lineage and the intent.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `parent_revision`
    /// equals `revision_id`, or when the intent is invalid.
    pub fn try_new(
        project_id: ProjectId,
        material_id: MaterialId,
        revision_id: MaterialRevisionId,
        parent_revision: Option<MaterialRevisionId>,
        geometry_revision: Option<RevisionId>,
        intent: MaterialIntent,
    ) -> Result<Self, ContractError> {
        let record = Self {
            contract_version: CONTRACT_VERSION,
            project_id,
            material_id,
            revision_id,
            parent_revision,
            geometry_revision,
            intent,
        };
        record.validate()?;
        Ok(record)
    }

    /// Re-validates the record (contract version, lineage and intent).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for a future or
    /// unknown contract version, [`ContractError::InvalidField`] when
    /// the parent equals the revision id, and the intent's own errors
    /// for an invalid intent.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("material revision", self.contract_version)?;
        if self.parent_revision.as_ref() == Some(&self.revision_id) {
            return Err(ContractError::invalid_field(
                "parent_revision",
                format!("must not equal revision_id '{}'", self.revision_id.as_str()),
            ));
        }
        self.intent.validate()
    }
}

// ---------------------------------------------------------------------------
// Safe image resolution and dependency reporting
// ---------------------------------------------------------------------------

/// One reason an image reference could not be resolved
/// (DESIGN.md 9.1: track missing resources; 8.1: fail clearly or
/// report).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageDependencyIssue {
    /// The referenced file does not exist under the project root.
    Missing {
        /// The project-relative path as referenced.
        path: String,
    },
    /// The path could not be resolved safely (lexical violation on a
    /// deserialized value, a non-file target, a canonicalization
    /// failure, or a symlink resolving outside the project root).
    UnsafePath {
        /// The project-relative path as referenced.
        path: String,
        /// Why the path is not safely resolvable.
        reason: String,
    },
    /// The file exists but its SHA-256 does not match the recorded
    /// checksum (external edit or corruption).
    HashMismatch {
        /// The project-relative path as referenced.
        path: String,
        /// The checksum recorded in the reference.
        expected: String,
        /// The checksum computed from the file contents.
        actual: String,
    },
}

impl fmt::Display for ImageDependencyIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => {
                write!(f, "'{path}' does not exist under the project root")
            }
            Self::UnsafePath { path, reason } => {
                write!(f, "'{path}' is not safely resolvable: {reason}")
            }
            Self::HashMismatch {
                path,
                expected,
                actual,
            } => write!(
                f,
                "'{path}' checksum mismatch: expected {expected}, found {actual}"
            ),
        }
    }
}

/// One safely-resolved image reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImage {
    /// The role the image plays in the intent.
    pub role: ImageRole,
    /// The reference that was resolved.
    pub reference: TextureReference,
    /// The resolved absolute path (validated inside the project root).
    pub absolute_path: PathBuf,
}

/// The outcome of resolving every image reference of an intent: all
/// successfully resolved references plus all problems found. The
/// report is exhaustive — resolution never stops at the first issue,
/// so one call lists every missing dependency (DESIGN.md 9.1).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageDependencyReport {
    /// References that resolved safely (in role order).
    pub resolved: Vec<ResolvedImage>,
    /// Every problem found, in role order.
    pub issues: Vec<ImageDependencyIssue>,
}

impl ImageDependencyReport {
    /// Whether every reference resolved without issues.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }

    /// All issues joined into one human-readable sentence (for
    /// structured error messages).
    #[must_use]
    pub fn describe_issues(&self) -> String {
        self.issues
            .iter()
            .map(|issue| issue.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// Resolves one texture reference against a project root.
///
/// Safety rules (all fail closed):
///
/// 1. the stored path must be lexically project-relative (re-checked
///    here because deserialized values bypass construction-time
///    validation);
/// 2. the joined path must exist and be a regular file;
/// 3. the canonicalized path must stay inside the canonicalized root
///    (a symlink inside the project pointing outside is rejected);
/// 4. when the reference records a SHA-256, the file's contents must
///    hash to it.
///
/// # Errors
///
/// Returns an [`ImageDependencyIssue`] describing the first rule
/// that fails; the path is never reported as resolved when any rule
/// fails.
pub fn resolve_texture_reference(
    root: &Path,
    reference: &TextureReference,
) -> Result<PathBuf, ImageDependencyIssue> {
    if let Err(error) = reference.validate() {
        return Err(ImageDependencyIssue::UnsafePath {
            path: reference.path.clone(),
            reason: error.to_string(),
        });
    }
    let joined = root.join(&reference.path);
    let metadata = match fs::metadata(&joined) {
        Ok(metadata) => metadata,
        Err(_) => {
            return Err(ImageDependencyIssue::Missing {
                path: reference.path.clone(),
            });
        }
    };
    if !metadata.is_file() {
        return Err(ImageDependencyIssue::UnsafePath {
            path: reference.path.clone(),
            reason: "path is not a regular file".to_owned(),
        });
    }
    let canonical_root =
        fs::canonicalize(root).map_err(|error| ImageDependencyIssue::UnsafePath {
            path: reference.path.clone(),
            reason: format!("project root could not be canonicalized: {error}"),
        })?;
    let canonical =
        fs::canonicalize(&joined).map_err(|error| ImageDependencyIssue::UnsafePath {
            path: reference.path.clone(),
            reason: format!("path could not be canonicalized: {error}"),
        })?;
    if !canonical.starts_with(&canonical_root) {
        return Err(ImageDependencyIssue::UnsafePath {
            path: reference.path.clone(),
            reason: "path resolves outside the project root".to_owned(),
        });
    }
    if let Some(expected) = &reference.sha256 {
        let actual =
            storage::hash_file(&joined).map_err(|error| ImageDependencyIssue::UnsafePath {
                path: reference.path.clone(),
                reason: format!("file could not be hashed: {error}"),
            })?;
        if &actual != expected {
            return Err(ImageDependencyIssue::HashMismatch {
                path: reference.path.clone(),
                expected: expected.clone(),
                actual,
            });
        }
    }
    Ok(joined)
}

/// Resolves every image reference of `intent` against `root`,
/// collecting all results and problems into one
/// [`ImageDependencyReport`] (never stops at the first issue).
#[must_use]
pub fn resolve_intent_images(root: &Path, intent: &MaterialIntent) -> ImageDependencyReport {
    let mut report = ImageDependencyReport::default();
    for (role, reference) in intent.image_references() {
        match resolve_texture_reference(root, reference) {
            Ok(absolute_path) => report.resolved.push(ResolvedImage {
                role,
                reference: reference.clone(),
                absolute_path,
            }),
            Err(issue) => report.issues.push(issue),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "lm019-material-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn write_file(path: &Path, contents: &[u8]) {
        fs::write(path, contents).expect("write fixture file");
    }

    fn reference(path: &str) -> TextureReference {
        TextureReference::try_new(path, ColorSpace::Srgb, None).expect("valid reference")
    }

    fn intent() -> MaterialIntent {
        MaterialIntent::try_new([0.8, 0.2, 0.1, 1.0], 0.4, 0.0).expect("valid intent")
    }

    // -- intent validation -------------------------------------------------

    #[test]
    fn valid_intent_constructs_and_round_trips() {
        let intent = MaterialIntent::try_new([0.0, 1.0, 0.5, 0.25], 0.0, 1.0)
            .expect("boundary values are within [0, 1]");
        assert_eq!(intent.roughness, 0.0);
        assert_eq!(intent.metallic, 1.0);

        let json = serde_json::to_value(&intent).expect("serialize");
        let back: MaterialIntent = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, intent);
    }

    #[test]
    fn out_of_range_components_are_rejected() {
        for base_color in [
            [1.5, 0.0, 0.0, 1.0],
            [-0.1, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0001],
        ] {
            let error = MaterialIntent::try_new(base_color, 0.5, 0.5).unwrap_err();
            assert_eq!(error.category(), crate::error::ErrorCategory::InvalidInput);
            assert!(error.to_string().contains("base_color"), "{error}");
        }
        for (field, roughness, metallic) in [
            ("roughness", 1.5, 0.5),
            ("roughness", -0.5, 0.5),
            ("metallic", 0.5, 2.0),
            ("metallic", 0.5, -0.0001),
        ] {
            let error = MaterialIntent::try_new([0.5; 4], roughness, metallic).unwrap_err();
            assert_eq!(error.category(), crate::error::ErrorCategory::InvalidInput);
            assert!(error.to_string().contains(field), "{error}");
        }
    }

    #[test]
    fn non_finite_components_are_rejected() {
        // Non-finite numbers are their own ContractError variant, in the
        // InvalidInput category.
        let error = MaterialIntent::try_new([f64::NAN, 0.0, 0.0, 1.0], 0.5, 0.5).unwrap_err();
        assert!(
            matches!(error, ContractError::NonFiniteNumber { .. }),
            "{error}"
        );
        let error = MaterialIntent::try_new([0.5; 4], f64::INFINITY, 0.5).unwrap_err();
        assert!(
            matches!(error, ContractError::NonFiniteNumber { .. }),
            "{error}"
        );
        let error = MaterialIntent::try_new([0.5; 4], 0.5, f64::NAN).unwrap_err();
        assert!(
            matches!(error, ContractError::NonFiniteNumber { .. }),
            "{error}"
        );
    }

    #[test]
    fn deserialization_bypass_is_caught_by_validate() {
        // A hand-crafted document bypasses try_new; validate must
        // reject it (storage re-validates every loaded record).
        let crafted = serde_json::json!({
            "base_color": [9.0, 0.0, 0.0, 1.0],
            "roughness": 0.5,
            "metallic": 0.5,
        });
        let intent: MaterialIntent = serde_json::from_value(crafted).expect("deserialize");
        assert!(intent.validate().is_err());
    }

    // -- texture references --------------------------------------------------

    #[test]
    fn color_space_is_explicit_and_serialized() {
        let json = serde_json::to_value(ColorSpace::Srgb).expect("serialize");
        assert_eq!(json, serde_json::json!("srgb"));
        let json = serde_json::to_value(ColorSpace::NonColor).expect("serialize");
        assert_eq!(json, serde_json::json!("non_color"));
        assert_eq!(ColorSpace::Srgb.wire(), "srgb");
        assert_eq!(ColorSpace::NonColor.wire(), "non_color");
        // No default color space exists: the type has no Default impl and
        // every field of a TextureReference requires it explicitly.
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        for path in [
            "",                     // empty
            "/absolute/path.png",   // absolute
            "../escape.png",        // traversal
            "textures/../../x.png", // nested traversal
            "..",                   // bare traversal
            "a//b.png",             // not normalized
            "C:drive.png",          // drive prefix form
            "a\\b.png",             // backslash separator
            "nul\0byte.png",        // null byte
        ] {
            let error = TextureReference::try_new(path, ColorSpace::Srgb, None).unwrap_err();
            assert_eq!(error.category(), crate::error::ErrorCategory::InvalidInput);
            assert!(
                TextureReference::try_new(path, ColorSpace::Srgb, None).is_err(),
                "path {path:?} must be rejected"
            );
        }
        // Valid nested relative paths are accepted.
        assert!(TextureReference::try_new("textures/a/b.png", ColorSpace::NonColor, None).is_ok());
        assert!(TextureReference::try_new("plain.png", ColorSpace::Srgb, None).is_ok());
    }

    #[test]
    fn malformed_checksums_are_rejected() {
        for sha256 in [
            "xyz".to_owned(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b85".to_owned(), // 63 chars
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855".to_owned(), // uppercase
        ] {
            assert!(
                TextureReference::try_new("a.png", ColorSpace::Srgb, Some(sha256)).is_err(),
                "checksum must be rejected"
            );
        }
        let ok = TextureReference::try_new(
            "a.png",
            ColorSpace::Srgb,
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_owned()),
        );
        assert!(ok.is_ok());
    }

    // -- resolution ------------------------------------------------------------

    #[test]
    fn nested_reference_resolves_inside_root() {
        let root = temp_dir("resolve-ok");
        fs::create_dir_all(root.join("textures")).expect("create texture dir");
        write_file(&root.join("textures").join("deep.png"), b"not really a png");
        let reference = reference("textures/deep.png");
        let resolved = resolve_texture_reference(&root, &reference).expect("resolves");
        assert!(resolved.starts_with(&root));
        assert!(resolved.ends_with("textures/deep.png"));
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn missing_files_are_reported() {
        let root = temp_dir("resolve-missing");
        let report = resolve_intent_images(&root, &intent());
        assert!(report.is_clean()); // no images in the bare intent
        let intent = intent()
            .with_base_color_image(reference("textures/gone.png"))
            .with_normal_image(reference("also-gone.png"));
        let report = resolve_intent_images(&root, &intent);
        assert!(!report.is_clean());
        assert_eq!(report.issues.len(), 2);
        assert!(matches!(
            &report.issues[0],
            ImageDependencyIssue::Missing { path } if path == "textures/gone.png"
        ));
        assert!(report.describe_issues().contains("does not exist"));
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn hash_mismatches_are_reported_with_both_digests() {
        let root = temp_dir("resolve-hash");
        write_file(&root.join("base.png"), b"actual contents");
        let actual = storage::sha256_hex(b"actual contents");
        let wrong = "0".repeat(64);
        let reference =
            TextureReference::try_new("base.png", ColorSpace::Srgb, Some(wrong.clone()))
                .expect("valid reference");
        let error = resolve_texture_reference(&root, &reference).unwrap_err();
        match &error {
            ImageDependencyIssue::HashMismatch {
                expected,
                actual: got,
                ..
            } => {
                assert_eq!(expected, &wrong);
                assert_eq!(got, &actual);
            }
            other => panic!("unexpected issue: {other:?}"),
        }
        // The recorded checksum matches: resolves cleanly.
        let reference =
            TextureReference::try_new("base.png", ColorSpace::Srgb, Some(actual)).expect("valid");
        assert!(resolve_texture_reference(&root, &reference).is_ok());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn deserialized_unsafe_path_is_reported_not_trusted() {
        let root = temp_dir("resolve-crafted");
        let crafted = serde_json::json!({
            "base_color": [0.5, 0.5, 0.5, 1.0],
            "roughness": 0.5,
            "metallic": 0.0,
            "base_color_image": {"path": "../outside.png", "color_space": "srgb"},
        });
        let intent: MaterialIntent = serde_json::from_value(crafted).expect("deserialize");
        let report = resolve_intent_images(&root, &intent);
        assert!(matches!(
            &report.issues[0],
            ImageDependencyIssue::UnsafePath { path, .. } if path == "../outside.png"
        ));
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_reported() {
        let root = temp_dir("resolve-symlink");
        let outside = temp_dir("resolve-symlink-outside");
        write_file(&outside.join("secret.png"), b"outside the project");
        std::os::unix::fs::symlink(outside.join("secret.png"), root.join("link.png"))
            .expect("create symlink");
        let reference = reference("link.png");
        let error = resolve_texture_reference(&root, &reference).unwrap_err();
        assert!(
            matches!(&error, ImageDependencyIssue::UnsafePath { reason, .. }
                if reason.contains("outside the project root")),
            "unexpected issue: {error:?}"
        );
        fs::remove_dir_all(&root).expect("cleanup");
        fs::remove_dir_all(&outside).expect("cleanup");
    }

    // -- assignments and revisions ---------------------------------------------

    #[test]
    fn assignment_pairs_validated_ids() {
        let assignment = MaterialAssignment::new(
            ObjectId::new("cube-1").expect("object id"),
            MaterialId::new("paint").expect("material id"),
        );
        assert_eq!(assignment.object_id.as_str(), "cube-1");
        assert_eq!(assignment.material_id.as_str(), "paint");
    }

    #[test]
    fn revision_lineage_validates() {
        let project = ProjectId::new("proj").expect("project id");
        let material = MaterialId::new("paint").expect("material id");
        let revision = MaterialRevisionId::new("rev-1").expect("revision id");
        let geometry = RevisionId::new("geom-3").expect("geometry id");

        let first = MaterialRevisionRecord::try_new(
            project.clone(),
            material.clone(),
            revision.clone(),
            None,
            None,
            intent(),
        )
        .expect("root revision");
        assert!(first.parent_revision.is_none());
        assert!(first.geometry_revision.is_none());

        let second = MaterialRevisionRecord::try_new(
            project,
            material,
            MaterialRevisionId::new("rev-2").expect("id"),
            Some(revision.clone()),
            Some(geometry.clone()),
            intent(),
        )
        .expect("child revision");
        assert_eq!(second.parent_revision.as_ref(), Some(&revision));
        assert_eq!(second.geometry_revision.as_ref(), Some(&geometry));

        // Self-parenting is rejected (Revision pattern).
        let bad = MaterialRevisionRecord::try_new(
            ProjectId::new("proj").expect("id"),
            MaterialId::new("paint").expect("id"),
            revision.clone(),
            Some(revision),
            None,
            intent(),
        );
        assert!(bad.is_err());
    }

    #[test]
    fn revision_future_version_is_rejected() {
        let mut record = MaterialRevisionRecord::try_new(
            ProjectId::new("proj").expect("id"),
            MaterialId::new("paint").expect("id"),
            MaterialRevisionId::new("rev-1").expect("id"),
            None,
            None,
            intent(),
        )
        .expect("valid record");
        record.contract_version = CONTRACT_VERSION + 1;
        let error = record.validate().unwrap_err();
        assert_eq!(
            error.category(),
            crate::error::ErrorCategory::UnsupportedVersion
        );
        assert!(error.to_string().contains("material revision"), "{error}");
    }

    #[test]
    fn image_roles_are_ordered_and_wire_stable() {
        let intent = intent()
            .with_base_color_image(reference("b.png"))
            .with_roughness_image(reference("r.png"))
            .with_normal_image(reference("n.png"));
        let roles: Vec<(&str, String)> = intent
            .image_references()
            .map(|(role, reference)| (role.wire(), reference.path.clone()))
            .collect();
        assert_eq!(
            roles,
            vec![
                ("base_color", "b.png".to_owned()),
                ("roughness", "r.png".to_owned()),
                ("normal", "n.png".to_owned()),
            ]
        );
        assert_eq!(intent.images().count(), 3);
    }
}
