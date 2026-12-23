use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use thiserror::Error;

/// Enumerates errors that can occur while parsing an image tag specification.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImageTagParseError {
    #[error(
        "Invalid image tag format '{raw_tag}': expected exactly {expected_segments} segments separated by '/', but found {actual_segments}"
    )]
    InvalidSegmentCount {
        raw_tag: String,
        expected_segments: usize,
        actual_segments: usize,
    },

    #[error("Invalid image tag format '{raw_tag}': segment at index {segment_index} is empty")]
    EmptySegment {
        raw_tag: String,
        segment_index: usize,
    },

    #[error("Invalid image tag format '{raw_tag}': UUP ID '{uup_id}' is not a valid RFC-4122 UUID")]
    InvalidUupId { raw_tag: String, uup_id: String },

    #[error(
        "Invalid image tag format '{raw_tag}': language '{language}' is not a valid BCP-47 language tag"
    )]
    InvalidLanguage { raw_tag: String, language: String },

    #[error(
        "Invalid image tag format '{raw_tag}': revision '{revision}' must be a positive integer prefixed with 'r' (e.g. 'r1')"
    )]
    InvalidRevision { raw_tag: String, revision: String },
}

/// Enumerates errors that can occur during content-addressed flavor resolution.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FlavorResolutionError {
    #[error(
        "Unknown base image flavor '{requested_flavor}'. Available flavors: {available_flavors:?}"
    )]
    UnknownFlavor {
        requested_flavor: String,
        available_flavors: Vec<String>,
    },

    #[error("Nix store path for flavor must be an absolute path, but got relative path: {path}")]
    RelativeNixStorePathNotAllowed { path: PathBuf },

    #[error("Content hash for flavor derivation cannot be empty")]
    EmptyContentHash,
}

/// Helper function to validate if a string conforms to RFC-4122 8-4-4-4-12 hex syntax.
pub fn is_valid_rfc4122(raw_uuid: &str) -> bool {
    crate::config::model::InstanceUuid::is_valid_rfc4122(raw_uuid)
}

/// Helper function to validate if a string conforms to BCP-47 language tag syntax.
pub fn is_valid_bcp47(tag: &str) -> bool {
    let subtags: Vec<&str> = tag.split('-').collect();
    if subtags.is_empty() {
        return false;
    }
    let primary = subtags[0];
    if !(primary.len() == 2 || primary.len() == 3)
        || !primary
            .chars()
            .all(|character| character.is_ascii_alphabetic())
    {
        return false;
    }
    subtags.iter().skip(1).all(|subtag| {
        subtag.len() >= 2
            && subtag.len() <= 8
            && subtag
                .chars()
                .all(|character| character.is_ascii_alphanumeric())
    })
}

/// Parses a canonical revision segment (`r<N>` where `N >= 1`, no leading zeros).
fn parse_revision_segment(raw_tag: &str, segment: &str) -> Result<u32, ImageTagParseError> {
    let trimmed = segment.trim();
    let digits = trimmed
        .strip_prefix('r')
        .or_else(|| trimmed.strip_prefix('R'))
        .ok_or_else(|| ImageTagParseError::InvalidRevision {
            raw_tag: raw_tag.to_string(),
            revision: trimmed.to_string(),
        })?;
    let is_canonical_digits = !digits.is_empty()
        && !digits.starts_with('0')
        && digits.chars().all(|character| character.is_ascii_digit());
    if !is_canonical_digits {
        return Err(ImageTagParseError::InvalidRevision {
            raw_tag: raw_tag.to_string(),
            revision: trimmed.to_string(),
        });
    }
    digits
        .parse::<u32>()
        .ok()
        .filter(|&revision| revision >= 1)
        .ok_or_else(|| ImageTagParseError::InvalidRevision {
            raw_tag: raw_tag.to_string(),
            revision: trimmed.to_string(),
        })
}

