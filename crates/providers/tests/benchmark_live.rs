//! LM-018 live evaluation (acceptance criteria A1, A3; requirements 2 and 3).
//!
//! The test is inert unless `LIBREMODELOR_PROVIDER_LIVE=1` is set; it then
//! reads the endpoint configuration from the standard environment variables
//! (see [`ProviderConfig::from_env`]) and runs the **pre-defined trial
//! protocol** — read from the versioned specification, never hardcoded —
//! over the stepped-housing fixture family:
//!
//! - **Baseline arm** (`spec.trial_protocol.baseline`): the documented
//!   no-provider path. The same bounded feedback loop runs with the
//!   deterministic [`DimensionPolicy`] and **no** inspector: zero endpoint
//!   calls. The baseline still exercises one correction cycle, so the two
//!   arms are comparable on every setting except the variable under test.
//! - **Guided arm** (`spec.trial_protocol.guided`): the identical loop plus
//!   the live [`VisualInspector`]. The model's findings are advisory
//!   (DESIGN.md 10.2) — promotion is decided by the numerical gate alone, so
//!   under comparable settings both arms share the same numerical trajectory
//!   and only the guided arm records live visual findings.
//!
//! Every fixture of the family is evaluated for `min_trials_per_fixture`
//! trials per arm. Each trial starts from the same documented initial
//! discrepancy: a `mesh.create_cube` action whose `size_m` overshoots the
//! fixture's block size by 10%. The deterministic staged backend maps
//! `size_m` to a uniform scale of the fixture's acceptance geometry, so the
//! failed required `Dimensions` check is corrected in exactly one cycle by
//! the numerical evidence (LM-014 D2), and the achieved dimensions meet the
//! acceptance thresholds.
//!
//! The live model inspects synthetic front renders (one per scale state:
//! correct vs oversized) standing in for the aligned views; the real-Blender
//! tier evidences the actual geometry and native files. This limitation — and
//! the assignment's scope boundary ("No claim of universal reconstruction
//! based on a single fixture") — is published with the report.
//!
//! Per-trial records (completion, achieved dimensions, visual findings,
//! corrections, elapsed time, interventions), failures and limitations are
//! assembled into a [`BenchmarkReport`] and printed; records, renders and
//! the report are saved under `LIBREMODELOR_LIVE_EVIDENCE_DIR` when set.
//!
//! Run with:
//!
//! ```sh
//! LIBREMODELOR_PROVIDER_LIVE=1 \
//! LIBREMODELOR_PROVIDER_BASE_URL=http://127.0.0.1:1234/v1 \
//! LIBREMODELOR_PROVIDER_MODEL=local-model \
//! LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS=480 \
//! LIBREMODELOR_LIVE_EVIDENCE_DIR=/abs/evidence/dir \
//! cargo test -p libremodeler-providers --test benchmark_live -- --nocapture
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use libremodeler_core::ImageId;
use libremodeler_core::backend::{CancellationToken, RenderView};
use libremodeler_core::benchmark::{
    AcceptanceThresholds, BenchmarkReport, FailureRecord, FixtureSpec, LimitationRecord,
    MeasuredGeometry, TrialRecord, evaluate_acceptance, load_spec,
};
use libremodeler_core::checks::{CheckKind, CheckPlan, CheckSpec, GeometryMeasurements};
use libremodeler_core::feedback::{
    CycleOutcome, DimensionPolicy, FeedbackConfig, FeedbackError, FeedbackLoop, FeedbackOutcome,
    FeedbackRecord, StagedExecution, StagedExecutor, SystemClock, VisualInspector,
};
use libremodeler_core::id::{ActionId, ObjectId, RevisionId, RunId};
use libremodeler_core::operations::OperationName;
use libremodeler_core::provider::{CapabilityState, ProviderAdapter, ProviderCapabilityId};
use libremodeler_core::run::PlannedAction;
use libremodeler_core::vision::{ObservationImage, ObservationImageRole};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};
use serde_json::json;
use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------
// Minimal deterministic PNG encoder (RGB8, stored deflate) — LM-012/014 pattern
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

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Synthetic renders of the stepped housing (front view stand-ins)
// ---------------------------------------------------------------------------

/// Pixel edge of the synthetic render. Raised from 64 so the part, the
/// boundary frame and the tick scale reference are unambiguous at the
/// model's input resolution.
const SIZE: u32 = 256;

