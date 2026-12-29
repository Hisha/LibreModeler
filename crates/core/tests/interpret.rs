//! Integration tests for LM-017 reference interpretation (acceptance
//! criteria A1–A3).
//!
//! - **A1**: original raster reference fixtures with known camera (view) and
//!   scale metadata are imported with full provenance — checksum, media
//!   type, pixel dimensions, view label, scale, declared dimensions with
//!   provenance and notes — the original source is preserved and the
//!   record survives a store reopen.
//! - **A2**: conflicting dimensions are detected and raise a deterministic
//!   clarification request; unknown features carry no value; assumptions
//!   pass through unchanged.
//! - **A3**: misalignment in calibrated comparisons is measured (never
//!   silently corrected); comparisons without known scale or alignment are
//!   marked inconclusive with no measurements, so they can never establish
//!   absolute dimensions.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use libremodeler_core::plan::Assumption;
use libremodeler_core::storage::sha256_hex;
use libremodeler_core::{
    AssumptionId, ClaimSource, ComparisonVerdict, DeclaredDimension, DimensionClaim,
    DimensionProvenance, ErrorCategory, InterpretError, InterpretationInput,
    MAX_RASTER_REFERENCE_BYTES, ProjectId, ProjectStore, RasterImportSpec, Reference, ReferenceId,
    ReferenceScale, RenderView, SilhouetteComparisonRequest, SilhouetteFrame,
    SilhouetteInconclusiveReason, SilhouetteSource, compare_silhouettes, import_raster_reference,
    interpret_references,
};

// -- test harness ----------------------------------------------------------

/// A unique temporary directory, removed on drop.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "lm017-interpret-{}-{count}-{tag}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(name);
        fs::write(&path, bytes).expect("temp file must be written");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn project_id() -> ProjectId {
    ProjectId::new("demo-project").unwrap()
}

fn reference_id(name: &str) -> ReferenceId {
    ReferenceId::new(name).unwrap()
}

fn new_store(dir: &TempDir) -> ProjectStore {
    ProjectStore::init(&dir.path, project_id(), "Interpretation test project").unwrap()
}

// -- raster fixture builders -----------------------------------------------
//
// The import is decode-free (ADR 0007), but the fixtures are built as fully
// valid containers so the acceptance tests exercise real raster sources: a
// zlib-wrapped, stored-deflate IDAT (no compression) with correct CRC32 and
// Adler-32 for PNGs, and a structural JPEG segment chain for JPEGs.

/// CRC-32 (IEEE 802.3, reflected polynomial) as used by PNG chunks.
fn crc32(bytes: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        let mut value = index as u32;
        for _ in 0..8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
        }
        *entry = value;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc = table[(crc ^ u32::from(byte)) as usize & 0xFF] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// Adler-32 as used by zlib streams.