/// Validates the shared Canonical Release Tuple (`uup_id`, `edition`, `language`).
fn validate_release_tuple(
    raw_tag: &str,
    uup_id: &str,
    edition: &str,
    language: &str,
) -> Result<(), ImageTagParseError> {
    if uup_id.is_empty() {
        Err(ImageTagParseError::EmptySegment {
            raw_tag: raw_tag.to_string(),
            segment_index: 0,
        })
    } else if !is_valid_rfc4122(uup_id) {
        Err(ImageTagParseError::InvalidUupId {
            raw_tag: raw_tag.to_string(),
            uup_id: uup_id.to_string(),
        })
    } else if edition.is_empty() {
        Err(ImageTagParseError::EmptySegment {
            raw_tag: raw_tag.to_string(),
            segment_index: 1,
        })
    } else if language.is_empty() {
        Err(ImageTagParseError::EmptySegment {
            raw_tag: raw_tag.to_string(),
            segment_index: 2,
        })
    } else if !is_valid_bcp47(language) {
        Err(ImageTagParseError::InvalidLanguage {
            raw_tag: raw_tag.to_string(),
            language: language.to_string(),
        })
    } else {
        Ok(())
    }
}

/// Canonical Stage 1 Windows installation ISO tag: `<uup_id>/<edition>/<language>/r<iso_rev>`.
/// Example: `ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r1`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IsoTagSpecification {
    pub uup_id: String,
    pub edition: String,
    pub language: String,
    pub revision: u32,
}

impl IsoTagSpecification {
    /// Constructs a new `IsoTagSpecification` from verified segments.
    pub fn new(
        uup_id: impl Into<String>,
        edition: impl Into<String>,
        language: impl Into<String>,
        revision: u32,
    ) -> Result<Self, ImageTagParseError> {
        let uup_id = uup_id.into().trim().to_ascii_lowercase();
        let edition = edition.into().trim().to_ascii_lowercase();
        let language = language.into().trim().to_ascii_lowercase();

        let raw_tag = format!("{uup_id}/{edition}/{language}/r{revision}");
        validate_release_tuple(&raw_tag, &uup_id, &edition, &language)?;

        if revision == 0 {
            Err(ImageTagParseError::InvalidRevision {
                raw_tag,
                revision: "r0".to_string(),
            })
        } else {
            Ok(Self {
                uup_id,
                edition,
                language,
                revision,
            })
        }
    }

    /// Canonical Release Tuple `<uup_id>-<edition>-<language>` without revision.
    pub fn release_tuple(&self) -> String {
        format!("{}-{}-{}", self.uup_id, self.edition, self.language)
    }
}

impl FromStr for IsoTagSpecification {
    type Err = ImageTagParseError;

    fn from_str(raw_tag: &str) -> Result<Self, Self::Err> {
        let segments: Vec<&str> = raw_tag.split('/').collect();

        if segments.len() != 4 {
            Err(ImageTagParseError::InvalidSegmentCount {
                raw_tag: raw_tag.to_string(),
                expected_segments: 4,
                actual_segments: segments.len(),
            })
        } else if segments[3].trim().is_empty() {
            Err(ImageTagParseError::EmptySegment {
                raw_tag: raw_tag.to_string(),
                segment_index: 3,
            })
        } else {
            let revision = parse_revision_segment(raw_tag, segments[3])?;
            Self::new(segments[0], segments[1], segments[2], revision)
        }
    }
}

impl fmt::Display for IsoTagSpecification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}/{}/{}/r{}",
            self.uup_id, self.edition, self.language, self.revision
        )
    }
}

#[derive(Serialize)]
struct StructuredIsoTagRef<'a> {
    uup_id: &'a str,
    edition: &'a str,
    language: &'a str,
    revision: u32,
}