/// The render's design space: all geometry is authored in these coordinates
/// and mapped to pixels by [`px`].
const DESIGN: f64 = 64.0;

/// Pixels per design unit.
const PX_PER_UNIT: f64 = SIZE as f64 / DESIGN;

const BG: [u8; 3] = [245, 245, 245];
const FRAME: [u8; 3] = [60, 60, 60];
const BODY: [u8; 3] = [158, 158, 158];
const STEP: [u8; 3] = [96, 96, 96];
const HOLE: [u8; 3] = [255, 255, 255];

/// Design coordinates of the fixed reference frame (the expected-extent
/// boundary). The frame is **never scaled**: a part scaled beyond 1.0
/// visibly crosses it, so the render depicts the question the inspection
/// task asks. (A frame scaled with the part could never show a crossing —
/// the defect this replaced.)
const FRAME_RECTS: [[f64; 4]; 4] = [
    [8.0, 8.0, 56.0, 9.0],   // top
    [8.0, 55.0, 56.0, 56.0], // bottom
    [8.0, 8.0, 9.0, 56.0],   // left
    [55.0, 8.0, 56.0, 56.0], // right
];

/// Design coordinates and colors of the part: main block, top step, the
/// through-opening stand-in and the mounting-hole pattern. Scaled about the
/// design centre by [`render_housing`].
const PART_RECTS: [([f64; 4], [u8; 3]); 7] = [
    ([10.0, 12.0, 54.0, 54.0], BODY), // main block
    ([38.0, 10.0, 54.0, 24.0], STEP), // top step
    ([18.0, 30.0, 26.0, 38.0], HOLE), // through-opening stand-in
    ([14.0, 44.0, 18.0, 48.0], HOLE), // mounting hole
    ([24.0, 44.0, 28.0, 48.0], HOLE), // mounting hole
    ([34.0, 44.0, 38.0, 48.0], HOLE), // mounting hole
    ([44.0, 44.0, 48.0, 48.0], HOLE), // mounting hole
];

/// Maps a design-space coordinate to a pixel coordinate.
fn px(value: f64) -> u32 {
    (value * PX_PER_UNIT).round().clamp(0.0, SIZE as f64 - 1.0) as u32
}

/// Scales one design-space coordinate about the design centre (32).
fn scale_about_centre(value: f64, scale: f64) -> f64 {
    DESIGN / 2.0 + (value - DESIGN / 2.0) * scale
}

fn fill_rect(rgb: &mut [u8], color: [u8; 3], x0: u32, y0: u32, x1: u32, y1: u32) {
    let x1 = x1.min(SIZE);
    let y1 = y1.min(SIZE);
    for row in y0..y1 {
        for column in x0..x1 {
            let index = (row * SIZE + column) as usize * 3;
            rgb[index..index + 3].copy_from_slice(&color);
        }
    }
}

/// Renders the synthetic stepped housing: the dark boundary frame marks the
/// expected extent and is **fixed**; the part (main block + step + opening +
/// mounting holes) is drawn scaled by `scale` about the design centre. At
/// `scale = 1.0` the part fits inside the frame with a margin; at
/// `scale > 1.0` the part visibly crosses the frame. A tick ruler in the
/// bottom-left margin provides a fixed scale reference. The part is drawn
/// first so the fixed frame stays visible where the part crosses it.
fn render_housing(scale: f64) -> Vec<u8> {
    let mut rgb = vec![0u8; SIZE as usize * SIZE as usize * 3];
    fill_rect(&mut rgb, BG, 0, 0, SIZE, SIZE);

    // The part, scaled about the design centre.
    for ([x0, y0, x1, y1], color) in PART_RECTS {
        let (x0, x1) = (scale_about_centre(x0, scale), scale_about_centre(x1, scale));
        let (y0, y1) = (scale_about_centre(y0, scale), scale_about_centre(y1, scale));
        fill_rect(&mut rgb, color, px(x0), px(y0), px(x1), px(y1));
    }

    // The fixed reference frame (design coordinates, never scaled).
    for [x0, y0, x1, y1] in FRAME_RECTS {
        fill_rect(&mut rgb, FRAME, px(x0), px(y0), px(x1), px(y1));
    }

    // Tick scale reference: a horizontal ruler in the bottom-left margin
    // (below the frame), one design unit per tick and a taller tick every
    // fifth unit, so the model has a fixed scale reference instead of
    // judging relative position alone. The schematic carries no metric
    // scale — absolute dimensions are gated numerically, not visually.
    fill_rect(&mut rgb, FRAME, px(8.0), px(59.0), px(32.0), px(60.0));
    for tick in 8..=32 {
        let top = if tick % 5 == 0 { 57.0 } else { 58.0 };
        fill_rect(
            &mut rgb,
            FRAME,
            px(tick as f64),
            px(top),
            px(tick as f64 + 1.0),
            px(59.0),
        );
    }
    rgb
}

