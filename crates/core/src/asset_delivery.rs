//! Asset delivery evidence: export + re-import checks (LM-021;
//! DESIGN.md 7.4, 8.1, 10.1–10.2, 11.2).
//!
//! DESIGN.md 7.4: "record unsupported features, conversions and known
//! losses" — a delivery must never assume a lossless round trip. 8.1:
//! adapters export "supported formats with conversion warnings". 10.1:
//! deliverables carry evidence (existence, re-import checks, units).
//! 10.2: checks document their tolerances. 11.2: "Export to new paths
//! by default unless overwrite is authorized."
//!
//! This module is the **typed evidence** side of that contract. The
//! Blender bridge (`asset.export` / `asset.reimport`, LM-021) produces
//! the raw facts; a caller (the deterministic workflow, or an
//! acceptance test) assembles them into a [`DeliveryReport`] that
//! distinguishes the three evidence sources DESIGN.md 10.1 asks to keep
//! apart:
//!
//! - [`NativeSourceEvidence`] — the staged native `.blend` (path,
//!   SHA-256 of the accepted revision) and the per-object measurements
//!   taken **before** export;
//! - [`ExportEvidence`] — the exported artifact (format, path, SHA-256,
//!   byte size, glTF container facts) and the per-object facts the
//!   exporter saw;
//! - [`ReimportEvidence`] — the measurements taken after importing the
//!   artifact into an **isolated** workspace (a fresh Blender process
//!   that never loads the native file).
//!
//! [`ConversionRecord`]s state every conversion the delivery performed —
//! units, axes, materials, dependencies, geometry — each with an
//! explicit [`ConversionRecord::lossy`] flag and a note; a loss is
//! never reported as lossless by omission. [`compare_object`] turns the
//! before/after measurements into [`ComparisonCheck`] outcomes against
//! the documented tolerances ([`TOLERANCE_DIMENSIONS_M`],
//! [`TOLERANCE_FACTOR`]); triangulation-aware face counting avoids a
//! false loss report for quads→triangles.
//!
//! The format gate itself ("advertise other formats only when tested")
//! is enforced at runtime by the bridge; this module records whatever
//! format token the delivery used and validates it as a token.

use serde::{Deserialize, Serialize};

use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::ContractError;
use crate::evidence::validate_sha256;

/// Documented tolerance for world-space dimension comparisons (meters,
/// absolute per axis). DESIGN.md 10.2 requires documented defaults
/// rather than invented precision: 0.1 mm covers float32 quantization of
/// glTF accessors plus meter-scale transforms with margin, far below any
/// modeling-relevant difference.
pub const TOLERANCE_DIMENSIONS_M: f64 = 1e-4;

/// Documented tolerance for material factor comparisons (base color
/// channels, roughness, metallic; absolute). glTF stores factors as
/// float32, so a float64→float32→float64 round trip shifts values by at
/// most ~6e-8; 1e-3 documents the quantization band with wide margin
/// while still catching real material changes.
pub const TOLERANCE_FACTOR: f64 = 1e-3;

/// The aspect of the delivery a [`ConversionRecord`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversionAspect {
    /// Length units of the native scene vs. the exported artifact.
    Units,
    /// Up-axis / handedness conventions (e.g. Z-up right-handed →
    /// glTF Y-up right-handed).
    Axes,
    /// Shader material content (constants, textures, node graphs).
    Materials,
    /// External dependencies (image files, linked assets) and how they
    /// travel into the artifact.
    Dependencies,
    /// Mesh geometry representation (topology, triangulation, modifier
    /// history).
    Geometry,
}

impl ConversionAspect {
    /// Stable lowercase wire token (`units`, `axes`, `materials`,
    /// `dependencies`, `geometry`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Units => "units",
            Self::Axes => "axes",
            Self::Materials => "materials",
            Self::Dependencies => "dependencies",
            Self::Geometry => "geometry",
        }
    }
}

/// One conversion the delivery performed, with its known loss state.
///
/// DESIGN.md 7.4: conversions and known losses are *recorded*. Each
/// record names the [`ConversionAspect`], states whether the conversion
/// is lossy for the recorded fixture, and carries a human-readable note
/// (what converted, what — if anything — does not survive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversionRecord {
    /// Which part of the delivery this record describes.
    pub aspect: ConversionAspect,
    /// `true` when the conversion does not fully preserve the native
    /// content (e.g. quad→triangle tessellation, applied modifier
    /// history, procedural shaders beyond the portable intent).
    pub lossy: bool,
    /// What was converted and what survives (or is lost). Non-empty.
    pub note: String,
}

impl ConversionRecord {
    /// Creates a record, validating the note is non-empty.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty note.
    pub fn try_new(
        aspect: ConversionAspect,
        lossy: bool,
        note: impl Into<String>,
    ) -> Result<Self, ContractError> {
        let note = note.into();
        if note.is_empty() {
            return Err(ContractError::invalid_field(
                "conversion note",
                "must not be empty",
            ));
        }
        Ok(Self {
            aspect,
            lossy,
            note,
        })
    }
}

