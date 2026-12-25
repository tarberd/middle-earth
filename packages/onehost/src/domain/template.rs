use std::path::{Path, PathBuf};
use thiserror::Error;

use super::element::{DomainXmlElement, DomainXmlParseError};

/// XML namespace URI identifying Onehost-managed domain metadata.
pub const ONEHOST_METADATA_NAMESPACE: &str = "https://middle-earth.internal/onehost";

/// Enumerates errors that can occur during domain template XML synthesis.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum DomainTemplateSynthesisError {
    #[error("Failed to parse domain template XML: {0}")]
    XmlParseError(#[from] DomainXmlParseError),

    #[error(
        "Template XML root element must be <domain>, but found an alternative root or empty document"
    )]
    MissingRootDomainElement,

    #[error(
        "No <name> element found in template XML: expected a <name> element to inject instance identity"
    )]
    MissingNameElement,

    #[error(
        "No <uuid> element found in template XML: expected a <uuid> element to inject instance UUID"
    )]
    MissingUuidElement,

    #[error(
        "Template XML is missing <metadata><onehost:instance xmlns:onehost='{ONEHOST_METADATA_NAMESPACE}' os-disk='...'/>"
    )]
    MissingOnehostMetadata,

    #[error(
        "No designated OS disk found in template XML: expected exactly one <disk device='disk'> element with <target dev='{target_device}'/>"
    )]
    MissingDesignatedOsDisk { target_device: String },

    #[error(
        "Ambiguous template XML: expected exactly one designated OS disk matching <target dev='{target_device}'/>, but found {count}"
    )]
    MultipleDesignatedOsDisksFound { target_device: String, count: usize },

    #[error("Path for '{field_name}' is not valid UTF-8: '{}'", path.display())]
    NonUtf8Path {
        field_name: &'static str,
        path: PathBuf,
    },
}

/// Parameters supplied to `DomainTemplateEngine` to synthesize concrete Domain XML.
pub struct DomainTemplateInjectionParameters<'a> {
    pub instance_name: &'a str,
    pub instance_uuid: &'a str,
    pub overlay_disk_path: &'a Path,
    pub instance_nvram_path: &'a Path,
    pub nvram_template_path: Option<&'a Path>,
}

/// Transforms declarative Libvirt Domain Template XML into concrete, instance-specific Domain XML.
pub struct DomainTemplateEngine;

impl DomainTemplateEngine {
    fn parse_and_validate_template(
        template_xml_content: &str,
    ) -> Result<(DomainXmlElement, String), DomainTemplateSynthesisError> {
        let template_root = DomainXmlElement::parse(template_xml_content)?;

        (template_root.tag_name == "domain")
            .then_some(())
            .ok_or(DomainTemplateSynthesisError::MissingRootDomainElement)?;

        template_root
            .has_child("name")
            .then_some(())
            .ok_or(DomainTemplateSynthesisError::MissingNameElement)?;

        template_root
            .has_child("uuid")
            .then_some(())
            .ok_or(DomainTemplateSynthesisError::MissingUuidElement)?;

        let os_disk_target = Self::extract_os_disk_target_from_element(&template_root)
            .ok_or(DomainTemplateSynthesisError::MissingOnehostMetadata)?;

        let designated_disk_count = template_root
            .find_child_by_tag("devices")
            .map(|devices| {
                devices
                    .find_children("disk")
                    .filter(|disk| Self::is_matching_os_disk(disk, &os_disk_target))
                    .count()
            })
            .unwrap_or(0);

        match designated_disk_count {
            0 => Err(DomainTemplateSynthesisError::MissingDesignatedOsDisk {
                target_device: os_disk_target,
            }),
            1 => Ok((template_root, os_disk_target)),
            count => Err(
                DomainTemplateSynthesisError::MultipleDesignatedOsDisksFound {
                    target_device: os_disk_target,
                    count,
                },
            ),
        }
    }