/// The inspection task shared by every guided trial: the model checks
/// whether the part fits inside the expected-extent frame. Findings are
/// advisory; the numerical gate decides promotion (DESIGN.md 10.2).
const INSPECTION_TASK: &str = "The image is an orthographic front render of a stepped housing \
part inside a dark boundary frame that marks the expected extent of the part. The tick ruler in \
the bottom-left corner is a fixed scale reference: its ticks mark equal reference intervals. \
Check whether the part fits completely inside the boundary frame and whether it looks like a \
stepped housing (a main block with a smaller step on top, one through-opening and a pattern of \
mounting holes). Report a discrepancy if the part crosses or exceeds the boundary frame or if \
the shape is inconsistent; otherwise state that the part fits inside the frame.";

// ---------------------------------------------------------------------------
// Deterministic render regression guards (run in CI; no endpoint)
// ---------------------------------------------------------------------------

/// Returns the color of one pixel.
fn pixel(rgb: &[u8], x: u32, y: u32) -> [u8; 3] {
    let index = (y * SIZE + x) as usize * 3;
    [rgb[index], rgb[index + 1], rgb[index + 2]]
}

/// The fixed frame's inclusive pixel bounding box. The frame is never
/// scaled, so both render states share it: design 8..56 maps to pixels
/// 32..=223.
fn frame_bounds() -> (u32, u32) {
    (px(8.0), px(56.0) - 1)
}

/// Counts pixels outside the frame's bounding box that carry a part color
/// (body / step / hole). The ruler is frame-colored, so it never counts.
fn part_pixels_outside_frame(rgb: &[u8]) -> usize {
    let (frame_min, frame_max) = frame_bounds();
    let mut count = 0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let inside = x >= frame_min && x <= frame_max && y >= frame_min && y <= frame_max;
            if inside {
                continue;
            }
            let color = pixel(rgb, x, y);
            if color == BODY || color == STEP || color == HOLE {
                count += 1;
            }
        }
    }
    count
}

/// The oversized render must depict the part crossing the fixed frame: part
/// pixels must appear outside the frame's bounding box, with the body
/// crossing the left and bottom bars and the step the top bar. The old
/// render scaled the frame with the part, so a crossing could never be
/// drawn; this guard makes that regression impossible to reintroduce
/// silently.
#[test]
fn oversized_render_depicts_part_crossing_frame() {
    let oversized = render_housing(1.1);
    assert!(
        part_pixels_outside_frame(&oversized) > 0,
        "the oversized render must show part pixels outside the fixed frame"
    );
    // Body left of the left bar (part spans design 7.8.. at scale 1.1).
    assert_eq!(pixel(&oversized, px(7.8), 128), BODY);
    // Step above the top bar.
    assert_eq!(pixel(&oversized, 160, px(7.8)), STEP);
    // Body below the bottom bar (fill is exclusive of `px(56.2)` = 225).
    assert_eq!(pixel(&oversized, 128, px(56.2) - 1), BODY);
}

/// The correct render must keep the part wholly inside the fixed frame: no
/// part pixels outside the frame's bounding box.
#[test]
fn correct_render_keeps_part_inside_frame() {
    let correct = render_housing(1.0);
    assert_eq!(
        part_pixels_outside_frame(&correct),
        0,
        "the correct render must not show part pixels outside the frame"
    );
}

