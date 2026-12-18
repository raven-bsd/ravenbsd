// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Authentication of module bytes against a boot-authenticated keyring and allowlist.

use alloc::vec::Vec;
use core::{ops::RangeInclusive, str};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"RVNMOD1\0";
const PACKAGE_MAGIC: &[u8; 8] = b"RVNPKG1\0";
const HEADER_BYTES: usize = 84;
const MAX_NAME: usize = 64;
const MAX_DEPENDENCIES: u16 = 32;

/// A public key from the trusted boot configuration.
#[derive(Clone, Copy, Debug)]
pub struct TrustedKey {
    /// Signed identifier used to select the key.
    pub id: u32,
    /// Strict Ed25519 verification key.
    pub public: [u8; 32],
    /// Revocation overrides every allowlist entry for this key.
    pub revoked: bool,
}

/// One allowed combination of module identity, signing key, ABI and image digest.
pub struct AllowedModule<'a> {
    /// Exact module name.
    pub name: &'a str,
    /// Required signing key.
    pub key: u32,
    /// Inclusive ABI versions admitted for this image.
    pub abi: RangeInclusive<u32>,
    /// SHA-256 digest of the ELF object.
    pub image_sha256: [u8; 32],
}

/// Policy supplied by the kernel from trusted boot data, not from the module package.
pub struct ModuleTrust<'a> {
    /// Public keys and revocations.
    pub keys: &'a [TrustedKey],
    /// Exact approved images.
    pub allowed: &'a [AllowedModule<'a>],
    /// The kernel ABI version understood by this loader.
    pub abi: u32,
    /// Identity of the kernel build for which the module was signed.
    pub build: [u8; 32],
}

/// Metadata used by the offline signer to bind an image to its intended kernel.
pub struct ModuleMetadata<'a> {
    /// Exact module name.
    pub name: &'a str,
    /// Canonically ordered list of other modules required by this image.
    pub dependencies: &'a [&'a str],
    /// Required Raven module ABI version.
    pub abi: u32,
    /// Identifier of the signing key.
    pub key: u32,
    /// Target kernel build identity.
    pub build: [u8; 32],
}

/// A rejected module's admission error, with no confidential data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrustError {
    /// Missing or invalid package framing.
    Package,
    /// Incorrect manifest encoding or name.
    Manifest,
    /// No signature was supplied.
    Unsigned,
    /// The key does not appear in trusted boot data.
    KeyUnknown,
    /// The selected key has been revoked.
    KeyRevoked,
    /// Trusted boot data contains a duplicate or invalid public key.
    Keyring,
    /// The Ed25519 signature was malformed or did not verify.
    Signature,
    /// The manifest's ABI version does not match the running kernel.
    Abi,
    /// The manifest targets a different kernel build.
    Build,
    /// No allowlist entry binds this image to its name, ABI and signing key.
    NotAllowed,
    /// The supplied image does not match the authenticated digest.
    ImageHash,
    /// Insufficient memory to construct the manifest.
    NoMemory,
}

/// Bundle manifest bytes, a signature and the ELF object for staging in the boot archive.
pub fn pack_signed_module(
    signed: &[u8],
    signature: &[u8; 64],
    image: &[u8],
) -> Result<Vec<u8>, TrustError> {
    Manifest::parse(signed)?;
    if image.is_empty() {
        return Err(TrustError::Package);
    }
    let len = (12 + signed.len() + signature.len())
        .checked_add(image.len())
        .ok_or(TrustError::NoMemory)?;
    let mut package = Vec::new();
    package
        .try_reserve_exact(len)
        .map_err(|_| TrustError::NoMemory)?;
    package.extend_from_slice(PACKAGE_MAGIC);
    package.extend_from_slice(&(signed.len() as u32).to_le_bytes());
    package.extend_from_slice(signed);
    package.extend_from_slice(signature);
    package.extend_from_slice(image);
    Ok(package)
}

impl ModuleMetadata<'_> {
    /// Encode the canonical manifest bytes to sign, including the image's SHA-256 digest.
    pub fn encode(&self, image: &[u8]) -> Result<Vec<u8>, TrustError> {
        let count = u16::try_from(self.dependencies.len()).map_err(|_| TrustError::Manifest)?;
        if count > MAX_DEPENDENCIES
            || self.name.len() > MAX_NAME
            || self.dependencies.iter().any(|name| name.len() > MAX_NAME)
        {
            return Err(TrustError::Manifest);
        }
        let dependencies = self
            .dependencies
            .iter()
            .map(|name| 1 + name.len())
            .sum::<usize>();
        let size = HEADER_BYTES + self.name.len() + dependencies;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| TrustError::NoMemory)?;
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&self.abi.to_le_bytes());
        bytes.extend_from_slice(&self.key.to_le_bytes());
        bytes.extend_from_slice(&(self.name.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes.extend_from_slice(&self.build);
        bytes.extend_from_slice(&Sha256::digest(image));
        bytes.extend_from_slice(self.name.as_bytes());
        for dependency in self.dependencies {
            bytes.push(dependency.len() as u8);
            bytes.extend_from_slice(dependency.as_bytes());
        }
        Manifest::parse(&bytes)?;
        Ok(bytes)
    }
}

/// An ELF image and metadata that passed signature, allowlist and hash checks.
pub struct VerifiedModule<'a> {
    image: &'a [u8],
    name: &'a str,
    dependencies: &'a [u8],
}

