//! Namespaced extension definitions (LM-004; DESIGN.md 8.1).
//!
//! Backend-specific operations are described as plain [`OperationDefinition`]
//! **data** that lives outside `libremodeler-core`: the core registry stores
//! and validates them, and adapters execute them, without core importing any
//! adapter code. This module demonstrates the mechanism with a namespaced
//! operation in the `mock.` namespace.
//!
//! A real adapter crate would ship its own extension definitions the same
//! way (e.g. `engine_name.operation`); nothing about the mechanism is
//! mock-specific.

use libremodeler_core::operations::OperationName;
use libremodeler_core::registry::{
    FieldKind, FieldSpec, InputSchema, OperationDefinition, OperationEffect,
};

/// Namespace prefix for operations defined by this crate's mock adapter.
pub const MOCK_NAMESPACE: &str = "mock";

/// Definition data for the `mock.widget_probe` extension operation.
///
/// The operation reads the state of a mock widget: it takes one required
/// string field `widget` and is a read-only, idempotent probe. The mock
/// adapter ships the matching execution handler; any other backend can
/// register this same definition as data without core changes.
///
/// # Panics
///
/// Panics if the static definition is invalid; it is fixed and covered by
/// tests, so this cannot happen.
#[must_use]
pub fn widget_probe_definition() -> OperationDefinition {
    OperationDefinition::try_new(
        OperationName::new("mock.widget_probe").expect("static operation name"),
        1,
        "Reports the state of a mock widget (namespaced extension demo).",
        InputSchema::try_new(vec![
            FieldSpec::try_new(
                "widget",
                FieldKind::String,
                true,
                "Widget identifier to probe.",
            )
            .expect("static field"),
        ])
        .expect("static input schema"),
        vec![OperationEffect::Read],
        true,
    )
    .expect("widget probe definition is valid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use libremodeler_core::registry::OperationRegistry;

    #[test]
    fn extension_definition_is_valid_data() {
        let definition = widget_probe_definition();
        definition.validate().unwrap();
        assert_eq!(definition.name.as_str(), "mock.widget_probe");
        assert_eq!(definition.version, 1);
        assert_eq!(definition.effects, vec![OperationEffect::Read]);
        assert!(definition.idempotent);
    }

    #[test]
    fn extension_registers_without_core_changes() {
        // The registry accepts the extension as plain data; a fresh core
        // registry knows nothing about it until an adapter registers it.
        let mut registry = OperationRegistry::new();
        assert!(
            registry
                .resolve(&OperationName::new("mock.widget_probe").unwrap(), None)
                .is_err()
        );
        registry.register(widget_probe_definition()).unwrap();
        let definition = registry
            .resolve(&OperationName::new("mock.widget_probe").unwrap(), None)
            .unwrap();
        assert_eq!(definition.version, 1);
    }
}