/// The frame is fixed in every render state: its bars carry frame color at
/// the same pixels whether the part is correct or oversized.
#[test]
fn frame_is_fixed_in_both_render_states() {
    let correct = render_housing(1.0);
    let oversized = render_housing(1.1);
    for (name, rgb) in [("correct", &correct), ("oversized", &oversized)] {
        let (frame_min, frame_max) = frame_bounds();
        let mid = (frame_min + frame_max) / 2;
        // Top, bottom, left and right bar midpoints.
        assert_eq!(pixel(rgb, mid, frame_min), FRAME, "{name}: top bar");
        assert_eq!(pixel(rgb, mid, frame_max), FRAME, "{name}: bottom bar");
        assert_eq!(pixel(rgb, frame_min, mid), FRAME, "{name}: left bar");
        assert_eq!(pixel(rgb, frame_max, mid), FRAME, "{name}: right bar");
    }
    assert_ne!(correct, oversized, "the two render states must differ");
}

// ---------------------------------------------------------------------------
// Deterministic staged backend (stands in for the real Blender build)
// ---------------------------------------------------------------------------

/// Scales a bounds pair uniformly by `scale` about its centre.
fn scale_bounds(min: [f64; 3], max: [f64; 3], scale: f64) -> ([f64; 3], [f64; 3]) {
    let mut new_min = [0.0; 3];
    let mut new_max = [0.0; 3];
    for axis in 0..3 {
        let centre = (min[axis] + max[axis]) / 2.0;
        new_min[axis] = centre + (min[axis] - centre) * scale;
        new_max[axis] = centre + (max[axis] - centre) * scale;
    }
    (new_min, new_max)
}

/// Closed manifold measurements of the scaled envelope (cube-like topology:
/// the acceptance solid's envelope, finite and connected).
fn envelope_measurements(min: [f64; 3], max: [f64; 3]) -> GeometryMeasurements {
    GeometryMeasurements {
        bounds_min_m: Some(min),
        bounds_max_m: Some(max),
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

/// The deterministic staged backend for one fixture.
///
/// It maps the action's `size_m` to a uniform scale of the fixture's
/// acceptance geometry about the bounds centre, reports closed manifold
/// measurements of the scaled envelope, and attaches the synthetic front
/// render matching the current scale state. `size_m / block_size_m == 1.0`
/// reproduces the acceptance geometry exactly, so the `DimensionPolicy`
/// correction converges in one cycle (LM-014 D2: the correction is derived
/// from the numerical evidence alone).
struct FixtureBackend {
    fixture_id: String,
    block_size_m: f64,
    acceptance: AcceptanceThresholds,
    oversized_png: Vec<u8>,
    correct_png: Vec<u8>,
    executions: u32,
    last: Option<GeometryMeasurements>,
}

impl FixtureBackend {
    fn new(fixture: &FixtureSpec, block_size_m: f64, dir: &Path) -> Self {
        let oversized_png = encode_png(SIZE, SIZE, &render_housing(1.1));
        let correct_png = encode_png(SIZE, SIZE, &render_housing(1.0));
        fs::write(
            dir.join(format!("render-{}-oversized.png", fixture.id)),
            &oversized_png,
        )
        .expect("write oversized render fixture");
        fs::write(
            dir.join(format!("render-{}-correct.png", fixture.id)),
            &correct_png,
        )
        .expect("write correct render fixture");
        Self {
            fixture_id: fixture.id.clone(),
            block_size_m,
            acceptance: fixture.acceptance,
            oversized_png,
            correct_png,
            executions: 0,
            last: None,
        }
    }

    fn reset(&mut self) {
        self.executions = 0;
        self.last = None;
    }
}

impl StagedExecutor for FixtureBackend {
    fn execute(
        &mut self,
        action: &PlannedAction,
        _cancellation: &CancellationToken,
    ) -> Result<StagedExecution, FeedbackError> {
        let stage = |detail: String| FeedbackError::StageFailure {
            stage: "execution".to_owned(),
            detail,
        };
        let size_m = action
            .arguments
            .get("size_m")
            .and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite() && *value > 0.0)
            .ok_or_else(|| {
                stage(format!(
                    "action '{}' carries no positive numeric size_m",
                    action.action_id
                ))
            })?;
        let scale = size_m / self.block_size_m;
        let (min, max) = scale_bounds(
            self.acceptance.bounds_min_m,
            self.acceptance.bounds_max_m,
            scale,
        );
        let measurements = envelope_measurements(min, max);
        self.executions += 1;
        self.last = Some(measurements.clone());

        let oversized = scale > 1.0 + 1e-9;
        let state = if oversized { "oversized" } else { "correct" };
        let png = if oversized {
            &self.oversized_png
        } else {
            &self.correct_png
        };
        let image = ObservationImage::try_new(
            ImageId::new(format!(
                "render-{}-{}-r{}",
                self.fixture_id, state, self.executions
            ))
            .map_err(|error| stage(error.to_string()))?,
            ObservationImageRole::Render,
            Some(RenderView::Front),
            format!("render-{}-{}.png", self.fixture_id, state),
            sha256_hex(png),
            "image/png",
            Some(SIZE),
            Some(SIZE),
        )
        .map_err(|error| stage(error.to_string()))?;

        Ok(StagedExecution {
            object_id: ObjectId::new(format!("obj-{}", self.fixture_id))
                .map_err(|error| stage(error.to_string()))?,
            revision: RevisionId::new(format!("rev-{}", self.executions))
                .map_err(|error| stage(error.to_string()))?,
            measurements,
            images: vec![image],
        })
    }
}

// ---------------------------------------------------------------------------
// Protocol helpers (the evaluation reads the protocol from the spec)
// ---------------------------------------------------------------------------

/// Locates the versioned benchmark spec at the workspace root.
fn spec_path() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .join("fixtures")
        .join("benchmark")
        .join("v1")
        .join("fixture_spec.json")
}

