use onehost::xdg::{XdgBaseDirectories, XdgDirectoryResolutionError};
use std::collections::HashMap;
use std::path::PathBuf;

#[test]
fn test_explicit_xdg_environment_variables_are_honored() {
    let environment_variables: HashMap<String, String> = [
        ("XDG_CONFIG_HOME", "/custom/config"),
        ("XDG_CACHE_HOME", "/custom/cache"),
    ]
    .into_iter()
    .map(|(env_key, env_value)| (env_key.to_string(), env_value.to_string()))
    .collect();

    let resolver = XdgBaseDirectories::from_environment_lookup(move |variable_name| {
        environment_variables.get(variable_name).cloned()
    });

    assert_eq!(
        resolver
            .configuration_home()
            .expect("resolve configuration_home"),
        PathBuf::from("/custom/config")
    );
    assert_eq!(
        resolver.cache_home().expect("resolve cache_home"),
        PathBuf::from("/custom/cache")
    );
    assert_eq!(
        resolver.lookup_variable("XDG_CONFIG_HOME"),
        Some("/custom/config".to_string())
    );
    assert_eq!(resolver.lookup_variable("UNSET_VAR"), None);
}

#[test]
fn test_fallback_to_home_directory_when_xdg_variables_are_unset() {
    let environment_variables: HashMap<String, String> = [("HOME", "/home/testuser")]
        .into_iter()
        .map(|(env_key, env_value)| (env_key.to_string(), env_value.to_string()))
        .collect();

    let resolver = XdgBaseDirectories::from_environment_lookup(move |variable_name| {
        environment_variables.get(variable_name).cloned()
    });

    assert_eq!(
        resolver
            .configuration_home()
            .expect("resolve configuration_home"),
        PathBuf::from("/home/testuser/.config")
    );
    assert_eq!(
        resolver.cache_home().expect("resolve cache_home"),
        PathBuf::from("/home/testuser/.cache")
    );
}

#[test]
fn test_missing_home_directory_returns_error_when_fallback_is_needed() {
    let environment_variables = HashMap::<String, String>::new();

    let resolver = XdgBaseDirectories::from_environment_lookup(move |variable_name| {
        environment_variables.get(variable_name).cloned()
    });

    assert!(matches!(
        resolver.configuration_home(),
        Err(XdgDirectoryResolutionError::MissingHomeDirectory { fallback_target }) if fallback_target == ".config"
    ));

    assert!(matches!(
        resolver.cache_home(),
        Err(XdgDirectoryResolutionError::MissingHomeDirectory { fallback_target }) if fallback_target == ".cache"
    ));
}

#[test]
fn test_relative_path_in_xdg_environment_variable_is_rejected() {
    let environment_variables: HashMap<String, String> = [("XDG_CONFIG_HOME", "relative/config")]
        .into_iter()
        .map(|(env_key, env_value)| (env_key.to_string(), env_value.to_string()))
        .collect();

    let resolver = XdgBaseDirectories::from_environment_lookup(move |variable_name| {
        environment_variables.get(variable_name).cloned()
    });

    assert!(matches!(
        resolver.configuration_home(),
        Err(XdgDirectoryResolutionError::RelativePathNotAllowed {
            variable_name,
            provided_path,
        }) if variable_name == "XDG_CONFIG_HOME" && provided_path == std::path::Path::new("relative/config")
    ));
}

#[test]
fn test_application_specific_directories_append_application_name() {
    let environment_variables: HashMap<String, String> = [
        ("XDG_CONFIG_HOME", "/custom/config"),
        ("XDG_CACHE_HOME", "/custom/cache"),
    ]
    .into_iter()
    .map(|(env_key, env_value)| (env_key.to_string(), env_value.to_string()))
    .collect();

    let resolver = XdgBaseDirectories::from_environment_lookup(move |variable_name| {
        environment_variables.get(variable_name).cloned()
    });

    assert_eq!(
        resolver
            .onehost_configuration_directory()
            .expect("resolve onehost_configuration_directory"),
        PathBuf::from("/custom/config/onehost")
    );
    assert_eq!(
        resolver
            .onehost_cache_directory()
            .expect("resolve onehost_cache_directory"),
        PathBuf::from("/custom/cache/onehost")
    );
}
