//! Units and coordinate conventions (LM-002; DESIGN.md 5, 7).
//!
//! LibreModeler's canonical conventions:
//! - All lengths are in **meters** (SI base unit).
//! - Coordinates are **right-handed** and **Z-up**.
//! - Angles are handled in radians internally; degree helpers convert at
//!   interface boundaries.
//!
//! Every numeric constructor and conversion validates that values are finite;
//! non-finite inputs are rejected with [`ContractError::NonFiniteNumber`].

use crate::error::ContractError;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Millimeters per meter.
pub const MILLIMETERS_PER_METER: f64 = 1000.0;

/// An axis of the coordinate system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// X axis.
    X,
    /// Y axis.
    Y,
    /// Z axis.
    Z,
}

/// Handedness of a coordinate system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Handedness {
    /// Right-handed coordinate system.
    Right,
    /// Left-handed coordinate system.
    Left,
}

/// LibreModeler's canonical up axis: Z-up.
pub const COORDINATE_UP_AXIS: Axis = Axis::Z;

/// LibreModeler's canonical handedness: right-handed.
pub const COORDINATE_HANDINESS: Handedness = Handedness::Right;

fn check_finite(field: &str, value: f64) -> Result<(), ContractError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(ContractError::non_finite(field))
    }
}

/// Validates that a numeric value is finite.
///
/// # Errors
///
/// Returns [`ContractError::NonFiniteNumber`] when `value` is NaN or infinite.
pub fn validate_finite(field: &str, value: f64) -> Result<(), ContractError> {
    check_finite(field, value)
}

/// Converts millimeters to meters.
///
/// # Errors
///
/// Returns [`ContractError::NonFiniteNumber`] when `millimeters` is not finite.
pub fn millimeters_to_meters(millimeters: f64) -> Result<f64, ContractError> {
    check_finite("millimeters", millimeters)?;
    Ok(millimeters / MILLIMETERS_PER_METER)
}

/// Converts meters to millimeters.
///
/// # Errors
///
/// Returns [`ContractError::NonFiniteNumber`] when `meters` is not finite.
pub fn meters_to_millimeters(meters: f64) -> Result<f64, ContractError> {
    check_finite("meters", meters)?;
    Ok(meters * MILLIMETERS_PER_METER)
}

/// Converts degrees to radians.
///
/// # Errors
///
/// Returns [`ContractError::NonFiniteNumber`] when `degrees` is not finite.
pub fn degrees_to_radians(degrees: f64) -> Result<f64, ContractError> {
    check_finite("degrees", degrees)?;
    Ok(degrees * PI / 180.0)
}

/// Converts radians to degrees.
///
/// # Errors
///
/// Returns [`ContractError::NonFiniteNumber`] when `radians` is not finite.
pub fn radians_to_degrees(radians: f64) -> Result<f64, ContractError> {
    check_finite("radians", radians)?;
    Ok(radians * 180.0 / PI)
}

/// A three-component quantity in the canonical right-handed Z-up frame.
///
/// Used for directions, offsets and positions; all components are in meters.
/// The point/vector distinction is not enforced at the type level.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vector3 {
    /// X component (meters).
    pub x: f64,
    /// Y component (meters).
    pub y: f64,
    /// Z component (meters).
    pub z: f64,
}

impl Vector3 {
    /// The zero vector.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    /// Unit vector along X.
    pub const X: Self = Self {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };

    /// Unit vector along Y.
    pub const Y: Self = Self {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    };