impl Serialize for IsoTagSpecification {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        StructuredIsoTagRef {
            uup_id: &self.uup_id,
            edition: &self.edition,
            language: &self.language,
            revision: self.revision,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StructuredIsoTag {
    uup_id: String,
    edition: String,
    language: String,
    revision: u32,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IsoTagRepresentation {
    Structured(StructuredIsoTag),
    String(String),
}

impl<'de> Deserialize<'de> for IsoTagSpecification {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let representation = IsoTagRepresentation::deserialize(deserializer)?;
        match representation {
            IsoTagRepresentation::String(tag_str) => {
                Self::from_str(&tag_str).map_err(serde::de::Error::custom)
            }
            IsoTagRepresentation::Structured(StructuredIsoTag {
                uup_id,
                edition,
                language,
                revision,
            }) => Self::new(uup_id, edition, language, revision).map_err(serde::de::Error::custom),
        }
    }
}

/// Canonical Stage 2 golden master image tag: `<uup_id>/<edition>/<language>/<flavor>/r<image_rev>`.
/// Example: `ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r1`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageTagSpecification {
    pub uup_id: String,
    pub edition: String,
    pub language: String,
    pub flavor: String,
    pub revision: u32,
}

impl ImageTagSpecification {
    /// Constructs a new `ImageTagSpecification` from verified segments.
    pub fn new(
        uup_id: impl Into<String>,
        edition: impl Into<String>,
        language: impl Into<String>,
        flavor: impl Into<String>,
        revision: u32,
    ) -> Result<Self, ImageTagParseError> {
        let uup_id = uup_id.into().trim().to_ascii_lowercase();
        let edition = edition.into().trim().to_ascii_lowercase();
        let language = language.into().trim().to_ascii_lowercase();
        let flavor = flavor.into().trim().to_string();

        let raw_tag = format!("{uup_id}/{edition}/{language}/{flavor}/r{revision}");
        validate_release_tuple(&raw_tag, &uup_id, &edition, &language)?;

        if flavor.is_empty() {
            Err(ImageTagParseError::EmptySegment {
                raw_tag,
                segment_index: 3,
            })
        } else if revision == 0 {
            Err(ImageTagParseError::InvalidRevision {
                raw_tag,
                revision: "r0".to_string(),
            })
        } else {
            Ok(Self {
                uup_id,
                edition,
                language,
                flavor,
                revision,
            })
        }
    }

    /// Canonical Release Tuple `<uup_id>-<edition>-<language>` without flavor, content hash, or revision.
    pub fn release_tuple(&self) -> String {
        format!("{}-{}-{}", self.uup_id, self.edition, self.language)
    }
}

impl FromStr for ImageTagSpecification {
    type Err = ImageTagParseError;

    fn from_str(raw_tag: &str) -> Result<Self, Self::Err> {
        let segments: Vec<&str> = raw_tag.split('/').collect();

        if segments.len() != 5 {
            Err(ImageTagParseError::InvalidSegmentCount {
                raw_tag: raw_tag.to_string(),
                expected_segments: 5,
                actual_segments: segments.len(),
            })
        } else if segments[4].trim().is_empty() {
            Err(ImageTagParseError::EmptySegment {
                raw_tag: raw_tag.to_string(),
                segment_index: 4,
            })
        } else {
            let revision = parse_revision_segment(raw_tag, segments[4])?;
            Self::new(segments[0], segments[1], segments[2], segments[3], revision)
        }
    }
}

impl fmt::Display for ImageTagSpecification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}/{}/{}/{}/r{}",
            self.uup_id, self.edition, self.language, self.flavor, self.revision
        )
    }
}

#[derive(Serialize)]
struct StructuredImageTagRef<'a> {
    uup_id: &'a str,
    edition: &'a str,
    language: &'a str,
    flavor: &'a str,
    revision: u32,
}

