use std::path::Path;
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
        "No designated OS disk found in template XML: expected exactly one <disk> element with onehost:role='os-disk'"
    )]
    MissingDesignatedOsDisk,

    #[error(
        "Ambiguous template XML: expected exactly one designated OS disk, but found {count} <disk> elements with onehost:role='os-disk'"
    )]
    MultipleDesignatedOsDisksFound { count: usize },

    #[error(
        "Designated OS disk in template XML is missing a non-empty <target dev='...'/> attribute"
    )]
    MissingOsDiskTargetDevice,
}

/// Parameters supplied to `DomainTemplateEngine` to synthesize concrete Domain XML.
pub struct DomainTemplateInjectionParameters<'a> {
    pub instance_name: &'a str,
    pub instance_uuid: &'a str,
    pub overlay_disk_path: &'a Path,
    pub instance_nvram_path: &'a Path,
    pub nvram_template_path: Option<&'a Path>,
    pub ovmf_code_path: Option<&'a Path>,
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

        // Validate designated OS disk count and target device
        let designated_disks: Vec<&DomainXmlElement> = template_root
            .find_child_by_tag("devices")
            .map(|devices| {
                devices
                    .find_children("disk")
                    .filter(|device_child| Self::is_designated_os_disk(device_child))
                    .collect()
            })
            .unwrap_or_default();

        let os_disk_target = match designated_disks.as_slice() {
            [] => Err(DomainTemplateSynthesisError::MissingDesignatedOsDisk),
            [os_disk] => os_disk
                .child_attribute("target", "dev")
                .map(str::trim)
                .filter(|dev| !dev.is_empty())
                .map(ToString::to_string)
                .ok_or(DomainTemplateSynthesisError::MissingOsDiskTargetDevice),
            multiple => Err(
                DomainTemplateSynthesisError::MultipleDesignatedOsDisksFound {
                    count: multiple.len(),
                },
            ),
        }?;

        Ok((template_root, os_disk_target))
    }

    /// Ingests a domain template XML string and returns the concrete Domain XML string via pure functional AST transformation.
    pub fn synthesize_concrete_domain_xml(
        template_xml_content: &str,
        injection_parameters: &DomainTemplateInjectionParameters,
    ) -> Result<String, DomainTemplateSynthesisError> {
        let (template_root, os_disk_target) =
            Self::parse_and_validate_template(template_xml_content)?;

        // 1. Strip xmlns:onehost attributes and transform children purely
        let DomainXmlElement {
            attributes,
            children,
            ..
        } = template_root;

        let sanitized_attributes: Vec<(String, String)> = attributes
            .into_iter()
            .filter(|(attribute_key, _)| {
                !attribute_key.starts_with("xmlns:onehost") && attribute_key != "onehost"
            })
            .collect();

        let has_metadata = children.iter().any(|child| child.tag_name == "metadata");

        let transformed_children: Vec<DomainXmlElement> = children
            .into_iter()
            .flat_map(|child| match child.tag_name.as_str() {
                "name" => vec![child.with_replaced_text(injection_parameters.instance_name)],
                "uuid" => {
                    let updated_uuid = child.with_replaced_text(injection_parameters.instance_uuid);
                    if has_metadata {
                        vec![updated_uuid]
                    } else {
                        vec![updated_uuid, Self::build_metadata_element(&os_disk_target)]
                    }
                }
                "metadata" => vec![Self::inject_onehost_metadata(child, &os_disk_target)],
                "os" => vec![Self::transform_os_node(child, injection_parameters)],
                "devices" => vec![Self::transform_devices_node(child, injection_parameters)],
                _ => vec![child],
            })
            .collect();

        let transformed_domain = DomainXmlElement::new("domain")
            .with_attributes(sanitized_attributes)
            .with_children(transformed_children);

        Ok(transformed_domain.to_xml_string(0))
    }

    /// Inspects domain XML and returns `true` when it carries the Onehost managed metadata marker.
    pub fn is_onehost_managed_domain(domain_xml: &str) -> Result<bool, DomainXmlParseError> {
        let root = DomainXmlElement::parse(domain_xml)?;
        let is_managed = root.find_child_by_tag("metadata").is_some_and(|metadata| {
            metadata.children.iter().any(|child| {
                child.tag_name == "onehost:instance"
                    && child.has_attribute_value("xmlns:onehost", ONEHOST_METADATA_NAMESPACE)
                    && child.has_attribute_value("managed", "true")
            })
        });
        Ok(is_managed)
    }

    /// Extracts the designated OS disk target device (`os-disk` attribute) from Onehost domain metadata.
    pub fn extract_os_disk_target(domain_xml: &str) -> Result<Option<String>, DomainXmlParseError> {
        let root = DomainXmlElement::parse(domain_xml)?;
        let target = root.find_child_by_tag("metadata").and_then(|metadata| {
            metadata.children.iter().find_map(|child| {
                (child.tag_name == "onehost:instance"
                    && child.has_attribute_value("xmlns:onehost", ONEHOST_METADATA_NAMESPACE)
                    && child.has_attribute_value("managed", "true"))
                .then(|| {
                    child
                        .get_attribute("os-disk")
                        .map(str::trim)
                        .filter(|dev| !dev.is_empty())
                        .map(ToString::to_string)
                })
                .flatten()
            })
        });
        Ok(target)
    }

    fn build_onehost_instance_marker(os_disk_target: &str) -> DomainXmlElement {
        DomainXmlElement::new("onehost:instance")
            .with_attribute("xmlns:onehost", ONEHOST_METADATA_NAMESPACE)
            .with_attribute("managed", "true")
            .with_attribute("os-disk", os_disk_target)
    }

    fn build_metadata_element(os_disk_target: &str) -> DomainXmlElement {
        DomainXmlElement::new("metadata")
            .with_child(Self::build_onehost_instance_marker(os_disk_target))
    }

    fn inject_onehost_metadata(
        metadata_node: DomainXmlElement,
        os_disk_target: &str,
    ) -> DomainXmlElement {
        metadata_node
            .transform_children(|child| (child.tag_name != "onehost:instance").then_some(child))
            .with_child(Self::build_onehost_instance_marker(os_disk_target))
    }

    fn is_designated_os_disk(element: &DomainXmlElement) -> bool {
        element.has_matching_attribute(|attribute_key, attribute_value| {
            (attribute_key == "onehost:role"
                || attribute_key.ends_with(":role")
                || attribute_key == "role")
                && attribute_value == "os-disk"
        })
    }

    fn transform_os_node(
        os_node: DomainXmlElement,
        injection_parameters: &DomainTemplateInjectionParameters,
    ) -> DomainXmlElement {
        let rendered_nvram_path = injection_parameters
            .instance_nvram_path
            .to_str()
            .unwrap_or("");

        let has_nvram = os_node.has_child("nvram");

        if has_nvram {
            os_node.transform_children(|child| {
                if child.tag_name == "nvram" {
                    let base_nvram = child.with_replaced_text(rendered_nvram_path);
                    Some(match injection_parameters.nvram_template_path {
                        Some(template_path) => base_nvram
                            .with_attribute("template", template_path.to_str().unwrap_or("")),
                        None => base_nvram,
                    })
                } else {
                    Some(child)
                }
            })
        } else {
            let base_nvram = DomainXmlElement::with_text_node("nvram", rendered_nvram_path);
            let new_nvram = match injection_parameters.nvram_template_path {
                Some(template_path) => {
                    base_nvram.with_attribute("template", template_path.to_str().unwrap_or(""))
                }
                None => base_nvram,
            };
            os_node.with_child(new_nvram)
        }
    }

    fn transform_devices_node(
        devices_node: DomainXmlElement,
        injection_parameters: &DomainTemplateInjectionParameters,
    ) -> DomainXmlElement {
        devices_node.transform_children(|child| {
            if child.tag_name == "disk" && Self::is_designated_os_disk(&child) {
                Some(Self::transform_designated_disk(
                    child,
                    injection_parameters.overlay_disk_path,
                ))
            } else {
                Some(child)
            }
        })
    }

    fn transform_designated_disk(
        disk: DomainXmlElement,
        overlay_disk_path: &Path,
    ) -> DomainXmlElement {
        let DomainXmlElement {
            tag_name,
            attributes,
            children,
            ..
        } = disk;

        let sanitized_attributes: Vec<(String, String)> = attributes
            .into_iter()
            .filter(|(attribute_key, _)| {
                !(attribute_key == "onehost:role"
                    || attribute_key.ends_with(":role")
                    || attribute_key == "role")
            })
            .collect();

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

        let source_node = DomainXmlElement::new("source")
            .with_attribute("file", overlay_disk_path.to_str().unwrap_or(""));

        let final_children: Vec<DomainXmlElement> = [driver_node, source_node]
            .into_iter()
            .chain(remaining_children)
            .collect();

        DomainXmlElement::new(tag_name)
            .with_attributes(sanitized_attributes)
            .with_children(final_children)
    }
}