/// Per-object measurements of the native scene, taken before export
/// (LM-021 requirement: the report distinguishes native source evidence).
///
/// `triangle_count` is the native tessellation-equivalent: the sum of
/// `len(face.vertices) - 2` over every face — what the geometry becomes
/// once every polygon is triangulated. Comparing it against the
/// re-imported face count (glTF primitives are triangles) is the
/// triangulation-aware geometry check; raw face counts differ by design
/// when the native mesh carries quads or n-gons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeObjectEvidence {
    /// Stable object id (`lm_object_id` token).
    pub object_id: String,
    /// Blender display name at export time (informational).
    pub name: String,
    /// World-space axis-aligned bounding dimensions (meters).
    pub dimensions_m: [f64; 3],
    /// Number of mesh vertices.
    pub vertex_count: u64,
    /// Number of mesh faces (polygons as stored natively).
    pub face_count: u64,
    /// Tessellation-equivalent face count: `Σ (face vertices − 2)`.
    pub triangle_count: u64,
    /// Number of mesh loops (one per face corner).
    pub loop_count: u64,
    /// Sorted names of the mesh's UV layers (LM-020 tracking).
    pub uv_layers: Vec<String>,
    /// Names of the materials assigned to the object, in slot order.
    pub material_names: Vec<String>,
    /// Per-material facts read from the native scene (constants and
    /// image dependencies as the exporter's source of truth sees them).
    pub materials: Vec<NativeMaterialEvidence>,
}

/// One material's native facts (mirrors the re-imported shape so the
/// comparison is apples-to-apples).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeMaterialEvidence {
    /// Material display name (Blender datablock name).
    pub name: String,
    /// Principled BSDF base color constant (RGBA, `[0, 1]` channels),
    /// or `None` when the material has no Principled BSDF node **or
    /// the Base Color input is node-driven** — a linked socket's
    /// default is not part of the artifact (the glTF exporter omits
    /// the factor for linked inputs), so there is no portable constant
    /// to compare.
    pub base_color: Option<[f64; 4]>,
    /// Principled BSDF roughness constant, or `None` (no Principled
    /// node, or the Roughness input is node-driven).
    pub roughness: Option<f64>,
    /// Principled BSDF metallic constant, or `None` (no Principled
    /// node, or the Metallic input is node-driven).
    pub metallic: Option<f64>,
    /// Image dependencies wired into the material.
    pub images: Vec<NativeMaterialImage>,
}

/// One image dependency of a native material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeMaterialImage {
    /// Blender image datablock name.
    pub name: String,
    /// Absolute source file path (as resolved by the bridge), or `None`
    /// for packed/generated images without a file path.
    pub source_path: Option<String>,
    /// Color space tag (`sRGB`, `Non-Color`, ...).
    pub colorspace: String,
    /// Image width in pixels.
    pub width_px: u32,
    /// Image height in pixels.
    pub height_px: u32,
}

/// The native source side of a delivery: the staged `.blend` file and
/// the pre-export measurements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeSourceEvidence {
    /// Absolute path of the native `.blend` file.
    pub scene_path: String,
    /// SHA-256 (64 lowercase hex) of the accepted revision file at
    /// export time — the caller re-hashes after export/re-import and
    /// requires it unchanged (DESIGN.md 11.2 native preservation).
    pub scene_sha256: String,
    /// Per-object measurements, in a stable order chosen by the caller.
    pub objects: Vec<NativeObjectEvidence>,
}

/// Per-object facts of the exported artifact, as the exporter saw them
/// in the native scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportedObjectEvidence {
    /// Stable object id (`lm_object_id` token).
    pub object_id: String,
    /// Blender display name (informational).
    pub name: String,
    /// Number of mesh vertices at export time.
    pub vertex_count: u64,
    /// Number of mesh faces (polygons) at export time.
    pub face_count: u64,
    /// Number of mesh loops at export time.
    pub loop_count: u64,
    /// Tessellation-equivalent face count: `Σ (face vertices − 2)`.
    pub triangle_count: u64,
    /// World-space axis-aligned bounding dimensions (meters).
    pub dimensions_m: [f64; 3],
    /// Sorted UV layer names.
    pub uv_layers: Vec<String>,
    /// Modifier stack depth at export time (export applies it; the
    /// applied history does not survive the artifact).
    pub modifier_count: u64,
    /// Materials assigned to the object, in slot order.
    pub materials: Vec<NativeMaterialEvidence>,
}

/// The export side of a delivery: the exported artifact and its glTF
/// container facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportEvidence {
    /// Export format token (the bridge's tested set, e.g. `glb`).
    pub format: String,
    /// Absolute path of the exported artifact.
    pub path: String,
    /// SHA-256 (64 lowercase hex) of the artifact bytes.
    pub sha256: String,
    /// Artifact size in bytes.
    pub byte_size: u64,
    /// glTF asset version reported by the container (e.g. `2.0`).
    pub gltf_version: String,
    /// glTF generator string reported by the container.
    pub gltf_generator: String,
    /// Mesh/material/image/node counts inside the glTF container.
    pub gltf_counts: GltfContainerCounts,
    /// Scene unit settings recorded at export time (the bridge reads
    /// them from the native scene; the artifact's unit convention is
    /// the glTF meter convention — see the conversion records).
    pub scene_units: SceneUnitFacts,
    /// Per-object facts the exporter saw.
    pub objects: Vec<ExportedObjectEvidence>,
    /// Warnings the exporter/bridge raised (non-empty entries).
    pub warnings: Vec<String>,
}

/// Object counts inside a glTF container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GltfContainerCounts {
    /// Number of `meshes` entries.
    pub meshes: u64,
    /// Number of `materials` entries.
    pub materials: u64,
    /// Number of `images` entries.
    pub images: u64,
    /// Number of `nodes` entries.
    pub nodes: u64,
}

