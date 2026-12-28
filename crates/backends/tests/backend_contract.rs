//! Runs the shared backend contract suite ([`run_backend_contract_suite`])
//! against the mock adapter (LM-004 acceptance criterion A001).
//!
//! The suite is backend-agnostic; wiring it here proves the mock satisfies
//! the same contract any real adapter must.

use libremodeler_backends::{MockAdapter, contract_tests::run_backend_contract_suite};
use libremodeler_core::backend::BackendAdapter;

/// Factory that builds fresh mock adapters, optionally withholding
/// capabilities listed in the argument.
fn make_mock(removed: &[&str]) -> Box<dyn BackendAdapter> {
    let mut adapter = MockAdapter::new();
    for operation in removed {
        adapter = adapter.without_operation(operation);
    }
    Box::new(adapter)
}

#[test]
fn mock_adapter_passes_the_shared_contract_suite() {
    run_backend_contract_suite(&make_mock);
}
