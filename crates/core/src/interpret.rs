//! Reference interpretation (LM-017; DESIGN.md 6.1, 6.2, 10; ADR 0008).
//!
//! This module turns dimensioned references into constrained, auditable
//! modeling input:
//!
//! - **Import** ([`import_raster_reference`]): reads a raster source, sniffs
//!   its media type from magic bytes, extracts pixel dimensions from
//!   container headers only (PNG IHDR; JPEG SOF marker scan) and hashes the
//!   bytes. Import is **decode-free** per ADR 0007: no pixel data is ever
//!   decompressed. The original file is copied into the project so
//!   references are preserved, and an enriched [`Reference`] record
//!   (checksum, media type, dimensions, view label, scale, declared
//!   dimensions with provenance, notes) is persisted via
//!   [`ProjectStore::save_reference`].
//! - **Constraints and conflicts** ([`interpret_references`]): groups
//!   dimension claims per feature, computes consensus (explicit, inferred or
//!   unresolved), detects conflicting claims and raises a deterministic
//!   [`ClarificationRequest`] when conflicts or consequential unknowns
//!   prevent a justified decision (DESIGN.md 6.2). An unknown dimension
//!   carries no value — the service never invents precision (DESIGN.md
//!   10.2).
//! - **Aligned silhouette comparison** ([`compare_silhouettes`]): compares
//!   two pre-registered binary [`SilhouetteFrame`] masks where projection
//!   and scale are known (DESIGN.md 6.3). Calibration preconditions
//!   (equal view, orthographic projection, equal grids, known equal scale,
//!   non-empty masks, documented alignment) gate measurement; anything else
//!   is [`ComparisonVerdict::Inconclusive`] with **no metric values**, so an
//!   uncalibrated comparison can never establish absolute dimensions. The
//!   comparator performs no automatic alignment: alignment is a documented
//!   precondition, so misalignment is measured, never silently corrected.
//!
//! Scope boundary (assignment, verbatim): "Automatic OCR and arbitrary
//! drawing interpretation are not required." Declared dimensions come from
//! callers and reference records, never from recognized text; extracting
//! silhouettes from rendered images or raster drawings is evidence/tooling
//! work (ADR 0007), not core.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::backend::RenderView;
use crate::error::{ContractError, ErrorCategory};
use crate::id::ReferenceId;
use crate::plan::Assumption;
use crate::records::{DeclaredDimension, DimensionProvenance, Reference};
use crate::storage::{ProjectStore, REFERENCE_RECORD_FILE, REFERENCES_DIR, StorageError};

/// Maximum accepted size, in bytes, of a raster reference source file
/// (32 MiB). Larger sources are rejected with
/// [`InterpretError::TooLarge`] before being read into memory.
pub const MAX_RASTER_REFERENCE_BYTES: u64 = 32 * 1024 * 1024;

/// PNG file signature (ISO 32000 / W3C PNG specification).
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, 0x0a];

/// Errors raised by reference interpretation (DESIGN.md 11.4 categories via
/// [`InterpretError::category`]).
#[derive(Debug)]
pub enum InterpretError {
    /// A source or content file could not be read or written.
    Io {
        /// Path involved in the failed operation.
        path: PathBuf,
        /// Human-readable failure detail.
        detail: String,
    },
    /// The source file exceeds [`MAX_RASTER_REFERENCE_BYTES`].
    TooLarge {
        /// Path of the oversized source.
        path: PathBuf,
        /// The configured limit in bytes.
        limit_bytes: u64,
    },
    /// The source is not a supported raster format (PNG or JPEG).
    UnsupportedMedia {
        /// Path of the unsupported source.
        path: PathBuf,
        /// Human-readable failure detail.
        detail: String,
    },
    /// A supported raster's container headers are missing or malformed.
    CorruptHeader {
        /// Path of the malformed source.
        path: PathBuf,
        /// Human-readable failure detail.
        detail: String,
    },
    /// The interpretation input or spec failed validation.
    InvalidInput {
        /// Human-readable failure detail.
        detail: String,
    },
    /// A reference id already holds different content or a record with a
    /// different checksum; imports never overwrite provenance-bearing
    /// content silently.
    ContentConflict {
        /// The contested reference id.
        reference_id: ReferenceId,
        /// Human-readable failure detail.
        detail: String,
    },
    /// Storage failed while importing or loading a reference.
    Storage(StorageError),
}

impl fmt::Display for InterpretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, detail } => {
                write!(f, "I/O failure at '{}': {detail}", path.display())
            }
            Self::TooLarge { path, limit_bytes } => {
                write!(
                    f,
                    "'{}' exceeds the raster reference size limit of {limit_bytes} bytes",
                    path.display()
                )
            }
            Self::UnsupportedMedia { path, detail } => {
                write!(
                    f,
                    "'{}' is not a supported raster: {detail}",
                    path.display()
                )
            }
            Self::CorruptHeader { path, detail } => {
                write!(f, "corrupt raster header in '{}': {detail}", path.display())
            }
            Self::InvalidInput { detail } => {
                write!(f, "invalid interpretation input: {detail}")
            }
            Self::ContentConflict {
                reference_id,
                detail,
            } => {
                write!(f, "reference '{reference_id}': {detail}")
            }
            Self::Storage(err) => write!(f, "storage failure: {err}"),
        }
    }
}

impl std::error::Error for InterpretError {}

impl From<StorageError> for InterpretError {
    fn from(err: StorageError) -> Self {
        Self::Storage(err)
    }
}

impl InterpretError {
    /// Returns the high-level category of this error (DESIGN.md 11.4),
    /// mirroring [`StorageError::category`] and
    /// [`ContractError::category`].
    #[must_use]
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::Io { .. } => ErrorCategory::InternalFault,
            Self::TooLarge { .. } => ErrorCategory::ResourceExhausted,
            Self::UnsupportedMedia { .. }
            | Self::CorruptHeader { .. }
            | Self::InvalidInput { .. }
            | Self::ContentConflict { .. } => ErrorCategory::InvalidInput,
            Self::Storage(err) => err.category(),
        }
    }
}

/// A raster media type supported by reference import, sniffed from magic
/// bytes (GIF/WebP are known provider media types but are not imported in
/// LM-017 — no header dimension parser; recorded limitation, ADR 0008).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RasterMedia {
    /// PNG (`image/png`); dimensions from the IHDR chunk.
    Png,
    /// JPEG (`image/jpeg`); dimensions from the first SOF marker.
    Jpeg,
}

impl RasterMedia {
    /// The media type string recorded on the [`Reference`] record.
    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    /// Sniffs the media type from the leading magic bytes.
    ///
    /// Returns `None` when the bytes do not start with a supported
    /// signature.
    #[must_use]
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(&PNG_SIGNATURE) {
            return Some(Self::Png);
        }
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            return Some(Self::Jpeg);
        }
        None
    }

    /// Extracts `(width_px, height_px)` from container headers only.
    ///
    /// Decode-free (ADR 0007): the PNG IHDR chunk or the first JPEG SOF
    /// marker is read structurally; chunk checksums and pixel data are not
    /// validated or decompressed.
    ///
    /// # Errors
    ///
    /// Returns a human-readable detail string when the signature is
    /// missing, the header is truncated or malformed, or a declared pixel
    /// dimension is zero.
    pub fn pixel_dimensions(self, bytes: &[u8]) -> Result<(u32, u32), String> {
        match self {
            Self::Png => png_pixel_dimensions(bytes),
            Self::Jpeg => jpeg_pixel_dimensions(bytes),
        }
    }
}

/// Reads the PNG IHDR chunk header (decode-free).
fn png_pixel_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err("missing PNG signature".to_owned());
    }
    if bytes.len() < 24 {
        return Err("truncated PNG: IHDR chunk shorter than 24 bytes".to_owned());
    }
    // Bytes 8..12: IHDR data length (must be 13); 12..16: chunk type.
    let data_length = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if data_length != 13 || &bytes[12..16] != b"IHDR" {
        return Err("first PNG chunk is not a 13-byte IHDR".to_owned());
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return Err("PNG IHDR declares a zero pixel dimension".to_owned());
    }
    Ok((width, height))
}