/// Blender scene unit settings at export time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneUnitFacts {
    /// Unit system (`METRIC`, `IMPERIAL`, ...).
    pub system: String,
    /// Scale from Blender units to meters.
    pub scale_length: f64,
    /// Display length unit (`METERS`, `CENTIMETERS`, ...).
    pub length_unit: String,
}

/// One image of a re-imported material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReimportedMaterialImage {
    /// Image datablock name inside the isolated workspace.
    pub name: String,
    /// Color space tag after re-import (must match the native tag for
    /// the comparison to pass).
    pub colorspace: String,
    /// Image width in pixels.
    pub width_px: u32,
    /// Image height in pixels.
    pub height_px: u32,
    /// `true` when the image is packed into the artifact (GLB embeds
    /// images in its buffer — the external dependency no longer exists
    /// as a file; see the dependency conversion record).
    pub packed: bool,
}

/// One material of a re-imported object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReimportedMaterialEvidence {
    /// Material datablock name after re-import.
    pub name: String,
    /// Principled BSDF base color constant (RGBA), or `None` when the
    /// re-imported material has no Principled BSDF node **or the Base
    /// Color input is node-driven** (same semantics as
    /// [`NativeMaterialEvidence::base_color`]).
    pub base_color: Option<[f64; 4]>,
    /// Principled BSDF roughness constant, or `None` (no Principled
    /// node, or the Roughness input is node-driven).
    pub roughness: Option<f64>,
    /// Principled BSDF metallic constant, or `None` (no Principled
    /// node, or the Metallic input is node-driven).
    pub metallic: Option<f64>,
    /// Image dependencies rebuilt from the artifact.
    pub images: Vec<ReimportedMaterialImage>,
}

/// Per-object measurements of a re-imported artifact (isolated
/// workspace).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReimportedObjectEvidence {
    /// Object display name after re-import (informational; glTF node
    /// names, not the native `lm_object_id`).
    pub name: String,
    /// Number of vertices after re-import.
    pub vertex_count: u64,
    /// Number of edges after re-import.
    pub edge_count: u64,
    /// Number of faces after re-import (glTF primitives are triangles,
    /// so this is the tessellated face count).
    pub face_count: u64,
    /// Number of loops after re-import.
    pub loop_count: u64,
    /// Tessellation-equivalent face count: `Σ (face vertices − 2)`.
    pub triangle_count: u64,
    /// World-space axis-aligned bounding dimensions (meters).
    pub dimensions_m: [f64; 3],
    /// World-space bounds minimum (meters), or `None` when the mesh has
    /// no vertices or non-finite world positions.
    pub bounds_min_m: Option<[f64; 3]>,
    /// World-space bounds maximum (meters), or `None` under the same
    /// conditions.
    pub bounds_max_m: Option<[f64; 3]>,
    /// Sorted UV layer names after re-import.
    pub uv_layers: Vec<String>,
    /// Materials rebuilt from the artifact, in slot order.
    pub materials: Vec<ReimportedMaterialEvidence>,
}

/// The re-import side of a delivery: measurements taken after importing
/// the artifact into an isolated workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReimportEvidence {
    /// Absolute path of the artifact that was re-imported.
    pub glb_path: String,
    /// Per-object measurements, in a stable order chosen by the caller.
    pub objects: Vec<ReimportedObjectEvidence>,
}

/// One before/after measurement outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparisonCheck {
    /// Check name (e.g. `dimensions`, `triangulated_face_count`).
    pub name: String,
    /// Whether the outcome is within the documented tolerance.
    pub passed: bool,
    /// Human-readable outcome detail, including the observed values.
    pub detail: String,
}

/// The outcome of comparing native evidence against re-imported
/// evidence ([`compare_object`] produces the checks).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoundTripComparison {
    /// The per-object (or delivery-level) check outcomes.
    pub checks: Vec<ComparisonCheck>,
}

impl RoundTripComparison {
    /// `true` when every check passed (an empty comparison passes —
    /// callers that need checks require them in the report validation).
    #[must_use]
    pub fn all_passed(&self) -> bool {
        self.checks.iter().all(|check| check.passed)
    }
}

/// The full delivery report: three distinguished evidence sections, the
/// conversion records, and the round-trip comparison (LM-021
/// acceptance 3: reports distinguish native source, export and
/// re-import evidence).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeliveryReport {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Export format token used (the bridge's tested set).
    pub format: String,
    /// Every conversion the delivery performed, losses included.
    pub conversions: Vec<ConversionRecord>,
    /// Native source evidence (scene file + pre-export measurements).
    pub native: NativeSourceEvidence,
    /// Export evidence (artifact + container facts).
    pub export: ExportEvidence,
    /// Re-import evidence (isolated-workspace measurements).
    pub reimport: ReimportEvidence,
    /// Round-trip comparison outcomes.
    pub comparison: RoundTripComparison,
}

impl DeliveryReport {
    /// Creates a delivery report, validating every field.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for a stale
    /// contract version and [`ContractError::InvalidField`] for an empty
    /// format, an empty conversion note, a malformed SHA-256, a relative
    /// scene/artifact path, a non-finite or out-of-range dimension or
    /// factor, an inconsistent triangle/face count, an empty comparison
    /// or an empty object set.
    #[allow(clippy::too_many_arguments)]
    pub fn try_new(
        format: impl Into<String>,
        conversions: Vec<ConversionRecord>,
        native: NativeSourceEvidence,
        export: ExportEvidence,
        reimport: ReimportEvidence,
        comparison: RoundTripComparison,
    ) -> Result<Self, ContractError> {
        let report = Self {
            contract_version: CONTRACT_VERSION,
            format: format.into(),
            conversions,
            native,
            export,
            reimport,
            comparison,
        };
        report.validate()?;
        Ok(report)
    }

    fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("delivery report", self.contract_version)?;
        if self.format.is_empty() {
            return Err(ContractError::invalid_field("format", "must not be empty"));
        }
        if self.conversions.is_empty() {
            return Err(ContractError::invalid_field(
                "conversions",
                "a delivery report must record its conversions",
            ));
        }
        for (index, record) in self.conversions.iter().enumerate() {
            if record.note.is_empty() {
                return Err(ContractError::invalid_field(
                    "conversions",
                    format!("record {index} has an empty note"),
                ));
            }
        }
        if self.native.scene_path.is_empty() || !self.native.scene_path.starts_with('/') {
            return Err(ContractError::invalid_field(
                "native.scene_path",
                "must be an absolute path",
            ));
        }
        validate_sha256(&self.native.scene_sha256)?;
        if self.native.objects.is_empty() {
            return Err(ContractError::invalid_field(
                "native.objects",
                "a delivery report must measure at least one native object",
            ));
        }
        for object in &self.native.objects {
            validate_object_evidence(
                &object.object_id,
                &object.name,
                &object.dimensions_m,
                object.face_count,
                object.triangle_count,
                object.loop_count,
            )?;
            for material in &object.materials {
                validate_material_facts(&material.name, material.base_color)?;
                for image in &material.images {
                    if image.name.is_empty() {
                        return Err(ContractError::invalid_field(
                            "native material image name",
                            "must not be empty",
                        ));
                    }
                }
            }
        }
        if self.export.path.is_empty() || !self.export.path.starts_with('/') {
            return Err(ContractError::invalid_field(
                "export.path",
                "must be an absolute path",
            ));
        }
        validate_sha256(&self.export.sha256)?;
        if self.export.byte_size == 0 {
            return Err(ContractError::invalid_field(
                "export.byte_size",
                "an exported artifact must not be empty",
            ));
        }
        if self.export.gltf_version.is_empty() {
            return Err(ContractError::invalid_field(
                "export.gltf_version",
                "must not be empty",
            ));
        }
        if !self.export.scene_units.scale_length.is_finite()
            || self.export.scene_units.scale_length <= 0.0
        {
            return Err(ContractError::invalid_field(
                "export.scene_units.scale_length",
                "must be a positive finite number",
            ));
        }
        if self.export.scene_units.system.is_empty()
            || self.export.scene_units.length_unit.is_empty()
        {
            return Err(ContractError::invalid_field(
                "export.scene_units",
                "system and length_unit must not be empty",
            ));
        }
        if self.export.objects.is_empty() {
            return Err(ContractError::invalid_field(
                "export.objects",
                "an export must report at least one object",
            ));
        }
        for object in &self.export.objects {
            validate_object_evidence(
                &object.object_id,
                &object.name,
                &object.dimensions_m,
                object.face_count,
                object.triangle_count,
                object.loop_count,
            )?;
            for material in &object.materials {
                validate_material_facts(&material.name, material.base_color)?;
            }
        }
        for warning in &self.export.warnings {
            if warning.is_empty() {
                return Err(ContractError::invalid_field(
                    "export.warnings",
                    "warning entries must not be empty",
                ));
            }
        }
        if self.reimport.glb_path.is_empty() || !self.reimport.glb_path.starts_with('/') {
            return Err(ContractError::invalid_field(
                "reimport.glb_path",
                "must be an absolute path",
            ));
        }
        if self.reimport.objects.is_empty() {
            return Err(ContractError::invalid_field(
                "reimport.objects",
                "a re-import must measure at least one object",
            ));
        }
        for object in &self.reimport.objects {
            if object.name.is_empty() {
                return Err(ContractError::invalid_field(
                    "reimport object name",
                    "must not be empty",
                ));
            }
            validate_finite_vector(&object.dimensions_m, "reimport dimensions_m")?;
            if object.triangle_count < object.face_count {
                return Err(ContractError::invalid_field(
                    "reimport triangle_count",
                    format!(
                        "{} is below the face count {}",
                        object.triangle_count, object.face_count
                    ),
                ));
            }
            for material in &object.materials {
                validate_material_facts(&material.name, material.base_color)?;
                if let Some(value) = material.roughness
                    && !(0.0..=1.0).contains(&value)
                {
                    return Err(ContractError::invalid_field(
                        "reimport roughness",
                        format!("{value} outside [0, 1]"),
                    ));
                }
                if let Some(value) = material.metallic
                    && !(0.0..=1.0).contains(&value)
                {
                    return Err(ContractError::invalid_field(
                        "reimport metallic",
                        format!("{value} outside [0, 1]"),
                    ));
                }
            }
        }
        if self.comparison.checks.is_empty() {
            return Err(ContractError::invalid_field(
                "comparison.checks",
                "a delivery report must carry at least one comparison check",
            ));
        }
        for check in &self.comparison.checks {
            if check.name.is_empty() || check.detail.is_empty() {
                return Err(ContractError::invalid_field(
                    "comparison.checks",
                    "check name and detail must not be empty",
                ));
            }
        }
        Ok(())
    }
}

fn validate_finite_vector(values: &[f64; 3], field: &str) -> Result<(), ContractError> {
    if !values.iter().all(|value| value.is_finite()) {
        return Err(ContractError::non_finite(field));
    }
    Ok(())
}

