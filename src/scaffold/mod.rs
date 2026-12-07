//! Scaffold module for generating new Soli MVC applications.
//!
//! Provides functionality for `soli new app_name` command and resource scaffolding.

pub mod app_generator;
pub mod app_links_generator;
pub mod audit_generator;
pub mod auth_extras_generator;
pub mod auth_generator;
pub mod client_generator;
pub mod component_generator;
pub mod controller_generator;
pub mod devices_generator;
pub mod engine;
pub mod feature_generator;
pub mod mailer_generator;
pub mod migration_generator;
pub mod model_generator;
pub mod oauth_generator;
pub mod offline_generator;
pub mod oidc_generator;
pub mod passkeys_generator;
pub mod privacy_generator;
pub mod saml_generator;
pub mod scim_generator;
pub mod seed_generator;
pub mod templates;
pub mod two_factor_generator;
pub mod ui;
pub mod utils;
pub mod view_generator;

use std::path::Path;

use crate::scaffold::app_generator::write_file;
use crate::scaffold::controller_generator::{create_controller, create_tests};
use crate::scaffold::migration_generator::create_migration;
use crate::scaffold::model_generator::create_model;
use crate::scaffold::utils::{to_pascal_case, to_snake_case, to_snake_case_plural};
use crate::scaffold::view_generator::{create_form_partial, create_views};

/// A field definition parsed from scaffold arguments
#[derive(Debug, Clone)]
pub struct FieldDefinition {
    name: String,
    field_type: String,
}

impl FieldDefinition {
    pub fn parse(field_str: &str) -> Option<Self> {
        let parts: Vec<&str> = field_str.split(':').collect();
        match parts.as_slice() {
            [name, field_type] => Some(Self {
                name: name.to_string(),
                field_type: field_type.to_string(),
            }),
            _ => None,
        }
    }

    pub fn to_snake_case(&self) -> String {
        utils::to_snake_case(&self.name)
    }

    pub fn to_title_case(&self) -> String {
        utils::to_title_case(&self.name)
    }

    /// The field in the model's body (`published: Bool = false`), which casts
    /// what a form sends; `None` for a type the model does not cast, or a name
    /// that is a keyword and cannot start a declaration.
    pub fn declaration(&self) -> Option<String> {
        let ty = match self.field_type.as_str() {
            // A day is its ISO text: a `DateTime` would add a time and a zone.
            "string" | "text" | "email" | "password" | "url" | "date" => "String",
            "integer" | "int" => "Int",
            "float" | "number" => "Float",
            "decimal" => "Decimal",
            "boolean" | "bool" => "Bool = false",
            "datetime" => "DateTime",
            _ => return None,
        };
        let name = self.to_snake_case();
        if crate::lexer::TokenKind::keyword(&name).is_some() {
            return None;
        }
        Some(format!("{name}: {ty}"))
    }
}

/// Create scaffold for a resource with field definitions
pub fn create_scaffold_with_fields(
    folder: &str,
    name: &str,
    fields: &[String],
) -> Result<(), String> {
    let app_path = Path::new(folder);

    if !app_path.exists() {
        return Err(format!("Directory '{}' does not exist", folder));
    }

    if !app_path.is_dir() {
        return Err(format!("'{}' is not a directory", folder));
    }

    // The model name, singular whichever way it was typed: `scaffold posts`
    // builds `Post`, `posts_controller.sl`, `/posts` like `scaffold post`.
    let singular = crate::inflect::singularize(&to_snake_case(name));
    let name = singular.as_str();

    let parsed_fields: Vec<FieldDefinition> = fields
        .iter()
        .filter_map(|f| FieldDefinition::parse(f))
        .collect();
    if parsed_fields.iter().any(|f| f.field_type == "password") {
        println!(
            "  \x1b[33mNote:\x1b[0m a `password` field is stored as it is typed. The generated \
             views do not display it, but it is not hashed: for sign-in, use \
             \x1b[36msoli generate auth\x1b[0m; for another secret, `encrypts` it in the model."
        );
    }

    // Ensure directory structure exists
    ensure_directory_structure(app_path)?;

    // Create model
    create_model(app_path, name, &parsed_fields)?;

    // Create controller
    create_controller(app_path, name, &parsed_fields)?;

    // Create views (index, show, new, edit)
    create_views(app_path, name, &parsed_fields)?;

    // Create form partial (shared by new/edit)
    create_form_partial(app_path, name, &parsed_fields)?;

    // Create migration
    create_migration(app_path, name, &parsed_fields)?;

    // Create tests
    create_tests(app_path, name, &parsed_fields)?;

    // Add routes
    add_routes(app_path, name)?;

    Ok(())
}

fn ensure_directory_structure(app_path: &Path) -> Result<(), String> {
    use std::fs;

    let dirs = [
        "app/models",
        "app/models/concerns",
        "app/controllers",
        "app/views",
        "tests",
        "tests/models",
        "tests/controllers",
        "config",
        "db/migrations",
    ];

    for dir in dirs {
        let path = app_path.join(dir);
        if !path.exists() {
            fs::create_dir_all(&path)
                .map_err(|e| format!("Failed to create directory '{}': {}", path.display(), e))?;
        }
    }

    Ok(())
}