/// The numerical check plan for one fixture, built from its declared
/// acceptance thresholds (the promotion evidence).
fn fixture_plan(fixture: &FixtureSpec) -> CheckPlan {
    CheckPlan::try_new(vec![
        CheckSpec::simple(CheckKind::Bounds, true),
        CheckSpec::try_new(
            CheckKind::Dimensions,
            true,
            Some(fixture.acceptance.dimensions_m),
            Some(fixture.acceptance.tolerance_m),
        )
        .expect("valid dimensions spec"),
        CheckSpec::simple(CheckKind::FiniteCoordinates, true),
    ])
    .expect("valid check plan")
}

/// The documented initial discrepancy: a cube whose `size_m` overshoots the
/// fixture's block size by 10% (the known error both arms must handle).
fn initial_action(fixture: &FixtureSpec, block_size_m: f64) -> PlannedAction {
    PlannedAction::try_new(
        ActionId::new(format!("act-{}", fixture.id)).expect("valid action id"),
        OperationName::new("mesh.create_cube").expect("valid operation name"),
        None,
        json!({ "size_m": block_size_m * 1.1 }),
        None,
    )
    .expect("valid action")
}

/// One arm run: the loop record plus the trial's elapsed wall time.
type ArmRun = (FeedbackRecord, u64);

/// Runs one arm of the protocol: the same loop, the same deterministic
/// correction policy and the same cycle budget for both arms; the only
/// difference is the optional live inspector (comparable settings, A3).
fn run_arm(
    run_id: RunId,
    config: &FeedbackConfig,
    plan: &CheckPlan,
    initial: &PlannedAction,
    backend: &mut FixtureBackend,
    inspector: Option<&mut VisualInspector>,
) -> ArmRun {
    let started = Instant::now();
    let record = FeedbackLoop::run(
        run_id,
        config,
        plan,
        initial,
        backend,
        inspector,
        &DimensionPolicy::new("size_m"),
        &CancellationToken::new(),
        &SystemClock::new(),
    )
    .expect("the feedback loop must run");
    (record, started.elapsed().as_millis() as u64)
}