fn validate_material_facts(name: &str, base_color: Option<[f64; 4]>) -> Result<(), ContractError> {
    if name.is_empty() {
        return Err(ContractError::invalid_field(
            "material name",
            "must not be empty",
        ));
    }
    if let Some(color) = base_color {
        validate_finite_vector(&[color[0], color[1], color[2]], "base_color")?;
        if !color[3].is_finite() {
            return Err(ContractError::non_finite("base_color"));
        }
        if !color.iter().all(|channel| (0.0..=1.0).contains(channel)) {
            return Err(ContractError::invalid_field(
                "base_color",
                "channels must be within [0, 1]",
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_object_evidence(
    object_id: &str,
    name: &str,
    dimensions_m: &[f64; 3],
    face_count: u64,
    triangle_count: u64,
    loop_count: u64,
) -> Result<(), ContractError> {
    if object_id.is_empty() {
        return Err(ContractError::invalid_field(
            "object_id",
            "must not be empty",
        ));
    }
    if name.is_empty() {
        return Err(ContractError::invalid_field(
            "object name",
            "must not be empty",
        ));
    }
    validate_finite_vector(dimensions_m, "dimensions_m")?;
    if triangle_count < face_count {
        return Err(ContractError::invalid_field(
            "triangle_count",
            format!(
                "{triangle_count} is below the face count {face_count} (every \
                 face contributes at least one triangle)"
            ),
        ));
    }
    if face_count > 0 && loop_count < face_count {
        return Err(ContractError::invalid_field(
            "loop_count",
            format!(
                "{loop_count} is below the face count {face_count} (every face \
                 has at least three loops)"
            ),
        ));
    }
    Ok(())
}

/// Compares one native object's pre-export measurements against the
/// re-imported object, producing [`ComparisonCheck`] outcomes against
/// the documented tolerances ([`TOLERANCE_DIMENSIONS_M`],
/// [`TOLERANCE_FACTOR`]).
///
/// The checks are the "supported measurements" of DESIGN.md 10.1 for a
/// GLB delivery:
///
/// - `dimensions` — world-space dimensions within
///   [`TOLERANCE_DIMENSIONS_M`] per axis (float32 accessor quantization
///   plus the Y-up↔Z-up transform round trip);
/// - `triangulated_face_count` — the native tessellation-equivalent
///   `triangle_count` equals the re-imported face count (glTF
///   primitives are triangles; this is triangulation-aware, so quads do
///   not read as a loss);
/// - `uv_layer_count` — the number of UV layers is preserved (layer
///   *names* may differ between the native unwrap and the glTF import;
///   the count is the supported measurement);
/// - `material_names` — the sorted material name sets are equal (names
///   survive the GLB material round trip);
/// - `base_color` / `roughness` / `metallic` — per matched material,
///   the Principled BSDF constants are equal within
///   [`TOLERANCE_FACTOR`] (glTF float32 quantization). An input driven
///   by a node link reports `None` on **both** sides (the exporter
///   omits the factor for linked inputs — probe-verified: a
///   texture-driven Base Color carries no `baseColorFactor`), and a
///   `None` pair passes as "no portable constant"; a presence mismatch
///   (one side linked, the other constant) fails, because the artifact
///   changed what drives the input. The texture itself is covered by
///   the `image_colorspaces` check;
/// - `image_colorspaces` — per matched material, the image color space
///   multiset is preserved (sRGB / Non-Color tags survive).
///
/// Vertex and loop counts are deliberately *not* checked for equality:
/// tessellation and per-face-corner splitting can legitimately change
/// them; the evidence sections record the raw values either way.
#[must_use]
pub fn compare_object(
    native: &NativeObjectEvidence,
    reimported: &ReimportedObjectEvidence,
) -> Vec<ComparisonCheck> {
    let mut checks = Vec::new();

    // Dimensions within tolerance.
    let worst = native
        .dimensions_m
        .iter()
        .zip(&reimported.dimensions_m)
        .fold(0.0f64, |worst, (a, b)| worst.max((a - b).abs()));
    checks.push(ComparisonCheck {
        name: "dimensions".to_string(),
        passed: worst <= TOLERANCE_DIMENSIONS_M,
        detail: format!(
            "max per-axis difference {worst:.e} m (tolerance \
             {TOLERANCE_DIMENSIONS_M:e} m); native {:?} vs re-imported {:?}",
            native.dimensions_m, reimported.dimensions_m
        ),
    });

    // Triangulation-aware face count.
    checks.push(ComparisonCheck {
        name: "triangulated_face_count".to_string(),
        passed: native.triangle_count == reimported.face_count,
        detail: format!(
            "native tessellation-equivalent {} triangles vs re-imported {} \
             faces (glTF primitives are triangles)",
            native.triangle_count, reimported.face_count
        ),
    });

    // UV layer count.
    checks.push(ComparisonCheck {
        name: "uv_layer_count".to_string(),
        passed: native.uv_layers.len() == reimported.uv_layers.len(),
        detail: format!(
            "native {} UV layer(s) {:?} vs re-imported {} UV layer(s) {:?} \
             (names may differ; the count is the supported measurement)",
            native.uv_layers.len(),
            native.uv_layers,
            reimported.uv_layers.len(),
            reimported.uv_layers
        ),
    });

    // Material name sets.
    let mut native_materials: Vec<&str> = native
        .materials
        .iter()
        .map(|material| material.name.as_str())
        .collect();
    let mut reimported_materials: Vec<&str> = reimported
        .materials
        .iter()
        .map(|material| material.name.as_str())
        .collect();
    native_materials.sort_unstable();
    reimported_materials.sort_unstable();
    checks.push(ComparisonCheck {
        name: "material_names".to_string(),
        passed: native_materials == reimported_materials,
        detail: format!(
            "native materials {native_materials:?} vs re-imported \
             {reimported_materials:?}"
        ),
    });

    // Per-material factors and image color spaces (matched by name).
    for native_material in &native.materials {
        let Some(reimported_material) = reimported
            .materials
            .iter()
            .find(|material| material.name == native_material.name)
        else {
            checks.push(ComparisonCheck {
                name: format!("factor:{}", native_material.name),
                passed: false,
                detail: format!(
                    "material '{}' is missing from the re-imported object",
                    native_material.name
                ),
            });
            continue;
        };
        checks.push(compare_factor(
            &format!("base_color:{}", native_material.name),
            native_material.base_color,
            reimported_material.base_color,
        ));
        checks.push(compare_optional_factor(
            &format!("roughness:{}", native_material.name),
            native_material.roughness,
            reimported_material.roughness,
        ));
        checks.push(compare_optional_factor(
            &format!("metallic:{}", native_material.name),
            native_material.metallic,
            reimported_material.metallic,
        ));

        let mut native_colorspaces: Vec<&str> = native_material
            .images
            .iter()
            .map(|image| image.colorspace.as_str())
            .collect();
        let mut reimported_colorspaces: Vec<&str> = reimported_material
            .images
            .iter()
            .map(|image| image.colorspace.as_str())
            .collect();
        native_colorspaces.sort_unstable();
        reimported_colorspaces.sort_unstable();
        checks.push(ComparisonCheck {
            name: format!("image_colorspaces:{}", native_material.name),
            passed: native_colorspaces == reimported_colorspaces,
            detail: format!(
                "material '{}': native color spaces {native_colorspaces:?} vs \
                 re-imported {reimported_colorspaces:?}",
                native_material.name
            ),
        });
    }

    checks
}

fn compare_factor(
    name: &str,
    native: Option<[f64; 4]>,
    reimported: Option<[f64; 4]>,
) -> ComparisonCheck {
    let (Some(native), Some(reimported)) = (native, reimported) else {
        let both_absent = native.is_none() && reimported.is_none();
        return ComparisonCheck {
            name: name.to_string(),
            passed: native.is_none() == reimported.is_none(),
            detail: if both_absent {
                format!(
                    "neither side carries a portable base color constant \
                     (no Principled BSDF, or the input is node-driven on \
                     both sides); native {native:?} vs re-imported \
                     {reimported:?}"
                )
            } else {
                format!(
                    "base color presence differs: native {native:?} vs \
                     re-imported {reimported:?}"
                )
            },
        };
    };
    let worst = native
        .iter()
        .zip(&reimported)
        .fold(0.0f64, |worst, (a, b)| worst.max((a - b).abs()));
    ComparisonCheck {
        name: name.to_string(),
        passed: worst <= TOLERANCE_FACTOR,
        detail: format!(
            "max channel difference {worst:.e} (tolerance {TOLERANCE_FACTOR:e}); \
             native {native:?} vs re-imported {reimported:?}"
        ),
    }
}

fn compare_optional_factor(
    name: &str,
    native: Option<f64>,
    reimported: Option<f64>,
) -> ComparisonCheck {
    let (Some(native), Some(reimported)) = (native, reimported) else {
        return ComparisonCheck {
            name: name.to_string(),
            passed: native.is_none() == reimported.is_none(),
            detail: format!("presence differs: native {native:?} vs re-imported {reimported:?}"),
        };
    };
    let difference = (native - reimported).abs();
    ComparisonCheck {
        name: name.to_string(),
        passed: difference <= TOLERANCE_FACTOR,
        detail: format!(
            "difference {difference:.e} (tolerance {TOLERANCE_FACTOR:e}); \
             native {native} vs re-imported {reimported}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;

    fn sha() -> String {
        "a".repeat(64)
    }

    fn native_object() -> NativeObjectEvidence {
        NativeObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            dimensions_m: [2.0, 2.0, 2.0],
            vertex_count: 24,
            face_count: 6,
            triangle_count: 12,
            loop_count: 24,
            uv_layers: ["UVMap".to_string()].into(),
            material_names: ["painted".to_string()].into(),
            materials: vec![NativeMaterialEvidence {
                name: "painted".to_string(),
                base_color: Some([0.9, 0.2, 0.1, 1.0]),
                roughness: Some(0.5),
                metallic: Some(0.0),
                images: vec![NativeMaterialImage {
                    name: "albedo".to_string(),
                    source_path: Some("/project/textures/albedo.png".to_string()),
                    colorspace: "sRGB".to_string(),
                    width_px: 4,
                    height_px: 4,
                }],
            }],
        }
    }

    fn reimported_object() -> ReimportedObjectEvidence {
        ReimportedObjectEvidence {
            name: "Cube".to_string(),
            vertex_count: 24,
            edge_count: 36,
            face_count: 12,
            loop_count: 36,
            triangle_count: 12,
            dimensions_m: [2.0, 2.0, 2.0],
            bounds_min_m: Some([-1.0, -1.0, -1.0]),
            bounds_max_m: Some([1.0, 1.0, 1.0]),
            uv_layers: ["UVMap".to_string()].into(),
            materials: vec![ReimportedMaterialEvidence {
                name: "painted".to_string(),
                base_color: Some([0.9, 0.2, 0.1, 1.0]),
                roughness: Some(0.5),
                metallic: Some(0.0),
                images: vec![ReimportedMaterialImage {
                    name: "albedo".to_string(),
                    colorspace: "sRGB".to_string(),
                    width_px: 4,
                    height_px: 4,
                    packed: true,
                }],
            }],
        }
    }

    fn report() -> DeliveryReport {
        DeliveryReport {
            contract_version: CONTRACT_VERSION,
            format: "glb".to_string(),
            conversions: vec![
                ConversionRecord::try_new(
                    ConversionAspect::Geometry,
                    true,
                    "quads triangulate into glTF primitives",
                )
                .expect("valid record"),
            ],
            native: NativeSourceEvidence {
                scene_path: "/project/staging/scene.blend".to_string(),
                scene_sha256: sha(),
                objects: vec![native_object()],
            },
            export: ExportEvidence {
                format: "glb".to_string(),
                path: "/project/exports/scene.glb".to_string(),
                sha256: sha(),
                byte_size: 1948,
                gltf_version: "2.0".to_string(),
                gltf_generator: "Khronos glTF Blender I/O".to_string(),
                gltf_counts: GltfContainerCounts {
                    meshes: 1,
                    materials: 1,
                    images: 1,
                    nodes: 1,
                },
                scene_units: SceneUnitFacts {
                    system: "METRIC".to_string(),
                    scale_length: 1.0,
                    length_unit: "METERS".to_string(),
                },
                objects: vec![],
                warnings: vec![],
            },
            reimport: ReimportEvidence {
                glb_path: "/project/exports/scene.glb".to_string(),
                objects: vec![reimported_object()],
            },
            comparison: RoundTripComparison {
                checks: vec![ComparisonCheck {
                    name: "dimensions".to_string(),
                    passed: true,
                    detail: "exact".to_string(),
                }],
            },
        }
    }

    #[test]
    fn valid_report_round_trips_through_json() {
        let mut report = report();
        report.export.objects = vec![ExportedObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            vertex_count: 24,
            face_count: 6,
            loop_count: 24,
            triangle_count: 12,
            dimensions_m: [2.0, 2.0, 2.0],
            uv_layers: ["UVMap".to_string()].into(),
            modifier_count: 0,
            materials: report.native.objects[0].materials.clone(),
        }];
        report.validate().expect("valid report");

        let json = serde_json::to_value(&report).expect("serialize");
        let back: DeliveryReport = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, report);
        assert!(back.comparison.all_passed());
    }

    #[test]
    fn stale_contract_version_is_rejected() {
        let mut report = report();
        report.export.objects = vec![ExportedObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            vertex_count: 24,
            face_count: 6,
            loop_count: 24,
            triangle_count: 12,
            dimensions_m: [2.0, 2.0, 2.0],
            uv_layers: vec![],
            modifier_count: 0,
            materials: vec![],
        }];
        report.contract_version = CONTRACT_VERSION + 1;
        let error = report.validate().unwrap_err();
        assert_eq!(error.category(), ErrorCategory::UnsupportedVersion);
    }

    #[test]
    fn malformed_evidence_is_rejected() {
        // Malformed SHA-256 on the native section.
        let mut candidate = report();
        candidate.export.objects = vec![ExportedObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            vertex_count: 24,
            face_count: 6,
            loop_count: 24,
            triangle_count: 12,
            dimensions_m: [2.0, 2.0, 2.0],
            uv_layers: vec![],
            modifier_count: 0,
            materials: vec![],
        }];
        candidate.native.scene_sha256 = "not-a-hash".to_string();
        assert_eq!(
            candidate.validate().unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        // Relative export path.
        let mut candidate = report();
        candidate.export.objects = vec![ExportedObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            vertex_count: 24,
            face_count: 6,
            loop_count: 24,
            triangle_count: 12,
            dimensions_m: [2.0, 2.0, 2.0],
            uv_layers: vec![],
            modifier_count: 0,
            materials: vec![],
        }];
        candidate.export.path = "relative.glb".to_string();
        assert_eq!(
            candidate.validate().unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        // Empty conversion list.
        let mut candidate = report();
        candidate.export.objects = vec![ExportedObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            vertex_count: 24,
            face_count: 6,
            loop_count: 24,
            triangle_count: 12,
            dimensions_m: [2.0, 2.0, 2.0],
            uv_layers: vec![],
            modifier_count: 0,
            materials: vec![],
        }];
        candidate.conversions = vec![];
        assert_eq!(
            candidate.validate().unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        // Empty comparison.
        let mut candidate = report();
        candidate.export.objects = vec![ExportedObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            vertex_count: 24,
            face_count: 6,
            loop_count: 24,
            triangle_count: 12,
            dimensions_m: [2.0, 2.0, 2.0],
            uv_layers: vec![],
            modifier_count: 0,
            materials: vec![],
        }];
        candidate.comparison.checks = vec![];
        assert_eq!(
            candidate.validate().unwrap_err().category(),
            ErrorCategory::InvalidInput
        );

        // Triangle count below the face count is inconsistent.
        let mut candidate = report();
        candidate.export.objects = vec![ExportedObjectEvidence {
            object_id: "cube-1".to_string(),
            name: "Cube".to_string(),
            vertex_count: 24,
            face_count: 12,
            loop_count: 24,
            triangle_count: 6,
            dimensions_m: [2.0, 2.0, 2.0],
            uv_layers: vec![],
            modifier_count: 0,
            materials: vec![],
        }];
        let error = candidate.validate().unwrap_err();
        assert!(error.to_string().contains("triangle_count"), "{error}");
    }

    #[test]
    fn conversion_record_requires_a_note() {
        let error = ConversionRecord::try_new(ConversionAspect::Units, false, "").unwrap_err();
        assert_eq!(error.category(), ErrorCategory::InvalidInput);
        assert_eq!(ConversionAspect::Units.as_str(), "units");
        assert_eq!(ConversionAspect::Dependencies.as_str(), "dependencies");
    }

    #[test]
    fn comparison_passes_on_an_exact_round_trip() {
        let checks = compare_object(&native_object(), &reimported_object());
        assert!(
            checks.iter().all(|check| check.passed),
            "unexpected failures: {checks:?}"
        );
        // The check set is documented: dimensions, triangulated face
        // count, UV layer count, material names, and per-material base
        // color / roughness / metallic / image color spaces.
        let names: Vec<&str> = checks.iter().map(|check| check.name.as_str()).collect();
        assert!(names.contains(&"dimensions"));
        assert!(names.contains(&"triangulated_face_count"));
        assert!(names.contains(&"uv_layer_count"));
        assert!(names.contains(&"material_names"));
        assert!(names.contains(&"base_color:painted"));
        assert!(names.contains(&"roughness:painted"));
        assert!(names.contains(&"metallic:painted"));
        assert!(names.contains(&"image_colorspaces:painted"));
    }

    #[test]
    fn comparison_detects_real_round_trip_breaks() {
        // Dimension drift beyond tolerance.
        let mut drifted = reimported_object();
        drifted.dimensions_m = [2.0005, 2.0, 2.0];
        let checks = compare_object(&native_object(), &drifted);
        let dimensions = checks
            .iter()
            .find(|check| check.name == "dimensions")
            .expect("dimensions check");
        assert!(!dimensions.passed);

        // Wrong tessellation count.
        let mut wrong_faces = reimported_object();
        wrong_faces.face_count = 6;
        let checks = compare_object(&native_object(), &wrong_faces);
        assert!(
            !checks
                .iter()
                .any(|check| check.name == "triangulated_face_count" && check.passed)
        );

        // Color space flip (sRGB -> Non-Color) is detected.
        let mut wrong_colorspace = reimported_object();
        wrong_colorspace.materials[0].images[0].colorspace = "Non-Color".to_string();
        let checks = compare_object(&native_object(), &wrong_colorspace);
        assert!(
            !checks
                .iter()
                .any(|check| check.name == "image_colorspaces:painted" && check.passed)
        );

        // Factor drift beyond the float32 quantization band.
        let mut wrong_factor = reimported_object();
        wrong_factor.materials[0].roughness = Some(0.52);
        let checks = compare_object(&native_object(), &wrong_factor);
        assert!(
            !checks
                .iter()
                .any(|check| check.name == "roughness:painted" && check.passed)
        );

        // Factor drift inside the band passes.
        let mut tiny_drift = reimported_object();
        tiny_drift.materials[0].base_color = Some([0.9000001, 0.2, 0.1, 1.0]);
        let checks = compare_object(&native_object(), &tiny_drift);
        assert!(
            checks
                .iter()
                .any(|check| check.name == "base_color:painted" && check.passed)
        );

        // A missing material fails its factor checks.
        let mut missing_material = reimported_object();
        missing_material.materials.clear();
        let checks = compare_object(&native_object(), &missing_material);
        assert!(
            !checks
                .iter()
                .any(|check| check.name.starts_with("base_color:") && check.passed)
        );
    }

    /// LM-021: a node-driven input reports `None` on both sides — the
    /// glTF exporter omits the factor for linked sockets (probe-verified
    /// on 5.3.0: a texture-driven Base Color carries no
    /// `baseColorFactor`, and the re-imported socket keeps a fresh
    /// default with the texture linked). A `None` pair passes as "no
    /// portable constant"; a presence mismatch fails, because the
    /// artifact changed what drives the input.
    #[test]
    fn comparison_handles_node_driven_inputs() {
        // Texture-driven base color on both sides: there is no portable
        // constant to compare, so the check passes and says why.
        let mut native = native_object();
        native.materials[0].base_color = None;
        let mut reimported = reimported_object();
        reimported.materials[0].base_color = None;
        let checks = compare_object(&native, &reimported);
        let base_color = checks
            .iter()
            .find(|check| check.name == "base_color:painted")
            .expect("base color check");
        assert!(base_color.passed, "{}", base_color.detail);
        assert!(
            base_color.detail.contains("node-driven"),
            "the detail explains why there is nothing to compare: {}",
            base_color.detail
        );

        // Native is texture-driven but the re-import lost the link (a
        // constant on one side only): a real structural change, fails.
        let checks = compare_object(&native, &reimported_object());
        let base_color = checks
            .iter()
            .find(|check| check.name == "base_color:painted")
            .expect("base color check");
        assert!(!base_color.passed, "{}", base_color.detail);
        assert!(
            base_color.detail.contains("presence differs"),
            "the detail names the mismatch: {}",
            base_color.detail
        );

        // And the mirror case: constant native, node-driven re-import.
        let mut native_linked = native_object();
        native_linked.materials[0].base_color = None;
        let checks = compare_object(&native_linked, &reimported_object());
        assert!(
            !checks
                .iter()
                .any(|check| check.name == "base_color:painted" && check.passed)
        );
    }
}