fn add_routes(app_path: &Path, name: &str) -> Result<(), String> {
    use std::fs;

    let resource_name = to_snake_case_plural(name);
    let routes_file = app_path.join("config/routes.sl");

    let new_routes = format!(
        r#"

# {name} resource routes
get("/{resource}", "{resource}#index")
get("/{resource}/new", "{resource}#new")
post("/{resource}", "{resource}#create")
get("/{resource}/:id", "{resource}#show")
get("/{resource}/:id/edit", "{resource}#edit")
put("/{resource}/:id", "{resource}#update")
patch("/{resource}/:id", "{resource}#update")
delete("/{resource}/:id", "{resource}#delete")
"#,
        name = name,
        resource = resource_name
    );

    if routes_file.exists() {
        let mut content = fs::read_to_string(&routes_file)
            .map_err(|e| format!("Failed to read routes file: {}", e))?;
        content.push_str(&new_routes);
        write_file(&routes_file, &content)?;
        println!("  Updated: {}/config/routes.sl", app_path.display());
    } else {
        write_file(&routes_file, &new_routes)?;
    }

    Ok(())
}

/// Print success message after creating a scaffold.
///
/// The paths are derived exactly as the generators derive them: the model
/// file takes the singular (`post_model.sl`), the controller and its spec the
/// plural the routes name (`posts_controller.sl`), whichever way the name was
/// typed. Printing the raw name listed files that were never written.
pub fn print_scaffold_success_message(name: &str) {
    let singular = crate::inflect::singularize(&to_snake_case(name));
    let model_file = to_snake_case(&singular);
    let resource = to_snake_case_plural(&singular);

    println!();
    println!(
        "  \x1b[32m\x1b[1mSuccess!\x1b[0m Created scaffold for \x1b[1m{}\x1b[0m",
        to_pascal_case(&singular)
    );
    println!();
    println!("  \x1b[2mGenerated files:\x1b[0m");
    println!();
    for path in scaffold_generated_paths(&model_file, &resource) {
        println!("    \x1b[36m{}\x1b[0m", path);
    }
    println!();
    println!("  \x1b[2mTest files:\x1b[0m");
    println!();
    println!(
        "    \x1b[36mtests/controllers/{}_controller_spec.sl\x1b[0m",
        resource
    );
    println!();
    println!("  \x1b[2mRoutes added to:\x1b[0m \x1b[36mconfig/routes.sl\x1b[0m");
    println!();
}

fn scaffold_generated_paths(model_file: &str, resource: &str) -> Vec<String> {
    let mut paths = vec![
        format!("app/models/{}_model.sl", model_file),
        format!("app/controllers/{}_controller.sl", resource),
    ];
    for view in ["index", "show", "new", "edit", "_form"] {
        paths.push(format!("app/views/{}/{}.html.slv", resource, view));
    }
    paths
}

// Re-export public functions for backward compatibility
pub use app_generator::create_app;
pub use app_links_generator::{create_app_links, print_app_links_success_message, AppLinksOptions};
pub use audit_generator::{create_audit, print_audit_success_message};
pub use auth_extras_generator::{
    create_api_tokens, create_impersonation, create_magic_link, print_auth_extras_success_message,
};
pub use auth_generator::{create_auth, create_auth_with, print_auth_success_message};
pub use client_generator::{
    create_client, print_client_success_message, ClientFlags, ClientOptions,
};
pub use component_generator::create_component;
pub use devices_generator::{create_devices, print_devices_success_message};
pub use engine::create_engine;
pub use feature_generator::create_feature;
pub use mailer_generator::create_mailer;
pub use oauth_generator::create_oauth;
pub use offline_generator::{create_offline, print_offline_success_message};
pub use oidc_generator::{create_oidc_provider, print_oidc_success_message};
pub use passkeys_generator::{create_passkeys, print_passkeys_success_message};
pub use privacy_generator::{create_privacy, print_privacy_success_message};
pub use saml_generator::{create_saml, print_saml_success_message};
pub use scim_generator::{create_scim, print_scim_success_message};
pub use two_factor_generator::{create_two_factor, print_two_factor_success_message};

#[cfg(test)]
mod tests {
    use super::*;

    /// Every path the summary prints must be a file the scaffold wrote,
    /// whichever way the name is typed.
    #[test]
    fn summary_paths_are_the_files_written() {
        for typed in ["Article", "articles", "blog_post"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::write(root.join("soli.toml"), "").unwrap();
            create_scaffold_with_fields(root.to_str().unwrap(), typed, &["title:string".into()])
                .unwrap();

            let singular = crate::inflect::singularize(&to_snake_case(typed));
            let resource = to_snake_case_plural(&singular);
            let mut paths = scaffold_generated_paths(&to_snake_case(&singular), &resource);
            paths.push(format!("tests/controllers/{}_controller_spec.sl", resource));
            for path in paths {
                assert!(
                    root.join(&path).exists(),
                    "{typed}: summary lists missing {path}"
                );
            }
        }
    }
}