/// Converts one arm run into a [`TrialRecord`], recording every failure
/// reason instead of panicking (the aggregate assertion enforces honesty at
/// the end, after the report is published — R4).
fn to_trial_record(
    fixture: &FixtureSpec,
    arm_id: &str,
    trial: u32,
    run: &ArmRun,
    backend: &FixtureBackend,
    inference_budget: Option<u32>,
) -> TrialRecord {
    let (record, elapsed_ms) = run;
    let completed = matches!(record.outcome, FeedbackOutcome::Completed { .. });
    let corrections = record
        .cycles
        .iter()
        .filter(|cycle| cycle.outcome == CycleOutcome::CorrectionProposed)
        .count() as u32;
    let visual_findings: Vec<String> = record
        .cycles
        .iter()
        .filter_map(|cycle| cycle.inspection.as_ref())
        .flat_map(|inspection| inspection.findings.iter().cloned())
        .collect();
    let measured = backend
        .last
        .as_ref()
        .and_then(MeasuredGeometry::from_measurements);

    let mut failures: Vec<String> = Vec::new();
    if !completed {
        failures.push(format!("loop outcome: {:?}", record.outcome));
    }
    let acceptance = measured.as_ref().map(|geometry| {
        let outcome = evaluate_acceptance(geometry, &fixture.acceptance);
        failures.extend(outcome.failures.clone());
        outcome
    });
    if corrections != 1 {
        failures.push(format!("expected exactly 1 correction, got {corrections}"));
    }
    if record.interventions != 0 {
        failures.push(format!(
            "unexpected human interventions: {}",
            record.interventions
        ));
    }
    match inference_budget {
        Some(max) => {
            if record.inferences_used < 1 || record.inferences_used > max {
                failures.push(format!(
                    "live inferences {} outside the declared budget 1..={max}",
                    record.inferences_used
                ));
            }
        }
        None => {
            if record.inferences_used != 0 {
                failures.push(format!(
                    "baseline arm must not call the endpoint, used {}",
                    record.inferences_used
                ));
            }
        }
    }

    TrialRecord {
        fixture_id: fixture.id.clone(),
        role: fixture.role,
        arm: arm_id.to_owned(),
        trial,
        completed,
        achieved_dimensions_m: measured.as_ref().map(MeasuredGeometry::dimensions_m),
        achieved_bounds_m: measured
            .as_ref()
            .map(|geometry| (geometry.bounds_min_m, geometry.bounds_max_m)),
        visual_findings,
        corrections,
        elapsed_ms: *elapsed_ms,
        interventions: record.interventions,
        passed: failures.is_empty() && acceptance.is_some_and(|outcome| outcome.passed),
        failures,
    }
}

/// Prints one record and (when the evidence dir is set) saves it.
fn save_run_record(
    evidence_dir: Option<&PathBuf>,
    fixture_id: &str,
    arm_id: &str,
    trial: u32,
    record: &FeedbackRecord,
) {
    if let Some(dir) = evidence_dir {
        fs::create_dir_all(dir).expect("evidence dir must be created");
        let name = format!("benchmark_live_record-{fixture_id}-{arm_id}-t{trial}.json");
        let json = serde_json::to_string_pretty(record).expect("record must serialize");
        fs::write(dir.join(name), &json).expect("evidence record json");
    }
}

