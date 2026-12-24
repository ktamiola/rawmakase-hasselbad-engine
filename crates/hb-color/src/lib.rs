//! Color science for the Hasselblad engine.
//!
//! Everything here is pure math over `f64`: CIE spaces and ΔE2000 (`space`,
//! `de`), 3×3 matrix helpers (`mat3`), DNG-style two-illuminant camera
//! profiles and white-balance solving (`profile`), profile fitting from
//! chart patches (`fit`), the Natural look (`look`) and image metrics
//! (`metrics`).

pub mod de;
pub mod fit;
pub mod look;
pub mod mat3;
pub mod metrics;
pub mod profile;
pub mod space;
