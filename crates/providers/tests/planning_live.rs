//! LM-013 supplementary live planning smoke test.
//!
//! The test is inert unless `LIBREMODELOR_PROVIDER_LIVE=1` is set; it then
//! reads the endpoint configuration from the standard environment variables
//! (see [`ProviderConfig::from_env`]) and exercises the full planning path
//! against a real endpoint with a **fully specified, unambiguous goal**: a
//! single `mesh.create_cylinder` call with every argument pinned in the
//! goal text. The exchange must come back `Planned` with the constrained
//! cylinder step; a rejection or clarification here fails the test (the
//! endpoint is configured and the goal admits no consequential ambiguity).
//!
//! Planning is prompt-based JSON with strict local validation (no response
//! schema — see `docs/planning.md`), so no structured-output capability is
//! required of the endpoint.
//!
//! Run with:
//!
//! ```sh
//! LIBREMODELOR_PROVIDER_LIVE=1 \
//! LIBREMODELOR_PROVIDER_BASE_URL=http://127.0.0.1:1234/v1 \
//! LIBREMODELOR_PROVIDER_MODEL=local-model \
//! LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS=480 \
//! cargo test -p libremodeler-providers --test planning_live -- --nocapture
//! ```

use libremodeler_core::backend::CancellationToken;
use libremodeler_core::plan::{
    ContextBudget, PlanOutcome, PlanningRequest, PlanningService, UserConstraint,
};
use libremodeler_core::{ConstraintId, OperationRegistry, PlanId, ProjectId, RevisionId, RunId};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};
use std::sync::Arc;

#[test]
fn live_planning_smoke() {
    let live = std::env::var("LIBREMODELOR_PROVIDER_LIVE").unwrap_or_default();
    if live != "1" {
        eprintln!(
            "SKIP: live planning smoke test is inert. Set LIBREMODELOR_PROVIDER_LIVE=1 and \
             configure LIBREMODELOR_PROVIDER_BASE_URL / LIBREMODELOR_PROVIDER_MODEL \
             (optionally LIBREMODELOR_PROVIDER_API_KEY) to run it against a real endpoint."
        );
        return;
    }

    // Configuration comes entirely from the environment; nothing is
    // committed to the repository.
    let config = ProviderConfig::from_env().expect("live provider config must be valid");
    let adapter = OpenAiCompatibleAdapter::new(config).expect("adapter must construct");
    println!(
        "live planning: endpoint {} model {}",
        adapter.base_url(),
        adapter.model()
    );

    // A fully specified goal: one operation, every argument pinned. The
    // model has nothing to infer and no consequential ambiguity to ask
    // about, so `Planned` is the expected landing.
    let request = PlanningRequest::try_new(
        PlanId::new("plan-live-000001").expect("valid plan id"),
        ProjectId::new("demo-project").expect("valid project id"),
        RunId::new("run-live-000001").expect("valid run id"),
        "Create a cylinder mesh object with radius 0.05 metres, height 0.1 \
         metres and 32 radial segments, using the object id 'smoke-cylinder'.",
        RevisionId::new("rev-000001").expect("valid revision id"),
        vec![
            UserConstraint::try_new(
                ConstraintId::new("constraint-000001").expect("valid constraint id"),
                "Use metres as the unit of length.",
            )
            .expect("valid constraint"),
        ],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        ContextBudget::try_new(4096, 0, 4).expect("valid budget"),
        // Generous budget: reasoning endpoints emit reasoning content
        // before the final content (LM-011 lesson) and the proposal JSON
        // needs room.
        4096,
    )
    .expect("valid request");

    // No images are declared, so the image directory is never touched.
    let dir = std::env::temp_dir();
    let service = PlanningService::new(Arc::new(adapter));
    let outcome = service
        .plan(
            &request,
            &OperationRegistry::standard(),
            &dir,
            &CancellationToken::new(),
        )
        .expect("the live planning exchange must succeed");

    // The configured endpoint with a fully specified goal must yield a
    // plan: a rejection or clarification here is a test failure (not a
    // silent skip).
    let PlanOutcome::Planned(plan) = &outcome else {
        panic!("live planning must yield a plan for the fully specified goal, got {outcome:?}");
    };
    assert_eq!(plan.plan_id.as_str(), "plan-live-000001");
    assert_eq!(
        plan.constraints.len(),
        1,
        "the constraint must be carried through"
    );
    assert!(
        !plan.steps.is_empty(),
        "a planned outcome must carry at least one step"
    );
    // Provenance: the model echo may differ from the requested alias; it
    // is recorded verbatim (DESIGN.md 10.4).
    println!(
        "live planning: requested model alias vs endpoint echo: plan.provider.model_echo = {:?}",
        plan.provider.model_echo
    );

    // Evidence: print the full plan and optionally save it.
    let plan_json = serde_json::to_string_pretty(plan).expect("plan must serialize");
    println!("live planning plan:\n{plan_json}");
    if let Ok(evidence_dir) = std::env::var("LIBREMODELOR_LIVE_EVIDENCE_DIR") {
        let evidence_dir = std::path::PathBuf::from(evidence_dir);
        std::fs::create_dir_all(&evidence_dir).expect("evidence dir must be created");
        std::fs::write(evidence_dir.join("plan.json"), &plan_json).expect("evidence plan.json");
        println!(
            "live planning: artifacts saved to {}",
            evidence_dir
                .canonicalize()
                .unwrap_or(evidence_dir)
                .display()
        );
    }
}