impl<'a> VerifiedModule<'a> {
    /// The authenticated object bytes. ELF and relocation checks are still required.
    #[must_use]
    pub fn image(&self) -> &'a [u8] {
        self.image
    }

    /// The authenticated module name.
    #[must_use]
    pub fn name(&self) -> &'a str {
        self.name
    }

    /// Authenticated dependency names in ascending order.
    pub fn dependencies(&self) -> impl Iterator<Item = &'a str> {
        let mut bytes = self.dependencies;
        core::iter::from_fn(move || {
            let (name, rest) = decode_dependency(bytes)?;
            bytes = rest;
            Some(name)
        })
    }
}

impl ModuleTrust<'_> {
    /// Authenticate a complete package from an untrusted source.
    pub fn verify_package<'a>(&self, bytes: &'a [u8]) -> Result<VerifiedModule<'a>, TrustError> {
        let (magic, bytes) = bytes.split_first_chunk::<8>().ok_or(TrustError::Package)?;
        if magic != PACKAGE_MAGIC {
            return Err(TrustError::Package);
        }
        let (length, rest) = bytes.split_first_chunk::<4>().ok_or(TrustError::Package)?;
        let length =
            usize::try_from(u32::from_le_bytes(*length)).map_err(|_| TrustError::Package)?;
        let (signed, rest) = rest.split_at_checked(length).ok_or(TrustError::Package)?;
        let (signature, image) = rest.split_first_chunk::<64>().ok_or(TrustError::Package)?;
        if image.is_empty() {
            return Err(TrustError::Package);
        }
        self.verify(signed, signature, image)
    }

    /// Authenticate a package without allocation or any ELF parsing or mapping.
    ///
    /// The Ed25519 signature covers the canonical little-endian manifest,
    /// including the expected SHA-256 digest of the exact module image.
    pub fn verify<'a>(
        &self,
        signed: &'a [u8],
        signature: &[u8],
        image: &'a [u8],
    ) -> Result<VerifiedModule<'a>, TrustError> {
        if signature.is_empty() {
            return Err(TrustError::Unsigned);
        }
        let signature = Signature::from_slice(signature).map_err(|_| TrustError::Signature)?;
        let manifest = Manifest::parse(signed)?;
        let mut matches = self.keys.iter().filter(|key| key.id == manifest.key);
        let key = matches.next().ok_or(TrustError::KeyUnknown)?;
        if matches.next().is_some() {
            return Err(TrustError::Keyring);
        }
        if key.revoked {
            return Err(TrustError::KeyRevoked);
        }
        let public = VerifyingKey::from_bytes(&key.public).map_err(|_| TrustError::Keyring)?;
        public
            .verify_strict(signed, &signature)
            .map_err(|_| TrustError::Signature)?;
        if manifest.abi != self.abi {
            return Err(TrustError::Abi);
        }
        if manifest.build != self.build {
            return Err(TrustError::Build);
        }
        if !self.allowed.iter().any(|entry| {
            entry.name == manifest.name
                && entry.key == manifest.key
                && entry.abi.contains(&manifest.abi)
                && entry.image_sha256 == manifest.image_sha256
        }) {
            return Err(TrustError::NotAllowed);
        }
        let digest: [u8; 32] = Sha256::digest(image).into();
        if digest != manifest.image_sha256 {
            return Err(TrustError::ImageHash);
        }
        Ok(VerifiedModule {
            image,
            name: manifest.name,
            dependencies: manifest.dependencies,
        })
    }
}

struct Manifest<'a> {
    abi: u32,
    key: u32,
    build: [u8; 32],
    image_sha256: [u8; 32],
    name: &'a str,
    dependencies: &'a [u8],
}

impl<'a> Manifest<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, TrustError> {
        let (header, bytes) = bytes
            .split_first_chunk::<HEADER_BYTES>()
            .ok_or(TrustError::Manifest)?;
        if &header[..8] != MAGIC {
            return Err(TrustError::Manifest);
        }
        let abi = u32::from_le_bytes(field(header, 8)?);
        let key = u32::from_le_bytes(field(header, 12)?);
        let name_len = u16::from_le_bytes(field(header, 16)?);
        let count = u16::from_le_bytes(field(header, 18)?);
        if count > MAX_DEPENDENCIES {
            return Err(TrustError::Manifest);
        }
        let (name, dependencies) = bytes
            .split_at_checked(usize::from(name_len))
            .ok_or(TrustError::Manifest)?;
        let name = decode_name(name).ok_or(TrustError::Manifest)?;
        let mut rest = dependencies;
        let mut previous = "";
        for _ in 0..count {
            let (dependency, tail) = decode_dependency(rest).ok_or(TrustError::Manifest)?;
            if dependency <= previous || dependency == name {
                return Err(TrustError::Manifest);
            }
            rest = tail;
            previous = dependency;
        }
        if !rest.is_empty() {
            return Err(TrustError::Manifest);
        }
        Ok(Self {
            abi,
            key,
            build: field(header, 20)?,
            image_sha256: field(header, 52)?,
            name,
            dependencies,
        })
    }
}

fn field<const N: usize>(
    header: &[u8; HEADER_BYTES],
    offset: usize,
) -> Result<[u8; N], TrustError> {
    header
        .get(offset..offset + N)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(TrustError::Manifest)
}

fn decode_dependency(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let (&len, bytes) = bytes.split_first()?;
    let (name, rest) = bytes.split_at_checked(usize::from(len))?;
    Some((decode_name(name)?, rest))
}

fn decode_name(bytes: &[u8]) -> Option<&str> {
    let (&first, rest) = bytes.split_first()?;
    let token = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    if bytes.len() > MAX_NAME
        || !token(first)
        || rest
            .iter()
            .any(|&byte| !token(byte) && !b"-_.".contains(&byte))
    {
        return None;
    }
    str::from_utf8(bytes).ok()
}
