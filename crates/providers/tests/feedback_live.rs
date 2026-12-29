//! LM-014 acceptance criterion A3: opt-in live feedback-loop smoke test.
//!
//! The test is inert unless `LIBREMODELOR_PROVIDER_LIVE=1` is set; it then
//! reads the endpoint configuration from the standard environment variables
//! (see [`ProviderConfig::from_env`]) and runs the full feedback loop —
//! staged execution (scripted, deterministic), numerical checks, real
//! image inspection through the live endpoint and numerical correction —
//! over a **known discrepancy pair**: cycle 1 renders a white plate whose
//! red block sits bottom-right (the wrong position), cycle 2 renders the
//! corrected plate (block top-left). The fixture PNGs are generated
//! deterministically in-test by a minimal stored-deflate PNG encoder (the
//! LM-012 pattern; DESIGN.md 10.4: the reproduction command *is* running
//! this test).
//!
//! The loop must complete on the numerical gate (the promotion evidence),
//! with the live model's findings recorded as advisory findings. The record
//! JSON, the intervention count and both fixture PNGs are printed, and
//! saved under `LIBREMODELOR_LIVE_EVIDENCE_DIR` when set. A second, fully
//! deterministic scenario (no endpoint calls) records a `Waiting` outcome
//! with an intervention count of 1, so the evidence covers both honest
//! end states.
//!
//! Run with:
//!
//! ```sh
//! LIBREMODELOR_PROVIDER_LIVE=1 \
//! LIBREMODELOR_PROVIDER_BASE_URL=http://127.0.0.1:1234/v1 \
//! LIBREMODELOR_PROVIDER_MODEL=local-model \
//! LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS=480 \
//! cargo test -p libremodeler-providers --test feedback_live -- --nocapture
//! ```

use libremodeler_core::ImageId;
use libremodeler_core::backend::{CancellationToken, RenderView};
use libremodeler_core::checks::{
    CheckKind, CheckPlan, CheckReport, CheckSpec, GeometryMeasurements,
};
use libremodeler_core::feedback::{
    CorrectionPolicy, DimensionPolicy, FeedbackConfig, FeedbackError, FeedbackLoop,
    FeedbackOutcome, FeedbackRecord, StagedExecution, StagedExecutor, SystemClock, VisualInspector,
};
use libremodeler_core::id::{ActionId, ObjectId, RevisionId, RunId};
use libremodeler_core::operations::OperationName;
use libremodeler_core::provider::{CapabilityState, ProviderAdapter, ProviderCapabilityId};
use libremodeler_core::run::PlannedAction;
use libremodeler_core::vision::{ObservationImage, ObservationImageRole};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Minimal deterministic PNG encoder (RGB8, stored deflate) — LM-012 pattern
// ---------------------------------------------------------------------------