/// Scans JPEG segment markers for the first SOF (start-of-frame) marker and
/// reads its declared pixel dimensions (decode-free).
///
/// The scan is bounded by the file length: every iteration advances at
/// least two bytes. Entropy-coded data (after SOS) is never entered.
fn jpeg_pixel_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err("missing JPEG SOI marker".to_owned());
    }
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            return Err(format!(
                "expected marker 0xFF at offset {i} while scanning JPEG segments"
            ));
        }
        // Skip 0xFF fill bytes before the marker code.
        while i + 1 < bytes.len() && bytes[i + 1] == 0xFF {
            i += 1;
        }
        if i + 1 >= bytes.len() {
            break;
        }
        let marker = bytes[i + 1];
        i += 2;
        match marker {
            // Standalone markers without a segment payload.
            0x01 | 0xD0..=0xD7 | 0xD8 | 0xD9 => continue,
            // Start of scan: compressed data follows; without a prior SOF
            // the frame geometry was never declared.
            0xDA => break,
            _ => {
                if i + 2 > bytes.len() {
                    return Err("truncated JPEG segment length".to_owned());
                }
                let length = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if length < 2 {
                    return Err(format!("invalid JPEG segment length {length}"));
                }
                let payload_start = i + 2;
                let segment_end = i + length;
                if segment_end > bytes.len() {
                    return Err("truncated JPEG segment".to_owned());
                }
                // SOF markers: 0xC0..=0xCF except 0xC4 (DAC), 0xC8 (JPG)
                // and 0xCC (DAC).
                let is_sof = (0xC0..=0xCF).contains(&marker)
                    && marker != 0xC4
                    && marker != 0xC8
                    && marker != 0xCC;
                if is_sof {
                    // Payload: precision (1) + height (2) + width (2) + ...
                    if length < 7 {
                        return Err("truncated JPEG SOF segment".to_owned());
                    }
                    let height =
                        u16::from_be_bytes([bytes[payload_start + 1], bytes[payload_start + 2]])
                            as u32;
                    let width =
                        u16::from_be_bytes([bytes[payload_start + 3], bytes[payload_start + 4]])
                            as u32;
                    if width == 0 || height == 0 {
                        return Err("JPEG SOF declares a zero pixel dimension".to_owned());
                    }
                    return Ok((width, height));
                }
                i = segment_end;
            }
        }
    }
    Err("JPEG ended before any SOF marker (no pixel dimensions)".to_owned())
}

/// Caller-supplied metadata for a raster reference import.
///
/// The measured provenance (checksum, media type, pixel dimensions) is added
/// by [`import_raster_reference`]; everything here is caller knowledge
/// (DESIGN.md 6.1: label, view, scale information, declared dimensions and
/// notes).
#[derive(Debug, Clone, Default)]
pub struct RasterImportSpec {
    /// Optional human-readable label for the reference.
    pub label: Option<String>,
    /// View label associating the reference with a rendered view, where
    /// known (DESIGN.md 6.2).
    pub view: Option<RenderView>,
    /// Drawing scale, when known. An absent scale is the "no scale" case:
    /// a drawing without scale cannot establish absolute dimensions
    /// (DESIGN.md 6.2).
    pub scale: Option<crate::records::ReferenceScale>,
    /// Dimensions declared on the drawing; each carries its own provenance
    /// (explicit, inferred or unknown).
    pub dimensions: Vec<DeclaredDimension>,
    /// User-provided notes.
    pub notes: Vec<String>,
}

/// Measured result of a successful raster reference import.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterImportReport {
    /// The saved, enriched reference record (checksum, media type, pixel
    /// dimensions, view, scale, declared dimensions, notes and the
    /// project-relative URI of the copied content).
    pub reference: Reference,
    /// `true` when this import copied the source content into the project;
    /// `false` when an identical copy already existed (idempotent
    /// re-import).
    pub content_copied: bool,
}

/// Imports a raster reference into a project (LM-017; DESIGN.md 6.1).
///
/// The source file is read under [`MAX_RASTER_REFERENCE_BYTES`], its media
/// type sniffed (PNG/JPEG only), its pixel dimensions read from container
/// headers (decode-free, ADR 0007) and its bytes hashed with SHA-256. The
/// original is copied to `references/<reference_id>/<file_name>` so
/// references are preserved; the source file itself is never moved or
/// modified.
///
/// Idempotence and conflict rules (provenance is never silently replaced):
///
/// - Re-importing the same id with identical content succeeds
///   ([`RasterImportReport::content_copied`] is `false`).
/// - A reference id whose existing record declares a different checksum, or
///   whose directory already holds different content (or content under a
///   different file name), is rejected with [`InterpretError::ContentConflict`].
///
/// # Errors
///
/// Returns [`InterpretError`] for unreadable or oversized sources,
/// unsupported media, malformed headers, unsafe file names, content
/// conflicts, invalid specs/records and storage failures.
#[must_use = "an import report carries the saved record; ignoring it loses the provenance"]
pub fn import_raster_reference(
    store: &ProjectStore,
    source: &Path,
    reference_id: &ReferenceId,
    spec: RasterImportSpec,
) -> Result<RasterImportReport, InterpretError> {
    // 1. Size cap before reading; re-checked after reading (TOCTOU guard).
    let metadata = fs::metadata(source).map_err(|err| InterpretError::Io {
        path: source.to_path_buf(),
        detail: err.to_string(),
    })?;
    if metadata.len() > MAX_RASTER_REFERENCE_BYTES {
        return Err(InterpretError::TooLarge {
            path: source.to_path_buf(),
            limit_bytes: MAX_RASTER_REFERENCE_BYTES,
        });
    }
    let bytes = fs::read(source).map_err(|err| InterpretError::Io {
        path: source.to_path_buf(),
        detail: err.to_string(),
    })?;
    if u64::try_from(bytes.len()).map_err(|_| InterpretError::InvalidInput {
        detail: "source file size does not fit in u64".to_owned(),
    })? > MAX_RASTER_REFERENCE_BYTES
    {
        return Err(InterpretError::TooLarge {
            path: source.to_path_buf(),
            limit_bytes: MAX_RASTER_REFERENCE_BYTES,
        });
    }

    // 2. File-name safety: the basename becomes a content file name next to
    //    the record document and must not collide with it.
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| InterpretError::InvalidInput {
            detail: "source path has no file name component".to_owned(),
        })?;
    if file_name == REFERENCE_RECORD_FILE || file_name == "." || file_name == ".." {
        return Err(InterpretError::InvalidInput {
            detail: format!(
                "source file name '{file_name}' must not collide with the reference record"
            ),
        });
    }

    // 3. Decode-free provenance: media sniff, header dimensions, checksum.
    let media = RasterMedia::sniff(&bytes).ok_or_else(|| InterpretError::UnsupportedMedia {
        path: source.to_path_buf(),
        detail: "not a PNG or JPEG file (magic-byte sniff)".to_owned(),
    })?;
    let (width_px, height_px) =
        media
            .pixel_dimensions(&bytes)
            .map_err(|detail| InterpretError::CorruptHeader {
                path: source.to_path_buf(),
                detail,
            })?;
    let sha256 = crate::storage::sha256_hex(&bytes);

    // 4. Content and record guards: never silently replace provenance.
    let dir = store.reference_dir(reference_id)?;
    let record_path = dir.join(REFERENCE_RECORD_FILE);
    if record_path.is_file() {
        let existing = store.load_reference(reference_id)?;
        if existing.sha256.as_deref() != Some(sha256.as_str()) {
            return Err(InterpretError::ContentConflict {
                reference_id: reference_id.clone(),
                detail: "existing reference record declares different content".to_owned(),
            });
        }
    }
    let target_path = dir.join(file_name);
    if dir.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|err| InterpretError::Io {
                path: dir.clone(),
                detail: err.to_string(),
            })?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        entries.sort();
        for path in entries {
            if !path.is_file() || path == record_path {
                continue;
            }
            if path == target_path {
                let existing_bytes = fs::read(&path).map_err(|err| InterpretError::Io {
                    path: path.clone(),
                    detail: err.to_string(),
                })?;
                if existing_bytes != bytes {
                    return Err(InterpretError::ContentConflict {
                        reference_id: reference_id.clone(),
                        detail: format!("'{file_name}' already exists with different content"),
                    });
                }
            } else {
                let other_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                return Err(InterpretError::ContentConflict {
                    reference_id: reference_id.clone(),
                    detail: format!(
                        "reference directory already holds different content ('{other_name}')"
                    ),
                });
            }
        }
    }

    // 5. Copy the original into the project (idempotent: identical bytes
    //    already in place are kept as they are).
    let content_copied = !target_path.is_file();
    if content_copied {
        crate::storage::atomic_write(&target_path, &bytes)?;
    }

    // 6. Build, validate and save the enriched record.
    let uri = format!("{REFERENCES_DIR}/{}/{file_name}", reference_id.as_str());
    crate::evidence::validate_relative_path(&uri).map_err(|err| InterpretError::InvalidInput {
        detail: err.to_string(),
    })?;
    let mut reference = Reference::try_new(
        reference_id.clone(),
        store.manifest().project_id.clone(),
        uri,
        spec.label,
    )
    .map_err(|err| InterpretError::InvalidInput {
        detail: err.to_string(),
    })?;
    reference.sha256 = Some(sha256);
    reference.media_type = Some(media.media_type().to_owned());
    reference.width_px = Some(width_px);
    reference.height_px = Some(height_px);
    reference.view = spec.view;
    reference.scale = spec.scale;
    reference.dimensions = spec.dimensions;
    reference.notes = spec.notes;
    reference
        .validate()
        .map_err(|err| InterpretError::InvalidInput {
            detail: err.to_string(),
        })?;
    store.save_reference(&reference)?;
    Ok(RasterImportReport {
        reference,
        content_copied,
    })
}