fn adler32(bytes: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// Wraps raw bytes in a minimal valid zlib stream using stored (uncompressed)
/// deflate blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01]; // CMF/FLG: deflate, 32K window, FCHECK valid.
    if data.is_empty() {
        // One final empty stored block: BFINAL=1, BTYPE=00, LEN=0, NLEN=~0.
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    } else {
        let chunks: Vec<&[u8]> = data.chunks(65_535).collect();
        let last = chunks.len() - 1;
        for (index, chunk) in chunks.iter().enumerate() {
            out.push(u8::from(index == last)); // BFINAL on the last block only.
            let len = u16::try_from(chunk.len()).expect("chunk fits u16");
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// One PNG chunk: length + type + data + CRC over type and data.
fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    out
}

/// Builds a fully valid 8-bit non-interlaced RGB PNG of the given dimensions.
fn png_fixture(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::new();
    for row in 0..height {
        raw.push(0u8); // Scanline filter: none.
        for col in 0..width {
            raw.extend_from_slice(&pixel(col, row));
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // bit depth 8, color type RGB, no interlace.
    out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    out.extend_from_slice(&png_chunk(b"IDAT", &zlib_stored(&raw)));
    out.extend_from_slice(&png_chunk(b"IEND", &[]));
    out
}

/// Builds a structural JPEG (SOI, APP0/JFIF, SOF0 with the declared frame
/// geometry). Import reads headers only, so no entropy-coded data is needed.
fn jpeg_fixture(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF];
    // APP0 (JFIF): marker + length(16) + 14 payload bytes.
    bytes.extend_from_slice(&[
        0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01,
        0x00, 0x00,
    ]);
    // SOF0: marker + length(17) + precision + height + width + 3 components.
    bytes.extend_from_slice(&[0xFF, 0xC0]);
    bytes.extend_from_slice(&17u16.to_be_bytes());
    bytes.push(8);
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.push(3);
    bytes.extend_from_slice(&[1, 0x22, 0x00, 2, 0x11, 0x01, 3, 0x11, 0x01]);
    bytes
}

// -- record builders ---------------------------------------------------------

fn dimension(
    feature: &str,
    value_m: Option<f64>,
    tolerance_m: Option<f64>,
    provenance: DimensionProvenance,
) -> DeclaredDimension {
    DeclaredDimension::try_new(feature, value_m, tolerance_m, provenance).unwrap()
}

fn reference_with(id: &str, dimensions: Vec<DeclaredDimension>) -> Reference {
    let mut reference =
        Reference::try_new(reference_id(id), project_id(), "references/x.png", None).unwrap();
    reference.dimensions = dimensions;
    reference
}

fn caller_claim(
    feature: &str,
    value_m: Option<f64>,
    tolerance_m: Option<f64>,
    provenance: DimensionProvenance,
) -> DimensionClaim {
    DimensionClaim::try_new(
        feature,
        value_m,
        tolerance_m,
        provenance,
        ClaimSource::Caller,
    )
    .unwrap()
}

/// Builds a synthetic silhouette frame from a predicate over (row, col).
fn frame(
    view: RenderView,
    width: u32,
    height: u32,
    set: impl Fn(usize, usize) -> bool,
    meters_per_px: Option<f64>,
) -> SilhouetteFrame {
    let mut mask = Vec::with_capacity(width as usize * height as usize);
    for row in 0..height as usize {
        for col in 0..width as usize {
            mask.push(set(row, col));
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
        "registered by known camera and scale metadata",
        iou_threshold,
        max_offset_m,
    )
    .unwrap()
}

// -- A1: import with known camera and scale metadata -------------------------

#[test]
fn import_png_reference_records_camera_scale_and_dimension_provenance() {
    let dir = TempDir::new("import-png");
    let store = new_store(&dir);
    let source = dir.write(
        "front-view.png",
        &png_fixture(8, 6, |x, y| [x as u8 * 10, y as u8 * 10, 0x80]),
    );
    let source_bytes = fs::read(&source).unwrap();
    let ref_id = reference_id("ref-front");
    let spec = RasterImportSpec {
        label: Some("Front elevation with dimensions".to_owned()),
        view: Some(RenderView::Front),
        scale: Some(ReferenceScale::try_new(0.005, DimensionProvenance::Explicit).unwrap()),
        dimensions: vec![
            dimension(
                "outer_width",
                Some(0.42),
                Some(0.005),
                DimensionProvenance::Explicit,
            ),
            dimension("occluded_depth", None, None, DimensionProvenance::Unknown),
        ],
        notes: vec!["Scale bar verified against the title block.".to_owned()],
    };

    let report = import_raster_reference(&store, &source, &ref_id, spec).unwrap();
    assert!(report.content_copied, "a first import copies the content");
    let reference = &report.reference;
    assert_eq!(reference.reference_id, ref_id);
    assert_eq!(reference.project_id, project_id());
    assert_eq!(reference.uri, "references/ref-front/front-view.png");
    // Measured provenance: checksum over the original bytes, sniffed media
    // type and header-derived pixel dimensions.
    assert_eq!(
        reference.sha256.as_deref(),
        Some(sha256_hex(&source_bytes).as_str())
    );
    assert_eq!(reference.media_type.as_deref(), Some("image/png"));
    assert_eq!(reference.width_px, Some(8));
    assert_eq!(reference.height_px, Some(6));
    // Caller knowledge: view label, scale and dimension provenance.
    assert_eq!(reference.view, Some(RenderView::Front));
    assert_eq!(
        reference.scale,
        Some(ReferenceScale::try_new(0.005, DimensionProvenance::Explicit).unwrap())
    );
    assert_eq!(reference.dimensions.len(), 2);
    assert_eq!(
        reference.dimensions[0],
        dimension(
            "outer_width",
            Some(0.42),
            Some(0.005),
            DimensionProvenance::Explicit
        )
    );
    // An unknown dimension carries no value (no invented precision).
    assert_eq!(reference.dimensions[1].value_m, None);
    assert_eq!(reference.notes.len(), 1);
    reference.validate().unwrap();

    // The original is copied into the project; the source is never moved or
    // modified.
    let copied = dir
        .path
        .join("references")
        .join("ref-front")
        .join("front-view.png");
    assert_eq!(fs::read(&copied).unwrap(), source_bytes);
    assert!(source.is_file());
    assert_eq!(fs::read(&source).unwrap(), source_bytes);

    // The record survives a store reopen and appears in the listing.
    let reopened = ProjectStore::open(&dir.path).unwrap();
    let loaded = reopened.load_reference(&ref_id).unwrap();
    assert_eq!(&loaded, reference);
    let listed = reopened.references().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(&listed[0], reference);
}

#[test]
fn import_jpeg_reference_records_media_provenance() {
    let dir = TempDir::new("import-jpeg");
    let store = new_store(&dir);
    let source = dir.write("side-view.jpg", &jpeg_fixture(64, 32));
    let ref_id = reference_id("ref-side");
    let spec = RasterImportSpec {
        view: Some(RenderView::Left),
        // No scale: a drawing without scale cannot establish absolute
        // dimensions (DESIGN.md 6.2); the record simply omits it.
        scale: None,
        ..RasterImportSpec::default()
    };
    let report = import_raster_reference(&store, &source, &ref_id, spec).unwrap();
    assert!(report.content_copied);
    assert_eq!(report.reference.media_type.as_deref(), Some("image/jpeg"));
    assert_eq!(report.reference.width_px, Some(64));
    assert_eq!(report.reference.height_px, Some(32));
    assert_eq!(report.reference.view, Some(RenderView::Left));
    assert_eq!(report.reference.scale, None);
    assert_eq!(
        report.reference.sha256.as_deref(),
        Some(sha256_hex(&fs::read(&source).unwrap()).as_str())
    );
}

#[test]
fn import_is_idempotent_and_rejects_conflicting_content() {
    let dir = TempDir::new("import-idempotent");
    let store = new_store(&dir);
    let source = dir.write("view.png", &png_fixture(4, 4, |_, _| [1, 2, 3]));
    let ref_id = reference_id("ref-view");

    let first =
        import_raster_reference(&store, &source, &ref_id, RasterImportSpec::default()).unwrap();
    assert!(first.content_copied);

    // Re-importing the same id with identical content succeeds without
    // copying and yields the same record.
    let again =
        import_raster_reference(&store, &source, &ref_id, RasterImportSpec::default()).unwrap();
    assert!(!again.content_copied);
    assert_eq!(again.reference, first.reference);

    // A second source file under the same id is a content conflict: the
    // directory already holds different content.
    let other = dir.write("other.png", &png_fixture(4, 4, |_, _| [9, 9, 9]));
    let err =
        import_raster_reference(&store, &other, &ref_id, RasterImportSpec::default()).unwrap_err();
    assert!(
        matches!(err, InterpretError::ContentConflict { .. }),
        "expected a content conflict, got {err:?}"
    );

    // Changing the source content under an existing record is also rejected:
    // provenance is never silently replaced.
    let changed = dir.write("view.png", &png_fixture(4, 4, |_, _| [4, 5, 6]));
    let err = import_raster_reference(&store, &changed, &ref_id, RasterImportSpec::default())
        .unwrap_err();
    assert!(matches!(err, InterpretError::ContentConflict { .. }));
}

#[test]
fn import_rejects_unsupported_corrupt_oversized_and_unsafe_sources() {
    let dir = TempDir::new("import-reject");
    let store = new_store(&dir);
    let ref_id = reference_id("ref-x");

    // Unsupported media (GIF magic is not imported in LM-017).
    let gif = dir.write("drawing.gif", b"GIF89a\x01\x00\x01\x00\x00\x00\x00");
    let err =
        import_raster_reference(&store, &gif, &ref_id, RasterImportSpec::default()).unwrap_err();
    assert!(matches!(err, InterpretError::UnsupportedMedia { .. }));
    assert_eq!(err.category(), ErrorCategory::InvalidInput);

    // Truncated PNG header: signature present, IHDR incomplete.
    let png = png_fixture(4, 4, |_, _| [0, 0, 0]);
    let truncated = dir.write("truncated.png", &png[..20]);
    let err = import_raster_reference(&store, &truncated, &ref_id, RasterImportSpec::default())
        .unwrap_err();
    assert!(matches!(err, InterpretError::CorruptHeader { .. }));
    assert_eq!(err.category(), ErrorCategory::InvalidInput);

    // Missing source file.
    let err = import_raster_reference(
        &store,
        Path::new("/nonexistent/lm017-missing.png"),
        &ref_id,
        RasterImportSpec::default(),
    )
    .unwrap_err();
    assert!(matches!(err, InterpretError::Io { .. }));
    assert_eq!(err.category(), ErrorCategory::InternalFault);

    // Oversized source is rejected before reading, with the resource limit.
    let oversized = dir.write(
        "huge.png",
        &vec![0u8; MAX_RASTER_REFERENCE_BYTES as usize + 1],
    );
    let err = import_raster_reference(&store, &oversized, &ref_id, RasterImportSpec::default())
        .unwrap_err();
    assert!(matches!(err, InterpretError::TooLarge { .. }));
    assert_eq!(err.category(), ErrorCategory::ResourceExhausted);

    // A source named like the record document would corrupt the layout.
    let colliding = dir.write("record.json", &png);
    let err = import_raster_reference(&store, &colliding, &ref_id, RasterImportSpec::default())
        .unwrap_err();
    assert!(matches!(err, InterpretError::InvalidInput { .. }));
}

// -- A1 → A2: persisted records feed interpretation --------------------------

#[test]
fn persisted_reference_feeds_interpretation_after_reopen() {
    let dir = TempDir::new("interpret-reopen");
    let store = new_store(&dir);
    let source = dir.write(
        "front.png",
        &png_fixture(6, 6, |x, y| [(x * 20) as u8, (y * 20) as u8, 0]),
    );
    let ref_id = reference_id("ref-front");
    let spec = RasterImportSpec {
        label: None,
        view: Some(RenderView::Front),
        scale: Some(ReferenceScale::try_new(0.01, DimensionProvenance::Explicit).unwrap()),
        dimensions: vec![dimension(
            "outer_width",
            Some(0.42),
            Some(0.005),
            DimensionProvenance::Explicit,
        )],
        notes: Vec::new(),
    };
    import_raster_reference(&store, &source, &ref_id, spec).unwrap();

    // Interpretation consumes the persisted record after a reopen.
    let reopened = ProjectStore::open(&dir.path).unwrap();
    let reference = reopened.load_reference(&ref_id).unwrap();
    let input = InterpretationInput {
        references: vec![reference],
        user_claims: vec![caller_claim(
            "outer_width",
            Some(0.421),
            Some(0.002),
            DimensionProvenance::Inferred,
        )],
        assumptions: Vec::new(),
    };
    let report = interpret_references(&input).unwrap();
    assert!(report.conflicts.is_empty());
    assert_eq!(report.resolved.len(), 1);
    assert_eq!(report.resolved[0].feature, "outer_width");
    // Intervals [0.415, 0.425] and [0.419, 0.423] intersect at [0.419,
    // 0.423]: midpoint 0.421, half-width 0.002, provenance downgraded.
    assert!((report.resolved[0].value_m - 0.421).abs() < 1e-12);
    assert_eq!(report.resolved[0].provenance, DimensionProvenance::Inferred);
    assert!(report.clarification.is_none());
}

// -- A2: conflicts, unknowns and clarification -------------------------------

#[test]
fn interpret_detects_conflicting_dimensions_and_requests_clarification() {
    let ref_a = reference_with(
        "ref-a",
        vec![
            dimension(
                "outer_width",
                Some(0.42),
                Some(0.005),
                DimensionProvenance::Explicit,
            ),
            dimension(
                "height",
                Some(0.30),
                Some(0.005),
                DimensionProvenance::Explicit,
            ),
        ],
    );
    let ref_b = reference_with(
        "ref-b",
        vec![
            dimension(
                "outer_width",
                Some(0.50),
                Some(0.01),
                DimensionProvenance::Explicit,
            ),
            dimension("depth", None, None, DimensionProvenance::Unknown),
        ],
    );
    let assumption = Assumption {
        assumption_id: AssumptionId::new("asm-occluded").unwrap(),
        statement: "The occluded back face is flat.".to_owned(),
    };
    let input = InterpretationInput {
        references: vec![ref_a, ref_b],
        user_claims: vec![caller_claim(
            "height",
            Some(0.3002),
            Some(0.002),
            DimensionProvenance::Inferred,
        )],
        assumptions: vec![assumption.clone()],
    };

    let report = interpret_references(&input).unwrap();

    // The compatible height claims reach consensus (inferred midpoint).
    assert_eq!(report.resolved.len(), 1);
    assert_eq!(report.resolved[0].feature, "height");
    assert!((report.resolved[0].value_m - 0.3002).abs() < 1e-9);
    assert_eq!(report.resolved[0].provenance, DimensionProvenance::Inferred);

    // The incompatible width claims conflict, naming both sources.
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.conflicts[0].feature, "outer_width");
    assert_eq!(report.conflicts[0].claims.len(), 2);

    // Unresolved features are sorted: the conflict plus the unknown-only one.
    assert_eq!(
        report.unresolved_features,
        vec!["depth".to_owned(), "outer_width".to_owned()]
    );

    // A deterministic clarification request covers both kinds of problem.
    let clarification = report.clarification.expect("conflict needs clarification");
    assert!(
        clarification
            .reason
            .contains("'outer_width': conflicting values")
    );
    assert!(clarification.reason.contains("reference 'ref-a'"));
    assert!(clarification.reason.contains("reference 'ref-b'"));
    assert!(
        clarification
            .reason
            .contains("'depth': no valued claim (unknown)")
    );

    // Caller assumptions pass through unchanged; the service never
    // contradicts them.
    assert_eq!(report.assumptions, vec![assumption]);
}

#[test]
fn interpret_consensus_without_problems_needs_no_clarification() {
    let input = InterpretationInput {
        references: vec![reference_with(
            "ref-a",
            vec![dimension(
                "outer_width",
                Some(0.42),
                Some(0.005),
                DimensionProvenance::Explicit,
            )],
        )],
        user_claims: vec![caller_claim(
            "outer_width",
            Some(0.421),
            Some(0.002),
            DimensionProvenance::Inferred,
        )],
        assumptions: Vec::new(),
    };
    let report = interpret_references(&input).unwrap();
    assert_eq!(report.resolved.len(), 1);
    assert!(report.conflicts.is_empty());
    assert!(report.unresolved_features.is_empty());
    assert!(report.clarification.is_none());
    assert!(report.assumptions.is_empty());

    // Invalid inputs are rejected: duplicate reference ids and claims that
    // carry a value with unknown provenance.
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
    let bad_claim = DimensionClaim::try_new(
        "w",
        Some(1.0),
        None,
        DimensionProvenance::Unknown,
        ClaimSource::Caller,
    );
    assert!(bad_claim.is_err());
}

// -- A3: misalignment, missing scale, inconclusive semantics -----------------

#[test]
fn calibrated_comparison_measures_known_misalignment() {
    // Both frames carry known camera (view) and scale metadata, so the
    // comparison is calibrated. The model silhouette is the reference block
    // shifted by (+2, +1) pixels at 0.01 m/px.
    let scale = 0.01f64;
    let reference = frame(
        RenderView::Front,
        16,
        16,
        |row, col| (4..8).contains(&row) && (4..8).contains(&col),
        Some(scale),
    );
    let model = frame(
        RenderView::Front,
        16,
        16,
        |row, col| (5..9).contains(&row) && (6..10).contains(&col),
        Some(scale),
    );

    // A tight offset limit exposes the misalignment: measured, not corrected.
    let comparison = compare_silhouettes(&request(model.clone(), reference.clone(), 0.1, 0.005));
    assert_eq!(comparison.verdict, ComparisonVerdict::Fail);
    assert!(!comparison.is_inconclusive());
    let measurements = comparison
        .measurements
        .expect("calibrated comparison measures");
    assert!((measurements.offset_x_m - 0.02).abs() < 1e-12);
    assert!((measurements.offset_y_m - 0.01).abs() < 1e-12);
    // Reference block: 16 px; model block: 16 px; overlap rows 5..8 ×
    // cols 6..8 = 6 px; union 26 px; symmetric difference 20 px.
    assert_eq!(measurements.intersection_px, 6);
    assert_eq!(measurements.union_px, 26);
    assert_eq!(measurements.differing_px, 20);
    assert!((measurements.iou - 6.0 / 26.0).abs() < 1e-12);

    // The same misalignment passes a threshold that admits it: the
    // comparator decides against caller thresholds, it never realigns.
    let passing = compare_silhouettes(&request(model, reference.clone(), 0.1, 0.03));
    assert_eq!(passing.verdict, ComparisonVerdict::Pass);

    // Perfectly aligned frames: IoU 1.0, zero offset.
    let aligned = compare_silhouettes(&request(
        frame(
            RenderView::Front,
            16,
            16,
            |row, col| (4..8).contains(&row) && (4..8).contains(&col),
            Some(scale),
        ),
        reference,
        1.0,
        0.0,
    ));
    assert_eq!(aligned.verdict, ComparisonVerdict::Pass);
    let measurements = aligned.measurements.expect("measured");
    assert_eq!(measurements.iou, 1.0);
    assert_eq!(measurements.offset_x_m, 0.0);
    assert_eq!(measurements.offset_y_m, 0.0);
}

#[test]
fn missing_scale_is_inconclusive_and_never_establishes_dimensions() {
    let set = |row: usize, col: usize| (4..8).contains(&row) && (4..8).contains(&col);

    // A drawing without scale cannot establish absolute dimensions: the
    // comparison is inconclusive with no measurements at all.
    let comparison = compare_silhouettes(&request(
        frame(RenderView::Front, 16, 16, set, None),
        frame(RenderView::Front, 16, 16, set, None),
        0.5,
        0.01,
    ));
    assert_eq!(comparison.verdict, ComparisonVerdict::Inconclusive);
    assert!(comparison.is_inconclusive());
    assert_eq!(
        comparison.reason,
        Some(SilhouetteInconclusiveReason::UnknownScale)
    );
    assert!(
        comparison.measurements.is_none(),
        "an uncalibrated comparison must not produce measurements"
    );

    // A mismatched declared scale is equally uncalibrated.
    let comparison = compare_silhouettes(&request(
        frame(RenderView::Front, 16, 16, set, Some(0.01)),
        frame(RenderView::Front, 16, 16, set, Some(0.02)),
        0.5,
        0.01,
    ));
    assert_eq!(comparison.verdict, ComparisonVerdict::Inconclusive);
    assert_eq!(
        comparison.reason,
        Some(SilhouetteInconclusiveReason::ScaleMismatch)
    );
    assert!(comparison.measurements.is_none());
}

#[test]
fn uncalibrated_preconditions_are_inconclusive() {
    let set = |row: usize, col: usize| (4..8).contains(&row) && (4..8).contains(&col);
    let calibrated = || frame(RenderView::Front, 16, 16, set, Some(0.01));

    // Different views are never compared as if aligned.
    let comparison = compare_silhouettes(&request(
        frame(RenderView::Top, 16, 16, set, Some(0.01)),
        calibrated(),
        0.5,
        0.01,
    ));
    assert_eq!(comparison.verdict, ComparisonVerdict::Inconclusive);
    assert_eq!(
        comparison.reason,
        Some(SilhouetteInconclusiveReason::ViewMismatch)
    );
    assert!(comparison.measurements.is_none());

    // Perspective projection has no fixed silhouette scale.
    let comparison = compare_silhouettes(&request(
        frame(RenderView::Perspective, 16, 16, set, Some(0.01)),
        frame(RenderView::Perspective, 16, 16, set, Some(0.01)),
        0.5,
        0.01,
    ));
    assert_eq!(
        comparison.reason,
        Some(SilhouetteInconclusiveReason::PerspectiveProjection)
    );
    assert!(comparison.measurements.is_none());

    // Different pixel grids.
    let comparison = compare_silhouettes(&request(
        frame(RenderView::Front, 32, 16, set, Some(0.01)),
        calibrated(),
        0.5,
        0.01,
    ));
    assert_eq!(
        comparison.reason,
        Some(SilhouetteInconclusiveReason::DimensionMismatch)
    );
    assert!(comparison.measurements.is_none());

    // Empty silhouettes on either side.
    let comparison = compare_silhouettes(&request(
        frame(RenderView::Front, 16, 16, |_, _| false, Some(0.01)),
        calibrated(),
        0.5,
        0.01,
    ));
    assert_eq!(
        comparison.reason,
        Some(SilhouetteInconclusiveReason::EmptySilhouette)
    );
    assert!(comparison.measurements.is_none());
    let comparison = compare_silhouettes(&request(
        calibrated(),
        frame(RenderView::Front, 16, 16, |_, _| false, Some(0.01)),
        0.5,
        0.01,
    ));
    assert_eq!(
        comparison.reason,
        Some(SilhouetteInconclusiveReason::EmptySilhouette)
    );
    assert!(comparison.measurements.is_none());
}