fn crc32(bytes: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut value = i as u32;
        for _ in 0..8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ 0xEDB8_8320
            } else {
                value >> 1
            };
        }
        *entry = value;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc = (crc >> 8) ^ table[((crc ^ *byte as u32) & 0xFF) as usize];
    }
    crc ^ 0xFFFF_FFFF
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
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

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in bytes {
        a = (a + *byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// Encodes an 8-bit RGB raster as a valid PNG using stored (uncompressed)
/// deflate blocks — deterministic and decoder-independent.
fn encode_png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    assert_eq!(rgb.len(), width as usize * height as usize * 3);
    // Raw scanlines: one filter byte (0 = none) per row, then RGB pixels.
    let mut raw = Vec::with_capacity(height as usize * (1 + width as usize * 3));
    for row in 0..height as usize {
        raw.push(0u8);
        raw.extend_from_slice(&rgb[row * width as usize * 3..(row + 1) * width as usize * 3]);
    }
    // zlib stream: header, one stored deflate block, adler32 trailer.
    // Stored blocks hold at most 65535 bytes; split if needed.
    let mut zlib = vec![0x78u8, 0x01u8];
    let mut offset = 0usize;
    loop {
        let remaining = raw.len() - offset;
        let take = remaining.min(65535);
        let is_final = offset + take >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        zlib.extend_from_slice(&(take as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(take as u16)).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + take]);
        offset += take;
        if is_final {
            break;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // color type: truecolor RGB
    ihdr.push(0); // compression: deflate
    ihdr.push(0); // filter method
    ihdr.push(0); // interlace: none
    png.extend_from_slice(&chunk(b"IHDR", &ihdr));
    png.extend_from_slice(&chunk(b"IDAT", &zlib));
    png.extend_from_slice(&chunk(b"IEND", &[]));
    png
}

const SIZE: u32 = 64;
const BLOCK: u32 = 24;
const RED: [u8; 3] = [237, 28, 36];
const WHITE: [u8; 3] = [255, 255, 255];

/// Fills `canvas` (RGB) white and paints one red `BLOCK x BLOCK` square with
/// its top-left corner at `(x, y)`.
fn canvas_with_block(x: u32, y: u32) -> Vec<u8> {
    let mut rgb = vec![0u8; SIZE as usize * SIZE as usize * 3];
    for pixel in rgb.as_chunks_mut::<3>().0 {
        pixel.copy_from_slice(&WHITE);
    }
    for row in y..y + BLOCK {
        for column in x..x + BLOCK {
            let index = (row * SIZE + column) as usize * 3;
            rgb[index..index + 3].copy_from_slice(&RED);
        }
    }
    rgb
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn spec(id: &str, file_name: &str, png: &[u8]) -> ObservationImage {
    ObservationImage::try_new(
        ImageId::new(id).expect("valid image id"),
        ObservationImageRole::Render,
        Some(RenderView::Front),
        file_name,
        sha256_hex(png),
        "image/png",
        Some(SIZE),
        Some(SIZE),
    )
    .expect("valid image spec")
}

// ---------------------------------------------------------------------------
// Loop fixtures
// ---------------------------------------------------------------------------

/// A closed cube of the given extents (all axes equal), fully finite and
/// manifold.
fn cube_measurements(extents: [f64; 3]) -> GeometryMeasurements {
    GeometryMeasurements {
        bounds_min_m: Some([0.0, 0.0, 0.0]),
        bounds_max_m: Some(extents),
        vertex_count: 8,
        edge_count: 12,
        face_count: 6,
        nonfinite_coordinate_count: 0,
        boundary_edge_count: 0,
        nonmanifold_edge_count: 0,
        loose_edge_count: 0,
        loose_vertex_count: 0,
        connected_component_count: 1,
    }
}

/// Bounds + dimensions (expected 1 m cube, 1e-6 tolerance) + finite
/// coordinates, all required — the LM-010 workflow plan shape.
fn cube_plan() -> CheckPlan {
    CheckPlan::try_new(vec![
        CheckSpec::simple(CheckKind::Bounds, true),
        CheckSpec::try_new(CheckKind::Dimensions, true, Some([1.0; 3]), Some(1e-6))
            .expect("valid dimensions spec"),
        CheckSpec::simple(CheckKind::FiniteCoordinates, true),
    ])
    .expect("valid check plan")
}

fn action(size_m: f64) -> PlannedAction {
    PlannedAction::try_new(
        ActionId::new("act-1").expect("valid action id"),
        OperationName::new("mesh.create_cube").expect("valid operation name"),
        None,
        json!({ "size_m": size_m }),
        None,
    )
    .expect("valid action")
}

/// The scripted staged backend: cycle 1 produces the oversized 1.2 m cube
/// and the *wrong-position* render; cycle 2 produces the corrected 1.0 m
/// cube and the corrected render.
struct ScriptedBackend {
    responses: VecDeque<Result<StagedExecution, FeedbackError>>,
}

impl ScriptedBackend {
    fn new(render_1: Vec<u8>, render_2: Vec<u8>, dir: &std::path::Path) -> Self {
        fs::write(dir.join("render-1.png"), &render_1).expect("render-1 fixture");
        fs::write(dir.join("render-2.png"), &render_2).expect("render-2 fixture");
        Self {
            responses: VecDeque::from(vec![
                Ok(StagedExecution {
                    object_id: ObjectId::new("live-fixture").expect("valid object id"),
                    revision: RevisionId::new("rev-1").expect("valid revision id"),
                    measurements: cube_measurements([1.2, 1.2, 1.2]),
                    images: vec![spec("render-1", "render-1.png", &render_1)],
                }),
                Ok(StagedExecution {
                    object_id: ObjectId::new("live-fixture").expect("valid object id"),
                    revision: RevisionId::new("rev-2").expect("valid revision id"),
                    measurements: cube_measurements([1.0, 1.0, 1.0]),
                    images: vec![spec("render-2", "render-2.png", &render_2)],
                }),
            ]),
        }
    }
}

impl StagedExecutor for ScriptedBackend {
    fn execute(
        &mut self,
        _action: &PlannedAction,
        _cancellation: &CancellationToken,
    ) -> Result<StagedExecution, FeedbackError> {
        match self.responses.pop_front() {
            Some(result) => result,
            None => Err(FeedbackError::StageFailure {
                stage: "execution".to_owned(),
                detail: "script exhausted".to_owned(),
            }),
        }
    }
}

/// A policy that never derives a correction (the deterministic waiting
/// scenario).
struct NeverPolicy;

impl CorrectionPolicy for NeverPolicy {
    fn propose(
        &self,
        _report: &CheckReport,
        _action: &PlannedAction,
    ) -> Option<libremodeler_core::feedback::CorrectionProposal> {
        None
    }
}

/// Prints and (when the evidence dir is set) saves one record.
fn record_evidence(label: &str, record: &FeedbackRecord, evidence_dir: Option<&PathBuf>) {
    let json = serde_json::to_string_pretty(record).expect("record must serialize");
    println!("live feedback {label} record:\n{json}");
    println!(
        "live feedback {label}: outcome {:?} / interventions {} / inferences {}",
        record.outcome, record.interventions, record.inferences_used
    );
    if let Some(dir) = evidence_dir {
        fs::create_dir_all(dir).expect("evidence dir must be created");
        fs::write(dir.join(format!("record-{label}.json")), &json).expect("evidence record json");
    }
}

#[test]
fn live_feedback_loop_smoke() {
    let live = std::env::var("LIBREMODELOR_PROVIDER_LIVE").unwrap_or_default();
    if live != "1" {
        eprintln!(
            "SKIP: live feedback-loop smoke test is inert. Set LIBREMODELOR_PROVIDER_LIVE=1 \
             and configure LIBREMODELOR_PROVIDER_BASE_URL / LIBREMODELOR_PROVIDER_MODEL \
             (optionally LIBREMODELOR_PROVIDER_API_KEY) to run it against a real \
             multimodal endpoint."
        );
        return;
    }

    // Configuration comes entirely from the environment; nothing is
    // committed to the repository.
    let config = ProviderConfig::from_env().expect("live provider config must be valid");
    let adapter =
        OpenAiCompatibleAdapter::new(config.with_image_input(true).with_structured_output(true))
            .expect("adapter must construct");
    println!(
        "live feedback: endpoint {} model {}",
        adapter.base_url(),
        adapter.model()
    );

    // 1. Probe: the endpoint must accept image inputs (declared, then
    //    verified by the probe) before any observation is attempted.
    let report = adapter.probe().expect("live probe must succeed");
    for outcome in &report.outcomes {
        println!(
            "live feedback: probe {} = {:?} ({})",
            outcome.capability.label(),
            outcome.state,
            outcome.detail
        );
    }
    let image = report
        .outcomes
        .iter()
        .find(|outcome| outcome.capability == ProviderCapabilityId::ImageInput)
        .expect("probe must report image input");
    assert_eq!(
        image.state,
        CapabilityState::Verified,
        "the live endpoint must verify image input: {}",
        image.detail
    );

    // 2. Deterministic fixtures: cycle 1 renders the red block bottom-right
    //    (the known discrepancy), cycle 2 the corrected top-left position.
    let render_1 = encode_png(SIZE, SIZE, &canvas_with_block(32, 32));
    let render_2 = encode_png(SIZE, SIZE, &canvas_with_block(8, 8));
    println!(
        "live feedback: fixtures render-1.png ({} bytes, sha256 {}) / render-2.png ({} bytes, sha256 {})",
        render_1.len(),
        sha256_hex(&render_1),
        render_2.len(),
        sha256_hex(&render_2)
    );

    let dir = std::env::temp_dir().join(format!("lm014-live-feedback-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir must be created");

    // 3. The live loop: scripted staged execution + numerical correction,
    //    real image inspection per cycle.
    let mut backend = ScriptedBackend::new(render_1.clone(), render_2.clone(), &dir);
    let mut inspector = VisualInspector::new(
        Arc::new(adapter) as Arc<dyn ProviderAdapter>,
        &dir,
        "The image shows a white plate with exactly one red square block. In the \
         correct render the red block sits in the top-left area of the plate. \
         Check whether the red block is in the top-left area and report any \
         discrepancy.",
        // Generous budget: reasoning endpoints emit `reasoning_content`
        // before the final content (LM-011 lesson).
        4096,
    )
    .expect("valid inspector");

    let record = FeedbackLoop::run(
        RunId::new("run-live-1").expect("valid run id"),
        &FeedbackConfig::try_new(3)
            .expect("valid config")
            .with_max_inferences(2),
        &cube_plan(),
        &action(1.2),
        &mut backend,
        Some(&mut inspector),
        &DimensionPolicy::new("size_m"),
        &CancellationToken::new(),
        &SystemClock::new(),
    )
    .expect("the live loop must run");

    // 4. The numerical gate alone decides promotion: cycle 2 (corrected
    //    size) passes. The loop records interventions and inference usage.
    assert!(
        matches!(record.outcome, FeedbackOutcome::Completed { .. }),
        "the live loop must complete on the numerical gate: {:?}",
        record.outcome
    );
    assert!(
        record.inferences_used >= 1,
        "at least one live observation ran"
    );
    assert_eq!(
        record.interventions, 0,
        "a derivable correction never waits"
    );

    // 5. A second, fully deterministic scenario (no endpoint calls): a
    //    failing required check with no derivable correction must wait
    //    honestly with an intervention recorded.
    let mut waiting_backend = ScriptedBackend::new(render_1.clone(), render_2.clone(), &dir);
    // Only the failing first response is needed.
    waiting_backend.responses.pop_back();
    let waiting_record = FeedbackLoop::run(
        RunId::new("run-live-waiting").expect("valid run id"),
        &FeedbackConfig::try_new(2).expect("valid config"),
        &cube_plan(),
        &action(1.2),
        &mut waiting_backend,
        None::<&mut VisualInspector>,
        &NeverPolicy,
        &CancellationToken::new(),
        &SystemClock::new(),
    )
    .expect("the waiting loop must run");
    assert!(
        matches!(waiting_record.outcome, FeedbackOutcome::Waiting { .. }),
        "an undirected discrepancy must wait: {:?}",
        waiting_record.outcome
    );
    assert_eq!(waiting_record.interventions, 1);

    // 6. Evidence: print both records and save them with the fixtures.
    let evidence_dir = std::env::var("LIBREMODELOR_LIVE_EVIDENCE_DIR")
        .ok()
        .map(PathBuf::from);
    record_evidence("live", &record, evidence_dir.as_ref());
    record_evidence("waiting", &waiting_record, evidence_dir.as_ref());
    if let Some(dir) = &evidence_dir {
        fs::create_dir_all(dir).expect("evidence dir must be created");
        fs::write(dir.join("render-1.png"), &render_1).expect("evidence render-1.png");
        fs::write(dir.join("render-2.png"), &render_2).expect("evidence render-2.png");
        println!(
            "live feedback: artifacts saved to {}",
            dir.canonicalize().unwrap_or_else(|_| dir.clone()).display()
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