/// Where a [`DimensionClaim`] comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ClaimSource {
    /// A dimension declared on a reference record.
    Reference(ReferenceId),
    /// Supplied directly by the caller (e.g. a geometry measurement).
    Caller,
}

impl fmt::Display for ClaimSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reference(id) => write!(f, "reference '{}'", id.as_str()),
            Self::Caller => write!(f, "caller"),
        }
    }
}

/// A dimensional claim about a feature, with its source and provenance.
///
/// Claims are validated exactly like [`DeclaredDimension`] records: an
/// unknown-provenance claim carries no value (no invented precision), valued
/// claims carry a finite positive value in meters and an optional positive
/// finite tolerance.
#[derive(Debug, Clone, PartialEq)]
pub struct DimensionClaim {
    /// Feature label the claim applies to (e.g. `outer_width`).
    pub feature: String,
    /// The claimed value in meters; absent exactly for unknown provenance.
    pub value_m: Option<f64>,
    /// Optional tolerance in meters around `value_m`.
    pub tolerance_m: Option<f64>,
    /// How the value was established.
    pub provenance: DimensionProvenance,
    /// Where the claim comes from.
    pub source: ClaimSource,
}

impl DimensionClaim {
    /// Creates and validates a dimension claim.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when the underlying
    /// [`DeclaredDimension`] would be invalid (feature label, value,
    /// tolerance or provenance rules).
    pub fn try_new(
        feature: impl Into<String>,
        value_m: Option<f64>,
        tolerance_m: Option<f64>,
        provenance: DimensionProvenance,
        source: ClaimSource,
    ) -> Result<Self, ContractError> {
        let feature = feature.into();
        DeclaredDimension::try_new(feature.clone(), value_m, tolerance_m, provenance)?;
        Ok(Self {
            feature,
            value_m,
            tolerance_m,
            provenance,
            source,
        })
    }

    /// Re-validates the claim (for claims built via struct literals).
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        DeclaredDimension {
            feature: self.feature.clone(),
            value_m: self.value_m,
            tolerance_m: self.tolerance_m,
            provenance: self.provenance,
        }
        .validate()
    }
}

/// Input to [`interpret_references`].
#[derive(Debug, Clone, Default)]
pub struct InterpretationInput {
    /// References whose declared dimensions participate in the consensus.
    /// Each record must validate; duplicate reference ids are rejected.
    pub references: Vec<Reference>,
    /// Additional claims supplied directly by the caller (e.g. geometry
    /// measurements from inspection checks).
    pub user_claims: Vec<DimensionClaim>,
    /// Caller-recorded assumptions (e.g. for occluded features,
    /// DESIGN.md 6.2: "Treat unseen surfaces and occluded details as
    /// uncertain"). Passed through to the report unchanged; the service
    /// never contradicts them.
    pub assumptions: Vec<Assumption>,
}

/// A feature whose dimension claims reached consensus.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedDimension {
    /// The feature label.
    pub feature: String,
    /// The consensus value in meters. A single valued claim keeps its value
    /// (and provenance); multiple compatible claims yield the tolerance
    /// interval midpoint with half-width as tolerance, downgraded to
    /// `inferred` provenance (multi-source consensus is never explicit).
    pub value_m: f64,
    /// The consensus tolerance in meters, when non-zero.
    pub tolerance_m: Option<f64>,
    /// How the consensus value was established.
    pub provenance: DimensionProvenance,
}

/// A feature whose valued claims do not agree within their tolerances.
#[derive(Debug, Clone, PartialEq)]
pub struct InterpretationConflict {
    /// The feature label.
    pub feature: String,
    /// The conflicting valued claims, in input order.
    pub claims: Vec<DimensionClaim>,
}

/// A deterministic request to put a question to the user (DESIGN.md 6.2:
/// "Ask the user when conflicting references or consequential unknowns
/// prevent a justified decision").
#[derive(Debug, Clone, PartialEq)]
pub struct ClarificationRequest {
    /// The question to put to the user.
    pub question: String,
    /// Why clarification is needed (deterministic, evidence-oriented text).
    pub reason: String,
}

/// The result of interpreting a set of references and claims.
#[derive(Debug, Clone, PartialEq)]
pub struct InterpretationReport {
    /// Features with a consensus (resolved) dimension, sorted by feature.
    pub resolved: Vec<ResolvedDimension>,
    /// Features without consensus (unknown-only or conflicting), sorted by
    /// feature.
    pub unresolved_features: Vec<String>,
    /// Features whose valued claims conflict, sorted by feature.
    pub conflicts: Vec<InterpretationConflict>,
    /// Caller assumptions, passed through unchanged.
    pub assumptions: Vec<Assumption>,
    /// A deterministic clarification request when conflicts or unresolved
    /// features prevent a justified decision; `None` when every feature has
    /// a consensus.
    pub clarification: Option<ClarificationRequest>,
}

