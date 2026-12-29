//! LM-012 acceptance criterion A2: opt-in live vision smoke test.
//!
//! The test is inert unless `LIBREMODELOR_PROVIDER_LIVE=1` is set; it then
//! reads the endpoint configuration from the standard environment variables
//! (see [`ProviderConfig::from_env`]) and exercises the full visual
//! observation path against a real multimodal endpoint with a **known
//! reference/render pair**: both images are 64x64 white fields containing
//! exactly one red 24x24 block — top-left in the reference, bottom-right in
//! the render. The fixture PNGs are generated deterministically in-test by
//! a minimal stored-deflate PNG encoder (no new dependencies; DESIGN.md
//! 10.4 original/authorized fixtures with recorded reproduction commands —
//! the reproduction command *is* running this test).
//!
//! The observation must come back `Observed` with non-empty observations
//! referencing the supplied image ids; an inconclusive outcome fails the
//! test (the endpoint is configured and known multimodal). The full report
//! JSON is printed and, when `LIBREMODELOR_LIVE_EVIDENCE_DIR` is set, the
//! two fixture PNGs and the report are saved there for evidence capture.
//!
//! Run with:
//!
//! ```sh
//! LIBREMODELOR_PROVIDER_LIVE=1 \
//! LIBREMODELOR_PROVIDER_BASE_URL=http://127.0.0.1:1234/v1 \
//! LIBREMODELOR_PROVIDER_MODEL=local-model \
//! LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS=480 \
//! cargo test -p libremodeler-providers --test vision_live -- --nocapture
//! ```

use libremodeler_core::ImageId;
use libremodeler_core::backend::{CancellationToken, RenderView};
use libremodeler_core::provider::{CapabilityState, ProviderAdapter, ProviderCapabilityId};
use libremodeler_core::vision::{
    ObservationImage, ObservationImageRole, ObservationOutcome, ObservationRequest,
    VisualObservationService,
};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Minimal deterministic PNG encoder (RGB8, stored deflate)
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

fn spec(id: &str, role: ObservationImageRole, file_name: &str, png: &[u8]) -> ObservationImage {
    ObservationImage::try_new(
        ImageId::new(id).expect("valid image id"),
        role,
        Some(RenderView::Front),
        file_name,
        sha256_hex(png),
        "image/png",
        Some(SIZE),
        Some(SIZE),
    )
    .expect("valid image spec")
}

#[test]
fn live_vision_observation_smoke() {
    let live = std::env::var("LIBREMODELOR_PROVIDER_LIVE").unwrap_or_default();
    if live != "1" {
        eprintln!(
            "SKIP: live vision smoke test is inert. Set LIBREMODELOR_PROVIDER_LIVE=1 and \
             configure LIBREMODELOR_PROVIDER_BASE_URL / LIBREMODELOR_PROVIDER_MODEL \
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
        "live vision: endpoint {} model {}",
        adapter.base_url(),
        adapter.model()
    );

    // 1. Probe: the endpoint must accept image inputs (declared, then
    //    verified by the probe) before any observation is attempted.
    let report = adapter.probe().expect("live probe must succeed");
    for outcome in &report.outcomes {
        println!(
            "live vision: probe {} = {:?} ({})",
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

    // 2. Deterministic known reference/render pair: red block top-left in
    //    the reference, bottom-right in the render (see module docs).
    let reference_png = encode_png(SIZE, SIZE, &canvas_with_block(8, 8));
    let render_png = encode_png(SIZE, SIZE, &canvas_with_block(32, 32));
    println!(
        "live vision: fixtures reference.png ({} bytes, sha256 {}) / render.png ({} bytes, sha256 {})",
        reference_png.len(),
        sha256_hex(&reference_png),
        render_png.len(),
        sha256_hex(&render_png)
    );

    let dir = std::env::temp_dir().join(format!("lm012-live-vision-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir must be created");
    fs::write(dir.join("reference.png"), &reference_png).expect("reference fixture");
    fs::write(dir.join("render.png"), &render_png).expect("render fixture");

    let request = ObservationRequest::try_new(
        vec![
            spec(
                "ref-plate",
                ObservationImageRole::Reference,
                "reference.png",
                &reference_png,
            ),
            spec(
                "render-plate",
                ObservationImageRole::Render,
                "render.png",
                &render_png,
            ),
        ],
        vec![
            ObservationImageRole::Reference,
            ObservationImageRole::Render,
        ],
        "You are given two images of the same scene: a reference image and a \
         render. Each image contains exactly one red square block on a white \
         background. Compare them: state where the red block is located in \
         each image and whether its position differs between the reference \
         and the render.",
        // Generous budget: reasoning endpoints emit `reasoning_content`
        // before the final content (LM-011 lesson) and the observation
        // JSON needs room.
        4096,
    )
    .expect("valid request");

    let service = VisualObservationService::new(Arc::new(adapter));
    let outcome = service
        .observe(&request, &dir, &CancellationToken::new())
        .expect("the live observation exchange must succeed");

    // 3. The known pair must yield grounded observations: the endpoint is
    //    configured and verified multimodal, so an inconclusive outcome
    //    here is a test failure (not a silent skip).
    let ObservationOutcome::Observed(observation_report) = &outcome else {
        panic!("live vision observation must be Observed for the known pair, got {outcome:?}");
    };
    assert!(
        !observation_report.observations.is_empty(),
        "the known reference/render pair must produce at least one observation; report: {observation_report:?}"
    );
    let supplied = ["ref-plate", "render-plate"];
    for observation in &observation_report.observations {
        assert!(
            supplied.contains(&observation.image_id.as_str()),
            "observation references unsupplied image '{}'",
            observation.image_id
        );
    }
    assert_eq!(observation_report.provider.finish_reason, "stop");

    // 4. Evidence: print the full report and optionally save artifacts.
    let report_json =
        serde_json::to_string_pretty(observation_report).expect("report must serialize");
    println!("live vision report:\n{report_json}");
    if let Ok(evidence_dir) = std::env::var("LIBREMODELOR_LIVE_EVIDENCE_DIR") {
        let evidence_dir = PathBuf::from(evidence_dir);
        fs::create_dir_all(&evidence_dir).expect("evidence dir must be created");
        fs::write(evidence_dir.join("reference.png"), &reference_png)
            .expect("evidence reference.png");
        fs::write(evidence_dir.join("render.png"), &render_png).expect("evidence render.png");
        fs::write(evidence_dir.join("report.json"), &report_json).expect("evidence report.json");
        println!(
            "live vision: artifacts saved to {}",
            evidence_dir
                .canonicalize()
                .unwrap_or(evidence_dir)
                .display()
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