    fn path_to_utf8<'a>(
        field_name: &'static str,
        path: &'a Path,
    ) -> Result<&'a str, DomainTemplateSynthesisError> {
        path.to_str()
            .ok_or_else(|| DomainTemplateSynthesisError::NonUtf8Path {
                field_name,
                path: path.to_path_buf(),
            })
    }

    /// Ingests a domain template XML string and returns the concrete Domain XML string via pure functional AST transformation.
    pub fn synthesize_concrete_domain_xml(
        template_xml_content: &str,
        injection_parameters: &DomainTemplateInjectionParameters,
    ) -> Result<String, DomainTemplateSynthesisError> {
        let overlay_disk_path =
            Self::path_to_utf8("overlay_disk_path", injection_parameters.overlay_disk_path)?;
        let instance_nvram_path = Self::path_to_utf8(
            "instance_nvram_path",
            injection_parameters.instance_nvram_path,
        )?;
        let nvram_template_path = injection_parameters
            .nvram_template_path
            .map(|path| Self::path_to_utf8("nvram_template_path", path))
            .transpose()?;

        let (template_root, os_disk_target) =
            Self::parse_and_validate_template(template_xml_content)?;

        let DomainXmlElement {
            attributes,
            children,
            ..
        } = template_root;

        let transformed_children: Vec<DomainXmlElement> = children
            .into_iter()
            .map(|child| match child.tag_name.as_str() {
                "name" => child.with_replaced_text(injection_parameters.instance_name),
                "uuid" => child.with_replaced_text(injection_parameters.instance_uuid),
                "os" => Self::transform_os_node(child, instance_nvram_path, nvram_template_path),
                "devices" => {
                    Self::transform_devices_node(child, &os_disk_target, overlay_disk_path)
                }
                _ => child,
            })
            .collect();

        let transformed_domain = DomainXmlElement::new("domain")
            .with_attributes(attributes)
            .with_children(transformed_children);

        Ok(transformed_domain.to_xml_string(0))
    }

    /// Inspects domain XML and returns `true` when it carries the `<onehost:instance/>` metadata marker.
    pub fn is_onehost_managed_domain(domain_xml: &str) -> Result<bool, DomainXmlParseError> {
        let root = DomainXmlElement::parse(domain_xml)?;
        let is_managed = root.find_child_by_tag("metadata").is_some_and(|metadata| {
            metadata.children.iter().any(|child| {
                child.tag_name == "onehost:instance"
                    && child.has_attribute_value("xmlns:onehost", ONEHOST_METADATA_NAMESPACE)
            })
        });
        Ok(is_managed)
    }

    /// Extracts the designated OS disk target device (`os-disk` attribute) from Onehost domain metadata.
    pub fn extract_os_disk_target(domain_xml: &str) -> Result<Option<String>, DomainXmlParseError> {
        let root = DomainXmlElement::parse(domain_xml)?;
        Ok(Self::extract_os_disk_target_from_element(&root))
    }

    fn extract_os_disk_target_from_element(root: &DomainXmlElement) -> Option<String> {
        root.find_child_by_tag("metadata").and_then(|metadata| {
            metadata.children.iter().find_map(|child| {
                (child.tag_name == "onehost:instance"
                    && child.has_attribute_value("xmlns:onehost", ONEHOST_METADATA_NAMESPACE))
                .then(|| {
                    child
                        .get_attribute("os-disk")
                        .map(str::trim)
                        .filter(|dev| !dev.is_empty())
                        .map(ToString::to_string)
                })
                .flatten()
            })
        })
    }

    fn is_matching_os_disk(element: &DomainXmlElement, os_disk_target: &str) -> bool {
        element.has_attribute_value("device", "disk")
            && element.child_attribute("target", "dev") == Some(os_disk_target)
    }

    fn transform_os_node(
        os_node: DomainXmlElement,
        rendered_nvram_path: &str,
        nvram_template_path: Option<&str>,
    ) -> DomainXmlElement {
        let has_nvram = os_node.has_child("nvram");

        if has_nvram {
            os_node.transform_children(|child| {
                if child.tag_name == "nvram" {
                    let base_nvram = child.with_replaced_text(rendered_nvram_path);
                    Some(match nvram_template_path {
                        Some(template_path) => base_nvram.with_attribute("template", template_path),
                        None => base_nvram,
                    })
                } else {
                    Some(child)
                }
            })
        } else {
            let base_nvram = DomainXmlElement::with_text_node("nvram", rendered_nvram_path);
            let new_nvram = match nvram_template_path {
                Some(template_path) => base_nvram.with_attribute("template", template_path),
                None => base_nvram,
            };
            os_node.with_child(new_nvram)
        }
    }

    fn transform_devices_node(
        devices_node: DomainXmlElement,
        os_disk_target: &str,
        overlay_disk_path: &str,
    ) -> DomainXmlElement {
        devices_node.transform_children(|child| {
            if child.tag_name == "disk" && Self::is_matching_os_disk(&child, os_disk_target) {
                Some(Self::transform_designated_disk(child, overlay_disk_path))
            } else {
                Some(child)
            }
        })
    }

    fn transform_designated_disk(
        disk: DomainXmlElement,
        overlay_disk_path: &str,
    ) -> DomainXmlElement {
        let DomainXmlElement {
            tag_name,
            attributes,
            children,
            ..
        } = disk;

        let preserved_driver_attributes: Vec<(String, String)> = children
            .iter()
            .find(|child| child.tag_name == "driver")
            .map(|existing_driver| {
                existing_driver
                    .attributes
                    .iter()
                    .filter(|(key, _)| key != "name" && key != "type")
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let remaining_children: Vec<DomainXmlElement> = children
            .into_iter()
            .filter(|child| child.tag_name != "driver" && child.tag_name != "source")
            .collect();

        let driver_node = preserved_driver_attributes.into_iter().fold(
            DomainXmlElement::new("driver")
                .with_attribute("name", "qemu")
                .with_attribute("type", "qcow2"),
            |element, (key, value)| element.with_attribute(key, value),
        );

        let source_node = DomainXmlElement::new("source").with_attribute("file", overlay_disk_path);

        let final_children: Vec<DomainXmlElement> = [driver_node, source_node]
            .into_iter()
            .chain(remaining_children)
            .collect();

        DomainXmlElement::new(tag_name)
            .with_attributes(attributes)
            .with_children(final_children)
    }
}