/// Groups dimension claims per feature, computes consensus, detects
/// conflicts and raises clarification when needed (LM-017; DESIGN.md 6.2,
/// 10.2).
///
/// Claims are taken from the references' declared dimensions (in input
/// order) followed by [`InterpretationInput::user_claims`]. Features are
/// processed in sorted order, so the report is deterministic for identical
/// input.
///
/// # Errors
///
/// Returns [`InterpretError::InvalidInput`] when a reference or claim fails
/// validation or two references carry the same id.
#[must_use = "an interpretation report carries the consensus, conflicts and clarification"]
pub fn interpret_references(
    input: &InterpretationInput,
) -> Result<InterpretationReport, InterpretError> {
    let mut seen_ids: Vec<&ReferenceId> = Vec::new();
    for reference in &input.references {
        reference
            .validate()
            .map_err(|err| InterpretError::InvalidInput {
                detail: err.to_string(),
            })?;
        if seen_ids.contains(&&reference.reference_id) {
            return Err(InterpretError::InvalidInput {
                detail: format!(
                    "duplicate reference id '{}' in interpretation input",
                    reference.reference_id
                ),
            });
        }
        seen_ids.push(&reference.reference_id);
    }
    for claim in &input.user_claims {
        claim
            .validate()
            .map_err(|err| InterpretError::InvalidInput {
                detail: err.to_string(),
            })?;
    }

    // Gather claims: references first (input order), then caller claims.
    let mut claims: Vec<DimensionClaim> = Vec::new();
    for reference in &input.references {
        for dimension in &reference.dimensions {
            claims.push(DimensionClaim {
                feature: dimension.feature.clone(),
                value_m: dimension.value_m,
                tolerance_m: dimension.tolerance_m,
                provenance: dimension.provenance,
                source: ClaimSource::Reference(reference.reference_id.clone()),
            });
        }
    }
    claims.extend(input.user_claims.iter().cloned());

    let mut features: Vec<String> = claims.iter().map(|claim| claim.feature.clone()).collect();
    features.sort();
    features.dedup();

    let mut resolved: Vec<ResolvedDimension> = Vec::new();
    let mut unresolved_features: Vec<String> = Vec::new();
    let mut conflicts: Vec<InterpretationConflict> = Vec::new();

    for feature in &features {
        let valued: Vec<&DimensionClaim> = claims
            .iter()
            .filter(|claim| &claim.feature == feature && claim.value_m.is_some())
            .collect();
        if valued.is_empty() {
            // Unknown-only feature: no value can be established.
            unresolved_features.push(feature.clone());
            continue;
        }
        if valued.len() == 1 {
            // A single valued claim keeps its value and provenance; unknown
            // claims never conflict with it.
            let claim = valued[0];
            resolved.push(ResolvedDimension {
                feature: feature.clone(),
                value_m: claim.value_m.expect("valued claim has a value"),
                tolerance_m: claim.tolerance_m,
                provenance: claim.provenance,
            });
            continue;
        }
        // Multiple valued claims: intersect their tolerance intervals
        // (value ± tolerance; absent tolerance is a point).
        let mut low = f64::NEG_INFINITY;
        let mut high = f64::INFINITY;
        for claim in &valued {
            let value = claim.value_m.expect("valued claim has a value");
            let tolerance = claim.tolerance_m.unwrap_or(0.0);
            low = low.max(value - tolerance);
            high = high.min(value + tolerance);
        }
        if low <= high {
            // Compatible: consensus is the interval midpoint with
            // half-width as tolerance, downgraded to inferred provenance.
            let value = (low + high) / 2.0;
            let half_width = (high - low) / 2.0;
            resolved.push(ResolvedDimension {
                feature: feature.clone(),
                value_m: value,
                tolerance_m: if half_width > 0.0 {
                    Some(half_width)
                } else {
                    None
                },
                provenance: DimensionProvenance::Inferred,
            });
        } else {
            // Incompatible intervals: a conflict on this feature.
            conflicts.push(InterpretationConflict {
                feature: feature.clone(),
                claims: valued.into_iter().cloned().collect(),
            });
            unresolved_features.push(feature.clone());
        }
    }

    let clarification = if unresolved_features.is_empty() {
        None
    } else {
        Some(build_clarification(&conflicts, &unresolved_features))
    };

    Ok(InterpretationReport {
        resolved,
        unresolved_features,
        conflicts,
        assumptions: input.assumptions.clone(),
        clarification,
    })
}

/// Builds the deterministic clarification request text for the unresolved
/// features (conflicts first, then unknown-only features).
fn build_clarification(
    conflicts: &[InterpretationConflict],
    unresolved_features: &[String],
) -> ClarificationRequest {
    let mut parts: Vec<String> = Vec::new();
    for conflict in conflicts {
        let values: Vec<String> = conflict
            .claims
            .iter()
            .map(|claim| {
                format!(
                    "{} m from {}",
                    claim.value_m.expect("conflict claims are valued"),
                    claim.source
                )
            })
            .collect();
        parts.push(format!(
            "'{}': conflicting values ({})",
            conflict.feature,
            values.join(", ")
        ));
    }
    for feature in unresolved_features {
        let in_conflict = conflicts
            .iter()
            .any(|conflict| &conflict.feature == feature);
        if !in_conflict {
            parts.push(format!("'{feature}': no valued claim (unknown)"));
        }
    }
    ClarificationRequest {
        question: "Confirm the dimension claims for the listed features before modeling."
            .to_owned(),
        reason: parts.join("; "),
    }
}

/// Where a [`SilhouetteFrame`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SilhouetteSource {
    /// Extracted from a reference drawing by the caller.
    Reference,
    /// Extracted from a backend render (LM-009) by the caller.
    Render,
    /// Synthetic or test content.
    Synthetic,
}

/// A binary silhouette mask registered to a pixel grid.
///
/// Frames are pre-registered inputs: extracting silhouettes from rendered
/// images or raster drawings is pixel work that belongs to the
/// evidence/tooling layer (ADR 0007), not core.
#[derive(Debug, Clone, PartialEq)]
pub struct SilhouetteFrame {
    /// The view the silhouette represents.
    pub view: RenderView,
    /// Pixel width (columns); at least 1.
    pub width_px: u32,
    /// Pixel height (rows); at least 1.
    pub height_px: u32,
    /// Row-major binary mask; length must equal `width_px * height_px`.
    pub mask: Vec<bool>,
    /// Meters per pixel, when the frame is calibrated. An absent scale is
    /// the "no scale" case (DESIGN.md 6.2).
    pub meters_per_px: Option<f64>,
    /// Where the frame came from.
    pub source: SilhouetteSource,
}

impl SilhouetteFrame {
    /// Creates and validates a silhouette frame.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for zero pixel dimensions, a
    /// mask whose length differs from `width_px * height_px`, or a
    /// non-finite or non-positive `meters_per_px`.
    pub fn try_new(
        view: RenderView,
        width_px: u32,
        height_px: u32,
        mask: Vec<bool>,
        meters_per_px: Option<f64>,
        source: SilhouetteSource,
    ) -> Result<Self, ContractError> {
        if width_px == 0 || height_px == 0 {
            return Err(ContractError::invalid_field(
                "width_px/height_px",
                "must be at least 1",
            ));
        }
        let expected = (width_px as usize)
            .checked_mul(height_px as usize)
            .ok_or_else(|| {
                ContractError::invalid_field("width_px/height_px", "pixel grid overflows usize")
            })?;
        if mask.len() != expected {
            return Err(ContractError::invalid_field(
                "mask",
                format!(
                    "length {} does not match width_px * height_px = {expected}",
                    mask.len()
                ),
            ));
        }
        if let Some(meters_per_px) = meters_per_px {
            crate::units::validate_finite("meters_per_px", meters_per_px)?;
            if meters_per_px <= 0.0 {
                return Err(ContractError::invalid_field(
                    "meters_per_px",
                    "must be positive",
                ));
            }
        }
        Ok(Self {
            view,
            width_px,
            height_px,
            mask,
            meters_per_px,
            source,
        })
    }
}

/// Request to compare two aligned silhouettes.
///
/// `alignment` documents how the frames are registered (DESIGN.md 6.3: image
/// comparisons are used only "when alignment, projection, and scale are
/// known or documented"). The comparator performs no automatic alignment;
/// residual misalignment is measured, not corrected.
#[derive(Debug, Clone, PartialEq)]
pub struct SilhouetteComparisonRequest {
    /// The model silhouette (typically from a render).
    pub model: SilhouetteFrame,
    /// The reference silhouette (typically from a drawing).
    pub reference: SilhouetteFrame,
    /// How the frames are aligned; must be non-empty.
    pub alignment: String,
    /// Minimum intersection-over-union for a [`ComparisonVerdict::Pass`]
    /// verdict; finite and within `[0.0, 1.0]`.
    pub iou_threshold: f64,
    /// Maximum allowed absolute centroid offset in meters; finite and
    /// non-negative.
    pub max_offset_m: f64,
}

