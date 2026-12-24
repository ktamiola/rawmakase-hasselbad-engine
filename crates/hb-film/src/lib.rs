//! Film profiles for the Hasselblad engine.
//!
//! The films ship as RAWmakase looks: `.cube` files the app imports as
//! creative looks (an RGB table applied after the tone controls), plus XMP
//! presets that choose a look and set the matching grain. The color films
//! come from spektrafilm's spectral simulation (run separately, GPL; its
//! profiles and the LUTs baked from them are CC BY-SA 4.0); the black and
//! white films are modelled here from manufacturer datasheets.
//!
//! The one piece of color science of our own: a look's table receives the
//! photo *after* the base profile's tone curve (the DNG default, ACR3), so
//! a film curve baked naively would add contrast twice. Every cube here
//! therefore starts with the exact inverse of that rendering
//! ([`tone::display_to_scene`]) and applies the film to the recovered
//! scene-linear values.
#![forbid(unsafe_code)]

mod acr3_data;

pub mod acr3;
pub mod bake;
pub mod bw;
pub mod cube;
pub mod films;
pub mod grain;
pub mod manifest;
pub mod preset;
pub mod probe;
pub mod tone;
