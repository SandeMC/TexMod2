//! TexMod2 cross-platform core.
//!
//! This crate contains everything that must build and test on any OS with no
//! Win32/Direct3D dependency: the TPF package container, the `.def`/`.log`
//! definition format, the texture hash, DDS/texture helpers, and the IPC
//! protocol types shared with the graphics backends.

pub mod address_cache;
pub mod chaos;
pub mod convert;
pub mod def;
pub mod error;
pub mod hash;
pub mod identity;
pub mod package;
pub mod portable;
pub mod project;
pub mod protocol;
pub mod texture;
pub mod tpf;
pub mod transport;
pub mod zip;
pub mod zipcrypto;

pub use error::{Error, Result};