impl SilhouetteComparisonRequest {
    /// Creates and validates a comparison request.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty alignment or
    /// out-of-range thresholds, and
    /// [`ContractError::NonFiniteNumber`] for non-finite thresholds.
    pub fn try_new(
        model: SilhouetteFrame,
        reference: SilhouetteFrame,
        alignment: impl Into<String>,
        iou_threshold: f64,
        max_offset_m: f64,
    ) -> Result<Self, ContractError> {
        let alignment = alignment.into();
        if alignment.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "alignment",
                "must not be empty",
            ));
        }
        crate::units::validate_finite("iou_threshold", iou_threshold)?;
        if !(0.0..=1.0).contains(&iou_threshold) {
            return Err(ContractError::invalid_field(
                "iou_threshold",
                "must be within [0.0, 1.0]",
            ));
        }
        crate::units::validate_finite("max_offset_m", max_offset_m)?;
        if max_offset_m < 0.0 {
            return Err(ContractError::invalid_field(
                "max_offset_m",
                "must be non-negative",
            ));
        }
        Ok(Self {
            model,
            reference,
            alignment,
            iou_threshold,
            max_offset_m,
        })
    }
}

/// The verdict of a silhouette comparison (DESIGN.md 10.2: an inconclusive
/// required comparison never yields an automatic pass).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComparisonVerdict {
    /// The calibrated comparison met both thresholds.
    Pass,
    /// The calibrated comparison missed a threshold (with measurements).
    Fail,
    /// A calibration precondition failed; no measurements exist and the
    /// comparison can never establish absolute dimensions.
    Inconclusive,
}

/// Why a silhouette comparison could not be measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SilhouetteInconclusiveReason {
    /// The frames represent different views ("do not compare unrelated
    /// views as if they were aligned").
    ViewMismatch,
    /// A frame is a perspective view; silhouette comparison requires
    /// orthographic projection.
    PerspectiveProjection,
    /// The pixel grids differ.
    DimensionMismatch,
    /// A frame lacks a known scale; uncalibrated comparisons never
    /// establish absolute dimensions.
    UnknownScale,
    /// The frames declare different scales.
    ScaleMismatch,
    /// A frame has no set pixels.
    EmptySilhouette,
}

impl SilhouetteInconclusiveReason {
    /// The wire/log-form string of this reason.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ViewMismatch => "view_mismatch",
            Self::PerspectiveProjection => "perspective_projection",
            Self::DimensionMismatch => "dimension_mismatch",
            Self::UnknownScale => "unknown_scale",
            Self::ScaleMismatch => "scale_mismatch",
            Self::EmptySilhouette => "empty_silhouette",
        }
    }
}

/// Pixel measurements of a calibrated silhouette comparison.
///
/// These values exist only for calibrated comparisons; an
/// [`ComparisonVerdict::Inconclusive`] result carries `None` so it can never
/// establish absolute dimensions (acceptance A3).
#[derive(Debug, Clone, PartialEq)]
pub struct SilhouetteMeasurements {
    /// Number of pixels set in both frames.
    pub intersection_px: u64,
    /// Number of pixels set in at least one frame.
    pub union_px: u64,
    /// Intersection over union (`intersection_px / union_px`).
    pub iou: f64,
    /// Number of pixels set in exactly one frame (symmetric difference).
    pub differing_px: u64,
    /// Signed silhouette-centroid offset (model minus reference) on the
    /// pixel x axis, in meters.
    pub offset_x_m: f64,
    /// Signed silhouette-centroid offset (model minus reference) on the
    /// pixel y axis, in meters.
    pub offset_y_m: f64,
}

/// The result of a silhouette comparison.
#[derive(Debug, Clone, PartialEq)]
pub struct SilhouetteComparison {
    /// The verdict.
    pub verdict: ComparisonVerdict,
    /// Pixel measurements; `None` exactly when
    /// [`ComparisonVerdict::Inconclusive`].
    pub measurements: Option<SilhouetteMeasurements>,
    /// The calibration precondition that failed; `None` for
    /// [`ComparisonVerdict::Pass`] and [`ComparisonVerdict::Fail`].
    pub reason: Option<SilhouetteInconclusiveReason>,
    /// Human-readable explanation of the verdict (deterministic).
    pub detail: String,
}

impl SilhouetteComparison {
    /// `true` when the comparison could not be measured.
    #[must_use]
    pub fn is_inconclusive(&self) -> bool {
        self.verdict == ComparisonVerdict::Inconclusive
    }
}

fn inconclusive(
    reason: SilhouetteInconclusiveReason,
    detail: impl Into<String>,
) -> SilhouetteComparison {
    SilhouetteComparison {
        verdict: ComparisonVerdict::Inconclusive,
        measurements: None,
        reason: Some(reason),
        detail: detail.into(),
    }
}