    /// Unit vector along Z (the canonical up direction).
    pub const Z: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };

    /// Creates a vector, rejecting non-finite components.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::NonFiniteNumber`] for NaN or infinite inputs.
    pub fn try_new(x: f64, y: f64, z: f64) -> Result<Self, ContractError> {
        check_finite("x", x)?;
        check_finite("y", y)?;
        check_finite("z", z)?;
        Ok(Self { x, y, z })
    }

    /// Re-validates that all components are finite.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::NonFiniteNumber`] for NaN or infinite fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_finite("x", self.x)?;
        check_finite("y", self.y)?;
        check_finite("z", self.z)?;
        Ok(())
    }

    /// Dot product. Inputs must be finite.
    #[must_use]
    pub fn dot(&self, other: &Self) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    /// Cross product (right-handed rule). Inputs must be finite.
    #[must_use]
    pub fn cross(&self, other: &Self) -> Self {
        Self {
            x: self.y * other.z - self.z * other.y,
            y: self.z * other.x - self.x * other.z,
            z: self.x * other.y - self.y * other.x,
        }
    }

    /// Euclidean length. Inputs must be finite; may overflow for extreme
    /// magnitudes.
    #[must_use]
    pub fn length(&self) -> f64 {
        self.dot(self).sqrt()
    }

    /// Converts from the canonical right-handed Z-up frame to a right-handed
    /// Y-up frame: `(x, y, z) -> (x, z, -y)`.
    ///
    /// This is a rotation, so lengths and handedness are preserved. The
    /// inverse is [`Vector3::y_up_to_z_up`].
    #[must_use]
    pub fn z_up_to_y_up(self) -> Self {
        Self {
            x: self.x,
            y: self.z,
            z: -self.y,
        }
    }

    /// Converts from a right-handed Y-up frame to the canonical right-handed
    /// Z-up frame: `(x, y, z) -> (x, -z, y)`. Inverse of
    /// [`Vector3::z_up_to_y_up`].
    #[must_use]
    pub fn y_up_to_z_up(self) -> Self {
        Self {
            x: self.x,
            y: -self.z,
            z: self.y,
        }
    }
}

/// A rigid transform plus uniform scale in the canonical frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    /// Translation in meters.
    pub translation: Vector3,
    /// Rotation in radians about X, then Y, then Z (right-handed).
    pub rotation_radians: [f64; 3],
    /// Uniform scale factor; must be positive.
    pub scale: f64,
}

impl Transform {
    /// The identity transform.
    pub const IDENTITY: Self = Self {
        translation: Vector3::ZERO,
        rotation_radians: [0.0; 3],
        scale: 1.0,
    };

    fn check(
        translation: &Vector3,
        rotation_radians: &[f64; 3],
        scale: f64,
    ) -> Result<(), ContractError> {
        for (name, value) in [
            ("translation.x", translation.x),
            ("translation.y", translation.y),
            ("translation.z", translation.z),
        ] {
            check_finite(name, value)?;
        }
        for (index, value) in rotation_radians.iter().enumerate() {
            check_finite(&format!("rotation_radians[{index}]"), *value)?;
        }
        check_finite("scale", scale)?;
        if scale <= 0.0 {
            return Err(ContractError::invalid_field("scale", "must be positive"));
        }
        Ok(())
    }

    /// Creates a transform, rejecting non-finite components and non-positive
    /// scale.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::NonFiniteNumber`] or
    /// [`ContractError::InvalidField`] for invalid inputs.
    pub fn try_new(
        translation: Vector3,
        rotation_radians: [f64; 3],
        scale: f64,
    ) -> Result<Self, ContractError> {
        Self::check(&translation, &rotation_radians, scale)?;
        Ok(Self {
            translation,
            rotation_radians,
            scale,
        })
    }

    /// Re-validates the transform.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::NonFiniteNumber`] or
    /// [`ContractError::InvalidField`] for invalid fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        Self::check(&self.translation, &self.rotation_radians, self.scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ContractError, ErrorCategory};

    #[test]
    fn canonical_conventions_are_z_up_right_handed() {
        assert_eq!(COORDINATE_UP_AXIS, Axis::Z);
        assert_eq!(COORDINATE_HANDINESS, Handedness::Right);
        // The canonical basis is right-handed: ex × ey = ez.
        assert_eq!(Vector3::X.cross(&Vector3::Y), Vector3::Z);
    }

    #[test]
    fn length_conversions_round_trip() {
        assert_eq!(millimeters_to_meters(1000.0).unwrap(), 1.0);
        assert_eq!(meters_to_millimeters(1.0).unwrap(), 1000.0);
        assert_eq!(millimeters_to_meters(2.5).unwrap(), 0.0025);

        let original = 0.123_456;
        let round_trip = meters_to_millimeters(millimeters_to_meters(original).unwrap()).unwrap();
        assert!((round_trip - original).abs() < 1e-9);
    }

