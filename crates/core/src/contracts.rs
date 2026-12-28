//! Contract versioning (DESIGN.md 11.1; LM-002).
//!
//! Compatibility rules are documented in `docs/contract-compatibility.md`.

use crate::error::ContractError;

/// Current version shared by every persisted and external contract defined in
/// this crate. Documents carrying a `schema_version` or `contract_version`
/// field must use this value; anything else is rejected with a structured
/// `UnsupportedVersion` error.
pub const CONTRACT_VERSION: u32 = 1;

/// Returns `Ok(())` when `found` is a supported contract version for the
/// named contract.
///
/// # Errors
///
/// Returns [`ContractError::UnsupportedVersion`] when `found` differs from
/// [`CONTRACT_VERSION`].
pub fn check_contract_version(contract: &str, found: u32) -> Result<(), ContractError> {
    if found == CONTRACT_VERSION {
        Ok(())
    } else {
        Err(ContractError::unsupported_version(
            contract,
            found,
            CONTRACT_VERSION,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCategory;

    #[test]
    fn current_version_is_accepted() {
        assert!(check_contract_version("test contract", CONTRACT_VERSION).is_ok());
    }

    #[test]
    fn other_versions_are_rejected() {
        for found in [0, 2, 42, u32::MAX] {
            let err = check_contract_version("test contract", found).unwrap_err();
            assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
            match err {
                ContractError::UnsupportedVersion {
                    found: f,
                    supported,
                    ..
                } => {
                    assert_eq!(f, found);
                    assert_eq!(supported, CONTRACT_VERSION);
                }
                other => panic!("unexpected variant: {other:?}"),
            }
        }
    }
}
