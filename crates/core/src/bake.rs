//! Bake capability boundary (LM-020; DESIGN.md 9.1).
//!
//! DESIGN.md 9.1: "Procedural shaders may require baking for export.
//! Record bake settings and assess the result against the requested
//! target." Baking converts backend-native (procedural) shader content
//! into image textures so it can travel in a portable project.
//!
//! LM-020 **defines the capability boundary and reports unsupported
//! conversions**; the bake executor itself is deferred by the assignment
//! scope boundary ("advanced baking may be scheduled separately if not
//! required for the initial method"). What this module fixes:
//!
//! - [`BakeSourceKind`] — the kinds of material content a bake would
//!   convert: a portable [`crate::material::MaterialIntent`] (constants
//!   plus image references) or a backend-native shader graph (e.g.
//!   Blender procedural nodes).
//! - [`assess_bake_support`] — the assessment: portable intent content
//!   realizes directly and needs no bake ([`BakeAssessment::NotRequired`]);
//!   native procedural content *requires* a bake step this pipeline
//!   version does not offer, and the conversion is **reported
//!   unsupported** with a reason ([`BakeAssessment::Unsupported`]) — a
//!   typed gap downstream consumers (LM-021 export, workflows) record
//!   instead of dropping or guessing (DESIGN.md 7.4).

use serde::{Deserialize, Serialize};

/// The kind of material content a bake would convert
/// (LM-020; DESIGN.md 9.1 "procedural shaders may require baking").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BakeSourceKind {
    /// A portable [`crate::material::MaterialIntent`]: constants plus
    /// image references. Realizes directly on any backend — no bake
    /// step required.
    PortableIntent,
    /// A backend-native shader graph (e.g. Blender procedural nodes)
    /// that is not portable by itself. Converting it to a portable
    /// project requires baking it to image textures first.
    NativeShaderGraph,
}

impl BakeSourceKind {
    /// The wire token used in reports and persisted documents.
    #[must_use]
    pub fn wire(&self) -> &'static str {
        match self {
            Self::PortableIntent => "portable_intent",
            Self::NativeShaderGraph => "native_shader_graph",
        }
    }
}

/// The bake-capability assessment for one kind of material content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "assessment", rename_all = "snake_case")]
pub enum BakeAssessment {
    /// No bake step is required: the content realizes directly.
    NotRequired {
        /// Why no bake is needed.
        reason: String,
    },
    /// A bake would be required, but this pipeline version does not
    /// offer baking: the conversion is reported unsupported (a typed
    /// gap for downstream consumers to record), never executed, dropped
    /// silently or approximated.
    Unsupported {
        /// Why the conversion is unsupported.
        reason: String,
    },
}

impl BakeAssessment {
    /// Whether the content can travel in a portable project without a
    /// bake step this pipeline lacks.
    #[must_use]
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::NotRequired { .. })
    }
}

/// Assesses the bake capability for one kind of material content
/// (LM-020; DESIGN.md 9.1).
///
/// This is the capability boundary, not an executor:
///
/// - [`BakeSourceKind::PortableIntent`] — a [`crate::material::MaterialIntent`]
///   is image-based by construction (LM-019 supported set: constants +
///   base-color/roughness/normal image references); it realizes directly
///   on a backend and needs no bake → [`BakeAssessment::NotRequired`].
/// - [`BakeSourceKind::NativeShaderGraph`] — procedural/native shader
///   content is not portable; exporting it requires baking to image
///   textures, which this pipeline version does not implement (the
///   bake executor is deferred by the LM-020 scope boundary and the
///   LM-019 advanced-shader-graph deferral) →
///   [`BakeAssessment::Unsupported`] naming the gap, so consumers
///   record the unsupported conversion instead of losing it silently
///   (DESIGN.md 7.4).
#[must_use]
pub fn assess_bake_support(source: BakeSourceKind) -> BakeAssessment {
    match source {
        BakeSourceKind::PortableIntent => BakeAssessment::NotRequired {
            reason: "a portable material intent realizes directly as image \
                     textures; no bake step is required"
                .to_owned(),
        },
        BakeSourceKind::NativeShaderGraph => BakeAssessment::Unsupported {
            reason: "converting a native procedural shader graph to a \
                     portable project requires baking to image textures, \
                     which this pipeline version does not implement; the \
                     conversion is recorded as an unsupported gap, not \
                     dropped or approximated"
                .to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_intent_needs_no_bake() {
        let assessment = assess_bake_support(BakeSourceKind::PortableIntent);
        assert!(assessment.is_supported());
        match assessment {
            BakeAssessment::NotRequired { reason } => {
                assert!(reason.contains("no bake step is required"), "{reason}");
            }
            other => panic!("expected NotRequired, got {other:?}"),
        }
    }

    #[test]
    fn native_shader_graph_conversion_is_reported_unsupported() {
        let assessment = assess_bake_support(BakeSourceKind::NativeShaderGraph);
        assert!(!assessment.is_supported());
        match assessment {
            BakeAssessment::Unsupported { reason } => {
                assert!(reason.contains("requires baking"), "{reason}");
                assert!(reason.contains("unsupported gap"), "{reason}");
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn wire_tokens_and_serialization_are_stable() {
        assert_eq!(BakeSourceKind::PortableIntent.wire(), "portable_intent");
        assert_eq!(
            BakeSourceKind::NativeShaderGraph.wire(),
            "native_shader_graph"
        );
        let json = serde_json::to_string(&BakeSourceKind::NativeShaderGraph).unwrap();
        assert_eq!(json, "\"native_shader_graph\"");
        let assessment = assess_bake_support(BakeSourceKind::NativeShaderGraph);
        let json = serde_json::to_value(&assessment).unwrap();
        assert_eq!(json["assessment"], "unsupported");
        assert!(json["reason"].as_str().is_some());
        // Round trip.
        let back: BakeAssessment = serde_json::from_value(json).unwrap();
        assert_eq!(back, assessment);
    }
}