    #[test]
    fn angle_conversions_round_trip() {
        assert!((degrees_to_radians(180.0).unwrap() - PI).abs() < 1e-12);
        assert!((radians_to_degrees(PI).unwrap() - 180.0).abs() < 1e-12);

        let degrees = 37.5;
        let round_trip = radians_to_degrees(degrees_to_radians(degrees).unwrap()).unwrap();
        assert!((round_trip - degrees).abs() < 1e-12);
    }

    #[test]
    fn non_finite_values_are_rejected_with_structured_errors() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = Vector3::try_new(0.0, bad, 0.0).unwrap_err();
            assert_eq!(err.category(), ErrorCategory::InvalidInput);
            assert!(
                matches!(err, ContractError::NonFiniteNumber { ref field } if field == "y"),
                "unexpected error: {err:?}"
            );

            assert!(matches!(
                millimeters_to_meters(bad),
                Err(ContractError::NonFiniteNumber { .. })
            ));
            assert!(matches!(
                meters_to_millimeters(bad),
                Err(ContractError::NonFiniteNumber { .. })
            ));
            assert!(matches!(
                degrees_to_radians(bad),
                Err(ContractError::NonFiniteNumber { .. })
            ));
            assert!(matches!(
                radians_to_degrees(bad),
                Err(ContractError::NonFiniteNumber { .. })
            ));

            let vector = Vector3 {
                x: bad,
                y: 0.0,
                z: 0.0,
            };
            assert!(matches!(
                vector.validate(),
                Err(ContractError::NonFiniteNumber { .. })
            ));

            let err = Transform::try_new(Vector3::ZERO, [0.0; 3], bad).unwrap_err();
            assert!(
                matches!(err, ContractError::NonFiniteNumber { ref field } if field == "scale"),
                "unexpected error: {err:?}"
            );
        }
    }

    #[test]
    fn transform_rejects_non_positive_scale() {
        let err = Transform::try_new(Vector3::ZERO, [0.0; 3], 0.0).unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "scale"),
            "unexpected error: {err:?}"
        );
        assert!(Transform::try_new(Vector3::ZERO, [0.0; 3], -1.0).is_err());
        assert!(Transform::try_new(Vector3::ZERO, [0.0; 3], 1.0).is_ok());
    }

    #[test]
    fn axis_conversion_is_exact_and_invertible() {
        let vector = Vector3::try_new(1.0, 2.0, 3.0).unwrap();
        assert_eq!(
            vector.z_up_to_y_up(),
            Vector3::try_new(1.0, 3.0, -2.0).unwrap()
        );
        assert_eq!(
            vector.y_up_to_z_up(),
            Vector3::try_new(1.0, -3.0, 2.0).unwrap()
        );
        assert_eq!(vector.z_up_to_y_up().y_up_to_z_up(), vector);
        assert_eq!(vector.y_up_to_z_up().z_up_to_y_up(), vector);
    }

    #[test]
    fn axis_conversion_preserves_length_and_handedness() {
        let vector = Vector3::try_new(1.0, -2.5, 4.0).unwrap();
        assert!((vector.length() - vector.z_up_to_y_up().length()).abs() < 1e-12);

        // Right-handedness is preserved: in the converted frame ex' × ey' = ez'.
        let ex = Vector3::X.z_up_to_y_up();
        let ey = Vector3::Y.z_up_to_y_up();
        let ez = Vector3::Z.z_up_to_y_up();
        assert_eq!(ex.cross(&ey), ez);
    }

    #[test]
    fn json_cannot_express_non_finite_numbers() {
        // serde_json rejects overflow and NaN literals at parse time, so
        // non-finite values never reach deserialized contracts from JSON.
        assert!(serde_json::from_str::<Vector3>(r#"{"x":1e400,"y":0,"z":0}"#).is_err());
        assert!(serde_json::from_str::<Vector3>(r#"{"x":NaN,"y":0,"z":0}"#).is_err());
    }
}