/// Compares two aligned silhouette masks where projection and scale are
/// known (LM-017; DESIGN.md 6.3, 10.2).
///
/// Calibration preconditions are checked in a deterministic order; the
/// first failure yields [`ComparisonVerdict::Inconclusive`] with the
/// matching [`SilhouetteInconclusiveReason`] and **no measurements**:
///
/// 1. [`SilhouetteInconclusiveReason::ViewMismatch`] — different views;
/// 2. [`SilhouetteInconclusiveReason::PerspectiveProjection`] — either frame
///    is a perspective view;
/// 3. [`SilhouetteInconclusiveReason::DimensionMismatch`] — grids differ;
/// 4. [`SilhouetteInconclusiveReason::UnknownScale`] — either frame lacks
///    `meters_per_px`;
/// 5. [`SilhouetteInconclusiveReason::ScaleMismatch`] — scales differ;
/// 6. [`SilhouetteInconclusiveReason::EmptySilhouette`] — either mask has no
///    set pixels.
///
/// When all preconditions hold, the comparison measures intersection/union
/// counts, IoU, the symmetric-difference count and the signed centroid
/// offset in meters (pixel centers at `(col + 0.5, row + 0.5)`; model minus
/// reference), and decides `Pass`/`Fail` against the request thresholds. The
/// computation is deterministic (fixed row-major order, no randomness) and
/// performs no automatic alignment.
#[must_use = "the comparison verdict is the result of the service"]
pub fn compare_silhouettes(request: &SilhouetteComparisonRequest) -> SilhouetteComparison {
    let model = &request.model;
    let reference = &request.reference;

    if model.view != reference.view {
        return inconclusive(
            SilhouetteInconclusiveReason::ViewMismatch,
            format!(
                "model view {:?} differs from reference view {:?}",
                model.view, reference.view
            ),
        );
    }
    if model.view == RenderView::Perspective {
        return inconclusive(
            SilhouetteInconclusiveReason::PerspectiveProjection,
            "silhouette comparison requires orthographic projection".to_owned(),
        );
    }
    if (model.width_px, model.height_px) != (reference.width_px, reference.height_px) {
        return inconclusive(
            SilhouetteInconclusiveReason::DimensionMismatch,
            format!(
                "pixel grids differ: {}x{} vs {}x{}",
                model.width_px, model.height_px, reference.width_px, reference.height_px
            ),
        );
    }
    let (Some(model_scale), Some(reference_scale)) = (model.meters_per_px, reference.meters_per_px)
    else {
        return inconclusive(
            SilhouetteInconclusiveReason::UnknownScale,
            "both frames must declare a known scale (meters per pixel)".to_owned(),
        );
    };
    if model_scale != reference_scale {
        return inconclusive(
            SilhouetteInconclusiveReason::ScaleMismatch,
            format!("declared scales differ: {model_scale} vs {reference_scale} m/px"),
        );
    }
    if !model.mask.iter().any(|&set| set) || !reference.mask.iter().any(|&set| set) {
        return inconclusive(
            SilhouetteInconclusiveReason::EmptySilhouette,
            "a silhouette has no set pixels".to_owned(),
        );
    }

    let width = model.width_px as usize;
    let height = model.height_px as usize;
    let mut intersection = 0u64;
    let mut union = 0u64;
    let mut differing = 0u64;
    let mut model_cx = 0f64;
    let mut model_cy = 0f64;
    let mut model_count = 0f64;
    let mut reference_cx = 0f64;
    let mut reference_cy = 0f64;
    let mut reference_count = 0f64;
    for row in 0..height {
        for col in 0..width {
            let index = row * width + col;
            let model_set = model.mask[index];
            let reference_set = reference.mask[index];
            if !model_set && !reference_set {
                continue;
            }
            // Pixel centers are (col + 0.5, row + 0.5); every set pixel of
            // a frame contributes to that frame's centroid, intersections
            // included.
            let cx = col as f64 + 0.5;
            let cy = row as f64 + 0.5;
            union += 1;
            if model_set {
                model_cx += cx;
                model_cy += cy;
                model_count += 1.0;
            }
            if reference_set {
                reference_cx += cx;
                reference_cy += cy;
                reference_count += 1.0;
            }
            match (model_set, reference_set) {
                (true, true) => intersection += 1,
                _ => differing += 1,
            }
        }
    }
    // Both masks are non-empty, so the union is at least one pixel.
    let iou = intersection as f64 / union as f64;
    let offset_x_m = (model_cx / model_count - reference_cx / reference_count) * model_scale;
    let offset_y_m = (model_cy / model_count - reference_cy / reference_count) * model_scale;
    let measurements = SilhouetteMeasurements {
        intersection_px: intersection,
        union_px: union,
        iou,
        differing_px: differing,
        offset_x_m,
        offset_y_m,
    };
    let pass = iou >= request.iou_threshold
        && offset_x_m.abs() <= request.max_offset_m
        && offset_y_m.abs() <= request.max_offset_m;
    let verdict = if pass {
        ComparisonVerdict::Pass
    } else {
        ComparisonVerdict::Fail
    };
    let detail = format!(
        "IoU {iou:.6} over {union} union pixels ({intersection} intersecting, {differing} differing); centroid offset ({offset_x_m:.6} m, {offset_y_m:.6} m)"
    );
    SilhouetteComparison {
        verdict,
        measurements: Some(measurements),
        reason: None,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{AssumptionId, ProjectId, ReferenceId};

    fn project_id() -> ProjectId {
        ProjectId::new("demo-project").unwrap()
    }

    fn reference_id(name: &str) -> ReferenceId {
        ReferenceId::new(name).unwrap()
    }

    fn reference_with(id: &str, dimensions: Vec<DeclaredDimension>) -> Reference {
        Reference {
            dimensions,
            ..Reference::try_new(reference_id(id), project_id(), "references/x.png", None).unwrap()
        }
    }

    fn dimension(
        feature: &str,
        value_m: Option<f64>,
        tolerance_m: Option<f64>,
        provenance: DimensionProvenance,
    ) -> DeclaredDimension {
        DeclaredDimension::try_new(feature, value_m, tolerance_m, provenance).unwrap()
    }

    fn claim(
        feature: &str,
        value_m: Option<f64>,
        tolerance_m: Option<f64>,
        provenance: DimensionProvenance,
        source: ClaimSource,
    ) -> DimensionClaim {
        DimensionClaim::try_new(feature, value_m, tolerance_m, provenance, source).unwrap()
    }

    fn frame(
        view: RenderView,
        width: u32,
        height: u32,
        pixels: impl Fn(usize, usize) -> bool,
        meters_per_px: Option<f64>,
    ) -> SilhouetteFrame {
        let mut mask = Vec::with_capacity(width as usize * height as usize);
        for row in 0..height as usize {
            for col in 0..width as usize {
                mask.push(pixels(row, col));
            }
        }
        SilhouetteFrame::try_new(
            view,
            width,
            height,
            mask,
            meters_per_px,
            SilhouetteSource::Synthetic,
        )
        .unwrap()
    }

    fn request(
        model: SilhouetteFrame,
        reference: SilhouetteFrame,
        iou_threshold: f64,
        max_offset_m: f64,
    ) -> SilhouetteComparisonRequest {
        SilhouetteComparisonRequest::try_new(
            model,
            reference,
            "registered by known camera and scale",
            iou_threshold,
            max_offset_m,
        )
        .unwrap()
    }

    fn png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        // Bit depth, color type, compression, filter, interlace (structural
        // only — the parser reads the header decode-free).
        bytes.extend_from_slice(&[0x08, 0x02, 0x00, 0x00, 0x00]);
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes
    }

    fn jpeg_with_dimensions(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF];
        // APP0 (JFIF) segment: marker + length(16) + 14 payload bytes.
        bytes.extend_from_slice(&[
            0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
            0x01, 0x00, 0x00,
        ]);
        // SOF0: marker (0xFF 0xC0) + length(17) + precision + height +
        // width + 3 components.
        bytes.extend_from_slice(&[0xFF, 0xC0]);
        bytes.extend_from_slice(&17u16.to_be_bytes());
        bytes.push(8);
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.push(3);
        bytes.extend_from_slice(&[1, 0x22, 0x00, 2, 0x11, 0x01, 3, 0x11, 0x01]);
        bytes
    }

    #[test]
    fn png_sniff_and_header_dimensions() {
        let bytes = png_with_dimensions(640, 480);
        assert_eq!(RasterMedia::sniff(&bytes), Some(RasterMedia::Png));
        assert_eq!(RasterMedia::Png.media_type(), "image/png");
        assert_eq!(
            RasterMedia::Png.pixel_dimensions(&bytes).unwrap(),
            (640, 480)
        );
        // Truncated header, wrong chunk, zero dimension.
        assert!(RasterMedia::Png.pixel_dimensions(&bytes[..20]).is_err());
        let mut wrong_chunk = bytes.clone();
        wrong_chunk[12] = b'X';
        assert!(RasterMedia::Png.pixel_dimensions(&wrong_chunk).is_err());
        let zero = png_with_dimensions(0, 10);
        assert!(RasterMedia::Png.pixel_dimensions(&zero).is_err());
        // A PNG signature without a valid IHDR is corrupt, not unsupported.
        assert!(RasterMedia::sniff(&bytes).is_some());
    }

    #[test]
    fn jpeg_sniff_and_sof_dimensions() {
        let bytes = jpeg_with_dimensions(1920, 1080);
        assert_eq!(RasterMedia::sniff(&bytes), Some(RasterMedia::Jpeg));
        assert_eq!(RasterMedia::Jpeg.media_type(), "image/jpeg");
        assert_eq!(
            RasterMedia::Jpeg.pixel_dimensions(&bytes).unwrap(),
            (1920, 1080)
        );
        // Truncated before SOF, garbage after SOI, zero dimension.
        assert!(RasterMedia::Jpeg.pixel_dimensions(&bytes[..10]).is_err());
        let garbage = vec![0xFF, 0xD8, 0xFF, 0x00, 0x01, 0x02];
        assert!(RasterMedia::Jpeg.pixel_dimensions(&garbage).is_err());
        let mut zero = jpeg_with_dimensions(10, 10);
        // Patch the SOF width (two bytes after marker, length and
        // precision + height) to zero.
        let sof = zero.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        zero[sof + 7] = 0;
        zero[sof + 8] = 0;
        assert!(RasterMedia::Jpeg.pixel_dimensions(&zero).is_err());
    }

    #[test]
    fn unsupported_media_rejected() {
        // GIF89a magic is a known provider media type but not imported.
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00".to_vec();
        assert_eq!(RasterMedia::sniff(&gif), None);
        // Random bytes.
        assert_eq!(RasterMedia::sniff(&[0x00, 0x01, 0x02, 0x03]), None);
        // Truncated PNG signature.
        assert_eq!(RasterMedia::sniff(&PNG_SIGNATURE[..4]), None);
    }

    #[test]
    fn single_valued_claim_keeps_provenance() {
        let input = InterpretationInput {
            references: vec![reference_with(
                "ref-a",
                vec![
                    dimension(
                        "outer_width",
                        Some(0.42),
                        Some(0.005),
                        DimensionProvenance::Explicit,
                    ),
                    dimension("depth", None, None, DimensionProvenance::Unknown),
                ],
            )],
            user_claims: Vec::new(),
            assumptions: Vec::new(),
        };
        let report = interpret_references(&input).unwrap();
        assert_eq!(report.resolved.len(), 1);
        assert_eq!(report.resolved[0].feature, "outer_width");
        assert_eq!(report.resolved[0].value_m, 0.42);
        assert_eq!(report.resolved[0].tolerance_m, Some(0.005));
        assert_eq!(report.resolved[0].provenance, DimensionProvenance::Explicit);
        // The unknown-only feature stays unresolved and triggers clarification.
        assert_eq!(report.unresolved_features, vec!["depth".to_owned()]);
        assert!(report.conflicts.is_empty());
        let clarification = report
            .clarification
            .expect("unknown feature needs clarification");
        assert!(
            clarification
                .reason
                .contains("'depth': no valued claim (unknown)")
        );
    }

    #[test]
    fn compatible_claims_consensus_is_inferred_midpoint() {
        let input = InterpretationInput {
            references: Vec::new(),
            user_claims: vec![
                claim(
                    "outer_width",
                    Some(0.40),
                    Some(0.02),
                    DimensionProvenance::Inferred,
                    ClaimSource::Caller,
                ),
                claim(
                    "outer_width",
                    Some(0.44),
                    Some(0.02),
                    DimensionProvenance::Inferred,
                    ClaimSource::Caller,
                ),
            ],
            assumptions: Vec::new(),
        };
        let report = interpret_references(&input).unwrap();
        // Intervals [0.38, 0.42] and [0.42, 0.46] intersect at 0.42.
        assert_eq!(report.resolved.len(), 1);
        assert!((report.resolved[0].value_m - 0.42).abs() < 1e-12);
        // Touching intervals collapse to a point: the residual half-width is
        // floating-point noise (0.4 + 0.02 and 0.44 - 0.02 differ by one
        // ulp), far below any meaningful tolerance.
        let residual = report.resolved[0].tolerance_m.expect("residual half-width");
        assert!(
            residual < 1e-12,
            "residual half-width {residual} is float noise"
        );
        assert_eq!(report.resolved[0].provenance, DimensionProvenance::Inferred);
        assert!(report.conflicts.is_empty());
        assert!(report.unresolved_features.is_empty());
        assert!(report.clarification.is_none());

        // Overlapping intervals: midpoint with half-width tolerance.
        let overlapping = InterpretationInput {
            references: Vec::new(),
            user_claims: vec![
                claim(
                    "h",
                    Some(0.10),
                    Some(0.02),
                    DimensionProvenance::Explicit,
                    ClaimSource::Caller,
                ),
                claim(
                    "h",
                    Some(0.12),
                    None,
                    DimensionProvenance::Explicit,
                    ClaimSource::Caller,
                ),
            ],
            assumptions: Vec::new(),
        };
        let report = interpret_references(&overlapping).unwrap();
        // Intervals [0.08, 0.12] and [0.12, 0.12] intersect at 0.12.
        assert!((report.resolved[0].value_m - 0.12).abs() < 1e-12);
        assert_eq!(report.resolved[0].provenance, DimensionProvenance::Inferred);
    }

    #[test]
    fn incompatible_claims_conflict_and_request_clarification() {
        let reference = reference_with(
            "ref-a",
            vec![dimension(
                "outer_width",
                Some(0.42),
                None,
                DimensionProvenance::Explicit,
            )],
        );
        let input = InterpretationInput {
            references: vec![reference],
            user_claims: vec![claim(
                "outer_width",
                Some(0.50),
                None,
                DimensionProvenance::Inferred,
                ClaimSource::Caller,
            )],
            assumptions: Vec::new(),
        };
        let report = interpret_references(&input).unwrap();
        assert!(report.resolved.is_empty());
        assert_eq!(report.conflicts.len(), 1);
        assert_eq!(report.conflicts[0].feature, "outer_width");
        assert_eq!(report.conflicts[0].claims.len(), 2);
        assert_eq!(report.unresolved_features, vec!["outer_width".to_owned()]);
        let clarification = report.clarification.expect("conflict needs clarification");
        assert!(
            clarification
                .reason
                .contains("'outer_width': conflicting values")
        );
        assert!(clarification.reason.contains("reference 'ref-a'"));
        assert!(clarification.reason.contains("caller"));
    }

    #[test]
    fn assumptions_pass_through_unchanged() {
        let assumption = Assumption {
            assumption_id: AssumptionId::new("asm-1").unwrap(),
            statement: "The occluded back face is flat.".to_owned(),
        };
        let input = InterpretationInput {
            references: Vec::new(),
            user_claims: vec![claim(
                "w",
                Some(1.0),
                None,
                DimensionProvenance::Explicit,
                ClaimSource::Caller,
            )],
            assumptions: vec![assumption.clone()],
        };
        let report = interpret_references(&input).unwrap();
        assert_eq!(report.assumptions, vec![assumption]);
        assert!(report.clarification.is_none());
    }

    #[test]
    fn invalid_interpretation_input_rejected() {
        // Invalid claim (value with unknown provenance).
        let bad_claim = DimensionClaim::try_new(
            "w",
            Some(1.0),
            None,
            DimensionProvenance::Unknown,
            ClaimSource::Caller,
        );
        assert!(bad_claim.is_err());
        // Duplicate reference ids.
        let duplicate = InterpretationInput {
            references: vec![
                reference_with("ref-a", Vec::new()),
                reference_with("ref-a", Vec::new()),
            ],
            user_claims: Vec::new(),
            assumptions: Vec::new(),
        };
        assert!(matches!(
            interpret_references(&duplicate),
            Err(InterpretError::InvalidInput { .. })
        ));
        // Invalid reference (empty uri).
        let bad_reference = InterpretationInput {
            references: vec![Reference {
                uri: String::new(),
                ..Reference::try_new(
                    reference_id("ref-b"),
                    project_id(),
                    "references/x.png",
                    None,
                )
                .unwrap()
            }],
            user_claims: Vec::new(),
            assumptions: Vec::new(),
        };
        assert!(matches!(
            interpret_references(&bad_reference),
            Err(InterpretError::InvalidInput { .. })
        ));
    }

    #[test]
    fn claim_validation_matches_declared_dimension_rules() {
        // Unknown provenance carries no value.
        assert!(
            DimensionClaim::try_new(
                "w",
                Some(1.0),
                None,
                DimensionProvenance::Unknown,
                ClaimSource::Caller
            )
            .is_err()
        );
        // Non-positive value.
        assert!(
            DimensionClaim::try_new(
                "w",
                Some(0.0),
                None,
                DimensionProvenance::Explicit,
                ClaimSource::Caller
            )
            .is_err()
        );
        // Struct-literal claim re-validation.
        let bypassed = DimensionClaim {
            feature: "w".to_owned(),
            value_m: None,
            tolerance_m: None,
            provenance: DimensionProvenance::Explicit,
            source: ClaimSource::Caller,
        };
        assert!(bypassed.validate().is_err());
    }

    #[test]
    fn calibrated_comparison_measures_and_decides() {
        // 4x4 grid; reference: top-left 2x2 block; model: block shifted
        // down-right by one pixel. Intersection 1 px, union 7 px, IoU 1/7.
        let reference = frame(
            RenderView::Front,
            4,
            4,
            |row, col| row < 2 && col < 2,
            Some(0.01),
        );
        let model = frame(
            RenderView::Front,
            4,
            4,
            |row, col| (1..3).contains(&row) && (1..3).contains(&col),
            Some(0.01),
        );
        let comparison = compare_silhouettes(&request(model, reference.clone(), 0.1, 0.02));
        assert_eq!(comparison.verdict, ComparisonVerdict::Pass);
        assert!(!comparison.is_inconclusive());
        let measurements = comparison
            .measurements
            .expect("calibrated comparison measures");
        assert_eq!(measurements.intersection_px, 1);
        assert_eq!(measurements.union_px, 7);
        assert_eq!(measurements.differing_px, 6);
        assert!((measurements.iou - 1.0 / 7.0).abs() < 1e-12);
        // Centroids: reference (1.0, 1.0) px, model (2.0, 2.0) px, scale
        // 0.01 m/px → offset (+0.01 m, +0.01 m).
        assert!((measurements.offset_x_m - 0.01).abs() < 1e-12);
        assert!((measurements.offset_y_m - 0.01).abs() < 1e-12);

        // Tighter IoU threshold → Fail (with measurements retained).
        let failing = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| (1..3).contains(&row) && (1..3).contains(&col),
                Some(0.01),
            ),
            reference,
            0.2,
            0.02,
        ));
        assert_eq!(failing.verdict, ComparisonVerdict::Fail);
        assert!(failing.measurements.is_some());
        assert!(failing.reason.is_none());

        // Threshold boundary: IoU exactly at the threshold passes.
        let boundary = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| (1..3).contains(&row) && (1..3).contains(&col),
                Some(0.01),
            ),
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.01),
            ),
            1.0 / 7.0,
            0.02,
        ));
        assert_eq!(boundary.verdict, ComparisonVerdict::Pass);

        // Offset outside the limit → Fail.
        let offset_fail = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| (1..3).contains(&row) && (1..3).contains(&col),
                Some(0.01),
            ),
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.01),
            ),
            0.0,
            0.005,
        ));
        assert_eq!(offset_fail.verdict, ComparisonVerdict::Fail);

        // Identical frames: IoU 1.0, zero offset.
        let identical = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.01),
            ),
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.01),
            ),
            1.0,
            0.0,
        ));
        assert_eq!(identical.verdict, ComparisonVerdict::Pass);
        let measurements = identical.measurements.expect("measured");
        assert_eq!(measurements.intersection_px, 4);
        assert_eq!(measurements.union_px, 4);
        assert_eq!(measurements.differing_px, 0);
        assert_eq!(measurements.iou, 1.0);
        assert_eq!(measurements.offset_x_m, 0.0);
        assert_eq!(measurements.offset_y_m, 0.0);

        // Determinism: identical input yields identical output.
        let again = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| (1..3).contains(&row) && (1..3).contains(&col),
                Some(0.01),
            ),
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.01),
            ),
            0.1,
            0.02,
        ));
        let first = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| (1..3).contains(&row) && (1..3).contains(&col),
                Some(0.01),
            ),
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.01),
            ),
            0.1,
            0.02,
        ));
        assert_eq!(first, again);
    }

    #[test]
    fn comparison_preconditions_are_inconclusive_without_measurements() {
        let base = |view: RenderView| frame(view, 4, 4, |row, col| row < 2 && col < 2, Some(0.01));

        // View mismatch (checked first).
        let comparison = compare_silhouettes(&request(
            frame(RenderView::Top, 4, 4, |row, col| row < 2 && col < 2, None),
            base(RenderView::Front),
            0.5,
            0.1,
        ));
        assert_eq!(comparison.verdict, ComparisonVerdict::Inconclusive);
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::ViewMismatch)
        );
        assert!(comparison.measurements.is_none());

        // Perspective projection (equal views, both perspective).
        let comparison = compare_silhouettes(&request(
            base(RenderView::Perspective),
            base(RenderView::Perspective),
            0.5,
            0.1,
        ));
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::PerspectiveProjection)
        );
        assert!(comparison.measurements.is_none());

        // Dimension mismatch.
        let comparison = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                8,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.01),
            ),
            base(RenderView::Front),
            0.5,
            0.1,
        ));
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::DimensionMismatch)
        );
        assert!(comparison.measurements.is_none());

        // Unknown scale (either frame).
        let comparison = compare_silhouettes(&request(
            frame(RenderView::Front, 4, 4, |row, col| row < 2 && col < 2, None),
            base(RenderView::Front),
            0.5,
            0.1,
        ));
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::UnknownScale)
        );
        assert!(comparison.measurements.is_none());
        let comparison = compare_silhouettes(&request(
            base(RenderView::Front),
            frame(RenderView::Front, 4, 4, |row, col| row < 2 && col < 2, None),
            0.5,
            0.1,
        ));
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::UnknownScale)
        );

        // Scale mismatch.
        let comparison = compare_silhouettes(&request(
            frame(
                RenderView::Front,
                4,
                4,
                |row, col| row < 2 && col < 2,
                Some(0.02),
            ),
            base(RenderView::Front),
            0.5,
            0.1,
        ));
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::ScaleMismatch)
        );
        assert!(comparison.measurements.is_none());

        // Empty silhouette.
        let comparison = compare_silhouettes(&request(
            frame(RenderView::Front, 4, 4, |_, _| false, Some(0.01)),
            base(RenderView::Front),
            0.5,
            0.1,
        ));
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::EmptySilhouette)
        );
        assert!(comparison.measurements.is_none());
        let comparison = compare_silhouettes(&request(
            base(RenderView::Front),
            frame(RenderView::Front, 4, 4, |_, _| false, Some(0.01)),
            0.5,
            0.1,
        ));
        assert_eq!(
            comparison.reason,
            Some(SilhouetteInconclusiveReason::EmptySilhouette)
        );

        // Reason strings are stable.
        assert_eq!(
            SilhouetteInconclusiveReason::ViewMismatch.as_str(),
            "view_mismatch"
        );
        assert_eq!(
            SilhouetteInconclusiveReason::PerspectiveProjection.as_str(),
            "perspective_projection"
        );
    }

    #[test]
    fn frame_and_request_validation() {
        // Mask length must match the grid.
        let err = SilhouetteFrame::try_new(
            RenderView::Front,
            4,
            4,
            vec![true; 15],
            Some(0.01),
            SilhouetteSource::Synthetic,
        )
        .unwrap_err();
        assert!(matches!(err, ContractError::InvalidField { ref field, .. } if field == "mask"));
        // Zero dimensions.
        assert!(
            SilhouetteFrame::try_new(
                RenderView::Front,
                0,
                4,
                Vec::new(),
                Some(0.01),
                SilhouetteSource::Synthetic
            )
            .is_err()
        );
        // Bad scale.
        assert!(
            SilhouetteFrame::try_new(
                RenderView::Front,
                4,
                4,
                vec![false; 16],
                Some(0.0),
                SilhouetteSource::Synthetic
            )
            .is_err()
        );
        assert!(
            SilhouetteFrame::try_new(
                RenderView::Front,
                4,
                4,
                vec![false; 16],
                Some(f64::NAN),
                SilhouetteSource::Synthetic
            )
            .is_err()
        );

        // Request validation.
        let model = frame(RenderView::Front, 4, 4, |_, _| true, Some(0.01));
        let reference = frame(RenderView::Front, 4, 4, |_, _| true, Some(0.01));
        assert!(
            SilhouetteComparisonRequest::try_new(model.clone(), reference.clone(), "   ", 0.5, 0.1)
                .is_err()
        );
        assert!(
            SilhouetteComparisonRequest::try_new(
                model.clone(),
                reference.clone(),
                "aligned",
                1.5,
                0.1
            )
            .is_err()
        );
        assert!(
            SilhouetteComparisonRequest::try_new(
                model.clone(),
                reference.clone(),
                "aligned",
                -0.1,
                0.1
            )
            .is_err()
        );
        assert!(
            SilhouetteComparisonRequest::try_new(
                model.clone(),
                reference.clone(),
                "aligned",
                0.5,
                -1.0
            )
            .is_err()
        );
        assert!(matches!(
            SilhouetteComparisonRequest::try_new(
                model.clone(),
                reference.clone(),
                "aligned",
                f64::NAN,
                0.1
            ),
            Err(ContractError::NonFiniteNumber { .. })
        ));
        // Valid boundary values.
        SilhouetteComparisonRequest::try_new(model, reference, "aligned", 0.0, 0.0).unwrap();
    }

    #[test]
    fn import_error_categories_map() {
        let err = InterpretError::TooLarge {
            path: PathBuf::from("big.png"),
            limit_bytes: MAX_RASTER_REFERENCE_BYTES,
        };
        assert_eq!(err.category(), ErrorCategory::ResourceExhausted);
        let err = InterpretError::UnsupportedMedia {
            path: PathBuf::from("x.gif"),
            detail: "not a PNG or JPEG file".to_owned(),
        };
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        let err = InterpretError::Io {
            path: PathBuf::from("missing.png"),
            detail: "no such file".to_owned(),
        };
        assert_eq!(err.category(), ErrorCategory::InternalFault);
        assert!(!err.to_string().is_empty());
        assert!(
            !InterpretError::ContentConflict {
                reference_id: reference_id("ref-a"),
                detail: "different content".to_owned(),
            }
            .to_string()
            .is_empty()
        );
    }
}