#[test]
fn live_benchmark_baseline_and_guided_arms() {
    let live = std::env::var("LIBREMODELOR_PROVIDER_LIVE").unwrap_or_default();
    if live != "1" {
        eprintln!(
            "SKIP: the LM-018 live benchmark is inert. Set LIBREMODELOR_PROVIDER_LIVE=1 and \
             configure LIBREMODELOR_PROVIDER_BASE_URL / LIBREMODELOR_PROVIDER_MODEL \
             (optionally LIBREMODELOR_PROVIDER_API_KEY / LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS) \
             to run it against a real multimodal endpoint."
        );
        return;
    }

    // 1. The trial protocol is read from the versioned spec — it was defined
    //    before any evaluation runs (requirement 2, DESIGN.md 16).
    let path = spec_path();
    let spec = load_spec(&path)
        .unwrap_or_else(|error| panic!("benchmark spec {} must load: {error}", path.display()));
    let min_trials = spec.trial_protocol.min_trials_per_fixture;
    let baseline_arm = spec.trial_protocol.baseline.clone();
    let guided_arm = spec.trial_protocol.guided.clone();
    let max_cycles = guided_arm
        .max_cycles
        .expect("spec v1 guided arm declares max_cycles");
    let max_inferences = guided_arm
        .max_inferences
        .expect("spec v1 guided arm declares max_inferences");
    assert!(
        min_trials >= 1,
        "the protocol must declare at least one trial"
    );
    println!(
        "live benchmark: spec '{}' v{} family '{}' | min_trials_per_fixture={min_trials} | \
         baseline='{}' guided='{}' (max_cycles={max_cycles}, max_inferences={max_inferences})",
        spec.spec_id, spec.spec_version, spec.fixture_family, baseline_arm.id, guided_arm.id,
    );

    // 2. Configuration comes entirely from the environment; nothing is
    //    committed to the repository.
    let config = ProviderConfig::from_env().expect("live provider config must be valid");
    let adapter =
        OpenAiCompatibleAdapter::new(config.with_image_input(true).with_structured_output(true))
            .expect("adapter must construct");
    println!(
        "live benchmark: endpoint {} model {}",
        adapter.base_url(),
        adapter.model()
    );

    // 3. Probe: the endpoint must accept image inputs (declared, then
    //    verified) before any observation is attempted.
    let report = adapter.probe().expect("live probe must succeed");
    for outcome in &report.outcomes {
        println!(
            "live benchmark: probe {} = {:?} ({})",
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

    // 4. Run the protocol over the fixture family.
    let dir = std::env::temp_dir().join(format!("lm018-live-benchmark-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir must be created");

    let evidence_dir = match std::env::var("LIBREMODELOR_LIVE_EVIDENCE_DIR") {
        Ok(value) if !value.is_empty() => Some(PathBuf::from(value)),
        _ => None,
    };

    let mut inspector = VisualInspector::new(
        Arc::new(adapter) as Arc<dyn ProviderAdapter>,
        &dir,
        INSPECTION_TASK,
        // Generous budget: reasoning endpoints emit `reasoning_content`
        // before the final content (LM-011 lesson).
        4096,
    )
    .expect("valid inspector");

    let mut trials: Vec<TrialRecord> = Vec::new();
    let mut failures: Vec<FailureRecord> = Vec::new();

    for fixture in &spec.fixtures {
        let block_size_m = fixture
            .dimensions
            .get("block_size_m")
            .and_then(serde_json::Value::as_f64)
            .expect("spec fixtures declare block_size_m");
        assert!(
            block_size_m.is_finite() && block_size_m > 0.0,
            "fixture '{}' block_size_m must be positive and finite",
            fixture.id
        );
        let plan = fixture_plan(fixture);
        let initial = initial_action(fixture, block_size_m);
        let mut backend = FixtureBackend::new(fixture, block_size_m, &dir);

        // Publish this fixture's synthetic renders next to the records (R4).
        if let Some(evidence) = &evidence_dir {
            fs::create_dir_all(evidence).expect("evidence dir must be created");
            for (state, png) in [
                ("oversized", &backend.oversized_png),
                ("correct", &backend.correct_png),
            ] {
                fs::write(
                    evidence.join(format!("benchmark_live_render-{}-{state}.png", fixture.id)),
                    png,
                )
                .expect("evidence render png");
            }
        }

        for trial in 1..=min_trials {
            // Baseline arm: the documented no-provider path — the same loop
            // and deterministic corrections, zero endpoint calls.
            backend.reset();
            let baseline_config = FeedbackConfig::try_new(max_cycles).expect("valid config");
            let baseline = run_arm(
                RunId::new(format!("lm018-{}-{}-t{trial}", fixture.id, baseline_arm.id))
                    .expect("valid run id"),
                &baseline_config,
                &plan,
                &initial,
                &mut backend,
                None::<&mut VisualInspector>,
            );
            let baseline_trial =
                to_trial_record(fixture, &baseline_arm.id, trial, &baseline, &backend, None);
            save_run_record(
                evidence_dir.as_ref(),
                &fixture.id,
                &baseline_arm.id,
                trial,
                &baseline.0,
            );
            if !baseline_trial.passed {
                failures.push(FailureRecord {
                    fixture_id: fixture.id.clone(),
                    stage: format!("live/{}", baseline_arm.id),
                    detail: baseline_trial.failures.join("; "),
                });
            }
            println!(
                "live benchmark: fixture '{}' trial {trial} baseline: passed={} corrections={} \
                 inferences={} interventions={} elapsed_ms={}",
                fixture.id,
                baseline_trial.passed,
                baseline_trial.corrections,
                baseline.0.inferences_used,
                baseline_trial.interventions,
                baseline_trial.elapsed_ms,
            );
            trials.push(baseline_trial);

            // Guided arm: identical settings plus the live VisualInspector;
            // findings are advisory, promotion stays numerical.
            backend.reset();
            let guided_config = FeedbackConfig::try_new(max_cycles)
                .expect("valid config")
                .with_max_inferences(max_inferences);
            let guided = run_arm(
                RunId::new(format!("lm018-{}-{}-t{trial}", fixture.id, guided_arm.id))
                    .expect("valid run id"),
                &guided_config,
                &plan,
                &initial,
                &mut backend,
                Some(&mut inspector),
            );
            let guided_trial = to_trial_record(
                fixture,
                &guided_arm.id,
                trial,
                &guided,
                &backend,
                Some(max_inferences),
            );
            save_run_record(
                evidence_dir.as_ref(),
                &fixture.id,
                &guided_arm.id,
                trial,
                &guided.0,
            );
            if !guided_trial.passed {
                failures.push(FailureRecord {
                    fixture_id: fixture.id.clone(),
                    stage: format!("live/{}", guided_arm.id),
                    detail: guided_trial.failures.join("; "),
                });
            }
            println!(
                "live benchmark: fixture '{}' trial {trial} guided: passed={} corrections={} \
                 inferences={} interventions={} findings={} elapsed_ms={}",
                fixture.id,
                guided_trial.passed,
                guided_trial.corrections,
                guided.0.inferences_used,
                guided_trial.interventions,
                guided_trial.visual_findings.len(),
                guided_trial.elapsed_ms,
            );
            for finding in &guided_trial.visual_findings {
                println!("live benchmark:   finding: {finding}");
            }
            trials.push(guided_trial);
        }
    }

    // 5. Publish failures and limitations alongside the results (R4), then
    //    enforce them: every trial of every arm must pass.
    let limitations = vec![
        LimitationRecord {
            id: "live-tier-uses-staged-geometry".to_owned(),
            detail: "The live tier drives the LM-014 feedback loop over the benchmark fixture \
                     family with a deterministic staged backend standing in for the Blender \
                     build and synthetic renders standing in for the aligned views. \
                     Real-geometry reconstruction is evidenced by the real-Blender tier \
                     (native .blend files + report)."
                .to_owned(),
        },
        LimitationRecord {
            id: "findings-advisory-comparable-trajectory".to_owned(),
            detail: "The live model's findings are advisory (DESIGN.md 10.2): promotion is \
                     decided by the numerical gate alone, so under comparable settings both \
                     arms share the same numerical trajectory and only the guided arm records \
                     live visual findings."
                .to_owned(),
        },
        LimitationRecord {
            id: "no-universal-reconstruction-claim".to_owned(),
            detail: "Scope boundary: No claim of universal reconstruction based on a single \
                     fixture. The evidence covers one stepped-housing fixture family (one \
                     original plus held-out variations) and does not establish universal \
                     reconstruction."
                .to_owned(),
        },
    ];

    let report = BenchmarkReport {
        spec_id: spec.spec_id.clone(),
        spec_version: spec.spec_version.clone(),
        generated_by: "live-evaluation".to_owned(),
        trials: trials.clone(),
        failures: failures.clone(),
        limitations: limitations.clone(),
        summary: BenchmarkReport::summarize(&trials),
    };

    if let Some(evidence) = &evidence_dir {
        fs::create_dir_all(evidence).expect("evidence dir must be created");
        let destination = evidence.join("benchmark_live_report.json");
        fs::write(&destination, report.to_json().expect("report serializes"))
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", destination.display()));
        println!(
            "live benchmark: artifacts saved to {}",
            evidence
                .canonicalize()
                .unwrap_or_else(|_| evidence.clone())
                .display()
        );
    }

    println!(
        "live benchmark summary: {} trials | completed {} | passed {} | completion_rate {:.3} | \
         corrections {} | interventions {}",
        report.summary.total_trials,
        report.summary.completed,
        report.summary.passed,
        report.summary.completion_rate,
        report.summary.total_corrections,
        report.summary.total_interventions,
    );

    assert!(
        failures.is_empty(),
        "live benchmark trials failed: {:?}",
        failures
    );
    assert!(
        trials.iter().all(|trial| trial.passed),
        "every trial of every arm must pass: {:?}",
        trials
            .iter()
            .filter(|trial| !trial.passed)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        trials.len(),
        spec.fixtures.len() * usize::try_from(min_trials).expect("u32 trials fit usize") * 2,
        "min_trials per fixture per arm"
    );

    let _ = fs::remove_dir_all(&dir);
}