impl Serialize for ImageTagSpecification {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        StructuredImageTagRef {
            uup_id: &self.uup_id,
            edition: &self.edition,
            language: &self.language,
            flavor: &self.flavor,
            revision: self.revision,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StructuredImageTag {
    uup_id: String,
    edition: String,
    language: String,
    flavor: String,
    revision: u32,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ImageTagRepresentation {
    Structured(StructuredImageTag),
    String(String),
}

impl<'de> Deserialize<'de> for ImageTagSpecification {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let representation = ImageTagRepresentation::deserialize(deserializer)?;
        match representation {
            ImageTagRepresentation::String(tag_str) => {
                Self::from_str(&tag_str).map_err(serde::de::Error::custom)
            }
            ImageTagRepresentation::Structured(StructuredImageTag {
                uup_id,
                edition,
                language,
                flavor,
                revision,
            }) => Self::new(uup_id, edition, language, flavor, revision)
                .map_err(serde::de::Error::custom),
        }
    }
}

/// Represents declarative metadata describing a specific base image flavor's OEMDRV derivation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlavorDerivationMetadata {
    pub oemdrv_nix_store_path: PathBuf,
    pub content_hash: String,
}

impl FlavorDerivationMetadata {
    /// Creates and validates a new `FlavorDerivationMetadata` instance.
    pub fn new(
        oemdrv_nix_store_path: PathBuf,
        content_hash: String,
    ) -> Result<Self, FlavorResolutionError> {
        if !oemdrv_nix_store_path.is_absolute() {
            Err(FlavorResolutionError::RelativeNixStorePathNotAllowed {
                path: oemdrv_nix_store_path,
            })
        } else if content_hash.trim().is_empty() {
            Err(FlavorResolutionError::EmptyContentHash)
        } else {
            Ok(Self {
                oemdrv_nix_store_path,
                content_hash,
            })
        }
    }
}

/// Utility for resolving image tags and flavor metadata into concrete filesystem artifact paths.
pub struct ContentAddressedImageResolver;

impl ContentAddressedImageResolver {
    /// Look up the `FlavorDerivationMetadata` corresponding to an `ImageTagSpecification`
    /// from a registry of available flavors.
    pub fn lookup_flavor<'a>(
        image_tag: &ImageTagSpecification,
        flavor_registry: &'a HashMap<String, FlavorDerivationMetadata>,
    ) -> Result<&'a FlavorDerivationMetadata, FlavorResolutionError> {
        flavor_registry.get(&image_tag.flavor).ok_or_else(|| {
            let available_flavors: Vec<String> = flavor_registry
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            FlavorResolutionError::UnknownFlavor {
                requested_flavor: image_tag.flavor.clone(),
                available_flavors,
            }
        })
    }

    /// Generates the canonical filename for a golden master QCOW2 image:
    /// `${uup_id}-${edition}-${language}-${flavor}-${content_hash}-r${revision}.qcow2`
    pub fn resolve_golden_master_filename(
        image_tag: &ImageTagSpecification,
        flavor_metadata: &FlavorDerivationMetadata,
    ) -> String {
        Self::resolve_base_image_filename(image_tag, &flavor_metadata.content_hash)
    }

    /// Generates the canonical base image filename from an image tag and content hash:
    /// `${uup_id}-${edition}-${language}-${flavor}-${content_hash}-r${revision}.qcow2`
    pub fn resolve_base_image_filename(
        image_tag: &ImageTagSpecification,
        content_hash: &str,
    ) -> String {
        format!(
            "{}-{}-{}-r{}.qcow2",
            image_tag.release_tuple(),
            image_tag.flavor,
            content_hash,
            image_tag.revision
        )
    }

    /// Generates the canonical filename for a Stage 1 Windows installation ISO:
    /// `${uup_id}-${edition}-${language}-r${revision}.iso`
    pub fn resolve_iso_filename(iso_tag: &IsoTagSpecification) -> String {
        format!("{}-r{}.iso", iso_tag.release_tuple(), iso_tag.revision)
    }

    /// Resolves the absolute path to the Stage 1 Windows installation ISO in the depot ISO directory:
    /// `<depot_iso_directory>/${iso_filename}`
    pub fn resolve_depot_iso_path(
        depot_iso_directory: &Path,
        iso_tag: &IsoTagSpecification,
    ) -> PathBuf {
        depot_iso_directory.join(Self::resolve_iso_filename(iso_tag))
    }

    /// Resolves the absolute path to the golden master in the depot store directory:
    /// `<depot_store_directory>/${master_filename}`
    pub fn resolve_depot_master_path(
        depot_store_directory: &Path,
        image_tag: &ImageTagSpecification,
        flavor_metadata: &FlavorDerivationMetadata,
    ) -> PathBuf {
        let filename = Self::resolve_golden_master_filename(image_tag, flavor_metadata);
        depot_store_directory.join(filename)
    }

    /// Resolves the absolute path to the cached base image in the local storage pool:
    /// `<storage_pool_directory>/${master_filename}`
    pub fn resolve_storage_pool_base_path(
        storage_pool_directory: &Path,
        image_tag: &ImageTagSpecification,
        flavor_metadata: &FlavorDerivationMetadata,
    ) -> PathBuf {
        let filename = Self::resolve_golden_master_filename(image_tag, flavor_metadata);
        storage_pool_directory.join(filename)
    }

    /// Resolves the absolute path to an instance's volatile CoW overlay disk:
    /// `<storage_pool_directory>/<instance_name>.qcow2`
    pub fn resolve_instance_overlay_path(
        storage_pool_directory: &Path,
        instance_name: &str,
    ) -> PathBuf {
        storage_pool_directory.join(format!("{instance_name}.qcow2"))
    }
}
